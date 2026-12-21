//! A one-shot helper whose parent died while writing its request reads EOF
//! early. `--mutate-one` and `--bookmark-edit` must refuse such a request,
//! never act on a shortened operand or on the operands that did arrive.
//! Real children of `drake-fsio`, disposable fixtures.

use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The length frame of `ops::frame`: little-endian `u64` length, payload.
fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

/// Run `mode` with `input` on stdin, then EOF; its stdout.
fn run(mode: &str, input: &[u8], home: &Path) -> Vec<u8> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_drake-fsio"))
        .arg(mode)
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn drake-fsio");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input)
        .expect("write request");
    child.wait_with_output().expect("child output").stdout
}

/// A fresh fixture folder under Cargo's target tmp dir, removed with its guard.
struct Fixture(PathBuf);

impl std::ops::Deref for Fixture {
    type Target = std::path::Path;

    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::path::Path> for Fixture {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> Fixture {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("helper-requests-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("fixture dir");
    Fixture(root)
}

fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
    out.push(0);
}

#[test]
fn a_cut_mutation_request_changes_nothing() {
    let root = fixture("mutate");
    let full = root.join("folder-made-by-the-request");
    let mut payload = Vec::new();
    field(&mut payload, b"mkdir");
    field(&mut payload, full.as_os_str().as_bytes());
    let framed = frame(&payload);

    // Cut inside the path (the shortened path would be a real folder name)
    // and at the boundary after the verb.
    for cut in [framed.len() - 6, framed.len() - 1, 8 + b"mkdir\0".len()] {
        let raw = run("--mutate-one", &framed[..cut], &root);
        let reply = drake_fsio::ops::frame::unframe(&raw).expect("a framed reply");
        assert!(
            reply.starts_with(b"err\0"),
            "cut at {cut}: {}",
            String::from_utf8_lossy(reply)
        );
        let made: Vec<_> = std::fs::read_dir(&root)
            .expect("list")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(made.is_empty(), "cut at {cut} created {made:?}");
    }
    let raw = run("--mutate-one", &framed, &root);
    let reply = drake_fsio::ops::frame::unframe(&raw).expect("a framed reply");
    assert!(
        reply.starts_with(b"ok\0"),
        "{}",
        String::from_utf8_lossy(reply)
    );
    assert!(full.is_dir());
}

#[test]
fn a_cut_bookmark_request_leaves_the_file_alone() {
    let root = fixture("bookmark");
    let file = root.join("bookmarks");
    let (first, second) = (root.join("first"), root.join("second"));
    let mut payload = Vec::new();
    field(&mut payload, b"pin");
    field(&mut payload, file.as_os_str().as_bytes());
    field(&mut payload, b"");
    field(&mut payload, first.as_os_str().as_bytes());
    let boundary = 8 + payload.len();
    field(&mut payload, second.as_os_str().as_bytes());
    let framed = frame(&payload);

    // At the boundary after the first path the cut request is a well-formed
    // pin of one path; inside the second path it names a shortened one.
    for cut in [boundary, framed.len() - 3] {
        let reply = run("--bookmark-edit", &framed[..cut], &root);
        assert!(
            reply.starts_with(b"err\0"),
            "cut at {cut}: {}",
            String::from_utf8_lossy(&reply)
        );
        assert!(!file.exists(), "cut at {cut} wrote the bookmarks file");
    }
    let reply = run("--bookmark-edit", &framed, &root);
    assert!(
        reply.starts_with(b"ok\0"),
        "{}",
        String::from_utf8_lossy(&reply)
    );
    let written = std::fs::read(&file).expect("bookmarks written");
    let text = String::from_utf8_lossy(&written);
    assert!(text.contains("first") && text.contains("second"), "{text}");
}
