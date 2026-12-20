use std::io::{self, Read, Write};

use super::super::session::frame::{self, read_f64_at, read_msg, read_u32_at, write_msg};

pub const MAX_PAGE_PX: u32 = 8192;

const PAGE_HEADER: usize = 4 * 4;

pub const MAX_SELECTION_RECTS: usize = 4096;
pub const MAX_SELECTION_TEXT: usize = 1 << 20;
pub const MAX_FIND_QUERY: usize = 1024;
pub const MAX_FOUND_RECTS: usize = MAX_SELECTION_RECTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectStyle {
    Glyph,
    Word,
    Line,
}

impl SelectStyle {
    fn to_u8(self) -> u8 {
        match self {
            SelectStyle::Glyph => 0,
            SelectStyle::Word => 1,
            SelectStyle::Line => 2,
        }
    }

    fn from_u8(v: u8) -> io::Result<Self> {
        match v {
            0 => Ok(SelectStyle::Glyph),
            1 => Ok(SelectStyle::Word),
            2 => Ok(SelectStyle::Line),
            other => Err(invalid(&format!("unknown selection style {other}"))),
        }
    }
}

/// A rectangle in PDF points: `(x1, y1, x2, y2)`, origin top left.
pub type PtRect = (f64, f64, f64, f64);

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Render {
        page: u32,
        width_px: u32,
    },
    Stop,
    Select {
        seq: u32,
        page: u32,
        rect: PtRect,
        style: SelectStyle,
    },
    Find {
        seq: u32,
        page: u32,
        query: String,
    },
    HasText {
        seq: u32,
        page: u32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Opened {
        pages: Vec<(f64, f64)>,
    },
    Page {
        page: u32,
        w: u32,
        h: u32,
        stride: u32,
        bgra: Vec<u8>,
    },
    PageError {
        page: u32,
        msg: String,
    },
    Error(String),
    Selection {
        seq: u32,
        page: u32,
        text: String,
        rects: Vec<PtRect>,
    },
    Found {
        seq: u32,
        page: u32,
        has_text: bool,
        matches: Vec<Vec<PtRect>>,
    },
}

const T_RENDER: u8 = 1;
const T_STOP: u8 = 2;
const T_SELECT: u8 = 3;
const T_FIND: u8 = 4;
const T_HAS_TEXT: u8 = 5;
const T_OPENED: u8 = 10;
const T_PAGE: u8 = 11;
const T_PAGE_ERROR: u8 = 12;
const T_ERROR: u8 = 13;
const T_SELECTION: u8 = 14;
const T_FOUND: u8 = 15;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

impl Command {
    fn encode(&self) -> (u8, Vec<u8>) {
        match self {
            Command::Render { page, width_px } => {
                let mut p = page.to_le_bytes().to_vec();
                p.extend_from_slice(&width_px.to_le_bytes());
                (T_RENDER, p)
            }
            Command::Stop => (T_STOP, Vec::new()),
            Command::Select {
                seq,
                page,
                rect,
                style,
            } => {
                let mut p = seq.to_le_bytes().to_vec();
                p.extend_from_slice(&page.to_le_bytes());
                for v in [rect.0, rect.1, rect.2, rect.3] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                p.push(style.to_u8());
                (T_SELECT, p)
            }
            Command::Find { seq, page, query } => {
                let mut p = seq.to_le_bytes().to_vec();
                p.extend_from_slice(&page.to_le_bytes());
                p.extend_from_slice(query.as_bytes());
                (T_FIND, p)
            }
            Command::HasText { seq, page } => {
                let mut p = seq.to_le_bytes().to_vec();
                p.extend_from_slice(&page.to_le_bytes());
                (T_HAS_TEXT, p)
            }
        }
    }

    fn decode(tag: u8, payload: &[u8]) -> io::Result<Command> {
        match tag {
            T_RENDER => Ok(Command::Render {
                page: read_u32_at(payload, 0)?,
                width_px: read_u32_at(payload, 4)?,
            }),
            T_STOP => Ok(Command::Stop),
            T_SELECT => {
                if payload.len() != 8 + 32 + 1 {
                    return Err(invalid("Select payload has the wrong length"));
                }
                Ok(Command::Select {
                    seq: read_u32_at(payload, 0)?,
                    page: read_u32_at(payload, 4)?,
                    rect: (
                        read_f64_at(payload, 8)?,
                        read_f64_at(payload, 16)?,
                        read_f64_at(payload, 24)?,
                        read_f64_at(payload, 32)?,
                    ),
                    style: SelectStyle::from_u8(payload[40])?,
                })
            }
            T_FIND => {
                let query = payload.get(8..).unwrap_or_default();
                if query.is_empty() || query.len() > MAX_FIND_QUERY {
                    return Err(invalid("Find query empty or too long"));
                }
                Ok(Command::Find {
                    seq: read_u32_at(payload, 0)?,
                    page: read_u32_at(payload, 4)?,
                    query: std::str::from_utf8(query)
                        .map_err(|_| invalid("Find query is not UTF-8"))?
                        .to_string(),
                })
            }
            T_HAS_TEXT => {
                if payload.len() != 8 {
                    return Err(invalid("HasText payload has the wrong length"));
                }
                Ok(Command::HasText {
                    seq: read_u32_at(payload, 0)?,
                    page: read_u32_at(payload, 4)?,
                })
            }
            other => Err(invalid(&format!("unknown PDF command tag {other}"))),
        }
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let (tag, payload) = self.encode();
        write_msg(w, tag, &payload)
    }

    pub fn read(r: &mut impl Read) -> io::Result<Option<Command>> {
        let Some((tag, payload)) = read_msg(r)? else {
            return Ok(None);
        };
        Command::decode(tag, &payload).map(Some)
    }

    pub async fn write_async(
        &self,
        w: &mut (impl tokio::io::AsyncWriteExt + Unpin),
    ) -> io::Result<()> {
        let (tag, payload) = self.encode();
        frame::write_msg_async(w, tag, &payload).await
    }
}

/// A length as its wire field; a saturated length fails the reader's length check
/// instead of describing a shorter payload.
fn len_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl Event {
    fn encode(&self) -> (u8, Vec<u8>) {
        match self {
            Event::Opened { pages } => {
                let mut p = len_u32(pages.len()).to_le_bytes().to_vec();
                for (w, h) in pages {
                    p.extend_from_slice(&w.to_le_bytes());
                    p.extend_from_slice(&h.to_le_bytes());
                }
                (T_OPENED, p)
            }
            Event::Page {
                page,
                w,
                h,
                stride,
                bgra,
            } => {
                let mut p = Vec::with_capacity(PAGE_HEADER + bgra.len());
                for v in [page, w, h, stride] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                p.extend_from_slice(bgra);
                (T_PAGE, p)
            }
            Event::PageError { page, msg } => {
                let mut p = page.to_le_bytes().to_vec();
                p.extend_from_slice(msg.as_bytes());
                (T_PAGE_ERROR, p)
            }
            Event::Error(msg) => (T_ERROR, msg.as_bytes().to_vec()),
            Event::Selection {
                seq,
                page,
                text,
                rects,
            } => {
                let mut p = Vec::with_capacity(16 + text.len() + rects.len() * 32);
                for v in [*seq, *page, len_u32(text.len())] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                p.extend_from_slice(text.as_bytes());
                p.extend_from_slice(&len_u32(rects.len()).to_le_bytes());
                for r in rects {
                    for v in [r.0, r.1, r.2, r.3] {
                        p.extend_from_slice(&v.to_le_bytes());
                    }
                }
                (T_SELECTION, p)
            }
            Event::Found {
                seq,
                page,
                has_text,
                matches,
            } => {
                let rects: usize = matches.iter().map(Vec::len).sum();
                let mut p = Vec::with_capacity(13 + matches.len() * 4 + rects * 32);
                p.extend_from_slice(&seq.to_le_bytes());
                p.extend_from_slice(&page.to_le_bytes());
                p.push(u8::from(*has_text));
                p.extend_from_slice(&len_u32(matches.len()).to_le_bytes());
                for m in matches {
                    p.extend_from_slice(&len_u32(m.len()).to_le_bytes());
                    for r in m {
                        for v in [r.0, r.1, r.2, r.3] {
                            p.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                }
                (T_FOUND, p)
            }
        }
    }

    fn decode(tag: u8, payload: &[u8]) -> io::Result<Event> {
        match tag {
            T_OPENED => {
                let count = read_u32_at(payload, 0)? as usize;
                if payload.len() != 4 + count * 16 {
                    return Err(invalid(
                        "Opened payload length doesn't match its page count",
                    ));
                }
                let pages = (0..count)
                    .map(|i| {
                        let at = 4 + i * 16;
                        let f = |o: usize| {
                            f64::from_le_bytes(payload[o..o + 8].try_into().unwrap_or([0; 8]))
                        };
                        (f(at), f(at + 8))
                    })
                    .collect();
                Ok(Event::Opened { pages })
            }
            T_PAGE => {
                if payload.len() < PAGE_HEADER {
                    return Err(invalid("Page payload shorter than its header"));
                }
                Ok(Event::Page {
                    page: read_u32_at(payload, 0)?,
                    w: read_u32_at(payload, 4)?,
                    h: read_u32_at(payload, 8)?,
                    stride: read_u32_at(payload, 12)?,
                    bgra: payload[PAGE_HEADER..].to_vec(),
                })
            }
            T_PAGE_ERROR => Ok(Event::PageError {
                page: read_u32_at(payload, 0)?,
                msg: String::from_utf8_lossy(payload.get(4..).unwrap_or_default()).into_owned(),
            }),
            T_ERROR => Ok(Event::Error(String::from_utf8_lossy(payload).into_owned())),
            T_SELECTION => {
                let seq = read_u32_at(payload, 0)?;
                let page = read_u32_at(payload, 4)?;
                let text_len = read_u32_at(payload, 8)? as usize;
                if text_len > MAX_SELECTION_TEXT {
                    return Err(invalid("Selection text too long"));
                }
                let text_end = 12usize
                    .checked_add(text_len)
                    .filter(|e| *e <= payload.len())
                    .ok_or_else(|| invalid("Selection text runs past its payload"))?;
                let text = String::from_utf8_lossy(&payload[12..text_end]).into_owned();
                let count = read_u32_at(payload, text_end)? as usize;
                if count > MAX_SELECTION_RECTS || payload.len() != text_end + 4 + count * 32 {
                    return Err(invalid(
                        "Selection payload length doesn't match its rectangle count",
                    ));
                }
                let rects = (0..count)
                    .map(|i| {
                        let at = text_end + 4 + i * 32;
                        Ok((
                            read_f64_at(payload, at)?,
                            read_f64_at(payload, at + 8)?,
                            read_f64_at(payload, at + 16)?,
                            read_f64_at(payload, at + 24)?,
                        ))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                Ok(Event::Selection {
                    seq,
                    page,
                    text,
                    rects,
                })
            }
            T_FOUND => {
                let seq = read_u32_at(payload, 0)?;
                let page = read_u32_at(payload, 4)?;
                let has_text = match payload.get(8) {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(invalid("Found has_text is not a flag")),
                };
                let count = read_u32_at(payload, 9)? as usize;
                if count > MAX_FOUND_RECTS {
                    return Err(invalid("Found carries too many matches"));
                }
                let mut at = 13usize;
                let mut total = 0usize;
                let mut matches = Vec::with_capacity(count);
                for _ in 0..count {
                    let n = read_u32_at(payload, at)? as usize;
                    at += 4;
                    total = total.saturating_add(n);
                    if n == 0 || total > MAX_FOUND_RECTS {
                        return Err(invalid("Found match with no or too many rectangles"));
                    }
                    let mut rects = Vec::with_capacity(n);
                    for _ in 0..n {
                        rects.push((
                            read_f64_at(payload, at)?,
                            read_f64_at(payload, at + 8)?,
                            read_f64_at(payload, at + 16)?,
                            read_f64_at(payload, at + 24)?,
                        ));
                        at += 32;
                    }
                    matches.push(rects);
                }
                if at != payload.len() {
                    return Err(invalid("Found payload longer than its matches"));
                }
                Ok(Event::Found {
                    seq,
                    page,
                    has_text,
                    matches,
                })
            }
            other => Err(invalid(&format!("unknown PDF event tag {other}"))),
        }
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let (tag, payload) = self.encode();
        write_msg(w, tag, &payload)
    }

    pub fn read(r: &mut impl Read) -> io::Result<Option<Event>> {
        let Some((tag, payload)) = read_msg(r)? else {
            return Ok(None);
        };
        Event::decode(tag, &payload).map(Some)
    }

    pub async fn read_async(
        r: &mut (impl tokio::io::AsyncReadExt + Unpin),
    ) -> io::Result<Option<Event>> {
        let Some((tag, payload)) = frame::read_msg_async(r).await? else {
            return Ok(None);
        };
        Event::decode(tag, &payload).map(Some)
    }

    pub fn page_is_sane(w: u32, h: u32, stride: u32, len: usize) -> bool {
        w > 0
            && h > 0
            && w <= MAX_PAGE_PX
            && h <= MAX_PAGE_PX
            && stride >= w.saturating_mul(4)
            && (stride as usize).checked_mul(h as usize) == Some(len)
    }

    pub fn selection_is_sane(rects: &[PtRect], size: (f64, f64)) -> bool {
        const SLACK: f64 = 1.0;
        let within = |v: f64, max: f64| v.is_finite() && (-SLACK..=max + SLACK).contains(&v);
        rects.len() <= MAX_SELECTION_RECTS
            && rects.iter().all(|r| {
                within(r.0, size.0)
                    && within(r.2, size.0)
                    && within(r.1, size.1)
                    && within(r.3, size.1)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_roundtrip() {
        for cmd in [
            Command::Render {
                page: 3,
                width_px: 1200,
            },
            Command::Stop,
            Command::Select {
                seq: 7,
                page: 2,
                rect: (10.5, 20.0, 300.25, 40.0),
                style: SelectStyle::Word,
            },
            Command::Find {
                seq: 9,
                page: 4,
                query: "größe ab".into(),
            },
            Command::HasText { seq: 10, page: 1 },
        ] {
            let mut buf = Vec::new();
            cmd.write(&mut buf).unwrap();
            let mut cursor = &buf[..];
            assert_eq!(Command::read(&mut cursor).unwrap(), Some(cmd.clone()));
            assert_eq!(Command::read(&mut cursor).unwrap(), None);
        }
    }

    #[test]
    fn events_roundtrip() {
        let events = vec![
            Event::Opened {
                pages: vec![(595.0, 842.0), (842.0, 595.0)],
            },
            Event::Page {
                page: 1,
                w: 2,
                h: 1,
                stride: 8,
                bgra: vec![0, 1, 2, 0, 0, 0, 0, 255],
            },
            Event::PageError {
                page: 4,
                msg: "bad xref".into(),
            },
            Event::Error("not a PDF".into()),
            Event::Selection {
                seq: 7,
                page: 2,
                text: "héllo\nworld".into(),
                rects: vec![(1.0, 2.0, 3.0, 4.0)],
            },
            Event::Selection {
                seq: 8,
                page: 0,
                text: String::new(),
                rects: Vec::new(),
            },
            Event::Found {
                seq: 9,
                page: 3,
                has_text: true,
                matches: vec![
                    vec![(1.0, 2.0, 3.0, 4.0)],
                    vec![(5.0, 6.0, 7.0, 8.0), (1.0, 9.0, 2.0, 10.0)],
                ],
            },
            Event::Found {
                seq: 10,
                page: 0,
                has_text: false,
                matches: Vec::new(),
            },
        ];
        let mut buf = Vec::new();
        for ev in &events {
            ev.write(&mut buf).unwrap();
        }
        let mut cursor = &buf[..];
        for ev in &events {
            assert_eq!(Event::read(&mut cursor).unwrap().as_ref(), Some(ev));
        }
        assert_eq!(Event::read(&mut cursor).unwrap(), None);
    }

    #[test]
    fn opened_with_a_lying_count_is_rejected() {
        let mut buf = Vec::new();
        frame::write_msg(&mut buf, T_OPENED, &1000u32.to_le_bytes()).unwrap();
        let mut cursor = &buf[..];
        assert!(Event::read(&mut cursor).is_err());
    }

    #[test]
    fn a_selection_with_a_lying_count_or_text_length_is_rejected() {
        let mut p = Vec::new();
        for v in [1u32, 0, 0, 2] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(&[0u8; 32]);
        let mut buf = Vec::new();
        frame::write_msg(&mut buf, T_SELECTION, &p).unwrap();
        assert!(Event::read(&mut &buf[..]).is_err());
        let mut p = Vec::new();
        for v in [1u32, 0, 100] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        let mut buf = Vec::new();
        frame::write_msg(&mut buf, T_SELECTION, &p).unwrap();
        assert!(Event::read(&mut &buf[..]).is_err());
    }

    #[test]
    fn a_find_with_an_empty_long_or_broken_query_is_rejected() {
        for query in [Vec::new(), vec![b'a'; MAX_FIND_QUERY + 1], vec![0xff, 0xfe]] {
            let mut p = 1u32.to_le_bytes().to_vec();
            p.extend_from_slice(&0u32.to_le_bytes());
            p.extend_from_slice(&query);
            let mut buf = Vec::new();
            frame::write_msg(&mut buf, T_FIND, &p).unwrap();
            assert!(Command::read(&mut &buf[..]).is_err(), "{query:?}");
        }
    }

    #[test]
    fn a_found_with_lying_counts_is_rejected() {
        let found = |has_text: u8, counts: &[u32], rects: usize, extra: usize| {
            let mut p = 1u32.to_le_bytes().to_vec();
            p.extend_from_slice(&0u32.to_le_bytes());
            p.push(has_text);
            p.extend_from_slice(&u32::try_from(counts.len()).unwrap().to_le_bytes());
            for c in counts {
                p.extend_from_slice(&c.to_le_bytes());
            }
            p.extend(std::iter::repeat_n(0u8, rects * 32 + extra));
            let mut buf = Vec::new();
            frame::write_msg(&mut buf, T_FOUND, &p).unwrap();
            Event::read(&mut &buf[..])
        };
        let ok = found(1, &[1], 1, 0).unwrap();
        assert!(matches!(ok, Some(Event::Found { ref matches, .. }) if matches.len() == 1));
        assert!(found(1, &[2], 1, 0).is_err());
        assert!(found(1, &[1], 1, 8).is_err());
        assert!(found(1, &[0], 0, 0).is_err());
        assert!(found(2, &[1], 1, 0).is_err());
        assert!(found(1, &[u32::try_from(MAX_FOUND_RECTS).unwrap() + 1], 0, 0).is_err());
    }

    #[test]
    fn selection_geometry_checks() {
        let page = (595.0, 842.0);
        assert!(Event::selection_is_sane(&[(10.0, 10.0, 100.0, 20.0)], page));
        assert!(Event::selection_is_sane(&[], page));
        assert!(!Event::selection_is_sane(
            &[(f64::NAN, 10.0, 100.0, 20.0)],
            page
        ));
        assert!(!Event::selection_is_sane(
            &[(10.0, 10.0, 9000.0, 20.0)],
            page
        ));
        let many = vec![(0.0, 0.0, 1.0, 1.0); MAX_SELECTION_RECTS + 1];
        assert!(!Event::selection_is_sane(&many, page));
    }

    #[test]
    fn page_geometry_checks() {
        assert!(Event::page_is_sane(2, 1, 8, 8));
        assert!(!Event::page_is_sane(2, 1, 4, 4));
        assert!(!Event::page_is_sane(2, 2, 8, 8));
        assert!(!Event::page_is_sane(
            MAX_PAGE_PX + 1,
            1,
            (MAX_PAGE_PX + 1) * 4,
            ((MAX_PAGE_PX + 1) * 4) as usize
        ));
        assert!(!Event::page_is_sane(0, 1, 0, 0));
    }
}
