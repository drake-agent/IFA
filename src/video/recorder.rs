//! From frames to the file: the one-keyframe rules, parameter-set changes,
//! loss accounting and the frame-caused ends (media.md §2.5, §2.6, §2.8).

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use shiguredo_mp4::bitstream::h265::{H265ConstantFrameRate, H265SampleEntryConfig, LengthSize, build_hvc1_box};
use shiguredo_mp4::boxes::SampleEntry;

use super::mp4::{Finished, PushError, Writer};
use super::rtp::{Frame, PPS, SPS, VPS};

pub const PARAMS_CHANGED: &str = "the phone changed the video's parameter sets";
pub const TOO_LONG: &str = "the file reached the longest length it can hold";

/// What a recording has done so far.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub frames: u64,
    pub keyframes: u64,
    pub lost: u64,
    /// Ticks into the file of the first damaged frame.
    pub first_loss_ticks: Option<u64>,
    /// When the latest datagram arrived (frame or not).
    pub last_datagram: Instant,
}

/// The first usable keyframe's parameter sets, sample entry and picture size.
#[derive(Debug, Clone)]
pub struct Params {
    pub sets: [Vec<u8>; 3],
    pub entry: SampleEntry,
    pub width: u32,
    pub height: u32,
}

/// Parameter sets and picture size from a frame: `None` when one of the three
/// sets is missing or the SPS does not parse.
pub fn params(frame: &Frame) -> Option<Params> {
    let vps = frame.first_of(VPS)?.to_vec();
    let sps = frame.first_of(SPS)?.to_vec();
    let pps = frame.first_of(PPS)?.to_vec();
    let config = H265SampleEntryConfig {
        length_size: LengthSize::FourBytes,
        avg_frame_rate: H265SampleEntryConfig::AVG_FRAME_RATE_UNSPECIFIED,
        constant_frame_rate: H265ConstantFrameRate::Unknown,
    };
    let hvc1 =
        build_hvc1_box(std::slice::from_ref(&vps), std::slice::from_ref(&sps), std::slice::from_ref(&pps), &config)
            .ok()?;
    let (width, height) = (u32::from(hvc1.visual.width), u32::from(hvc1.visual.height));
    Some(Params { sets: [vps, sps, pps], entry: SampleEntry::Hvc1(hvc1), width, height })
}

/// A frame-caused end: the reason and the moment the file ends.
#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub reason: String,
    pub at: Instant,
}

pub struct Recorder {
    writer: Writer,
    sets: [Vec<u8>; 3],
    stats: Arc<Mutex<Stats>>,
}

impl Recorder {
    /// Start the file with its first keyframe. Losses before that keyframe's
    /// first packet are forgiven; a loss inside it counts at 0 s.
    pub fn start(
        mut writer: Writer,
        key: &Frame,
        params: Params,
        matrix: [i32; 9],
        last_datagram: Instant,
    ) -> io::Result<Recorder> {
        writer.set_entry(params.entry);
        writer.set_matrix(matrix);
        writer.push(key.ts, true, &key.sample(), key.arrival).map_err(|e| match e {
            PushError::Io(e) => e,
            PushError::TooLong => io::Error::other(TOO_LONG),
        })?;
        let stats = Stats {
            frames: 1,
            keyframes: 1,
            lost: u64::from(key.lost_inside),
            first_loss_ticks: (key.lost_inside > 0).then_some(0),
            last_datagram,
        };
        Ok(Recorder { writer, sets: params.sets, stats: Arc::new(Mutex::new(stats)) })
    }

    /// The stats, shared with whoever reports on the recording.
    pub fn stats(&self) -> Arc<Mutex<Stats>> {
        self.stats.clone()
    }

    pub fn snapshot(&self) -> Stats {
        self.stats.lock().expect("stats").clone()
    }

    pub fn saw_datagram(&self, at: Instant) {
        self.stats.lock().expect("stats").last_datagram = at;
    }

    pub fn work_path(&self) -> &std::path::Path {
        self.writer.work_path()
    }

    /// Take one completed frame; `Some` when it ended the recording (the frame
    /// is then not written).
    pub fn frame(&mut self, f: &Frame) -> Option<End> {
        if f.lost() > 0 {
            let at = self.writer.position_ticks(f.ts);
            let mut s = self.stats.lock().expect("stats");
            s.lost += u64::from(f.lost());
            s.first_loss_ticks.get_or_insert(at);
        }
        let changed = [VPS, SPS, PPS]
            .iter()
            .zip(&self.sets)
            .any(|(kind, first)| f.nals.iter().any(|n| super::rtp::nal_type(n) == *kind && n != first));
        if changed {
            return Some(End { reason: PARAMS_CHANGED.into(), at: f.arrival });
        }
        if !f.has_picture() {
            return None;
        }
        let keyframe = f.is_keyframe();
        match self.writer.push(f.ts, keyframe, &f.sample(), f.arrival) {
            Ok(()) => {
                let mut s = self.stats.lock().expect("stats");
                s.frames += 1;
                s.keyframes += u64::from(keyframe);
                None
            }
            Err(PushError::TooLong) => Some(End { reason: TOO_LONG.into(), at: f.arrival }),
            Err(PushError::Io(e)) => Some(End { reason: format!("writing the file failed: {e}"), at: f.arrival }),
        }
    }

    /// Complete and publish the file; the last frame lasts until `at`.
    pub fn finish(&mut self, at: Instant) -> io::Result<Finished> {
        self.writer.finish(at)
    }
}
