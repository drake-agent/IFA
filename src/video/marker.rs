//! The media marker `<state>/<udid>.media`: one client session id per line
//! for every video session ifa asked for and has not seen stopped, so a
//! later daemon can stop what a killed one left running (media.md §2.4).

use std::path::{Path, PathBuf};

fn file(udid: &str) -> PathBuf {
    crate::paths::state_file(udid, ".media")
}

/// Append a session id to `<state>/<udid>.media` (no duplicates). A failure
/// is a warning only: the stream still runs, it just cannot be stopped by a
/// later daemon.
pub fn mark(udid: &str, id: &str) {
    if let Err(e) = mark_in(&file(udid), id) {
        tracing::warn!("cannot write the media marker: {e}");
    }
}

/// Strike it; the file is deleted when empty.
pub fn unmark(udid: &str, id: &str) -> std::io::Result<()> {
    unmark_in(&file(udid), id)
}

pub fn ids(udid: &str) -> Vec<String> {
    ids_in(&file(udid))
}

/// The first id not in `live`, moved to the end of the file.
pub fn next_leftover(udid: &str, live: &[String]) -> Option<String> {
    next_leftover_in(&file(udid), live)
}

/// The marker file of a phone, for callers that strike ids themselves.
pub fn path_of(udid: &str) -> PathBuf {
    file(udid)
}

pub fn ids_in(path: &Path) -> Vec<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect(),
        Err(_) => Vec::new(),
    }
}

fn store(path: &Path, ids: &[String]) -> std::io::Result<()> {
    if ids.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = ids.join("\n");
    text.push('\n');
    std::fs::write(path, text)
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

pub fn mark_in(path: &Path, id: &str) -> std::io::Result<()> {
    let mut ids = ids_in(path);
    if ids.iter().any(|x| same(x, id)) {
        return Ok(());
    }
    ids.push(id.to_string());
    store(path, &ids)
}

pub fn unmark_in(path: &Path, id: &str) -> std::io::Result<()> {
    let ids = ids_in(path);
    let kept: Vec<String> = ids.iter().filter(|x| !same(x, id)).cloned().collect();
    if kept.len() == ids.len() && !kept.is_empty() {
        return Ok(());
    }
    store(path, &kept)
}

pub fn next_leftover_in(path: &Path, live: &[String]) -> Option<String> {
    let mut ids = ids_in(path);
    let at = ids.iter().position(|x| !live.iter().any(|l| same(l, x)))?;
    let id = ids.remove(at);
    ids.push(id.clone());
    let _ = store(path, &ids);
    Some(id)
}
