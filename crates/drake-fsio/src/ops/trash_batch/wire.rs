use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const MAX_FIELD: usize = 64 * 1024;
pub const MAX_MESSAGE: usize = 4 * 1024;
pub const MAX_OPERANDS: usize = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
}

impl Identity {
    fn encode(self) -> String {
        format!("{}:{}", self.dev, self.ino)
    }

    fn decode(field: &[u8]) -> Result<Self, WireError> {
        let text = std::str::from_utf8(field).map_err(|_| WireError::Malformed("identity"))?;
        let (dev, ino) = text
            .split_once(':')
            .ok_or(WireError::Malformed("identity"))?;
        Ok(Self {
            dev: parse_u64(dev.as_bytes())?,
            ino: parse_u64(ino.as_bytes())?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operand {
    pub path: PathBuf,
    pub expect: Option<Identity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    TooLong,
    Truncated,
    Malformed(&'static str),
    TooMany,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::TooLong => f.write_str("field too long"),
            WireError::Truncated => f.write_str("truncated"),
            WireError::Malformed(what) => write!(f, "malformed {what}"),
            WireError::TooMany => f.write_str("too many operands"),
        }
    }
}

fn parse_u64(field: &[u8]) -> Result<u64, WireError> {
    if field.is_empty() || field.len() > 20 || !field.iter().all(u8::is_ascii_digit) {
        return Err(WireError::Malformed("number"));
    }
    std::str::from_utf8(field)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or(WireError::Malformed("number"))
}

fn index(field: &[u8], n: usize) -> Result<usize, WireError> {
    let i = usize::try_from(parse_u64(field)?).map_err(|_| WireError::Malformed("index"))?;
    if i >= n {
        return Err(WireError::Malformed("index out of range"));
    }
    Ok(i)
}

fn push_field(buf: &mut Vec<u8>, field: &[u8]) {
    buf.extend_from_slice(field);
    buf.push(0);
}

pub fn encode_request(operands: &[Operand]) -> Vec<u8> {
    let mut buf = Vec::new();
    push_field(&mut buf, b"trash");
    for op in operands {
        push_field(&mut buf, op.path.as_os_str().as_bytes());
        match op.expect {
            Some(id) => push_field(&mut buf, id.encode().as_bytes()),
            None => push_field(&mut buf, b"-"),
        }
    }
    buf.push(0);
    buf
}

/// Splits NUL-terminated fields off a byte stream. Read fields are skipped by
/// `start` rather than drained one by one, which would shift the rest of the
/// buffer per field; `push` compacts once at least half the buffer is consumed,
/// so the cost is linear in the bytes pushed.
pub struct FieldReader {
    buf: Vec<u8>,
    start: usize,
}

impl Default for FieldReader {
    fn default() -> Self {
        Self::new()
    }
}

impl FieldReader {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            start: 0,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if self.start > 0 && self.start >= self.buf.len() / 2 {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    pub fn field(&mut self, max: usize) -> Result<Option<Vec<u8>>, WireError> {
        let unread = &self.buf[self.start..];
        match unread.iter().position(|&b| b == 0) {
            Some(len) if len > max => Err(WireError::TooLong),
            Some(len) => {
                let field = unread[..len].to_vec();
                self.start += len + 1;
                Ok(Some(field))
            }
            None if unread.len() > max => Err(WireError::TooLong),
            None => Ok(None),
        }
    }

    pub fn pending(&self) -> usize {
        self.buf.len() - self.start
    }
}

pub fn decode_request(bytes: &[u8]) -> Result<Vec<Operand>, WireError> {
    let mut reader = FieldReader::new();
    reader.push(bytes);
    let mut parser = RequestParser::new();
    loop {
        match reader.field(MAX_FIELD)? {
            Some(field) => {
                if let Some(ops) = parser.field(&field)? {
                    if reader.pending() != 0 {
                        return Err(WireError::Malformed("bytes after the request"));
                    }
                    return Ok(ops);
                }
            }
            None => return Err(WireError::Truncated),
        }
    }
}

pub struct RequestParser {
    started: bool,
    path: Option<PathBuf>,
    ops: Vec<Operand>,
    seen: std::collections::HashSet<Vec<u8>>,
}

impl Default for RequestParser {
    fn default() -> Self {
        Self::new()
    }
}

impl RequestParser {
    pub fn new() -> Self {
        Self {
            started: false,
            path: None,
            ops: Vec::new(),
            seen: std::collections::HashSet::default(),
        }
    }

    pub fn field(&mut self, field: &[u8]) -> Result<Option<Vec<Operand>>, WireError> {
        if !self.started {
            if field != b"trash" {
                return Err(WireError::Malformed("verb"));
            }
            self.started = true;
            return Ok(None);
        }
        match self.path.take() {
            None if field.is_empty() => {
                if self.ops.is_empty() {
                    return Err(WireError::Malformed("empty request"));
                }
                Ok(Some(std::mem::take(&mut self.ops)))
            }
            None => {
                if self.ops.len() >= MAX_OPERANDS {
                    return Err(WireError::TooMany);
                }
                if !self.seen.insert(field.to_vec()) {
                    return Err(WireError::Malformed("duplicate operand"));
                }
                self.path = Some(PathBuf::from(OsStr::from_bytes(field)));
                Ok(None)
            }
            Some(path) => {
                let expect = match field {
                    b"-" => None,
                    other => Some(Identity::decode(other)?),
                };
                self.ops.push(Operand { path, expect });
                Ok(None)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Go(usize),
    Stop,
}

pub fn encode_control(c: Control) -> Vec<u8> {
    let mut buf = Vec::new();
    match c {
        Control::Go(i) => {
            push_field(&mut buf, b"go");
            push_field(&mut buf, i.to_string().as_bytes());
        }
        Control::Stop => push_field(&mut buf, b"stop"),
    }
    buf
}

pub struct ControlParser {
    go: bool,
}

impl Default for ControlParser {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlParser {
    pub fn new() -> Self {
        Self { go: false }
    }

    pub fn field(&mut self, field: &[u8], n: usize) -> Result<Option<Control>, WireError> {
        if self.go {
            self.go = false;
            return Ok(Some(Control::Go(index(field, n)?)));
        }
        match field {
            b"go" => {
                self.go = true;
                Ok(None)
            }
            b"stop" => Ok(Some(Control::Stop)),
            _ => Err(WireError::Malformed("control")),
        }
    }

    pub fn mid_frame(&self) -> bool {
        self.go
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Code {
    NoTrash,
    Changed,
    Gone,
    Perm,
    Other,
}

impl Code {
    fn token(self) -> &'static [u8] {
        match self {
            Code::NoTrash => b"no-trash",
            Code::Changed => b"changed",
            Code::Gone => b"gone",
            Code::Perm => b"perm",
            Code::Other => b"other",
        }
    }

    fn decode(field: &[u8]) -> Result<Self, WireError> {
        Ok(match field {
            b"no-trash" => Code::NoTrash,
            b"changed" => Code::Changed,
            b"gone" => Code::Gone,
            b"perm" => Code::Perm,
            b"other" => Code::Other,
            _ => return Err(WireError::Malformed("code")),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Complete,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Id {
        i: usize,
        id: Identity,
        parent: Identity,
        rparent: PathBuf,
        under: Option<usize>,
    },
    Fail {
        i: usize,
        code: Code,
        message: String,
    },
    Begin {
        i: usize,
    },
    Done {
        i: usize,
    },
    End(EndReason),
}

pub fn clean_message(message: &str) -> String {
    let mut out: String = message
        .chars()
        .map(|c| if c == '\0' { ' ' } else { c })
        .collect();
    if out.len() > MAX_MESSAGE {
        let mut end = MAX_MESSAGE;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

pub fn encode_frame(frame: &Frame) -> Vec<u8> {
    let mut buf = Vec::new();
    match frame {
        Frame::Id {
            i,
            id,
            parent,
            rparent,
            under,
        } => {
            push_field(&mut buf, b"id");
            push_field(&mut buf, i.to_string().as_bytes());
            push_field(&mut buf, id.dev.to_string().as_bytes());
            push_field(&mut buf, id.ino.to_string().as_bytes());
            push_field(&mut buf, parent.dev.to_string().as_bytes());
            push_field(&mut buf, parent.ino.to_string().as_bytes());
            push_field(&mut buf, rparent.as_os_str().as_bytes());
            match under {
                Some(u) => push_field(&mut buf, u.to_string().as_bytes()),
                None => push_field(&mut buf, b"-"),
            }
        }
        Frame::Fail { i, code, message } => {
            push_field(&mut buf, b"fail");
            push_field(&mut buf, i.to_string().as_bytes());
            push_field(&mut buf, code.token());
            push_field(&mut buf, clean_message(message).as_bytes());
        }
        Frame::Begin { i } => {
            push_field(&mut buf, b"begin");
            push_field(&mut buf, i.to_string().as_bytes());
        }
        Frame::Done { i } => {
            push_field(&mut buf, b"done");
            push_field(&mut buf, i.to_string().as_bytes());
        }
        Frame::End(reason) => {
            push_field(&mut buf, b"end");
            push_field(
                &mut buf,
                match reason {
                    EndReason::Complete => b"complete".as_slice(),
                    EndReason::Stopped => b"stopped".as_slice(),
                },
            );
        }
    }
    buf
}

pub struct FrameParser {
    reader: FieldReader,
    fields: Vec<Vec<u8>>,
    n: usize,
}

impl FrameParser {
    pub fn new(n: usize) -> Self {
        Self {
            reader: FieldReader::new(),
            fields: Vec::new(),
            n,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.reader.push(bytes);
    }

    pub fn partial(&self) -> bool {
        self.reader.pending() > 0 || !self.fields.is_empty()
    }

    /// The bytes of the frame not yet complete, as they arrived: the fields
    /// already split off, each with its NUL, then the unread rest. Pushed into
    /// a fresh parser they resume the decode.
    pub fn tail(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for field in &self.fields {
            push_field(&mut out, field);
        }
        out.extend_from_slice(&self.reader.buf[self.reader.start..]);
        out
    }

    // Frame parsing is fallible and resumable after more input; `Iterator` fits neither.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Frame>, WireError> {
        loop {
            let Some(tag) = self.fields.first() else {
                match self.reader.field(MAX_FIELD)? {
                    Some(f) => {
                        self.fields.push(f);
                        continue;
                    }
                    None => return Ok(None),
                }
            };
            let arity = match tag.as_slice() {
                b"id" => 8,
                b"fail" => 4,
                b"begin" | b"done" | b"end" => 2,
                _ => return Err(WireError::Malformed("frame tag")),
            };
            while self.fields.len() < arity {
                match self.reader.field(MAX_FIELD)? {
                    Some(f) => self.fields.push(f),
                    None => return Ok(None),
                }
            }
            let f = std::mem::take(&mut self.fields);
            let n = self.n;
            return Ok(Some(match f[0].as_slice() {
                b"id" => Frame::Id {
                    i: index(&f[1], n)?,
                    id: Identity {
                        dev: parse_u64(&f[2])?,
                        ino: parse_u64(&f[3])?,
                    },
                    parent: Identity {
                        dev: parse_u64(&f[4])?,
                        ino: parse_u64(&f[5])?,
                    },
                    rparent: {
                        if f[6].first() != Some(&b'/') {
                            return Err(WireError::Malformed("resolved parent"));
                        }
                        PathBuf::from(OsStr::from_bytes(&f[6]))
                    },
                    under: match f[7].as_slice() {
                        b"-" => None,
                        other => Some(index(other, n)?),
                    },
                },
                b"fail" => {
                    if f[3].len() > MAX_MESSAGE {
                        return Err(WireError::TooLong);
                    }
                    Frame::Fail {
                        i: index(&f[1], n)?,
                        code: Code::decode(&f[2])?,
                        message: String::from_utf8_lossy(&f[3]).into_owned(),
                    }
                }
                b"begin" => Frame::Begin {
                    i: index(&f[1], n)?,
                },
                b"done" => Frame::Done {
                    i: index(&f[1], n)?,
                },
                _ => Frame::End(match f[1].as_slice() {
                    b"complete" => EndReason::Complete,
                    b"stopped" => EndReason::Stopped,
                    _ => return Err(WireError::Malformed("end reason")),
                }),
            }));
        }
    }
}

pub fn lexically_below(outer: &Path, inner: &Path) -> bool {
    // Raw segments: `Path::components` would silently drop a `.` in the middle.
    fn segments(p: &Path) -> Option<Vec<&[u8]>> {
        let bytes = p.as_os_str().as_bytes();
        if bytes.first() != Some(&b'/') {
            return None;
        }
        let segs: Vec<&[u8]> = bytes
            .split(|&b| b == b'/')
            .filter(|s| !s.is_empty())
            .collect();
        if segs.iter().any(|s| *s == b"." || *s == b"..") {
            return None;
        }
        Some(segs)
    }
    match (segments(outer), segments(inner)) {
        (Some(o), Some(i)) => i.len() > o.len() && i[..o.len()] == o[..],
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OpState {
    Unidentified,
    Identified,
    Begun,
    Authorised,
    Done,
    Failed {
        code: Code,
        message: String,
        phase2: bool,
    },
}

impl OpState {
    fn finished(&self) -> bool {
        matches!(self, OpState::Done | OpState::Failed { .. })
    }
}

#[derive(Debug, Clone)]
pub struct OpRecord {
    pub path: PathBuf,
    pub state: OpState,
    pub id: Option<Identity>,
    pub parent: Option<Identity>,
    pub rparent: Option<PathBuf>,
    pub under: Option<usize>,
}

/// A tracker's whole state, carried along when its helper is handed over.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrackerSnapshot {
    pub ops: Vec<OpSnapshot>,
    pub phase2: bool,
    pub cursor1: usize,
    pub cursor2: usize,
    pub open: Option<usize>,
    pub stop_sent: bool,
    pub partial_go: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpSnapshot {
    pub path: crate::ops::handover::WirePath,
    pub state: OpState,
    pub id: Option<Identity>,
    pub parent: Option<Identity>,
    pub rparent: Option<crate::ops::handover::WirePath>,
    pub under: Option<usize>,
}

pub struct Tracker {
    pub ops: Vec<OpRecord>,
    phase2: bool,
    cursor1: usize,
    cursor2: usize,
    open: Option<usize>,
    stop_sent: bool,
    partial_go: bool,
    ended: Option<EndReason>,
}

impl Tracker {
    pub fn new(paths: &[PathBuf]) -> Self {
        let ops = paths
            .iter()
            .map(|p| OpRecord {
                path: p.clone(),
                state: OpState::Unidentified,
                id: None,
                parent: None,
                rparent: None,
                under: None,
            })
            .collect();
        let mut t = Self {
            ops,
            phase2: false,
            cursor1: 0,
            cursor2: 0,
            open: None,
            stop_sent: false,
            partial_go: false,
            ended: None,
        };
        t.enter_phase2_if_done();
        t
    }

    fn enter_phase2_if_done(&mut self) {
        if !self.phase2 && self.cursor1 >= self.ops.len() {
            self.phase2 = true;
            self.advance_cursor2();
        }
    }

    fn advance_cursor2(&mut self) {
        while self.cursor2 < self.ops.len() && self.ops[self.cursor2].state != OpState::Identified {
            self.cursor2 += 1;
        }
    }

    pub fn ended(&self) -> Option<EndReason> {
        self.ended
    }

    /// Only a tracker still running is handed over.
    pub fn snapshot(&self) -> TrackerSnapshot {
        TrackerSnapshot {
            ops: self
                .ops
                .iter()
                .map(|op| OpSnapshot {
                    path: op.path.as_path().into(),
                    state: op.state.clone(),
                    id: op.id,
                    parent: op.parent,
                    rparent: op.rparent.as_deref().map(Into::into),
                    under: op.under,
                })
                .collect(),
            phase2: self.phase2,
            cursor1: self.cursor1,
            cursor2: self.cursor2,
            open: self.open,
            stop_sent: self.stop_sent,
            partial_go: self.partial_go,
        }
    }

    /// Rebuilds a tracker from a snapshot another process sent; every index
    /// in it is checked against the operand count.
    pub fn restore(s: TrackerSnapshot) -> Result<Self, String> {
        let n = s.ops.len();
        if n > MAX_OPERANDS {
            return Err("too many operands".into());
        }
        let index_ok = |i: Option<usize>| i.is_none_or(|i| i < n);
        if s.cursor1 > n || s.cursor2 > n || !index_ok(s.open) {
            return Err(format!(
                "cursor out of range: cursor1 {} cursor2 {} open {:?} of {n}",
                s.cursor1, s.cursor2, s.open
            ));
        }
        if let Some(bad) = s.ops.iter().position(|op| !index_ok(op.under)) {
            return Err(format!("operand {bad}: container out of range"));
        }
        let ops = s
            .ops
            .into_iter()
            .map(|op| OpRecord {
                path: op.path.into(),
                state: op.state,
                id: op.id,
                parent: op.parent,
                rparent: op.rparent.map(Into::into),
                under: op.under,
            })
            .collect();
        Ok(Self {
            ops,
            phase2: s.phase2,
            cursor1: s.cursor1,
            cursor2: s.cursor2,
            open: s.open,
            stop_sent: s.stop_sent,
            partial_go: s.partial_go,
            ended: None,
        })
    }

    pub fn stop_sent(&mut self) {
        self.stop_sent = true;
    }

    pub fn awaiting_go(&self) -> Option<usize> {
        self.open.filter(|&i| self.ops[i].state == OpState::Begun)
    }

    pub fn authorise(&mut self, i: usize) -> Result<(), &'static str> {
        if self.stop_sent || self.awaiting_go() != Some(i) {
            return Err("go without a matching begin");
        }
        self.ops[i].state = OpState::Authorised;
        Ok(())
    }

    pub fn revoke(&mut self, i: usize) {
        if self.open == Some(i) && self.ops[i].state == OpState::Authorised {
            self.ops[i].state = OpState::Begun;
        }
    }

    pub fn go_partial(&mut self) {
        self.partial_go = true;
    }

    pub fn accept(&mut self, frame: Frame) -> Result<bool, String> {
        if self.ended.is_some() {
            return Err("frame after end".into());
        }
        match frame {
            Frame::Id {
                i,
                id,
                parent,
                rparent,
                under,
            } => {
                if self.phase2 || i != self.cursor1 {
                    return Err(format!("id {i} out of order"));
                }
                if let Some(u) = under {
                    if u == i || !lexically_below(&self.ops[u].path, &self.ops[i].path) {
                        return Err(format!("id {i}: container {u} does not contain it"));
                    }
                }
                let op = &mut self.ops[i];
                op.state = OpState::Identified;
                op.id = Some(id);
                op.parent = Some(parent);
                op.rparent = Some(rparent);
                op.under = under;
                self.cursor1 += 1;
                self.enter_phase2_if_done();
                Ok(true)
            }
            Frame::Fail { i, code, message } => {
                if !self.phase2 {
                    if i != self.cursor1 {
                        return Err(format!("fail {i} out of order"));
                    }
                    self.ops[i].state = OpState::Failed {
                        code,
                        message,
                        phase2: false,
                    };
                    self.cursor1 += 1;
                    self.enter_phase2_if_done();
                    return Ok(true);
                }
                match self.open {
                    Some(o) if o == i && self.ops[i].state == OpState::Authorised => {
                        self.ops[i].state = OpState::Failed {
                            code,
                            message,
                            phase2: true,
                        };
                        self.open = None;
                        self.cursor2 = i + 1;
                        self.advance_cursor2();
                        Ok(true)
                    }
                    Some(_) => Err(format!("fail {i} while another operand is open")),
                    None if i == self.cursor2 => {
                        self.ops[i].state = OpState::Failed {
                            code,
                            message,
                            phase2: true,
                        };
                        self.cursor2 += 1;
                        self.advance_cursor2();
                        Ok(true)
                    }
                    None => Err(format!("fail {i} out of order")),
                }
            }
            Frame::Begin { i } => {
                if !self.phase2 || self.open.is_some() || i != self.cursor2 {
                    return Err(format!("begin {i} out of order"));
                }
                self.ops[i].state = OpState::Begun;
                self.open = Some(i);
                Ok(false)
            }
            Frame::Done { i } => match self.open {
                Some(o) if o == i && self.ops[i].state == OpState::Authorised => {
                    self.ops[i].state = OpState::Done;
                    self.open = None;
                    self.cursor2 = i + 1;
                    self.advance_cursor2();
                    Ok(true)
                }
                _ => Err(format!("done {i} without authorisation")),
            },
            Frame::End(EndReason::Complete) => {
                if !self.ops.iter().all(|o| o.state.finished()) {
                    return Err("end complete with operands left".into());
                }
                self.ended = Some(EndReason::Complete);
                Ok(false)
            }
            Frame::End(EndReason::Stopped) => {
                if !self.stop_sent {
                    return Err("end stopped without a stop".into());
                }
                if let Some(o) = self
                    .open
                    .filter(|&o| self.ops[o].state == OpState::Authorised)
                {
                    if !self.partial_go {
                        return Err("end stopped with an authorised operand open".into());
                    }
                    self.ops[o].state = OpState::Begun;
                }
                self.ended = Some(EndReason::Stopped);
                Ok(false)
            }
        }
    }

    /// The `under` chain is strictly ancestor-ward (`accept` takes only a container
    /// whose path lies strictly above the operand), so it has fewer than
    /// `ops.len()` links; the step bound is a guard, not the normal exit, and needs
    /// no per-call allocation.
    pub fn covered(&self, i: usize) -> bool {
        let mut cur = i;
        for _ in 0..self.ops.len() {
            match &self.ops[cur].state {
                OpState::Failed {
                    code: Code::Gone,
                    phase2: true,
                    ..
                } => {}
                _ => return false,
            }
            let Some(u) = self.ops[cur].under else {
                return false;
            };
            if self.ops[u].state == OpState::Done {
                return true;
            }
            cur = u;
        }
        false
    }

    pub fn in_flight(&self) -> Option<usize> {
        self.open
            .filter(|&i| self.ops[i].state == OpState::Authorised)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn a_parser_tail_resumes_the_decode_in_a_fresh_parser_at_every_split() {
        let frames = [
            Frame::Id {
                i: 1,
                id: Identity { dev: 1, ino: 9 },
                parent: Identity { dev: 1, ino: 2 },
                rparent: p("/t"),
                under: Some(0),
            },
            Frame::Begin { i: 1 },
            Frame::Fail {
                i: 0,
                code: Code::Perm,
                message: "no".into(),
            },
        ];
        let stream: Vec<u8> = frames.iter().flat_map(encode_frame).collect();
        for split in 0..stream.len() {
            let mut first = FrameParser::new(2);
            first.push(&stream[..split]);
            let mut got = Vec::new();
            while let Some(f) = first.next().unwrap() {
                got.push(f);
            }
            let mut second = FrameParser::new(2);
            second.push(&first.tail());
            second.push(&stream[split..]);
            while let Some(f) = second.next().unwrap() {
                got.push(f);
            }
            assert!(!second.partial(), "split at {split}");
            assert_eq!(got, frames, "split at {split}");
        }
    }

    #[test]
    fn field_reader_keeps_fields_split_across_pushes() {
        let mut r = FieldReader::new();
        r.push(b"aaaa\0b");
        assert_eq!(r.field(16), Ok(Some(b"aaaa".to_vec())));
        assert_eq!(r.field(16), Ok(None));
        assert_eq!(r.pending(), 1);
        // Most of the buffer is consumed: this push compacts it.
        r.push(b"c\0dd");
        assert_eq!(r.field(16), Ok(Some(b"bc".to_vec())));
        assert_eq!(r.pending(), 2);
        r.push(b"\0\0");
        assert_eq!(r.field(16), Ok(Some(b"dd".to_vec())));
        assert_eq!(r.field(16), Ok(Some(Vec::new())));
        assert_eq!(r.field(16), Ok(None));
        assert_eq!(r.pending(), 0);
        // The length limit counts only the unread field.
        r.push(b"xyz");
        assert_eq!(r.field(2), Err(WireError::TooLong));
        let mut r = FieldReader::new();
        r.push(b"0123456789\0ab\0");
        assert_eq!(r.field(10), Ok(Some(b"0123456789".to_vec())));
        assert_eq!(r.field(2), Ok(Some(b"ab".to_vec())));
    }

    /// Request decoding cost; run with --ignored --nocapture.
    #[test]
    #[ignore = "opt-in timing; not a gate"]
    fn trash_request_decode_timing() {
        let operands: Vec<Operand> = (0..100_000)
            .map(|i| Operand {
                path: PathBuf::from(format!("/home/user/folder/file-{i:06}.txt")),
                expect: None,
            })
            .collect();
        let bytes = encode_request(&operands);
        let started = std::time::Instant::now();
        let decoded = decode_request(&bytes).expect("decodes");
        println!(
            "decode_request: {} operands, {} bytes in {:?}",
            decoded.len(),
            bytes.len(),
            started.elapsed()
        );
        assert_eq!(decoded.len(), operands.len());
    }

    fn id(i: usize) -> Frame {
        Frame::Id {
            i,
            id: Identity {
                dev: 1,
                ino: i as u64 + 10,
            },
            parent: Identity { dev: 1, ino: 2 },
            rparent: p("/r"),
            under: None,
        }
    }

    fn tracker(n: usize) -> Tracker {
        let paths: Vec<PathBuf> = (0..n).map(|i| p(&format!("/d/f{i}"))).collect();
        Tracker::new(&paths)
    }

    #[test]
    fn request_round_trips_byte_exact() {
        let ops = vec![
            Operand {
                path: PathBuf::from(OsStr::from_bytes(b"/tmp/caf\xe9")),
                expect: None,
            },
            Operand {
                path: p("/tmp/a b"),
                expect: Some(Identity { dev: 7, ino: 9 }),
            },
        ];
        assert_eq!(decode_request(&encode_request(&ops)).unwrap(), ops);
    }

    #[test]
    fn request_rejects_truncation_duplicates_and_bad_identity() {
        let ops = vec![Operand {
            path: p("/a"),
            expect: None,
        }];
        let full = encode_request(&ops);
        assert_eq!(
            decode_request(&full[..full.len() - 1]),
            Err(WireError::Truncated)
        );
        let dup = encode_request(&[ops[0].clone(), ops[0].clone()]);
        assert!(matches!(
            decode_request(&dup),
            Err(WireError::Malformed("duplicate operand"))
        ));
        assert!(decode_request(b"trash\0/a\0x:1\0\0").is_err());
        assert!(decode_request(b"trash\0\0").is_err(), "empty request");
        assert!(decode_request(b"rm\0/a\0-\0\0").is_err());
        let mut long = b"trash\0".to_vec();
        long.extend(std::iter::repeat_n(b'a', MAX_FIELD + 1));
        long.extend_from_slice(b"\0-\0\0");
        assert_eq!(decode_request(&long), Err(WireError::TooLong));
    }

    #[test]
    fn control_and_frames_round_trip() {
        let mut c = ControlParser::new();
        let mut r = FieldReader::new();
        r.push(&encode_control(Control::Go(3)));
        r.push(&encode_control(Control::Stop));
        let mut got = Vec::new();
        while let Some(f) = r.field(MAX_FIELD).unwrap() {
            if let Some(ctl) = c.field(&f, 5).unwrap() {
                got.push(ctl);
            }
        }
        assert_eq!(got, vec![Control::Go(3), Control::Stop]);
        assert!(c.field(b"go", 5).unwrap().is_none());
        assert!(c.field(b"9", 5).is_err(), "go index out of range");

        let frames = vec![
            id(0),
            Frame::Fail {
                i: 1,
                code: Code::NoTrash,
                message: "x".into(),
            },
            Frame::Begin { i: 0 },
            Frame::Done { i: 0 },
            Frame::End(EndReason::Complete),
        ];
        let mut fp = FrameParser::new(2);
        for f in &frames {
            fp.push(&encode_frame(f));
        }
        let mut out = Vec::new();
        while let Some(f) = fp.next().unwrap() {
            out.push(f);
        }
        assert_eq!(out, frames);
    }

    #[test]
    fn partial_frame_waits_and_overflow_is_an_error() {
        let bytes = encode_frame(&Frame::Done { i: 1 });
        let mut fp = FrameParser::new(2);
        fp.push(&bytes[..bytes.len() - 1]);
        assert_eq!(fp.next().unwrap(), None);
        assert!(fp.partial());
        fp.push(&bytes[bytes.len() - 1..]);
        assert_eq!(fp.next().unwrap(), Some(Frame::Done { i: 1 }));
        let mut fp = FrameParser::new(2);
        fp.push(b"done\099999999999999999999999\0");
        assert!(fp.next().is_err(), "u64 overflow");
        let mut fp = FrameParser::new(2);
        fp.push(b"bogus\0");
        assert!(fp.next().is_err());
    }

    #[test]
    fn valid_trace_with_failures_in_both_phases() {
        let mut t = tracker(4);
        t.accept(id(0)).unwrap();
        t.accept(Frame::Fail {
            i: 1,
            code: Code::Gone,
            message: String::new(),
        })
        .unwrap();
        t.accept(id(2)).unwrap();
        t.accept(id(3)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.authorise(0).unwrap();
        t.accept(Frame::Done { i: 0 }).unwrap();
        t.accept(Frame::Fail {
            i: 2,
            code: Code::Changed,
            message: String::new(),
        })
        .unwrap();
        t.accept(Frame::Begin { i: 3 }).unwrap();
        t.authorise(3).unwrap();
        t.accept(Frame::Fail {
            i: 3,
            code: Code::NoTrash,
            message: String::new(),
        })
        .unwrap();
        t.accept(Frame::End(EndReason::Complete)).unwrap();
    }

    #[test]
    fn invalid_traces_are_rejected() {
        let mut t = tracker(2);
        assert!(t.accept(id(1)).is_err(), "phase 1 out of order");
        let mut t = tracker(2);
        t.accept(id(0)).unwrap();
        assert!(
            t.accept(Frame::Begin { i: 0 }).is_err(),
            "begin before phase 1 ended"
        );
        let mut t = tracker(2);
        t.accept(id(0)).unwrap();
        t.accept(id(1)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        assert!(
            t.accept(Frame::Begin { i: 1 }).is_err(),
            "second begin while one is open"
        );
        assert!(t.accept(Frame::Done { i: 0 }).is_err(), "done without go");
        assert!(t.authorise(1).is_err(), "go for another operand");
        t.authorise(0).unwrap();
        assert!(
            t.accept(Frame::Begin { i: 1 }).is_err(),
            "begin while one is authorised"
        );
        assert!(
            t.accept(Frame::End(EndReason::Stopped)).is_err(),
            "end stopped without stop"
        );
        t.accept(Frame::Done { i: 0 }).unwrap();
        assert!(
            t.accept(Frame::End(EndReason::Complete)).is_err(),
            "end complete with 1 left"
        );
    }

    #[test]
    fn stop_in_either_phase() {
        let mut t = tracker(2);
        t.accept(id(0)).unwrap();
        t.stop_sent();
        t.accept(Frame::End(EndReason::Stopped)).unwrap();
        let mut t = tracker(2);
        t.accept(id(0)).unwrap();
        t.accept(id(1)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.stop_sent();
        assert!(t.authorise(0).is_err(), "no go after stop");
        t.accept(Frame::End(EndReason::Stopped)).unwrap();
        assert_eq!(
            t.in_flight(),
            None,
            "a begun, unauthorised operand never ran"
        );
        assert!(t.accept(Frame::Done { i: 0 }).is_err(), "nothing after end");
    }

    #[test]
    fn a_partly_written_go_counts_until_end_stopped() {
        let mut t = tracker(1);
        t.accept(id(0)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.authorise(0).unwrap();
        t.stop_sent();
        assert!(
            t.accept(Frame::End(EndReason::Stopped)).is_err(),
            "a whole go was sent"
        );
        let mut t = tracker(1);
        t.accept(id(0)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.authorise(0).unwrap();
        t.go_partial();
        t.stop_sent();
        assert_eq!(
            t.in_flight(),
            Some(0),
            "possibly in flight until proven otherwise"
        );
        t.accept(Frame::End(EndReason::Stopped)).unwrap();
        assert_eq!(t.in_flight(), None);
        let mut t = tracker(1);
        t.accept(id(0)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.authorise(0).unwrap();
        t.revoke(0);
        assert_eq!(t.in_flight(), None, "a go never written authorised nothing");
    }

    #[test]
    fn authorised_counts_as_in_flight_before_any_reply() {
        let mut t = tracker(1);
        t.accept(id(0)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.authorise(0).unwrap();
        assert_eq!(t.in_flight(), Some(0));
    }

    #[test]
    fn containment_is_component_wise_and_plain() {
        assert!(lexically_below(&p("/a"), &p("/a/b")));
        assert!(!lexically_below(&p("/a"), &p("/ab")));
        assert!(!lexically_below(&p("/a"), &p("/a")));
        assert!(!lexically_below(&p("/a"), &p("/a/../b")));
        assert!(!lexically_below(&p("/a"), &p("/a/./b")));
        assert!(!lexically_below(&p("a"), &p("a/b")));
        let raw = |b: &[u8]| PathBuf::from(OsStr::from_bytes(b));
        assert!(lexically_below(&raw(b"/caf\xe9"), &raw(b"/caf\xe9/x")));
        assert!(!lexically_below(&raw(b"/caf\xe9"), &raw(b"/caf\xff/x")));
    }

    #[test]
    fn under_must_contain_and_coverage_follows_the_chain() {
        let paths = vec![p("/a"), p("/a/b"), p("/a/b/c"), p("/x/y")];
        let mut t = Tracker::new(&paths);
        let idf = |i: usize, under: Option<usize>| Frame::Id {
            i,
            id: Identity {
                dev: 1,
                ino: i as u64,
            },
            parent: Identity { dev: 1, ino: 1 },
            rparent: p("/"),
            under,
        };
        t.accept(idf(0, None)).unwrap();
        t.accept(idf(1, Some(0))).unwrap();
        t.accept(idf(2, Some(1))).unwrap();
        assert!(t.accept(idf(3, Some(0))).is_err(), "/x/y is not below /a");
        let mut t = Tracker::new(&paths);
        t.accept(idf(0, None)).unwrap();
        t.accept(idf(1, Some(0))).unwrap();
        t.accept(idf(2, Some(1))).unwrap();
        t.accept(idf(3, None)).unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.authorise(0).unwrap();
        t.accept(Frame::Done { i: 0 }).unwrap();
        t.accept(Frame::Fail {
            i: 1,
            code: Code::Gone,
            message: String::new(),
        })
        .unwrap();
        t.accept(Frame::Fail {
            i: 2,
            code: Code::Gone,
            message: String::new(),
        })
        .unwrap();
        t.accept(Frame::Fail {
            i: 3,
            code: Code::Gone,
            message: String::new(),
        })
        .unwrap();
        assert!(t.covered(1));
        assert!(t.covered(2), "transitive through a covered operand");
        assert!(!t.covered(3), "no container");
        assert!(!t.covered(0));
    }

    #[test]
    fn phase1_gone_is_never_covered() {
        let paths = vec![p("/a"), p("/a/b")];
        let mut t = Tracker::new(&paths);
        t.accept(Frame::Id {
            i: 0,
            id: Identity { dev: 1, ino: 1 },
            parent: Identity { dev: 1, ino: 2 },
            rparent: p("/"),
            under: None,
        })
        .unwrap();
        t.accept(Frame::Fail {
            i: 1,
            code: Code::Gone,
            message: String::new(),
        })
        .unwrap();
        t.accept(Frame::Begin { i: 0 }).unwrap();
        t.authorise(0).unwrap();
        t.accept(Frame::Done { i: 0 }).unwrap();
        assert!(!t.covered(1));
    }

    #[test]
    fn messages_are_cleaned() {
        assert_eq!(clean_message("a\0b"), "a b");
        let long = "é".repeat(MAX_MESSAGE);
        assert!(clean_message(&long).len() <= MAX_MESSAGE);
    }
}
