//! The build stamp: tells a client and a daemon apart when `ifa` was rebuilt
//! or reinstalled between them.

use std::path::Path;
use std::sync::OnceLock;

static STAMP: OnceLock<String> = OnceLock::new();

/// `<version>-<exe size>-<exe mtime>` or `<version>-unknown`.
pub fn stamp() -> String {
    STAMP
        .get_or_init(|| {
            let exe = std::env::current_exe().ok();
            stamp_of(exe.as_deref())
        })
        .clone()
}

/// The stamp of a given executable file (fresh, not cached).
pub fn stamp_of(exe: Option<&Path>) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let parts = exe.and_then(|p| std::fs::metadata(p).ok()).and_then(|m| {
        let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some((m.len(), mtime))
    });
    match parts {
        Some((size, mtime)) => format!("{version}-{size}-{mtime}"),
        None => format!("{version}-unknown"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_shapes() {
        let v = env!("CARGO_PKG_VERSION");
        assert_eq!(stamp_of(None), format!("{v}-unknown"));
        assert_eq!(stamp_of(Some(Path::new("/no/such/file"))), format!("{v}-unknown"));
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x");
        std::fs::write(&f, b"12345").unwrap();
        let s = stamp_of(Some(&f));
        let rest = s.strip_prefix(&format!("{v}-")).unwrap();
        let (size, mtime) = rest.split_once('-').unwrap();
        assert_eq!(size, "5");
        assert!(mtime.parse::<u64>().unwrap() > 1_600_000_000);
    }
}
