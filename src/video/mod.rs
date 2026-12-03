//! The phone's screen video: RTP/HEVC assembly into frames, the MP4 writer
//! with its never-overwrite publish, the media marker file and stopping one
//! client session's streams (media.md §2.4–§2.7, guard.md §3.1).

pub mod marker;
pub mod mp4;
pub mod recorder;
pub mod rtp;
pub mod stop;

/// The RTP clock of the phone's video: ticks per second (also the MP4 timescale).
pub const CLOCK: u32 = 24_000;

/// Ticks from one RTP timestamp to the next, across the 32-bit wrap; a zero or
/// backwards step counts as 1.
pub fn rtp_ticks(from: u32, to: u32) -> u32 {
    let d = to.wrapping_sub(from);
    if d == 0 || d > 1 << 31 { 1 } else { d }
}

/// A wall-clock span in ticks, at least 1.
pub fn wall_ticks(d: std::time::Duration) -> u64 {
    ((d.as_micros() * CLOCK as u128 / 1_000_000) as u64).max(1)
}

/// Ticks as seconds.
pub fn ticks_secs(ticks: u64) -> f64 {
    ticks as f64 / CLOCK as f64
}

#[cfg(test)]
mod tests;
