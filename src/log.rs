//! The two kinds of line ifa writes to stderr (the daemon's log): a
//! timestamped line, and a timing line when `IFA_TRACE=1`.

use std::sync::OnceLock;
use std::time::Instant;

/// `[<UTC time>] <text>`.
pub fn line(text: &str) {
    eprintln!("[{}] {text}", crate::clock::now_iso());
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
    eprintln!("[trace {:>8}] {text}", first.elapsed().as_millis());
}
