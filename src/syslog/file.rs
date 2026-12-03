//! The optional JSON Lines file: private, buffered in whole lines, rotated
//! to `<file>.1` at the size limit (syslog.md §8).

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::paths;

/// Lines are buffered up to this many bytes.
pub const BUFFER: usize = 32 * 1024;

pub struct JsonlFile {
    path: PathBuf,
    /// The file the last line went to (the main file, or `.1` after a
    /// rotation that failed half way).
    current: PathBuf,
    file: Option<File>,
    buf: Vec<u8>,
    /// Bytes in the current part, written and buffered.
    size: u64,
    max_bytes: u64,
    rotations: u64,
    /// The new file, written beside the target until its first flush puts
    /// it in place (so a start that fails leaves the old files alone).
    pending: Option<PathBuf>,
}

/// `<file>.1`.
pub fn previous_part(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

fn remove_if_there(p: &Path) -> io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn open_new(p: &Path) -> io::Result<File> {
    let f = paths::private_options().write(true).create(true).truncate(true).open(p)?;
    paths::set_mode(p, 0o600)?;
    Ok(f)
}

impl JsonlFile {
    /// Start a new file. Nothing existing is touched yet: the lines go to a
    /// private temp file beside the target, and the first flush removes a
    /// stale `<file>.1` and moves the new file into place. Every step that
    /// can fail comes before anything old is deleted or replaced.
    pub fn create(path: &Path, max_bytes: u64) -> io::Result<JsonlFile> {
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let temp = dir.join(format!(".{name}.{}.tmp", paths::hex32()));
        let file = paths::create_private_new(&temp)?;
        Ok(JsonlFile {
            path: path.to_path_buf(),
            current: temp.clone(),
            file: Some(file),
            buf: Vec::with_capacity(BUFFER),
            size: 0,
            max_bytes,
            rotations: 0,
            pending: Some(temp),
        })
    }

    /// Put the written temp file in place of the target.
    fn place(&mut self, temp: &Path) -> io::Result<()> {
        if let Some(f) = self.file.as_mut() {
            f.sync_all()?;
        }
        // The stale part is moved aside, not deleted, until the new file is in
        // place: a failure (or a kill) before that never loses it.
        let stale = previous_part(&self.path);
        let aside = match std::fs::symlink_metadata(&stale) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
            Ok(m) if m.is_dir() => {
                return Err(io::Error::other(format!("{} is a folder", stale.display())));
            }
            Ok(_) => {
                let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let aside = stale.with_file_name(format!(".{name}.1.{}.old", paths::hex32()));
                std::fs::rename(&stale, &aside)?;
                Some(aside)
            }
        };
        // Close first: an open file cannot be renamed on Windows.
        self.file = None;
        if let Err(e) = std::fs::rename(temp, &self.path) {
            if let Some(aside) = &aside {
                let _ = std::fs::rename(aside, &stale);
            }
            self.file = paths::open_private_append(temp).ok();
            return Err(e);
        }
        if let Some(aside) = aside {
            let _ = std::fs::remove_file(aside);
        }
        self.pending = None;
        self.current = self.path.clone();
        self.file = Some(paths::open_private_append(&self.path)?);
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rotations(&self) -> u64 {
        self.rotations
    }

    #[cfg(test)]
    pub fn max_bytes_for_test(&self) -> u64 {
        self.max_bytes
    }

    /// Add one line (newline added), rotating first when it would not fit.
    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let n = line.len() as u64 + 1;
        if self.size > 0 && self.size + n > self.max_bytes {
            self.rotate()?;
        }
        self.append(line)
    }

    /// The last line: no size check, flushed at once.
    pub fn write_end(&mut self, line: &str) -> io::Result<()> {
        self.append(line)?;
        self.flush()
    }

    fn append(&mut self, line: &str) -> io::Result<()> {
        if !self.buf.is_empty() && self.buf.len() + line.len() + 1 > BUFFER {
            self.flush()?;
        }
        self.buf.extend_from_slice(line.as_bytes());
        self.buf.push(b'\n');
        self.size += line.len() as u64 + 1;
        if self.buf.len() >= BUFFER {
            self.flush()?;
        }
        Ok(())
    }

    /// Write out the buffered lines.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let Some(f) = self.file.as_mut() else {
            self.buf.clear();
            return Err(io::Error::other("the file is not open"));
        };
        let r = f.write_all(&self.buf);
        // Never retry a half-written buffer: that would duplicate a line part.
        self.buf.clear();
        r?;
        match self.pending.clone() {
            Some(temp) => self.place(&temp),
            None => Ok(()),
        }
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.flush()?;
        self.file = None;
        let r = self.swap_parts();
        if r.is_err() && self.file.is_none() {
            // Keep the end line after the last entry.
            self.file = paths::open_private_append(&self.current).ok();
        }
        r
    }

    fn swap_parts(&mut self) -> io::Result<()> {
        let old = previous_part(&self.path);
        remove_if_there(&old)?;
        std::fs::rename(&self.path, &old)?;
        self.current = old;
        let f = open_new(&self.path)?;
        self.file = Some(f);
        self.current = self.path.clone();
        self.size = 0;
        self.rotations += 1;
        Ok(())
    }
}

impl Drop for JsonlFile {
    /// A start that failed before its file was placed leaves no temp file.
    fn drop(&mut self) {
        if let Some(temp) = self.pending.take() {
            self.file = None;
            let _ = std::fs::remove_file(temp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(p: &Path) -> Vec<String> {
        std::fs::read_to_string(p).unwrap().lines().map(str::to_string).collect()
    }

    /// What `start` does with the file: create it, write the start line, flush.
    fn start(p: &Path) -> io::Result<JsonlFile> {
        JsonlFile::create(p, 1 << 20).and_then(|mut f| {
            f.write_line("{\"event\":\"start\"}")?;
            f.flush()?;
            Ok(f)
        })
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn a_failed_start_leaves_the_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("capture.jsonl");
        std::fs::write(&p, "earlier capture\n").unwrap();
        // A directory where the stale part would be: it cannot be removed.
        std::fs::create_dir(previous_part(&p)).unwrap();
        assert!(start(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "earlier capture\n");
        assert_eq!(names(dir.path()), ["capture.jsonl", "capture.jsonl.1"]);
    }

    #[test]
    fn a_start_that_cannot_replace_the_target_keeps_the_old_part() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("capture.jsonl");
        std::fs::write(previous_part(&p), "older part\n").unwrap();
        // A non-empty folder at the target: the new file cannot go there.
        std::fs::create_dir(&p).unwrap();
        std::fs::write(p.join("keep"), "x").unwrap();
        assert!(start(&p).is_err());
        assert_eq!(std::fs::read_to_string(previous_part(&p)).unwrap(), "older part\n");
        assert_eq!(names(dir.path()), ["capture.jsonl", "capture.jsonl.1"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_start_that_cannot_write_keeps_both_old_parts() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("capture.jsonl");
        std::fs::write(&p, "newer part\n").unwrap();
        std::fs::write(previous_part(&p), "older part\n").unwrap();
        paths::set_mode(&p, 0o400).unwrap();
        // Nothing new can be created here.
        paths::set_mode(dir.path(), 0o500).unwrap();
        let r = start(&p);
        paths::set_mode(dir.path(), 0o700).unwrap();
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "newer part\n");
        assert_eq!(std::fs::read_to_string(previous_part(&p)).unwrap(), "older part\n");
        assert_eq!(names(dir.path()), ["capture.jsonl", "capture.jsonl.1"]);
    }

    #[test]
    fn a_start_replaces_a_read_only_target_and_drops_the_stale_part() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("capture.jsonl");
        std::fs::write(&p, "old\n").unwrap();
        std::fs::write(previous_part(&p), "stale\n").unwrap();
        paths::set_mode(&p, 0o400).unwrap();
        let f = start(&p).unwrap();
        drop(f);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"event\":\"start\"}\n");
        assert_eq!(names(dir.path()), ["capture.jsonl"]);
        crate::paths::assert_private(&p);
    }

    #[test]
    fn syslog_t22_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cap.jsonl");
        std::fs::write(previous_part(&p), "stale\n").unwrap();
        std::fs::write(&p, "old content\n").unwrap();
        paths::set_mode(&p, 0o644).unwrap();
        let line = |i: usize| format!("{{\"n\":{i:04}}}");
        let per = line(0).len() as u64 + 1;
        let mut f = JsonlFile::create(&p, 10 * per).unwrap();
        // The first line flushed puts the new file in place.
        f.write_line(&line(0)).unwrap();
        f.flush().unwrap();
        assert!(!previous_part(&p).exists());
        crate::paths::assert_private(&p);
        for i in 1..25 {
            f.write_line(&line(i)).unwrap();
        }
        f.flush().unwrap();
        assert_eq!(f.rotations(), 2);
        let old = lines(&previous_part(&p));
        let cur = lines(&p);
        assert_eq!(old, (10..20).map(line).collect::<Vec<_>>());
        assert_eq!(cur, (20..25).map(line).collect::<Vec<_>>());
        for part in [p.clone(), previous_part(&p)] {
            assert!(std::fs::metadata(&part).unwrap().len() <= 10 * per);
            assert!(std::fs::read_to_string(&part).unwrap().ends_with('\n'));
            crate::paths::assert_private(&part);
        }
    }

    #[test]
    fn syslog_t23_rotation_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cap.jsonl");
        let mut f = JsonlFile::create(&p, 12).unwrap();
        f.write_line("first-entry").unwrap();
        f.flush().unwrap();
        std::fs::create_dir(previous_part(&p)).unwrap();
        std::fs::write(previous_part(&p).join("keep"), "x").unwrap();
        assert!(f.write_line("second-entry").is_err());
        f.write_end("end-line").unwrap();
        assert_eq!(lines(&p), ["first-entry", "end-line"]);
    }

    #[test]
    fn syslog_t24_rotation_flushes_first() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cap.jsonl");
        let mut f = JsonlFile::create(&p, 6).unwrap();
        f.write_line("one").unwrap();
        // Still buffered: nothing is at the target yet.
        assert!(!p.exists());
        f.write_line("two").unwrap();
        f.flush().unwrap();
        assert_eq!(lines(&previous_part(&p)), ["one"]);
        assert_eq!(lines(&p), ["two"]);
    }

    #[test]
    fn buffer_holds_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cap.jsonl");
        let mut f = JsonlFile::create(&p, u64::MAX).unwrap();
        let line = "z".repeat(1000);
        for _ in 0..40 {
            f.write_line(&line).unwrap();
        }
        let on_disk = std::fs::read_to_string(&p).unwrap();
        assert!(!on_disk.is_empty() && on_disk.ends_with('\n'));
        assert_eq!(on_disk.len() % 1001, 0);
    }
}
