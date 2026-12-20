//! `install`, `uninstall` and `config`: the per-user installation under `~/.local`.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::assets::{APP_ID, DESKTOP_ENTRY, DRAKED_SERVICE, FILE_MANAGER1_SERVICE, ICON_SVG};

struct Dirs {
    bin: PathBuf,
    icons: PathBuf,
    apps: PathBuf,
    dbus: PathBuf,
    config: PathBuf,
    units: PathBuf,
}

impl Dirs {
    fn of_user() -> io::Result<Self> {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|c| !c.is_empty())
            .map_or_else(|| home.join(".config"), PathBuf::from)
            .join("drake");
        let share = home.join(".local/share");
        Ok(Self {
            bin: home.join(".local/bin"),
            icons: share.join("icons/hicolor/scalable/apps"),
            apps: share.join("applications"),
            dbus: share.join("dbus-1/services"),
            units: std::env::var_os("XDG_CONFIG_HOME")
                .filter(|c| !c.is_empty())
                .map_or_else(|| home.join(".config"), PathBuf::from)
                .join("systemd/user"),
            config,
        })
    }

    fn desktop_entry(&self) -> PathBuf {
        self.apps.join(format!("{APP_ID}.desktop"))
    }

    fn file_manager1(&self) -> PathBuf {
        self.dbus.join(format!("{APP_ID}.FileManager1.service"))
    }

    fn icon(&self) -> PathBuf {
        self.icons.join(format!("{APP_ID}.svg"))
    }
}

/// Installs the release `drake` and `drake-fsio`, the desktop integration and the
/// shipped themes. The binaries must already be built by `build`.
pub(crate) fn install() -> io::Result<()> {
    let dirs = Dirs::of_user()?;
    fs::create_dir_all(&dirs.bin)?;
    // drake-fsio first: a running drake pins its helper by inode, and a newly started
    // drake must never find a half-written helper.
    for name in ["drake-fsio", "drake"] {
        replace_file(
            &Path::new("target/release").join(name),
            &dirs.bin.join(name),
            0o755,
        )?;
    }
    println!("Installed drake, drake-fsio into {}", dirs.bin.display());

    let exe = dirs.bin.join("drake");
    let exe = exe.to_string_lossy();
    write_file(&dirs.desktop_entry(), &DESKTOP_ENTRY.replace("{exe}", &exe))?;
    write_file(
        &dirs.file_manager1(),
        &FILE_MANAGER1_SERVICE.replace("{exe}", &exe),
    )?;
    write_file(&dirs.icon(), ICON_SVG)?;
    best_effort(
        "gtk-update-icon-cache",
        &["-f", "-t", &dirs.icons.join("../../..").to_string_lossy()],
    );
    best_effort("update-desktop-database", &[&dirs.apps.to_string_lossy()]);
    println!("Installed {APP_ID}.desktop, its icon and the FileManager1 D-Bus service");

    install_themes(&dirs.config.join("themes"))
}

/// Adds the shipped themes that are not there yet; an existing file, edited or not, is
/// kept. Deleting a theme and installing again restores its stock palette.
fn install_themes(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut shipped: Vec<PathBuf> = fs::read_dir("crates/drake/themes")?
        .map(|e| e.map(|e| e.path()))
        .collect::<io::Result<_>>()?;
    shipped.sort();
    for src in shipped
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
    {
        let Some(name) = src.file_name() else {
            continue;
        };
        let dest = dir.join(name);
        if dest.symlink_metadata().is_ok() {
            println!("  keep {}", name.to_string_lossy());
        } else {
            fs::copy(src, &dest)?;
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o644))?;
            println!("  add  {}", name.to_string_lossy());
        }
    }
    println!("Themes in {} (existing files kept)", dir.display());
    Ok(())
}

/// Writes the documented configuration template, unless a configuration exists.
pub(crate) fn config() -> io::Result<()> {
    let dirs = Dirs::of_user()?;
    let dest = dirs.config.join("drake.toml");
    if dest.symlink_metadata().is_ok() {
        println!(
            "  keep {} (exists); crates/drake/resources/drake.toml lists every option",
            dest.display()
        );
        return Ok(());
    }
    fs::create_dir_all(&dirs.config)?;
    fs::copy("crates/drake/resources/drake.toml", &dest)?;
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o644))?;
    println!("  add  {}", dest.display());
    Ok(())
}

/// Removes what `install` put in place. Configuration and themes stay.
pub(crate) fn uninstall() -> io::Result<()> {
    let dirs = Dirs::of_user()?;
    for path in [
        dirs.bin.join("drake"),
        dirs.bin.join("drake-fsio"),
        dirs.desktop_entry(),
        dirs.file_manager1(),
        dirs.icon(),
    ] {
        match fs::remove_file(&path) {
            Ok(()) => println!("  removed {}", path.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
        }
    }
    best_effort("update-desktop-database", &[&dirs.apps.to_string_lossy()]);
    println!("Drake is uninstalled; {} is kept", dirs.config.display());
    Ok(())
}

/// Copies `src` beside `dest` and renames it into place, so `dest` is never partial.
fn replace_file(src: &Path, dest: &Path, mode: u32) -> io::Result<()> {
    let tmp = staging_name(dest);
    fs::copy(src, &tmp).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", src.display())))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, dest)
}

fn write_file(dest: &Path, contents: &str) -> io::Result<()> {
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = staging_name(dest);
    fs::write(&tmp, contents)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
    fs::rename(&tmp, dest)
}

fn staging_name(dest: &Path) -> PathBuf {
    let name = dest
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    dest.with_file_name(format!(".{name}.new"))
}

/// Runs a cache-refresh tool if it is installed; a missing tool or a failure only
/// leaves the cache stale until the desktop refreshes it.
fn best_effort(program: &str, args: &[&str]) {
    let _ = Command::new(program).args(args).status();
}

const SERVICE: &str = "draked.service";

/// Installs `draked` and `drake-mcp`, enables the user service and restarts it, so the
/// running daemon is the one just built. `install` must have run first.
pub(crate) fn install_daemon() -> io::Result<()> {
    let dirs = Dirs::of_user()?;
    for name in ["draked", "drake-mcp"] {
        replace_file(
            &Path::new("target/release").join(name),
            &dirs.bin.join(name),
            0o755,
        )?;
    }
    println!("Installed draked, drake-mcp into {}", dirs.bin.display());
    write_file(&dirs.units.join(SERVICE), DRAKED_SERVICE)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", SERVICE])?;
    systemctl(&["restart", SERVICE])?;
    println!("Installed and restarted {SERVICE}");
    Ok(())
}

/// Stops and removes the daemon, its service and `drake-mcp`; `drake` then runs
/// standalone. Parts that are already gone are skipped.
pub(crate) fn uninstall_daemon() -> io::Result<()> {
    let dirs = Dirs::of_user()?;
    let _ = systemctl(&["disable", "--now", SERVICE]);
    for path in [
        dirs.units.join(SERVICE),
        dirs.bin.join("draked"),
        dirs.bin.join("drake-mcp"),
    ] {
        match fs::remove_file(&path) {
            Ok(()) => println!("  removed {}", path.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
        }
    }
    let _ = systemctl(&["daemon-reload"]);
    println!("The daemon is uninstalled; drake runs standalone");
    Ok(())
}

fn systemctl(args: &[&str]) -> io::Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "systemctl --user {} failed: {status}",
            args.join(" ")
        )))
    }
}
