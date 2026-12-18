//! What the daemon holds for its phone between commands: the session, the
//! log capture and the recording. Every phone command runs on it; which
//! code runs a command is in the registry, above.

use std::sync::Arc;

use serde_json::Value;

use crate::config::Config;
use crate::device::session::Session;
use crate::reply::{Fields, Res};

#[cfg(test)]
mod tests;

/// Everything one daemon holds for its phone between commands.
pub struct Ctx {
    pub udid: String,
    pub config: Arc<Config>,
    pub session: Session,
    pub capture: crate::syslog::Capture,
    pub recorder: crate::record::Slot,
    pub viewers: crate::view::stream::Viewers,
    /// The script recording (`record_script`).
    pub script_recorder: crate::record::script::Slot,
    /// The folder `record_script` publishes to.
    pub scripts: std::path::PathBuf,
}

impl Ctx {
    pub fn new(udid: String, config: Arc<Config>, session: Session) -> Ctx {
        Ctx {
            script_recorder: crate::record::script::Slot::new(&udid, crate::paths::record_script_dir()),
            scripts: crate::paths::scripts_dir(),
            udid,
            config,
            session,
            capture: crate::syslog::Capture::default(),
            recorder: crate::record::Slot::default(),
            viewers: crate::view::stream::Viewers::default(),
        }
    }

    /// End what ran on the tunnels a reset dropped; what started on a newer
    /// tunnel (a reconnect inside the command) keeps going.
    pub async fn after_reset(&mut self) {
        if let Some(reset) = self.session.take_reset() {
            let why = crate::model::link::reset_reason(&reset.reason);
            let dropped = |on: Option<u64>| on.is_none_or(|t| t <= reset.tunnel);
            if dropped(self.capture.tunnel()) {
                self.capture.end(&why).await;
            }
            if dropped(self.recorder.tunnel()) {
                self.recorder.end(&mut self.session, &why).await;
            }
            self.viewers.end_dropped(reset.tunnel, &why);
        }
    }

    /// Housekeeping every 5 s while no command runs.
    pub async fn tick(&mut self) {
        self.after_reset().await;
        self.recorder.tick(&mut self.session, &self.config).await;
        self.viewers.tick(&mut self.session).await;
        self.script_recorder.tick();
        self.session.tick().await;
        self.after_reset().await;
    }

    /// The `syslog` command on this phone's capture.
    pub async fn syslog(&mut self, args: Value) -> Res<Fields> {
        crate::syslog::run(&mut self.capture, &mut self.session, &self.udid, args).await
    }

    /// The `record` command on this phone's recording slot.
    pub async fn record(&mut self, args: Value) -> Res<Fields> {
        let max = self.config.daemon.record_max_secs;
        crate::record::run(&mut self.recorder, &mut self.session, max, args).await
    }

    /// One look at the phone for a running script recording.
    pub async fn poll_script_recording(&mut self) {
        let max = std::time::Duration::from_secs(self.config.daemon.record_max_secs);
        self.script_recorder.poll(&mut self.session, max).await;
        self.after_reset().await;
    }

    /// Whether a script recording wants the phone read.
    pub fn script_recording(&self) -> bool {
        let max = std::time::Duration::from_secs(self.config.daemon.record_max_secs);
        self.script_recorder.holds_daemon(max)
    }

    /// The `screenshot` command.
    pub async fn screenshot(&mut self, args: Value) -> Res<Fields> {
        crate::record::screenshot(&mut self.session, args).await
    }

    /// Whether something keeps the daemon from exiting for idleness.
    pub fn holds_daemon(&self) -> bool {
        self.recorder.holds_daemon() || self.viewers.holds() || self.script_recording()
    }

    /// End capture and recordings before the daemon exits (a script
    /// recording's draft holds its last settled step; the next daemon of
    /// this phone publishes it).
    pub async fn shutdown(&mut self, reason: &str) {
        self.capture.end(reason).await;
        self.capture.wait_reset().await;
        self.recorder.end(&mut self.session, reason).await;
        self.viewers.end_all(reason);
        self.script_recorder.end();
        self.session.shutdown().await;
    }
}

/// The apps the latest reading lists (taking one first when there is none):
/// pids, names, and a screen summary of 6 labels. For the front-app rule of
/// scripts and batches.
pub async fn front_apps(ctx: &mut Ctx) -> Res<(Vec<i64>, Vec<String>, Value)> {
    let reading = match ctx.session.latest() {
        Some(r) => r,
        None => {
            ctx.session
                .reading(crate::model::link::Fresh::MaxAge(crate::env::reuse()), false, Default::default())
                .await?
        }
    };
    let s = &reading.screen;
    Ok((s.apps.iter().map(|a| a.pid).collect(), s.app_names(), s.summary(6)))
}
