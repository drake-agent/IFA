//! The watchdog: ends the daemon when whatever holds the session passes that
//! hold's budget plus the extra time.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::hold::Running;
use super::{Daemon, LOG_WAIT, ms, unknown_hold_path};
use crate::log;
use crate::reply::Fail;

/// Extra time beyond a hold's budget before the watchdog ends the daemon (it
/// covers the reset, cleanup and reply write after the budget).
pub(super) const EXTRA: Duration = Duration::from_secs(100);
/// How often the watchdog looks at the hold.
const WATCH_EVERY: Duration = Duration::from_millis(200);

impl Daemon {
    /// The hold that has passed its budget plus the extra time, if any.
    fn overdue(&self) -> Option<Running> {
        let r = self.session.running().borrow().clone()?;
        (r.started.elapsed() >= r.budget + self.extra).then_some(r)
    }

    /// Log a line from a thread of its own, waiting for it at most
    /// [`LOG_WAIT`]: a log sink that blocks never holds the caller up.
    fn log_unwaited(&self, text: String) {
        let sink = self.log_sink;
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            sink(&text);
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(LOG_WAIT);
        log::settle(LOG_WAIT);
    }

    /// End the process now, from the watchdog, with no exit-time flushing
    /// that could wait on a full pipe.
    fn end_process(&self, secs: u64) {
        #[cfg(test)]
        self.stops.lock().unwrap_or_else(|e| e.into_inner()).push(secs);
        #[cfg(not(test))]
        {
            let _ = secs;
            #[cfg(unix)]
            // SAFETY: `_exit` ends the process at once and touches no memory of ours.
            unsafe {
                libc::_exit(1)
            };
            #[cfg(windows)]
            std::process::exit(1);
        }
    }
}

/// The watchdog, on its own thread so a stuck runtime cannot stop it: when
/// the hold passes its budget plus the extra time, remove this daemon's
/// files, tell the holding request's client (`daemon_timeout`) in one write
/// that never waits, and end the process. Nothing on this path blocks.
fn watchdog(daemon: std::sync::Weak<Daemon>) {
    loop {
        std::thread::sleep(WATCH_EVERY);
        let Some(d) = daemon.upgrade() else { return };
        let Some(r) = d.overdue() else { continue };
        let secs = (r.budget + d.extra).as_secs();
        let mut daemon_paused = false;
        if r.may_send_input && !r.pause_files.is_empty() {
            let reason = format!("daemon_timeout after {secs} s: inspect the screen before resuming");
            let _ = crate::device::pause::UnknownHold::snapshot(&d.udid, &r.pause_files, reason, r.default_scope)
                .save(&unknown_hold_path(&d.ep));
            daemon_paused = true;
        }
        d.cleanup_files();
        if let Some(back) = r.back.as_ref().filter(|b| b.claim()) {
            let mut f = Fail::unknown(
                crate::codes::DAEMON_TIMEOUT,
                format!("the daemon did not answer within {secs} s and was stopped"),
            )
            .hint(d.timeout_hint.clone());
            if daemon_paused {
                f = f.with("daemon_paused", json!(true));
            }
            back.say(&f.to_json(ms(r.started)));
        }
        d.log_unwaited(format!("hung for {secs} s, stopping"));
        d.end_process(secs);
        return;
    }
}

pub(super) fn start_watchdog(daemon: &Arc<Daemon>) {
    let weak = Arc::downgrade(daemon);
    std::thread::spawn(move || watchdog(weak));
}
