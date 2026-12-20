#[cfg(unix)]
use std::sync::Arc;

use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::client::Conn;
use crate::log;

/// A second handle on a client's connection that a plain thread can write,
/// and the one right to send that client its final reply.
pub(super) struct Back {
    #[cfg(unix)]
    pub(super) s: std::os::unix::net::UnixStream,
    answered: std::sync::atomic::AtomicBool,
}

impl Back {
    #[cfg(unix)]
    pub(super) fn of(s: &tokio::net::UnixStream) -> Option<Arc<Back>> {
        use std::os::fd::AsFd;
        let fd = s.as_fd().try_clone_to_owned().ok()?;
        let s = std::os::unix::net::UnixStream::from(fd);
        s.set_nonblocking(true).ok()?;
        Some(Arc::new(Back { s, answered: Default::default() }))
    }

    /// Take the right to send the final reply; `false` when it was taken
    /// before (by the watchdog or by the request itself).
    pub(super) fn claim(&self) -> bool {
        !self.answered.swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    /// One write that never waits (the socket is non-blocking): a full or
    /// closed socket drops the line, and the client sees the connection end.
    pub(super) fn say(&self, v: &Value) {
        #[cfg(unix)]
        {
            use std::io::Write;
            let _ = (&self.s).write(format!("{v}\n").as_bytes());
        }
        #[cfg(windows)]
        let _ = v;
    }
}

/// Write one line; `false` (logged) when the client is gone.
pub(super) async fn reply(conn: &mut Conn, v: &Value) -> bool {
    let mut line = v.to_string();
    line.push('\n');
    let r = async {
        conn.write_all(line.as_bytes()).await?;
        conn.flush().await
    }
    .await;
    if let Err(e) = &r {
        log::line(&format!("connection error: {e}"));
    }
    r.is_ok()
}

/// Write a request's final reply unless the watchdog has answered it.
pub(super) async fn final_reply(conn: &mut Conn, back: Option<&Back>, v: &Value) -> bool {
    if back.is_some_and(|b| !b.claim()) {
        return false;
    }
    reply(conn, v).await
}
