//! `drake-fsio` must answer every GTK-free helper mode exactly as `drake`
//! does: drake falls back to itself whenever no matching helper is pinned, so
//! the two binaries are interchangeable children (`drake_fsio::headless::exe`).
//! Compared byte for byte on a disposable fixture with the awkward cases:
//! a non-UTF-8 name, a dot-file, relative/absolute/broken symlinks, a nested
//! tree and an unreadable directory.

use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const DRAKE: &str = env!("CARGO_BIN_EXE_drake");

fn sibling_helper() -> &'static str {
    static HELPER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HELPER.get_or_init(|| {
        let helper = Path::new(DRAKE).with_file_name("drake-fsio");
        assert!(
            helper.exists(),
            "{} is missing: build it with `cargo build -p drake-fsio` first",
            helper.display()
        );
        helper.to_string_lossy().into_owned()
    })
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("helper-parity-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub/deeper")).unwrap();
        std::fs::write(root.join("plain.txt"), b"hello").unwrap();
        std::fs::write(root.join(".dotfile"), b"").unwrap();
        std::fs::write(root.join("sub/nested.md"), b"in subdir").unwrap();
        std::fs::write(root.join("sub/deeper/leaf"), vec![7u8; 4096]).unwrap();
        std::fs::write(root.join(OsStr::from_bytes(b"bad-\xff-name")), b"x").unwrap();
        std::os::unix::fs::symlink("plain.txt", root.join("link-rel")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", root.join("link-abs")).unwrap();
        std::os::unix::fs::symlink("./does-not-exist", root.join("link-broken")).unwrap();
        std::fs::create_dir(root.join("locked")).unwrap();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        Self { root }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(
            self.root.join("locked"),
            std::fs::Permissions::from_mode(0o755),
        );
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn run(exe: &str, args: &[&OsStr], stdin: &[u8]) -> Output {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{exe}: {e}"));
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

/// Both binaries, same arguments and input: same exit status, same stdout.
fn assert_same(args: &[&OsStr], stdin: &[u8]) {
    let a = run(DRAKE, args, stdin);
    let b = run(sibling_helper(), args, stdin);
    assert_eq!(
        a.status.code(),
        b.status.code(),
        "exit status differs for {args:?}"
    );
    assert_eq!(a.stdout, b.stdout, "stdout differs for {args:?}");
}

/// `--read-dir`/`--walk-dir` list in readdir order, which is stable for one
/// directory between two runs; compare the records as a set anyway, so the
/// test pins content, not filesystem iteration order.
fn assert_same_records(args: &[&OsStr], fields: usize) {
    let a = run(DRAKE, args, b"");
    let b = run(sibling_helper(), args, b"");
    assert_eq!(
        a.status.code(),
        b.status.code(),
        "exit status differs for {args:?}"
    );
    let records = |out: &[u8]| -> Vec<Vec<Vec<u8>>> {
        let parts: Vec<Vec<u8>> = out.split(|&c| c == 0).map(<[u8]>::to_vec).collect();
        let mut recs: Vec<Vec<Vec<u8>>> = parts.chunks(fields).map(<[Vec<u8>]>::to_vec).collect();
        recs.sort();
        recs
    };
    assert_eq!(
        records(&a.stdout),
        records(&b.stdout),
        "records differ for {args:?}"
    );
    assert!(!a.stdout.is_empty(), "no output for {args:?}");
}

fn p(path: &Path) -> &OsStr {
    path.as_os_str()
}

#[test]
fn abi_matches_this_build() {
    let out = run(sibling_helper(), &[OsStr::new("--abi")], b"");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        drake::version::HELPER_ABI
    );
}

#[test]
fn probe_dir_answers_alike() {
    let f = Fixture::new("probe");
    for target in [
        f.root.clone(),
        f.root.join("plain.txt"),
        f.root.join("link-rel"),
        f.root.join("link-broken"),
        f.root.join("locked"),
        f.root.join("missing"),
        f.root.join(OsStr::from_bytes(b"bad-\xff-name")),
    ] {
        assert_same(&[OsStr::new("--probe-dir"), p(&target)], b"");
    }
}

#[test]
fn read_dir_lists_alike() {
    let f = Fixture::new("read");
    assert_same_records(&[OsStr::new("--read-dir"), p(&f.root)], 2);
    assert_same(&[OsStr::new("--read-dir"), p(&f.root.join("locked"))], b"");
    assert_same(&[OsStr::new("--read-dir"), p(&f.root.join("missing"))], b"");
}

#[test]
fn stat_batch_reports_alike() {
    let f = Fixture::new("stat");
    let mut input = Vec::new();
    for name in [
        &b"plain.txt"[..],
        b".dotfile",
        b"sub",
        b"link-rel",
        b"link-broken",
        b"locked",
        b"missing",
        b"bad-\xff-name",
    ] {
        input.extend_from_slice(f.root.join(OsStr::from_bytes(name)).as_os_str().as_bytes());
        input.push(0);
    }
    assert_same(&[OsStr::new("--stat-batch")], &input);
    assert_same(
        &[OsStr::new("--stat-batch"), OsStr::new("--access")],
        &input,
    );
    // Links' target kinds (icons, sort tier, completion), alike in both.
    assert_same(
        &[OsStr::new("--stat-batch"), OsStr::new("--follow-links")],
        &input,
    );
}

#[test]
fn walk_dir_streams_alike() {
    let f = Fixture::new("walk");
    for mode in ["all", "visible"] {
        assert_same_records(&[OsStr::new("--walk-dir"), OsStr::new(mode), p(&f.root)], 4);
    }
}

/// Permissions do not bind root: the unreadable cases cannot be built.
fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

/// The end record of a `--walk-dir` stream: its six fields.
fn end_record(out: &[u8]) -> Vec<Vec<u8>> {
    let fields: Vec<&[u8]> = out.split(|&c| c == 0).collect();
    // The stream ends with a NUL, so the split ends with an empty piece.
    assert!(
        fields.len() >= 7 && fields[fields.len() - 1].is_empty(),
        "no end record: {out:?}"
    );
    fields[fields.len() - 7..fields.len() - 1]
        .iter()
        .map(|f| f.to_vec())
        .collect()
}

#[test]
fn walk_dir_reports_what_it_cannot_read() {
    if running_as_root() {
        eprintln!("skipped: permissions do not bind root");
        return;
    }
    let f = Fixture::new("walk-end");
    for exe in [DRAKE, sibling_helper()] {
        // A readable tree: an empty end record, exit 0.
        let out = run(
            exe,
            &[
                OsStr::new("--walk-dir"),
                OsStr::new("all"),
                p(&f.root.join("sub")),
            ],
            b"",
        );
        assert_eq!(out.status.code(), Some(0), "{exe}");
        assert_eq!(
            end_record(&out.stdout),
            [&b""[..], b"0", b"0", b"E", b"", b""],
            "{exe}"
        );
        // The fixture's `locked` folder: counted and named, the rest listed.
        let out = run(
            exe,
            &[OsStr::new("--walk-dir"), OsStr::new("all"), p(&f.root)],
            b"",
        );
        assert_eq!(out.status.code(), Some(0), "{exe}");
        let end = end_record(&out.stdout);
        assert_eq!(
            (&end[1][..], &end[2][..], &end[3][..], &end[4][..]),
            (&b"1"[..], &b"0"[..], &b"E"[..], &b"locked"[..]),
            "{exe}"
        );
        assert!(
            String::from_utf8_lossy(&end[5]).contains("Permission denied"),
            "{exe}: {end:?}"
        );
        assert!(
            out.stdout
                .windows(b"sub/deeper/leaf".len())
                .any(|w| w == b"sub/deeper/leaf"),
            "{exe}: readable part missing"
        );
        // Folders are records too: size 0, type `d` (record: path, size, mtime, type).
        let fields: Vec<&[u8]> = out.stdout.split(|&c| c == 0).collect();
        let folder = fields
            .windows(4)
            .any(|r| r[0] == b"sub/deeper" && r[1] == b"0" && r[3] == b"d");
        assert!(folder, "{exe}: no folder record for sub/deeper");
    }
    // An unreadable root: the fatal end record, exit 2.
    let root = f.root.join("sub");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
    for exe in [DRAKE, sibling_helper()] {
        let out = run(
            exe,
            &[OsStr::new("--walk-dir"), OsStr::new("all"), p(&root)],
            b"",
        );
        assert_eq!(out.status.code(), Some(2), "{exe}");
        let end = end_record(&out.stdout);
        assert_eq!(
            (&end[1][..], &end[2][..], &end[3][..], &end[4][..]),
            (&b"0"[..], &b"0"[..], &b"F"[..], &b""[..]),
            "{exe}"
        );
        assert!(
            String::from_utf8_lossy(&end[5]).contains("Permission denied"),
            "{exe}: {end:?}"
        );
    }
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn helper_refuses_everything_else() {
    for args in [
        &["--preview-session", "/tmp/x.mp4"][..],
        &["--pdf-session", "/tmp/x.pdf"],
        &["/tmp"],
        &[],
        &["--bogus"],
    ] {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let out = run(sibling_helper(), &args, b"");
        assert!(!out.status.success(), "drake-fsio accepted {args:?}");
        assert!(
            out.stdout.is_empty(),
            "drake-fsio wrote output for {args:?}"
        );
    }
}

/// A bind mount of an ancestor inside the walked tree (the rule that also
/// covers btrfs subvolumes): the walk lists the mount point but never walks
/// the same folders again. Needs an unprivileged mount namespace
/// (`unshare -rm`); skipped where that is not available. On a btrfs target
/// dir this exercises the inode-256 check; elsewhere the superblock check.
#[test]
fn a_bind_mount_of_an_ancestor_is_not_walked_again() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("helper-parity-bind-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::write(root.join("a/f.txt"), b"x").unwrap();
    for exe in [DRAKE, sibling_helper()] {
        let out = std::process::Command::new("unshare")
            .args([
                "-rm",
                "sh",
                "-c",
                "mount --bind \"$1\" \"$1/a/b\" && exec \"$2\" --walk-dir all \"$1\"",
                "sh",
            ])
            .arg(&root)
            .arg(exe)
            .output();
        let Some(out) = out
            .ok()
            .filter(|o| o.status.success() || !o.stdout.is_empty())
        else {
            eprintln!("skipped: no unprivileged mount namespace (unshare -rm)");
            let _ = std::fs::remove_dir_all(&root);
            return;
        };
        assert_eq!(
            out.status.code(),
            Some(0),
            "{exe}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let fields: Vec<&[u8]> = out.stdout.split(|&c| c == 0).collect();
        let rels: Vec<String> = fields
            .chunks(4)
            .filter(|r| r.len() == 4 && !r[0].is_empty())
            .map(|r| String::from_utf8_lossy(r[0]).into_owned())
            .collect();
        assert!(
            rels.contains(&"a/b".to_string()),
            "{exe}: the mount point is a row: {rels:?}"
        );
        assert!(
            rels.iter().all(|r| !r.starts_with("a/b/")),
            "{exe}: the bound ancestor was walked again: {rels:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
