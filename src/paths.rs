//! Where ifa keeps things, and how it writes files that may show what is on
//! the phone: private (0600 / 0700) and, where asked, atomically.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::env;

pub fn home() -> PathBuf {
    env::home().unwrap_or_else(|| PathBuf::from("."))
}

pub fn state_dir() -> PathBuf {
    if let Some(d) = env::state_dir() {
        return d;
    }
    if cfg!(windows) {
        env::local_app_data().unwrap_or_else(|| home().join("AppData").join("Local")).join("ifa")
    } else {
        home().join("Library").join("Application Support").join("ifa")
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(d) = env::config_dir() {
        return d;
    }
    if cfg!(windows) {
        env::app_data().unwrap_or_else(|| home().join("AppData").join("Roaming")).join("ifa")
    } else {
        home().join(".config").join("ifa")
    }
}

/// The personal saved-scripts folder, `<config dir>/scripts`.
pub fn scripts_dir() -> PathBuf {
    config_dir().join("scripts")
}

/// Where a running script recording keeps its private draft,
/// `<state dir>/record-script` (scripting.md §1.7).
pub fn record_script_dir() -> PathBuf {
    state_dir().join("record-script")
}

/// `<state dir>/<udid><suffix>`, e.g. `.sock`, `.pid`, `.log`.
pub fn state_file(udid: &str, suffix: &str) -> PathBuf {
    state_dir().join(format!("{udid}{suffix}"))
}

/// Create a folder with its parents and make it private (0700), every time.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)
}

pub fn ensure_state_dir() -> std::io::Result<PathBuf> {
    let d = state_dir();
    // Synced into its parents when new: a draft saved in it survives a power loss.
    create_dir_synced(&d)?;
    private_dir(&d)?;
    Ok(d)
}

pub fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Open options for a private file (0600 when created).
pub fn private_options() -> std::fs::OpenOptions {
    #[allow(unused_mut)]
    let mut o = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

/// Append to a private file, creating it 0600.
pub fn open_private_append(path: &Path) -> std::io::Result<std::fs::File> {
    private_options().create(true).append(true).open(path)
}

/// Create a new private file; fails if anything is at the path.
pub fn create_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    private_options().write(true).create_new(true).open(path)
}

/// 32 lowercase hex characters.
pub fn hex32() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Replace `target` with `bytes` atomically: a new private temp file
/// `.<name>.<32 hex>.tmp` next to it, synced, renamed over. On failure the
/// temp file is removed and the target is untouched. Parents are created.
pub fn write_atomic_private(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = parent.join(format!(".{name}.{}.tmp", hex32()));
    let result = (|| {
        let mut f = create_private_new(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        set_mode(&tmp, 0o600)?;
        std::fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Make the names in `dir` durable (a rename or removal inside it survives
/// a power loss). Windows has no folder handle to sync: nothing to do.
pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Create `dir` (and its parents) if missing, syncing each parent a new
/// folder was made in, so the new path survives a power loss.
pub fn create_dir_synced(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_dir_synced(parent)?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => return Ok(()),
        // Something else is at that path: not a taken name.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(std::io::Error::other(format!("not a folder: {}", dir.display())));
        }
        Err(e) => return Err(e),
    }
    match dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => sync_dir(parent),
        None => Ok(()),
    }
}

/// Same, through a temp name `<file>.<uuid>.tmp` (the saved Wi-Fi address).
pub fn write_atomic_named(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = PathBuf::from(format!("{}.{}.tmp", target.display(), uuid::Uuid::new_v4()));
    let result = (|| {
        let mut f = create_private_new(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A UDID ifa will name files after: 1..=128 ASCII letters, digits or `-`.
pub fn valid_udid(udid: &str) -> bool {
    (1..=128).contains(&udid.len()) && udid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Make a path absolute against the current working directory; as given
/// when that is not possible.
pub fn absolute(p: &str) -> String {
    let path = Path::new(p);
    if path.is_absolute() {
        return p.to_string();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(path).to_string_lossy().to_string(),
        Err(_) => p.to_string(),
    }
}

/// Test check: the file is readable by its owner only. Windows has no mode bits, so there it checks nothing.
#[cfg(test)]
pub fn assert_private(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600, "{}", p.display());
    }
    #[cfg(not(unix))]
    let _ = p;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_private_replace() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("shot.png");
        std::fs::write(&p, b"old").unwrap();
        set_mode(&p, 0o644).unwrap();
        write_atomic_private(&p, b"new").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert_private(&p);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn udids() {
        assert!(valid_udid("00008130-001A2B"));
        assert!(!valid_udid("../escape"));
        assert!(!valid_udid(""));
        assert!(!valid_udid(&"a".repeat(129)));
    }
}
