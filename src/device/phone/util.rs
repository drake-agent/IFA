//! Small helpers the phone's parts share: time limits and the transport-error
//! check. Tuning knobs are in `crate::env`, log lines in `crate::log`.

use std::future::Future;
use std::time::Duration;

pub use crate::route::is_transport_error;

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
