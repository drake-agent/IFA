//! Event records: small connection events every process appends to
//! `<state dir>/events/<pid>.jsonl`. Writing one never fails a command.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value, json};

/// A file at this size is moved aside before the next write.
pub const ROTATE_BYTES: u64 = 512 * 1024;
/// How many `.jsonl` files the folder keeps.
pub const KEEP_FILES: usize = 32;

static LOCK: Mutex<()> = Mutex::new(());

/// Append one event record; failures are ignored.
pub fn record(stage: &str, status: &str, elapsed_ms: u64, details: Value) {
    let dir = crate::paths::state_dir().join("events");
    let _ = record_in(&dir, std::process::id(), stage, status, elapsed_ms, details);
}

/// The record as a JSON line (no newline).
pub fn line(pid: u32, stage: &str, status: &str, elapsed_ms: u64, details: Value) -> String {
    let now = crate::clock::unix_now();
    let details = match details {
        Value::Object(m) => Value::Object(m),
        Value::Null => Value::Object(Map::new()),
        other => json!({ "value": other }),
    };
    json!({
        "at": crate::clock::iso_utc(now),
        "unix_ms": now.as_millis() as u64,
        "pid": pid,
        "stage": stage,
        "status": status,
        "elapsed_ms": elapsed_ms,
        "details": details,
    })
    .to_string()
}

/// Write into a given folder as process `pid`.
pub fn record_in(
    dir: &Path,
    pid: u32,
    stage: &str,
    status: &str,
    elapsed_ms: u64,
    details: Value,
) -> std::io::Result<()> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = dir.parent().filter(|p| !p.exists()) {
        crate::paths::private_dir(parent)?;
    }
    crate::paths::private_dir(dir)?;
    let file = dir.join(format!("{pid}.jsonl"));
    if std::fs::metadata(&file).map(|m| m.len() >= ROTATE_BYTES).unwrap_or(false) {
        std::fs::rename(&file, dir.join(format!("{pid}.previous.jsonl")))?;
    }
    let mut f = crate::paths::open_private_append(&file)?;
    let mut text = line(pid, stage, status, elapsed_ms, details);
    text.push('\n');
    f.write_all(text.as_bytes())?;
    drop(f);
    prune(dir, &file);
    Ok(())
}

/// Keep the newest `KEEP_FILES` `.jsonl` files; never delete `current`.
fn prune(dir: &Path, current: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p.is_file())
        .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
        .collect();
    if files.len() <= KEEP_FILES {
        return;
    }
    // Newest first; the current file always counts as newest.
    files.sort_by(|a, b| {
        let a_cur = a.1 == current;
        let b_cur = b.1 == current;
        b_cur.cmp(&a_cur).then(b.0.cmp(&a.0))
    });
    for (_, p) in files.into_iter().skip(KEEP_FILES) {
        if p != current {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_shape() {
        let l: Value = serde_json::from_str(&line(7, "request", "ok", 3, json!({"udid": "X"}))).unwrap();
        assert_eq!(l["pid"], 7);
        assert_eq!(l["stage"], "request");
        assert_eq!(l["details"]["udid"], "X");
        assert!(l["at"].as_str().unwrap().ends_with('Z'));
        assert!(l["unix_ms"].as_u64().unwrap() > 0);
    }

    #[test]
    fn rotates_at_512_kib() {
        let dir = tempfile::tempdir().unwrap();
        let ev = dir.path().join("events");
        let big = "x".repeat(10_000);
        for _ in 0..62 {
            record_in(&ev, 42, "s", "ok", 0, json!({ "pad": big })).unwrap();
        }
        assert!(ev.join("42.jsonl").exists());
        assert!(ev.join("42.previous.jsonl").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&ev), 0o700);
            assert_eq!(mode(&ev.join("42.jsonl")), 0o600);
        }
    }

    #[test]
    fn keeps_32_newest() {
        let dir = tempfile::tempdir().unwrap();
        let ev = dir.path().join("events");
        std::fs::create_dir_all(&ev).unwrap();
        for i in 0..40 {
            std::fs::write(ev.join(format!("{}.jsonl", 1000 + i)), "{}\n").unwrap();
        }
        record_in(&ev, 5, "s", "ok", 0, Value::Null).unwrap();
        let left: Vec<_> = std::fs::read_dir(&ev).unwrap().filter_map(Result::ok).collect();
        assert_eq!(left.len(), 32);
        assert!(ev.join("5.jsonl").exists());
    }
}
