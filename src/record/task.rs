//! The running recording: a task that drains the video feed into the file
//! while commands run, until it is told to finish or ends on its own.

use std::io;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::video::mp4::Finished;
use crate::video::recorder::{End, Recorder, Stats};
use crate::video::rtp::Assembler;

/// Finish the file at `at` (later datagrams are not written).
pub struct Finish {
    pub at: Instant,
    /// Set when it ends for a reason other than `stop`.
    pub reason: Option<String>,
}

/// How the task ended.
pub struct TaskEnd {
    pub reason: Option<String>,
    pub result: io::Result<Finished>,
    pub stats: Stats,
}

/// `the recording reached its longest length, <N> s (record_max_secs)`; a 0 is raised to 1.
pub fn max_reason(max_secs: u64) -> String {
    format!("the recording reached its longest length, {} s (record_max_secs)", max_secs.max(1))
}

pub fn max_duration(max_secs: u64) -> Duration {
    Duration::from_secs(max_secs.max(1))
}

/// Run until finished. `deadline` is when `record_max_secs` is reached.
pub async fn run(
    mut rec: Recorder,
    mut asm: Assembler,
    mut rx: mpsc::Receiver<(Instant, Vec<u8>)>,
    mut cmds: mpsc::Receiver<Finish>,
    deadline: Instant,
    max_secs: u64,
    early_end: Option<End>,
) -> TaskEnd {
    if let Some(end) = early_end {
        return done(rec, Some(end.reason), end.at);
    }
    let mut feed_open = true;
    let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            biased;
            cmd = cmds.recv() => {
                let (at, reason) = match cmd {
                    Some(f) => (f.at, f.reason),
                    None => (Instant::now(), None),
                };
                // What already arrived before the finish moment still goes in.
                while let Ok((t, dg)) = rx.try_recv() {
                    if t > at {
                        break;
                    }
                    if let Some(end) = take(&mut rec, &mut asm, t, &dg) {
                        return done(rec, Some(end.reason), end.at);
                    }
                }
                return done(rec, reason, at);
            }
            _ = &mut sleep => {
                return done(rec, Some(max_reason(max_secs)), deadline);
            }
            dg = rx.recv(), if feed_open => match dg {
                Some((t, dg)) => {
                    if t >= deadline {
                        return done(rec, Some(max_reason(max_secs)), deadline);
                    }
                    if let Some(end) = take(&mut rec, &mut asm, t, &dg) {
                        return done(rec, Some(end.reason), end.at);
                    }
                }
                // The feed ended (the stream's socket closed): the silence
                // checks decide what that means.
                None => feed_open = false,
            },
        }
    }
}

fn take(rec: &mut Recorder, asm: &mut Assembler, at: Instant, dg: &[u8]) -> Option<End> {
    rec.saw_datagram(at);
    asm.push(at, dg).iter().find_map(|f| rec.frame(f))
}

fn done(mut rec: Recorder, reason: Option<String>, at: Instant) -> TaskEnd {
    let result = rec.finish(at);
    TaskEnd { reason, result, stats: rec.snapshot() }
}
