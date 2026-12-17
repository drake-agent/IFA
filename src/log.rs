//! The two kinds of line ifa writes to stderr (the daemon's log): a
//! timestamped line, and a timing line when `IFA_TRACE=1`. The daemon makes
//! them never wait ([`never_wait`]): a full stderr pipe must not hold it up.

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// How many lines may wait for a stuck stderr before new ones are dropped.
const QUEUE_LINES: usize = 1024;

/// Lines handed to a writer thread of their own, so handing one over never
/// waits: when the queue is full, the line is dropped.
struct Queue {
    tx: SyncSender<String>,
    /// Lines handed over and not yet written.
    pending: Arc<AtomicUsize>,
}

impl Queue {
    fn start(sink: fn(&str), capacity: usize) -> Queue {
        let (tx, rx) = sync_channel::<String>(capacity);
        let pending = Arc::new(AtomicUsize::new(0));
        let left = pending.clone();
        std::thread::spawn(move || {
            for l in rx {
                sink(&l);
                left.fetch_sub(1, Ordering::SeqCst);
            }
        });
        Queue { tx, pending }
    }

    fn put(&self, line: String) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.try_send(line).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn settle(&self, limit: Duration) {
        let until = Instant::now() + limit;
        while self.pending.load(Ordering::SeqCst) > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

static QUEUE: OnceLock<Queue> = OnceLock::new();

/// From now on this process's log lines never wait on stderr; a line that
/// does not fit the queue is dropped.
pub fn never_wait() {
    QUEUE.get_or_init(|| Queue::start(stderr_line, QUEUE_LINES));
}

/// Wait at most `limit` for the lines handed over so far to be written (before
/// the process ends).
pub fn settle(limit: Duration) {
    if let Some(q) = QUEUE.get() {
        q.settle(limit);
    }
}

/// A line as it is, e.g. the daemon's last words before it exits.
pub fn plain(text: &str) {
    emit(text.to_string());
}

fn stderr_line(l: &str) {
    let _ = writeln!(std::io::stderr(), "{l}");
}

fn emit(l: String) {
    match QUEUE.get() {
        Some(q) => q.put(l),
        None => stderr_line(&l),
    }
}

/// `[<UTC time>] <text>`.
pub fn line(text: &str) {
    emit(format!("[{}] {text}", crate::clock::now_iso()));
}

/// `[trace <ms since the first trace line>] <text>` when `IFA_TRACE=1`.
pub fn trace(text: impl FnOnce() -> String) {
    if crate::env::trace() {
        trace_line(&text());
    }
}

/// The trace line itself, for a caller that decided already (`ConnTuning`).
pub fn trace_line(text: &str) {
    static FIRST: OnceLock<Instant> = OnceLock::new();
    let first = FIRST.get_or_init(Instant::now);
    emit(format!("[trace {:>8}] {text}", first.elapsed().as_millis()));
}

/// A writer for the tracing subscriber: one event's text, logged as one
/// line when the subscriber lets go of it.
pub struct Writer(Vec<u8>);

pub fn writer() -> Writer {
    Writer(Vec::new())
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.0);
        let text = text.trim_end_matches('\n');
        if !text.is_empty() {
            emit(text.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stuck(_: &str) {
        std::thread::sleep(Duration::from_secs(3600));
    }

    // Real case: the daemon's stderr is a pipe nobody reads. Handing lines
    // over never waits; once the queue is full they are dropped.
    #[test]
    fn a_stuck_stderr_never_holds_a_line_up() {
        let q = Queue::start(stuck, 4);
        let started = Instant::now();
        for i in 0..100 {
            q.put(format!("line {i}"));
        }
        q.settle(Duration::from_millis(50));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
