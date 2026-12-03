//! What the daemon holds for its phone between commands: the session, the
//! log capture and the recording. Every phone command runs on it; which
//! code runs a command is in the registry, above.

use std::sync::Arc;

use serde_json::Value;

use crate::config::Config;
use crate::device::session::Session;
use crate::i18n::t;
use crate::reply::{Fail, Fields, Res};

#[cfg(test)]
mod tests;

/// Everything one daemon holds for its phone between commands.
pub struct Ctx {
    pub udid: String,
    pub config: Arc<Config>,
    pub session: Session,
    pub capture: crate::syslog::Capture,
    pub recorder: crate::record::Slot,
    /// The script recording (`record_script`).
    pub script_recorder: crate::record::script::Slot,
}

impl Ctx {
    pub fn new(udid: String, config: Arc<Config>, session: Session) -> Ctx {
        Ctx {
            udid,
            config,
            session,
            capture: crate::syslog::Capture::default(),
            recorder: crate::record::Slot::default(),
            script_recorder: crate::record::script::Slot::default(),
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
        }
    }

    /// Housekeeping every 5 s while no command runs.
    pub async fn tick(&mut self) {
        self.after_reset().await;
        self.recorder.tick(&mut self.session, &self.config).await;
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

    /// Save a running script recording before an exit; whether none is
    /// left (when saving fails the daemon stays, so `stop` can save it).
    pub async fn save_script_recording(&mut self) -> bool {
        self.save_script_recording_in(&crate::paths::scripts_dir()).await
    }

    async fn save_script_recording_in(&mut self, dir: &std::path::Path) -> bool {
        self.script_recorder.save_on_exit(&mut self.session, dir).await;
        !self.script_recorder.live()
    }

    /// Get ready to exit when asked to (`ifa stop`, a newer build, a
    /// signal): save a running script recording, then end everything. When
    /// the save fails nothing ends and the refusal says why; the recording
    /// stays for `ifa record-script stop`.
    pub async fn stop(&mut self, reason: &str) -> Res<()> {
        self.stop_in(reason, &crate::paths::scripts_dir()).await
    }

    pub(crate) async fn stop_in(&mut self, reason: &str, dir: &std::path::Path) -> Res<()> {
        if !self.save_script_recording_in(dir).await {
            return Err(Fail::not_sent(
                crate::codes::RECORDING_RUNNING,
                "a script recording could not be saved, so the daemon keeps running",
            )
            .hint(t(
                "기록은 그대로 있습니다. 저장 폴더를 고친 뒤 `ifa record-script stop`으로 저장하세요.",
                "The recording is kept. Fix the scripts folder, then save it with `ifa record-script stop`.",
            )));
        }
        self.shutdown(reason).await;
        Ok(())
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
        self.recorder.holds_daemon() || self.script_recording()
    }

    /// End capture and recordings before the daemon exits (a script
    /// recording is saved when it can be; callers save it first).
    pub async fn shutdown(&mut self, reason: &str) {
        self.capture.end(reason).await;
        self.capture.wait_reset().await;
        self.recorder.end(&mut self.session, reason).await;
        self.script_recorder.save_on_exit(&mut self.session, &crate::paths::scripts_dir()).await;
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
