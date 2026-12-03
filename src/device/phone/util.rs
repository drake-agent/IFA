//! Small helpers the phone's parts share: time limits and transport-error
//! words. Tuning knobs are in `crate::env`, log lines in `crate::log`.

use std::future::Future;
use std::time::Duration;

/// Words that mark an error as the connection's fault (device-protocol.md §15.2).
const TRANSPORT_WORDS: &[&str] = &[
    "adapter closed",
    "broken pipe",
    "channel recv timeout",
    "connection reset",
    "not connected",
    "timed out",
    "closed",
    "unreachable",
    "eof",
];

/// Whether an error is worth a reset and one more try.
pub fn is_transport_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    TRANSPORT_WORDS.iter().any(|w| lower.contains(w))
}

/// Run `fut` under a time limit; the error is its text, or
/// `timed out after <ms> ms`.
pub async fn within<T, E: std::fmt::Display>(
    limit: Duration,
    fut: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    match tokio::time::timeout(limit, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("timed out after {} ms", limit.as_millis())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_words() {
        assert!(is_transport_error("Broken pipe"));
        assert!(is_transport_error("adapter closed"));
        assert!(is_transport_error("unexpected EOF"));
        assert!(!is_transport_error("permission denied"));
    }
}
