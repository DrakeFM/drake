use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, TryLockError};
use std::time::Duration;

use super::{Preview, PreviewView, Renderer, ViewKind};

pub const EXTENSIONS: [&str; 7] = ["xlsx", "xlsm", "xls", "ods", "pptx", "ppt", "odp"];

/// `LibreOffice` startup and initial profile setup can take seconds.
const SOFFICE_DEADLINE: Duration = crate::tuning::preview::OFFICE_TIMEOUT;

const LOCK_POLL: Duration = Duration::from_millis(25);

/// A busy profile sends later jobs to the first `LibreOffice` instance.
static CONVERT: Mutex<()> = Mutex::new(());

const OFFICE_VIEWS: &[PreviewView] = &[PreviewView {
    kind: ViewKind::Reader,
    glyph: "▤",
}];

pub struct SofficeRenderer;

impl Renderer for SofficeRenderer {
    fn views(&self) -> &'static [PreviewView] {
        OFFICE_VIEWS
    }

    fn deadline(&self) -> Duration {
        SOFFICE_DEADLINE
    }

    fn render(&self, path: &Path) -> Preview {
        office_preview(path, None)
    }

    fn render_with_status(
        &self,
        path: &Path,
        _kind: ViewKind,
        status: super::PreviewStatus,
    ) -> Preview {
        office_preview(path, Some(status))
    }
}

fn office_preview(path: &Path, status: Option<super::PreviewStatus>) -> Preview {
    let p = path.to_path_buf();
    Preview::Staged {
        load: Box::new(move |cancel| {
            converted_pdf(&p, &|| cancel.is_cancelled())
                .map(|pdf| Box::new(pdf) as Box<dyn std::any::Any + Send>)
        }),
        build: Box::new(move |payload| match payload.downcast::<PathBuf>() {
            Ok(pdf) => super::pdf::pdf_widget(&pdf, status),
            Err(_) => super::error_widget(crate::strings::MSG_PREVIEW_TASK_FAILED),
        }),
    }
}

fn converted_pdf(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<PathBuf, String> {
    let t0 = std::time::Instant::now();
    let cached = super::cache::cache_path(path, ".pdf")
        .ok_or_else(|| crate::strings::msg_soffice_cannot_run("no preview cache directory"))?;
    if cached.is_file() {
        tracing::debug!(path = %path.display(), ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX), cached = true, "preview: soffice convert");
        return Ok(cached);
    }
    let _guard = loop {
        match CONVERT.try_lock() {
            Ok(g) => break g,
            Err(TryLockError::Poisoned(p)) => break p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                if cancelled() {
                    return Err(crate::strings::MSG_PREVIEW_TASK_FAILED.to_string());
                }
                std::thread::sleep(LOCK_POLL);
            }
        }
    };
    if cached.is_file() {
        return Ok(cached);
    }
    let root = cached.parent().map_or_default(Path::to_path_buf);
    let tmp = cached.with_extension("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(crate::strings::msg_soffice_cannot_run)?;
    let result = run_soffice(path, "soffice", &root, &tmp, cancelled).and_then(|pdf| {
        std::fs::rename(&pdf, &cached).map_err(crate::strings::msg_soffice_cannot_run)?;
        Ok(cached)
    });
    let _ = std::fs::remove_dir_all(&tmp);
    match &result {
        Ok(_) => {
            tracing::debug!(path = %path.display(), ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX), cached = false, "preview: soffice convert");
        }
        Err(e) => {
            tracing::debug!(path = %path.display(), ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX), err = %e, "preview: soffice failed");
        }
    }
    result
}

fn run_soffice(
    path: &Path,
    program: &str,
    cache_root: &Path,
    out_dir: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, String> {
    let profile = gtk4::glib::filename_to_uri(cache_root.join("soffice-profile"), None)
        .map_err(crate::strings::msg_soffice_cannot_run)?;
    let mut cmd = Command::new(program);
    cmd.arg("--headless")
        .arg("--norestore")
        .arg("--nologo")
        .arg(format!("-env:UserInstallation={profile}"))
        .arg("--convert-to")
        .arg("pdf")
        .arg("--outdir")
        .arg(out_dir)
        .arg(path);
    let out = match crate::core::process::output_unless(&mut cmd, cancelled) {
        Ok(Some(out)) => out,
        Ok(None) => return Err(crate::strings::MSG_PREVIEW_TASK_FAILED.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(crate::strings::MSG_SOFFICE_NOT_INSTALLED.to_string())
        }
        Err(e) => return Err(crate::strings::msg_soffice_cannot_run(e)),
    };
    // A successful exit does not guarantee that LibreOffice wrote a PDF.
    let mut name = path.file_stem().unwrap_or_default().to_os_string();
    name.push(".pdf");
    let pdf = out_dir.join(name);
    if pdf.is_file() {
        return Ok(pdf);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let reason = stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no PDF was written");
    Err(crate::strings::msg_soffice_failed(reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_libreoffice_says_so() {
        let dir = std::env::temp_dir().join(format!("drake-soffice-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let err = run_soffice(
            Path::new("/nonexistent.xlsx"),
            "drake-no-such-soffice",
            &dir,
            &dir,
            &|| false,
        )
        .unwrap_err();
        assert_eq!(err, crate::strings::MSG_SOFFICE_NOT_INSTALLED);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
