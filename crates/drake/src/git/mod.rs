use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Prevents status/diff from refreshing the index and blocking a concurrent commit.
fn git_in(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir);
    cmd
}

/// The child is killed on future drop so deadlines and navigation can reclaim a process stuck on a hung mount.
fn git_in_async(dir: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn git_stdout(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    if !available().await {
        return None;
    }
    let out = git_in_async(dir).args(args).output().await.ok()?;
    out.status.success().then_some(out.stdout)
}

static AVAILABLE: OnceLock<bool> = OnceLock::new();

pub fn git_available() -> bool {
    *AVAILABLE.get_or_init(|| {
        Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

async fn available() -> bool {
    if let Some(known) = AVAILABLE.get() {
        return *known;
    }
    let ok = tokio::process::Command::new("git")
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .is_ok_and(|s| s.success());
    *AVAILABLE.get_or_init(|| ok)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileStatus {
    pub staged: char,
    pub worktree: char,
}

impl FileStatus {
    pub const CLEAN: FileStatus = FileStatus {
        staged: ' ',
        worktree: ' ',
    };
}

pub async fn folder_status(dir: &Path) -> Option<HashMap<PathBuf, FileStatus>> {
    let root = repo_root(dir).await?;
    let stdout = git_stdout(dir, &["status", "--porcelain=v1", "-z", "--no-renames"]).await?;
    Some(parse_folder_status(&root, &stdout))
}

fn parse_folder_status(root: &Path, stdout: &[u8]) -> HashMap<PathBuf, FileStatus> {
    let mut map = HashMap::new();
    for record in stdout.split(|&b| b == 0) {
        if record.len() < 4 {
            continue;
        }
        let staged = record[0] as char;
        let worktree = record[1] as char;
        let path = PathBuf::from(os_str_from_bytes(&record[3..]));
        map.insert(root.join(path), FileStatus { staged, worktree });
    }
    map
}

pub async fn git_dir(dir: &Path) -> Option<PathBuf> {
    parse_path_line(&git_stdout(dir, &["rev-parse", "--absolute-git-dir"]).await?)
}

fn parse_path_line(stdout: &[u8]) -> Option<PathBuf> {
    let mut end = stdout.len();
    while end > 0 && matches!(stdout[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    (end > 0).then(|| PathBuf::from(os_str_from_bytes(&stdout[..end])))
}

pub fn diff(file: &Path) -> Option<String> {
    diff_cancellable(file, &|| false)
}

pub fn diff_cancellable(file: &Path, cancelled: &dyn Fn() -> bool) -> Option<String> {
    if !git_available() {
        return None;
    }
    let dir = file.parent()?;
    // Full context lets the preview render inline changes across the file; the renderer caps displayed lines.
    let mut cmd = git_in(dir);
    cmd.args(["diff", "HEAD", "--unified=100000", "--"])
        .arg(file);
    let out = crate::core::process::output_unless(&mut cmd, cancelled).ok()??;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

pub fn diff_stat(diff: &str) -> (u32, u32) {
    let mut added = 0;
    let mut removed = 0;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') => added += 1,
            Some(b'-') => removed += 1,
            _ => {}
        }
    }
    (added, removed)
}

async fn repo_root(dir: &Path) -> Option<PathBuf> {
    parse_path_line(&git_stdout(dir, &["rev-parse", "--show-toplevel"]).await?)
}

fn os_str_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes).to_os_string()
}

#[derive(Clone, Debug)]
pub struct Symbols {
    pub staged: String,
    pub modified: String,
    pub deleted: String,
    pub untracked: String,
    pub renamed: String,
    pub conflict: String,
    pub clean: String,
}

impl Default for Symbols {
    fn default() -> Self {
        Symbols {
            staged: "*".into(),
            modified: "!".into(),
            deleted: "x".into(),
            untracked: "?".into(),
            renamed: ">".into(),
            conflict: "≠".into(),
            clean: String::new(),
        }
    }
}

impl Symbols {
    pub fn load() -> Self {
        let mut sym = Symbols::default();
        let t = crate::config::get().git.symbols.clone();
        if let Some(v) = t.staged {
            sym.staged = v;
        }
        if let Some(v) = t.modified {
            sym.modified = v;
        }
        if let Some(v) = t.deleted {
            sym.deleted = v;
        }
        if let Some(v) = t.untracked {
            sym.untracked = v;
        }
        if let Some(v) = t.renamed {
            sym.renamed = v;
        }
        if let Some(v) = t.conflict {
            sym.conflict = v;
        }
        if let Some(v) = t.clean {
            sym.clean = v;
        }
        sym
    }

    pub fn cell(&self, s: FileStatus) -> String {
        if s.worktree == '?' {
            return self.untracked.clone();
        }
        if s.staged == 'U' || s.worktree == 'U' || (s.staged == s.worktree && s.staged == 'A') {
            return self.conflict.clone();
        }
        if s.staged != ' ' && s.staged != '?' {
            return self.staged.clone();
        }
        match s.worktree {
            'M' | 'T' => self.modified.clone(),
            'D' => self.deleted.clone(),
            'R' | 'C' => self.renamed.clone(),
            _ => self.clean.clone(),
        }
    }
}

pub struct BranchStatus {
    pub branch: String,
    pub dirty: bool,
}

impl BranchStatus {
    pub fn display(&self) -> String {
        if self.branch.is_empty() {
            return String::new();
        }
        let bits = if self.dirty { "!" } else { "" };
        format!("[{bits}{}]", self.branch)
    }
}

pub async fn branch_status(dir: &Path) -> Option<BranchStatus> {
    let stdout = git_stdout(dir, &["status", "--porcelain=v1", "--branch", "-z"]).await?;
    parse_branch_status(&stdout)
}

fn parse_branch_status(stdout: &[u8]) -> Option<BranchStatus> {
    let text = String::from_utf8_lossy(stdout);
    let header = text.split('\0').next().unwrap_or("");
    let branch = parse_branch_name(header)?;
    let dirty = text.split('\0').skip(1).any(|r| !r.trim().is_empty());
    Some(BranchStatus { branch, dirty })
}

fn parse_branch_name(header: &str) -> Option<String> {
    let rest = header.strip_prefix("## ")?;
    if rest.starts_with("HEAD ") || rest == "HEAD" {
        return Some(String::new());
    }
    let name = rest.split("...").next().unwrap_or(rest);
    let name = name.split(" [").next().unwrap_or(name);
    Some(name.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_formats_like_ps1() {
        let clean = BranchStatus {
            branch: "master".into(),
            dirty: false,
        };
        assert_eq!(clean.display(), "[master]");
        let dirty = BranchStatus {
            branch: "master".into(),
            dirty: true,
        };
        assert_eq!(dirty.display(), "[!master]");
        let detached = BranchStatus {
            branch: String::new(),
            dirty: true,
        };
        assert_eq!(detached.display(), "");
    }

    #[test]
    fn parse_branch_header_variants() {
        assert_eq!(
            parse_branch_name("## master...origin/master").as_deref(),
            Some("master")
        );
        assert_eq!(
            parse_branch_name("## feature/x").as_deref(),
            Some("feature/x")
        );
        assert_eq!(
            parse_branch_name("## master...origin/master [ahead 2]").as_deref(),
            Some("master")
        );
        assert_eq!(
            parse_branch_name("## HEAD (no branch)").as_deref(),
            Some("")
        );
        assert_eq!(parse_branch_name("garbage"), None);
    }

    #[test]
    fn cell_is_one_ps1_marker() {
        let s = Symbols::default();
        assert_eq!(
            s.cell(FileStatus {
                staged: '?',
                worktree: '?'
            }),
            "?"
        );
        assert_eq!(
            s.cell(FileStatus {
                staged: ' ',
                worktree: 'M'
            }),
            "!"
        );
        assert_eq!(
            s.cell(FileStatus {
                staged: 'A',
                worktree: ' '
            }),
            "*"
        );
        assert_eq!(
            s.cell(FileStatus {
                staged: 'M',
                worktree: ' '
            }),
            "*"
        );
        assert_eq!(
            s.cell(FileStatus {
                staged: 'M',
                worktree: 'M'
            }),
            "*"
        );
        assert_eq!(
            s.cell(FileStatus {
                staged: ' ',
                worktree: 'D'
            }),
            "x"
        );
        assert_eq!(s.cell(FileStatus::CLEAN), "");
        assert_eq!(
            s.cell(FileStatus {
                staged: 'U',
                worktree: 'U'
            }),
            "≠"
        );
    }

    #[test]
    fn git_dir_finds_this_repo_and_nothing_outside() {
        if !git_available() {
            return;
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let git = crate::TOKIO
            .block_on(git_dir(dir))
            .expect("drake source is a repo");
        assert!(git.is_absolute(), "{git:?}");
        assert!(crate::TOKIO.block_on(git_dir(Path::new("/"))).is_none());
    }

    #[test]
    fn rev_parse_line_keeps_raw_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let got = parse_path_line(b"/srv/r\xffepo/.git\r\n").unwrap();
        assert_eq!(got.as_os_str().as_bytes(), b"/srv/r\xffepo/.git");
        assert_eq!(parse_path_line(b"\n"), None);
        assert_eq!(parse_path_line(b""), None);
    }

    #[test]
    fn non_repo_is_none() {
        assert!(crate::TOKIO
            .block_on(branch_status(Path::new("/")))
            .is_none());
    }

    #[test]
    fn this_repo_reports_its_branch() {
        if !git_available() {
            return;
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let status = crate::TOKIO
            .block_on(branch_status(dir))
            .expect("drake source is a git repo");
        assert!(!status.branch.is_empty(), "expected a branch name");
    }

    #[test]
    fn folder_status_keys_absolute_under_repo() {
        if !git_available() {
            return;
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let map = crate::TOKIO
            .block_on(folder_status(dir))
            .expect("drake source is a repo");
        for path in map.keys() {
            assert!(path.is_absolute(), "key not absolute: {path:?}");
        }
    }

    #[test]
    fn folder_status_none_outside_repo() {
        if !git_available() {
            return;
        }
        assert!(crate::TOKIO
            .block_on(folder_status(Path::new("/")))
            .is_none());
    }

    #[test]
    fn diff_stat_counts_content_not_headers() {
        let diff = "\
diff --git a/x b/x
--- a/x
+++ b/x
@@ -1,3 +1,3 @@
 ctx
-old line
+new line
+extra added
";
        assert_eq!(diff_stat(diff), (2, 1));
    }
}
