//! The daemon's one script recording (scripting.md §1.7). `start` takes a
//! first reading; while it runs the daemon reads the phone every [`POLL`]
//! (`poll`), and each settled screen change becomes one step (`infer`).
//! `script` turns the steps into script text; saving it under a name is the
//! `record_script` command's (`crate::scripts`).

pub mod infer;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use crate::codes;
use crate::device::session::Session;
use crate::i18n::t;
use crate::model::link::{AppEntry, DisplayName, Fresh, apps_named};
use crate::model::tree::Screen;
use crate::reply::{Fail, Res};
use crate::selector::clean;
use infer::Step;

/// How often the daemon reads the phone while recording.
pub const POLL: Duration = Duration::from_millis(500);

struct Live {
    /// The name asked for at `start`.
    name: Option<String>,
    started: Instant,
    /// The last settled screen.
    settled: Screen,
    /// A different screen seen once, waiting for a second look.
    candidate: Option<Screen>,
    /// Every settled screen's title, for the description.
    trail: Vec<String>,
    seen_apps: Vec<String>,
    steps: Vec<Step>,
}

impl Live {
    fn new(name: Option<String>, first: Screen) -> Live {
        let mut live = Live {
            name,
            started: Instant::now(),
            settled: first.clone(),
            candidate: None,
            trail: vec![infer::screen_name(&first)],
            seen_apps: Vec::new(),
            steps: Vec::new(),
        };
        // The app in front at the start is launched fresh on replay.
        if let Some(app) = infer::front(&first).and_then(|a| a.name.as_deref()).map(clean).filter(|n| !n.is_empty()) {
            live.seen_apps.push(app.clone());
            live.steps.push(Step::Launch { app, restart: true, wait: infer::wait_on(&first) });
        }
        live
    }

    /// Take one reading: the same screen refreshes the settled one; a
    /// different one counts once it is seen twice in a row.
    fn see(&mut self, now: Screen) {
        if !infer::changed(&self.settled, &now) {
            self.settled = now;
            self.candidate = None;
            return;
        }
        match &self.candidate {
            Some(c) if !infer::changed(c, &now) => self.settle(now),
            _ => self.candidate = Some(now),
        }
    }

    fn settle(&mut self, now: Screen) {
        let step = infer::infer(&self.settled, &now, &self.seen_apps);
        if let Step::Launch { app, .. } = &step
            && !self.seen_apps.contains(app)
        {
            self.seen_apps.push(app.clone());
        }
        infer::push(&mut self.steps, step);
        let name = infer::screen_name(&now);
        if self.trail.last() != Some(&name) {
            self.trail.push(name);
        }
        self.settled = now;
        self.candidate = None;
    }
}

/// A finished recording as script text, with its step counts.
pub struct Recorded {
    pub text: String,
    pub known: usize,
    pub unknown: usize,
    pub skipped: usize,
}

/// The daemon's one script recording.
#[derive(Default)]
pub struct Slot {
    live: Option<Live>,
}

impl Slot {
    /// Whether a recording runs.
    pub fn live(&self) -> bool {
        self.live.is_some()
    }

    /// While a recording runs, up to `max` after its start: the daemon
    /// stays and keeps reading. A recording left running longer stops
    /// being read and no longer holds the daemon; it can still be saved.
    pub fn holds_daemon(&self, max: Duration) -> bool {
        self.live.as_ref().is_some_and(|l| l.started.elapsed() < max)
    }

    /// One look at the phone while recording (the daemon calls this every
    /// [`POLL`]). A reading that fails is skipped.
    pub async fn poll(&mut self, phone: &mut Session, max: Duration) {
        if !self.holds_daemon(max) {
            return;
        }
        if let Ok(r) = phone.reading(Fresh::Force, false, Default::default()).await
            && let Some(live) = self.live.as_mut()
        {
            live.see(r.screen);
        }
    }

    /// Start recording from what the phone shows now; the first screen's name.
    pub async fn start(&mut self, phone: &mut Session, name: Option<String>) -> Res<String> {
        self.check_free()?;
        let first = phone.reading(Fresh::Force, false, Default::default()).await?;
        let live = Live::new(name, first.screen);
        let shown = live.trail[0].clone();
        self.live = Some(live);
        Ok(shown)
    }

    /// Refuse a second `start` before anything else is checked.
    pub fn check_free(&self) -> Res<()> {
        match self.live {
            Some(_) => Err(Fail::not_sent(codes::RECORDING_RUNNING, "a script recording is already running").hint(t(
                "먼저 `ifa record-script stop`으로 멈추세요.",
                "Stop it first with `ifa record-script stop`.",
            ))),
            None => Ok(()),
        }
    }

    /// The name asked for at `start`; `no_recording` when none runs.
    pub fn asked_name(&self) -> Res<Option<String>> {
        match &self.live {
            Some(l) => Ok(l.name.clone()),
            None => Err(Fail::not_sent(codes::NO_RECORDING, "no script recording to stop")
                .hint(t("먼저 `ifa record-script start`로 시작하세요.", "Start one with `ifa record-script start`."))),
        }
    }

    /// The recording so far as a script, after one last look at the phone
    /// (where the person ended). The recording keeps running until `clear`.
    pub async fn script(&mut self, phone: &mut Session) -> Res<Recorded> {
        self.asked_name()?;
        let last = phone.reading(Fresh::Force, false, Default::default()).await.ok();
        let apps = phone.list_apps(false).await.unwrap_or_default();
        let live = self.live.as_mut().expect("a live recording");
        if let Some(r) = last
            && infer::changed(&live.settled, &r.screen)
        {
            live.settle(r.screen);
        }
        let steps: Vec<Step> = live.steps.iter().cloned().map(|s| resolve(s, &apps)).collect();
        let trail = live.trail.join(" › ");
        let description = t(&format!("기록한 흐름: {trail}"), &format!("Recorded flow: {trail}"));
        let known = steps.iter().filter(|s| s.known()).count();
        let skipped = steps.iter().filter(|s| matches!(s, Step::SecureSkipped { .. })).count();
        Ok(Recorded {
            text: infer::script(&description, &steps),
            known,
            unknown: steps.len() - known - skipped,
            skipped,
        })
    }

    /// End the recording (after its script was saved).
    pub fn clear(&mut self) {
        self.live = None;
    }
}

/// A launch by the app's name becomes a launch by its bundle id when
/// exactly one installed app has that name.
fn resolve(step: Step, apps: &[AppEntry]) -> Step {
    match step {
        Step::Launch { app, restart, wait } => {
            let app = match apps_named(&app, apps, DisplayName::Trimmed).as_slice() {
                [one] => one.bundle_identifier.clone(),
                _ => app,
            };
            Step::Launch { app, restart, wait }
        }
        other => other,
    }
}
