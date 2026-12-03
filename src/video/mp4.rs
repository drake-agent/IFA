//! The MP4 file of a recording (media.md §2.6, §2.7; guard.md §3.1).
//!
//! Samples go straight into a private working file next to the target,
//! `.<name>.<32 hex>.ifa-part`, after the initial boxes; only the sample
//! table stays in memory. Finishing writes `moov` at the end, cuts the file
//! there, syncs it and publishes it without ever replacing a file: a hard
//! link to the target (then the working file is removed), or an atomic rename
//! that refuses an existing target where links are not available.

use std::fs::File;
use std::io::{self, ErrorKind, Seek, SeekFrom, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Instant;

use shiguredo_mp4::boxes::{SampleEntry, TkhdBox};
use shiguredo_mp4::mux::{Mp4FileMuxer, Mp4FileMuxerOptions, Sample};
use shiguredo_mp4::{Encode, TrackKind};

use super::{CLOCK, rtp_ticks, wall_ticks};
use crate::model::display::Rotation;

const ONE: i32 = 0x0001_0000;
const W_ONE: i32 = 0x4000_0000;

/// The `tkhd` matrix `[a, b, u, c, d, v, tx, ty, w]` that plays a `w x h`
/// frame turned by `rotation` (media.md §2.6).
pub fn matrix(rotation: Rotation, w: u32, h: u32) -> [i32; 9] {
    let (wf, hf) = ((w as i32).saturating_mul(ONE), (h as i32).saturating_mul(ONE));
    let (a, b, c, d, tx, ty) = match rotation {
        Rotation::R0 => (ONE, 0, 0, ONE, 0, 0),
        Rotation::R90 => (0, ONE, -ONE, 0, hf, 0),
        Rotation::R180 => (-ONE, 0, 0, -ONE, wf, hf),
        Rotation::R270 => (0, -ONE, ONE, 0, 0, wf),
    };
    [a, b, 0, c, d, 0, tx, ty, W_ONE]
}

/// The never-replace message of a target that exists (without the leading `<path>: `).
pub fn exists_message(target: &Path) -> String {
    format!("{} already exists: a recording never replaces a file; choose another path", target.display())
}

/// Why a frame could not go into the file.
#[derive(Debug)]
pub enum PushError {
    /// It would make the file longer than u32 ticks.
    TooLong,
    Io(io::Error),
}

/// A finished, published file.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub bytes: u64,
    pub ticks: u64,
    pub samples: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Open,
    /// Finishing failed after frames were written: the working file stays.
    Kept,
    Published,
    Discarded,
}

struct Pending {
    ts: u32,
    offset: u64,
    size: usize,
    keyframe: bool,
    arrival: Instant,
}

pub struct Writer {
    target: PathBuf,
    work: PathBuf,
    file: File,
    muxer: Mp4FileMuxer,
    /// End of the sample data written so far.
    pos: u64,
    entry: Option<SampleEntry>,
    matrix: [i32; 9],
    pending: Option<Pending>,
    /// Ticks of the samples handed to the muxer.
    committed: u64,
    samples: u64,
    state: State,
}

fn timescale() -> NonZeroU32 {
    NonZeroU32::new(CLOCK).expect("clock")
}

impl Writer {
    /// Open a working file for `target`. Fails `AlreadyExists` when anything
    /// is at the target. Missing parent folders are created.
    pub fn create(target: &Path) -> io::Result<Writer> {
        if std::fs::symlink_metadata(target).is_ok() {
            return Err(io::Error::new(ErrorKind::AlreadyExists, exists_message(target)));
        }
        let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let name = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let work = parent.join(format!(".{name}.{}.ifa-part", crate::paths::hex32()));
        let options = Mp4FileMuxerOptions { creation_timestamp: crate::clock::unix_now(), ..Default::default() };
        let muxer = Mp4FileMuxer::with_options(options).map_err(|e| io::Error::other(format!("{e}")))?;
        let mut file = crate::paths::create_private_new(&work)?;
        let head = muxer.initial_boxes_bytes().to_vec();
        if let Err(e) = file.write_all(&head) {
            let _ = std::fs::remove_file(&work);
            return Err(e);
        }
        Ok(Writer {
            target: target.to_path_buf(),
            work,
            file,
            muxer,
            pos: head.len() as u64,
            entry: None,
            matrix: TkhdBox::DEFAULT_MATRIX,
            pending: None,
            committed: 0,
            samples: 0,
            state: State::Open,
        })
    }

    pub fn target(&self) -> &Path {
        &self.target
    }

    pub fn work_path(&self) -> &Path {
        &self.work
    }

    /// The sample entry the first sample carries.
    pub fn set_entry(&mut self, entry: SampleEntry) {
        self.entry = Some(entry);
    }

    pub fn set_matrix(&mut self, m: [i32; 9]) {
        self.matrix = m;
    }

    /// Where a frame with RTP time `ts` sits in the file, in ticks.
    pub fn position_ticks(&self, ts: u32) -> u64 {
        match &self.pending {
            Some(p) => self.committed + u64::from(rtp_ticks(p.ts, ts)),
            None => self.committed,
        }
    }

    /// Ticks of the samples whose length is known.
    pub fn committed_ticks(&self) -> u64 {
        self.committed
    }

    pub fn samples(&self) -> u64 {
        self.samples + u64::from(self.pending.is_some())
    }

    fn commit(&mut self, duration: u32) -> io::Result<()> {
        let Some(p) = self.pending.take() else { return Ok(()) };
        let sample = Sample {
            track_kind: TrackKind::Video,
            sample_entry: if self.samples == 0 { self.entry.clone() } else { None },
            keyframe: p.keyframe,
            timescale: timescale(),
            duration,
            composition_time_offset: None,
            data_offset: p.offset,
            data_size: p.size,
        };
        self.muxer.append_sample(&sample).map_err(|e| io::Error::other(format!("{e}")))?;
        self.committed += u64::from(duration);
        self.samples += 1;
        Ok(())
    }

    /// Append one sample. The one before it gets its length now.
    pub fn push(&mut self, ts: u32, keyframe: bool, data: &[u8], arrival: Instant) -> Result<(), PushError> {
        if self.state != State::Open {
            return Err(PushError::Io(io::Error::other("the file is finished")));
        }
        let duration = self.pending.as_ref().map(|p| rtp_ticks(p.ts, ts));
        if let Some(d) = duration
            && self.committed + u64::from(d) >= u64::from(u32::MAX)
        {
            return Err(PushError::TooLong);
        }
        self.file.seek(SeekFrom::Start(self.pos)).map_err(PushError::Io)?;
        self.file.write_all(data).map_err(PushError::Io)?;
        if let Some(d) = duration {
            self.commit(d).map_err(PushError::Io)?;
        }
        self.pending = Some(Pending { ts, offset: self.pos, size: data.len(), keyframe, arrival });
        self.pos += data.len() as u64;
        Ok(())
    }

    /// Complete the file with the last sample lasting until `end`, then
    /// publish it. A second call fails.
    pub fn finish(&mut self, end: Instant) -> io::Result<Finished> {
        if self.state != State::Open {
            return Err(io::Error::other("the recording was already finished"));
        }
        let Some(last) = self.pending.as_ref() else {
            self.remove_work();
            return Err(io::Error::new(ErrorKind::NotFound, "the phone sent no video"));
        };
        let room = u64::from(u32::MAX) - 1 - self.committed;
        let d = wall_ticks(end.saturating_duration_since(last.arrival)).min(room).max(1) as u32;
        self.state = State::Kept;
        let kept = |e: &dyn std::fmt::Display, w: &Path, t: &Path| {
            io::Error::other(format!("writing {}: {e}; the frames are kept in {}", t.display(), w.display()))
        };
        if let Err(e) = self.commit(d).and_then(|_| self.write_index()) {
            return Err(kept(&e, &self.work, &self.target));
        }
        let bytes = self.file.metadata().map(|m| m.len()).unwrap_or(0);
        match publish(&self.work, &self.target) {
            Ok(()) => {
                self.state = State::Published;
                Ok(Finished { bytes, ticks: self.committed, samples: self.samples })
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!(
                    "writing {}: {} already exists; the recording is kept as {}",
                    self.target.display(),
                    self.target.display(),
                    self.work.display()
                ),
            )),
            Err(e) => Err(kept(&e, &self.work, &self.target)),
        }
    }

    fn write_index(&mut self) -> io::Result<()> {
        let fin = self.muxer.finalize().map_err(|e| io::Error::other(format!("{e}")))?;
        let moov_size = fin.moov_box_size() as u64;
        let mut moov = fin.moov_box().clone();
        let turned = self.matrix != TkhdBox::DEFAULT_MATRIX;
        if turned {
            for trak in &mut moov.trak_boxes {
                trak.tkhd_box.matrix = self.matrix;
            }
        }
        let moov_bytes = moov.encode_to_vec().map_err(|e| io::Error::other(format!("{e}")))?;
        let pairs: Vec<(u64, Vec<u8>)> = fin.offset_and_bytes_pairs().map(|(o, b)| (o, b.to_vec())).collect();
        let end = self.pos + moov_size;
        for (offset, bytes) in pairs {
            let bytes = if offset == self.pos && turned { moov_bytes.clone() } else { bytes };
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.write_all(&bytes)?;
        }
        self.file.set_len(end)?;
        self.file.sync_all()
    }

    fn remove_work(&mut self) {
        let _ = std::fs::remove_file(&self.work);
        self.state = State::Discarded;
    }

    /// Drop it all: no target, no working file.
    pub fn discard(mut self) {
        self.remove_work();
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if self.state == State::Open {
            self.remove_work();
        }
    }
}

/// Put `work` at `target` without ever replacing what is there.
pub fn publish(work: &Path, target: &Path) -> io::Result<()> {
    match std::fs::hard_link(work, target) {
        Ok(()) => {
            let _ = std::fs::remove_file(work);
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(e),
        Err(_) => rename_no_replace(work, target),
    }
}

#[cfg(target_os = "macos")]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let a = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both are valid NUL-terminated paths for the duration of the call.
    let rc = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(target_os = "linux")]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let a = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    const RENAME_NOREPLACE: libc::c_uint = 1;
    // SAFETY: both are valid NUL-terminated paths for the duration of the call.
    let rc = unsafe {
        libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), RENAME_NOREPLACE)
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn rename_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(ErrorKind::Unsupported, "this system can neither link nor rename without replacing"))
}
