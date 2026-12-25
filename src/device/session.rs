//! The device session: one phone link plus what the commands above it need
//! to remember between calls (the last screen size, the app list, when the
//! screen last changed, the money guard's "system panel seen" mark).
//!
//! Readings come out of here with the screen-size retries and, on a phone
//! with several displays, the display in use (accessibility.md §4.4).
//!
//! The link is private. Input leaves only through the methods under
//! "input" below (and `press` in `gate`), each of which runs the input
//! gate's `check` first; everything else here reads or manages the phone
//! and sends no input (`tests/input_gate.rs`).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::apps_cache::AppCache;
use super::pause::PauseWatch;
use crate::codes;
use crate::config::Config;
use crate::model::display::{ActiveDisplay, Canvas, Space};
use crate::model::gesture::{Gesture, KeyCombo};
use crate::model::link::{
    AppEntry, AxProbe, Battery, Clip, Fresh, LaunchRequest, Link, Reading, Reset, SyslogFeed, VideoFeed,
};
use crate::model::tree::{BuildOptions, Screen};
use crate::reply::{Fail, Outcome, Res};

/// Readings taken when one comes back without an application frame.
const SIZE_TRIES: usize = 3;

/// The size and display of the last reading that had a size.
#[derive(Debug, Clone, PartialEq)]
pub struct Known {
    pub width: f64,
    pub height: f64,
    pub display: Option<ActiveDisplay>,
}

pub struct Session {
    link: Box<dyn Link>,
    pub config: Arc<Config>,
    /// When a reading last showed a system panel in front (no app name).
    pub guard_system_seen: Option<Instant>,
    /// The last screen size seen, for input sent while the screen cannot be read.
    pub known: Option<Known>,
    /// When input last went out (readings from before it are stale).
    pub changed_at: Option<Instant>,
    /// Inputs that reached the phone, or may have.
    inputs: u64,
    /// Only for links that keep no list of their own (`Link::caches_apps`).
    apps: AppCache,
    /// `config.rules` compiled; why not, when a selector there fails.
    pub(super) rules: Result<Arc<crate::rules::Rules>, String>,
    /// Pause state file(s) checked before any input reaches the phone.
    pub(super) pause: Option<PauseWatch>,
    /// Pause detected during the current request/run; stays latched until the next run.
    pause_latched: Arc<Mutex<Option<Fail>>>,
    /// True while a paste replaced the clipboard and restoration has not finished yet.
    clipboard_pending: bool,
    /// Latched true once any clipboard restore in the current request/run failed.
    clipboard_restore_failed: bool,
    /// Step/call input count reported by the active batch/script run, synced against `inputs`.
    run_inputs: u64,
    run_inputs_synced_at: u64,
}

/// What a paste left on the clipboard: what it held before and the text put
/// there (`None` when only clearing). Only `Session::paste` makes one, so
/// the clipboard is put back only after a paste the gate let through.
pub struct Pasted {
    saved: Clip,
    typed: Option<String>,
}

/// What is about to go out to the phone.
pub enum Intent<'a> {
    /// A touch or a hardware button.
    Gesture(&'a Gesture),
    /// Keys or text, with `submit` when Return, Enter or Space goes with it.
    Typing { reading: &'a Reading, submit: bool },
    /// Return after text, judged on the screen the text left.
    Submit { reading: &'a Reading },
    /// An app brought to the front, with a link for it to open or without.
    Launch(&'a LaunchRequest),
}

fn check_watch(watch: &PauseWatch, latched: &Mutex<Option<Fail>>) -> Res<()> {
    if let Some(f) = latched.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Err(f);
    }
    match watch.check() {
        Ok(()) => Ok(()),
        Err(f) => {
            *latched.lock().unwrap_or_else(|e| e.into_inner()) = Some(f.clone());
            Err(f)
        }
    }
}

impl Session {
    /// A session over a link. Nothing is sent to the phone here.
    pub fn new(link: Box<dyn Link>, config: Arc<Config>) -> Session {
        let rules = crate::rules::Rules::compile(&config.rules).map(Arc::new);
        Session {
            link,
            config,
            guard_system_seen: None,
            known: None,
            changed_at: None,
            inputs: 0,
            apps: AppCache::default(),
            rules,
            pause: None,
            pause_latched: Arc::new(Mutex::new(None)),
            clipboard_pending: false,
            clipboard_restore_failed: false,
            run_inputs: 0,
            run_inputs_synced_at: 0,
        }
    }

    /// Clear per-request pause latch, clipboard state, and step input count before a new request or run.
    pub(crate) fn clear_request_state(&mut self) {
        *self.pause_latched.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.clipboard_pending = false;
        self.clipboard_restore_failed = false;
        self.run_inputs = 0;
        self.run_inputs_synced_at = self.inputs;
    }

    /// Record the active batch/script's completed input-step count at the current session input count.
    pub(crate) fn note_run_inputs(&mut self, count: u64) {
        self.run_inputs = count;
        self.run_inputs_synced_at = self.inputs;
    }

    /// Input count for the active request on timeout: completed steps plus at most one in-flight step.
    pub(crate) fn request_inputs_sent(&self) -> u64 {
        self.run_inputs + u64::from(self.inputs > self.run_inputs_synced_at)
    }

    /// Whether a paste in the current request/run left the phone clipboard unrestored.
    pub(crate) fn clipboard_unrestored(&self) -> bool {
        self.clipboard_pending || self.clipboard_restore_failed
    }

    /// Set the human-takeover pause watcher checked before every input.
    pub fn set_pause(&mut self, pause: Option<PauseWatch>) {
        self.clear_request_state();
        let latched = self.pause_latched.clone();
        let check = pause.clone().map(|watch| {
            let f: crate::model::link::PauseCheck = Arc::new(move || check_watch(&watch, &latched));
            f
        });
        self.link.set_pause_check(check);
        self.pause = pause;
    }

    /// Fail closed with `PAUSED_FOR_HUMAN` if the watched pause state blocks this phone
    /// (or already latched a pause during this request).
    pub(crate) fn check_pause(&self) -> Res<()> {
        match &self.pause {
            Some(pause) => check_watch(pause, &self.pause_latched),
            None => Ok(()),
        }
    }

    // ---- readings ----

    /// A reading with the screen-size retries and the display (accessibility.md §4.4).
    pub async fn reading(&mut self, fresh: Fresh, full: bool, opts: BuildOptions) -> Res<Reading> {
        let mut fresh = fresh;
        let mut last = None;
        for _ in 0..SIZE_TRIES {
            let mut r = self.link.read(fresh, full, opts).await?;
            let sized = r.screen.width > 0.0 && r.screen.height > 0.0;
            self.place(&mut r.screen).await;
            self.note(&r);
            if sized {
                self.known =
                    Some(Known { width: r.screen.width, height: r.screen.height, display: r.screen.display.clone() });
                return Ok(r);
            }
            last = Some(r);
            fresh = Fresh::Force;
        }
        let mut r = last.expect("at least one reading");
        if let Some(k) = &self.known
            && (r.screen.width <= 0.0 || r.screen.height <= 0.0)
        {
            r.screen.width = k.width;
            r.screen.height = k.height;
        }
        Ok(r)
    }

    /// The newest reading the link holds, if no input went out after it.
    pub fn recent(&self) -> Option<Reading> {
        let r = self.link.latest()?;
        match self.changed_at {
            Some(t) if r.at <= t => None,
            _ => Some(r),
        }
    }

    /// The newest reading the link holds, even one from before the last input.
    pub fn latest(&self) -> Option<Reading> {
        self.link.latest()
    }

    /// One attribute of one element (accessibility.md §3); `None` = no such
    /// attribute or element gone.
    pub async fn attribute(&mut self, key: (i64, u64), attribute: u32, limit: Duration) -> Res<Option<Value>> {
        self.link.attribute(key, attribute, limit).await
    }

    /// Whether the phone sent unasked dumps within this long before now.
    pub fn unasked_within(&self, within: Duration) -> bool {
        self.link.unasked_within(within)
    }

    /// lockdown `PasswordProtected`; `None` = not known.
    pub async fn password_protected(&mut self) -> Option<bool> {
        self.link.password_protected().await
    }

    /// Whether the phone's route opens and answers; why not.
    pub async fn route_answers(&mut self) -> Result<(), String> {
        self.link.route_answers().await
    }

    pub async fn battery(&mut self) -> Battery {
        self.link.battery().await
    }

    /// A fresh accessibility read that restarts nothing and drops no session.
    pub async fn ax_probe(&mut self) -> AxProbe {
        self.link.ax_probe().await
    }

    /// On a phone with several displays, which one the reading is on.
    async fn place(&mut self, screen: &mut Screen) {
        if !self.several_displays() {
            return;
        }
        match self.link.active_display().await {
            Ok(d) => {
                let (w, h) = d.screen_size();
                screen.width = w;
                screen.height = h;
                screen.display = Some(d);
                screen.display_unknown = None;
            }
            Err(f) => {
                let why = f.message.strip_prefix("the display in use is not known: ").unwrap_or(&f.message).to_string();
                screen.display = None;
                screen.display_unknown = Some(why);
            }
        }
    }

    /// Remember a system panel in front (Control Center, a system sheet).
    fn note(&mut self, r: &Reading) {
        let system = r.screen.system_front();
        let after_input = self.changed_at.is_none_or(|t| r.at > t);
        if system && after_input {
            self.guard_system_seen = Some(r.at);
        }
    }

    /// Something went out to the phone: earlier readings no longer count,
    /// and a system panel seen before no longer allows a blind touch.
    pub fn invalidate_readings(&mut self) {
        self.link.mark_changed();
        self.changed_at = Some(Instant::now());
        self.guard_system_seen = None;
    }

    /// Whether the phone has more than one touchscreen (iPhone Duo).
    pub fn several_displays(&self) -> bool {
        self.link.touchscreens() > 1
    }

    /// Touchscreens the phone has (0 = not known yet).
    pub fn touchscreens(&self) -> usize {
        self.link.touchscreens()
    }

    /// The display in use (asked only on a phone with several displays).
    pub async fn active_display(&mut self) -> Res<ActiveDisplay> {
        self.link.active_display().await
    }

    /// The canvas of the last screen that had a size (screen space).
    pub fn last_canvas(&self) -> Option<Canvas> {
        let k = self.known.as_ref()?;
        Some(Canvas { display: k.display.clone(), size: (k.width, k.height), space: Space::Screen })
    }

    /// Installed apps, cached until a refresh is asked for. A link that keeps
    /// its own list is asked directly, so only one list is ever kept.
    pub async fn list_apps(&mut self, refresh: bool) -> Res<Vec<AppEntry>> {
        if self.link.caches_apps() {
            return self.link.list_apps(refresh).await;
        }
        if let Some(a) = self.apps.hit(refresh) {
            return Ok(a);
        }
        let list = self.link.list_apps(refresh).await?;
        Ok(self.apps.keep(list))
    }

    /// Whether the session itself keeps an app list (tests).
    #[cfg(test)]
    pub(crate) fn kept_apps(&self) -> bool {
        self.apps.hit(false).is_some()
    }

    // ---- the input session (opens and closes it; sends nothing) ----

    /// Open the input session if needed; how long that took.
    pub async fn ensure_input(&mut self) -> Res<Duration> {
        self.check_pause()?;
        let took = self.link.ensure_input().await?;
        self.check_pause()?;
        Ok(took)
    }

    pub async fn close_input(&mut self) {
        self.link.close_input().await
    }

    /// Take the temporary keyboard away; on failure close the input session.
    pub async fn close_keyboard(&mut self) {
        if self.link.keyboard_detach().await.is_err() {
            self.link.close_input().await;
        }
    }

    // ---- input: each checks with the gate first ----

    /// How many inputs reached the phone, or may have.
    pub fn inputs(&self) -> u64 {
        self.inputs
    }

    /// A command's result, `before` being `inputs()` when it started: a
    /// failure is `not_sent` only when the command sent nothing.
    pub fn settle<T>(&self, before: u64, result: Res<T>) -> Res<T> {
        if self.inputs == before { result } else { result.map_err(Fail::after_input) }
    }

    /// Send a gesture as it is. Only `press` in the gate calls this, after
    /// its check.
    pub(super) async fn send_gesture(&mut self, gesture: Gesture) -> Res<()> {
        self.check_pause()?;
        self.inputs += 1;
        let sent = self.link.send_gesture(&gesture).await;
        if matches!(&sent, Err(f) if f.outcome == Outcome::NotSent) {
            self.inputs -= 1;
        }
        self.invalidate_readings();
        sent
    }

    /// Keys on a temporary keyboard, judged on `reading` (`submit` when
    /// Return, Enter or Space is among them). A failure once the keys may
    /// have gone out is `unknown` `input_failed` with `sent_hint`.
    pub async fn send_keys(
        &mut self,
        reading: &Reading,
        keys: &[KeyCombo],
        submit: bool,
        sent_hint: fn() -> String,
    ) -> Res<()> {
        self.check(Intent::Typing { reading, submit }).await?;
        self.link.ensure_input().await?;
        self.check_pause()?;
        if let Err(f) = self.link.keyboard_attach().await {
            if f.code == codes::PAUSED_FOR_HUMAN {
                return Err(f);
            }
            return Err(Fail::not_sent(codes::KEYBOARD_FAILED, f.message));
        }
        if let Err(f) = self.check_pause() {
            let _ = self.link.keyboard_detach().await;
            return Err(f);
        }
        let pressed = {
            self.inputs += 1;
            let r = self.link.keyboard_press(keys).await;
            if matches!(&r, Err(f) if f.code == codes::PAUSED_FOR_HUMAN && f.outcome == Outcome::NotSent) {
                self.inputs -= 1;
            }
            r
        };
        let paused_not_sent =
            matches!(&pressed, Err(f) if f.code == codes::PAUSED_FOR_HUMAN && f.outcome == Outcome::NotSent);
        let detached = self.link.keyboard_detach().await;
        self.invalidate_readings();
        if let Err(f) = pressed {
            if !paused_not_sent {
                self.link.close_input().await;
            }
            if f.code == codes::PAUSED_FOR_HUMAN {
                return Err(f);
            }
            return Err(Fail::unknown(codes::INPUT_FAILED, f.message).hint(sent_hint()));
        }
        if detached.is_err() {
            self.link.close_input().await;
        }
        Ok(())
    }

    /// Paste `text` through the clipboard with `keys` on a temporary
    /// keyboard that stays attached (`close_keyboard` ends it), judged on
    /// `reading` (`submit` when Return follows). `target` is what the text
    /// goes to, or why there is none; it counts only after the gate. A
    /// failure once the keys may have gone out puts the clipboard back and
    /// is `unknown` `input_failed` with `sent_hint` and `clipboard_restored`.
    pub async fn paste<T>(
        &mut self,
        reading: &Reading,
        submit: bool,
        target: Res<T>,
        text: &str,
        keys: &[KeyCombo],
        sent_hint: fn() -> String,
    ) -> Res<(T, Pasted)> {
        self.check(Intent::Typing { reading, submit }).await?;
        let target = target?;
        let clear_only = text.is_empty();
        self.link.ensure_input().await?;
        let saved = if clear_only { Clip::Empty } else { self.link.clipboard_peek().await };
        self.check_pause()?;
        if let Err(f) = self.link.keyboard_attach().await {
            if f.code == codes::PAUSED_FOR_HUMAN {
                return Err(f);
            }
            return Err(Fail::not_sent(codes::KEYBOARD_FAILED, f.message));
        }
        if let Err(f) = self.check_pause() {
            let _ = self.link.keyboard_detach().await;
            return Err(f);
        }
        if !clear_only {
            self.inputs += 1;
            self.clipboard_pending = true;
            if let Err(f) = self.link.clipboard_set(&Clip::Text(text.to_string())).await {
                if f.outcome == Outcome::NotSent {
                    self.inputs -= 1;
                    self.clipboard_pending = false;
                }
                let _ = self.link.keyboard_detach().await;
                if f.code == codes::PAUSED_FOR_HUMAN {
                    return Err(f);
                }
                if f.outcome != Outcome::NotSent {
                    let pasted = Pasted { saved, typed: Some(text.to_string()) };
                    let (restored, _) = self.restore_clipboard(pasted).await;
                    if let Err(pf) = self.check_pause() {
                        return Err(pf.after_input().with("clipboard_restored", restored));
                    }
                    return Err(Fail::unknown(codes::CLIPBOARD_FAILED, f.message).with("clipboard_restored", restored));
                }
                return Err(Fail::not_sent(codes::CLIPBOARD_FAILED, f.message));
            }
        }
        let pasted = Pasted { saved, typed: (!clear_only).then(|| text.to_string()) };
        if let Err(f) = self.check_pause() {
            let _ = self.link.keyboard_detach().await;
            // Never perform a non-atomic clipboard write while paused for human control.
            if !clear_only {
                return Err(f.after_input().with("clipboard_restored", false));
            }
            return Err(f.with("clipboard_restored", true));
        }
        if clear_only {
            self.inputs += 1;
        }
        let pressed = self.link.keyboard_press(keys).await;
        let paused_not_sent =
            matches!(&pressed, Err(f) if f.code == codes::PAUSED_FOR_HUMAN && f.outcome == Outcome::NotSent);
        if clear_only && paused_not_sent {
            self.inputs -= 1;
        }
        if let Err(f) = pressed {
            let _ = self.link.keyboard_detach().await;
            if !paused_not_sent {
                self.link.close_input().await;
            }
            self.invalidate_readings();
            if f.code == codes::PAUSED_FOR_HUMAN {
                if paused_not_sent && !clear_only {
                    return Err(f.after_input().with("clipboard_restored", false));
                }
                return Err(f.with("clipboard_restored", clear_only));
            }
            let (restored, _) = self.restore_clipboard(pasted).await;
            return Err(Fail::unknown(codes::INPUT_FAILED, f.message)
                .hint(sent_hint())
                .with("clipboard_restored", restored));
        }
        self.invalidate_readings();
        Ok((target, pasted))
    }

    /// Put the clipboard a paste replaced back (scripting.md §5.1):
    /// `(restored, app_content_lost)`. Something copied in an app cannot be
    /// read, so it is not put back; the typed text is cleared instead.
    pub async fn restore_clipboard(&mut self, pasted: Pasted) -> (bool, bool) {
        let Some(typed) = pasted.typed else {
            return (true, false);
        };
        if self.check_pause().is_err() {
            self.clipboard_pending = false;
            self.clipboard_restore_failed = true;
            return (false, false);
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        if self.check_pause().is_err() {
            self.clipboard_pending = false;
            self.clipboard_restore_failed = true;
            return (false, false);
        }
        let link = &mut self.link;
        let (restored, lost) = match pasted.saved {
            Clip::Text(s) => {
                let wrote = link.clipboard_restore_if(&typed, &Clip::Text(s.clone())).await.unwrap_or(false);
                let ok = wrote && link.clipboard_peek().await == Clip::Text(s);
                (ok, false)
            }
            saved @ Clip::Image { .. } => {
                let wrote = link.clipboard_restore_if(&typed, &saved).await.unwrap_or(false);
                let ok = wrote && matches!(link.clipboard_peek().await, Clip::Image { .. });
                (ok, false)
            }
            Clip::Empty => {
                (link.clipboard_restore_if(&typed, &Clip::Text(String::new())).await.unwrap_or(false), false)
            }
            Clip::AppContent | Clip::Unknown => {
                let wrote = link.clipboard_restore_if(&typed, &Clip::Text(String::new())).await.unwrap_or(false);
                (false, wrote)
            }
        };
        self.clipboard_pending = false;
        if !restored {
            self.clipboard_restore_failed = true;
        }
        (restored, lost)
    }

    /// Return on the keyboard a paste left attached, judged on `reading`.
    /// `Err`: refused, nothing sent. `Ok(Err)`: Return may have gone out
    /// (`unknown` `input_failed` with `sent_hint`).
    pub async fn press_return(&mut self, reading: &Reading, sent_hint: fn() -> String) -> Res<Res<()>> {
        self.check(Intent::Submit { reading }).await?;
        self.check_pause()?;
        self.inputs += 1;
        let pressed = self.link.keyboard_press(&[KeyCombo::plain(0x28)]).await;
        let paused_not_sent =
            matches!(&pressed, Err(f) if f.code == codes::PAUSED_FOR_HUMAN && f.outcome == Outcome::NotSent);
        if paused_not_sent {
            self.inputs -= 1;
        }
        match pressed {
            Ok(()) => Ok(Ok(())),
            Err(e) if e.code == codes::PAUSED_FOR_HUMAN => {
                if !paused_not_sent {
                    self.link.close_input().await;
                    Ok(Err(e))
                } else {
                    Err(e)
                }
            }
            Err(e) => {
                self.link.close_input().await;
                Ok(Err(Fail::unknown(codes::INPUT_FAILED, e.message).hint(sent_hint())))
            }
        }
    }

    /// Bring an app to the front; its pid. A failure is the link's own.
    pub async fn launch_app(&mut self, req: &LaunchRequest) -> Res<i64> {
        self.check(Intent::Launch(req)).await?;
        self.check_pause()?;
        self.inputs += 1;
        let launched = self.link.launch(req).await;
        if matches!(&launched, Err(f) if f.outcome == Outcome::NotSent) {
            self.inputs -= 1;
        }
        launched
    }

    // ---- media and logs ----

    pub async fn screenshot(&mut self, display_unique_id: Option<&str>) -> Res<Vec<u8>> {
        self.link.screenshot(display_unique_id).await
    }

    pub async fn video_start(&mut self, display: i64, session_id: &str) -> Res<VideoFeed> {
        self.link.video_start(display, session_id).await
    }

    /// The display service's `getmediastreamserverstatus` answer.
    pub async fn media_status(&mut self) -> Res<plist::Value> {
        self.link.media_status().await
    }

    /// Stop streams by name, or all (`None`).
    pub async fn media_stop(&mut self, ids: Option<&[u64]>) -> Res<()> {
        self.link.media_stop(ids).await
    }

    pub async fn syslog_start(&mut self, pid: Option<u32>) -> Res<SyslogFeed> {
        self.link.syslog_start(pid).await
    }

    // ---- the connection ----

    /// `udid`, `connection`, `tunnel`, `accessibility`, `input_session`, `connects`, `ax_restarts`.
    pub fn status(&self) -> Value {
        self.link.status()
    }

    /// Drop tunnel, accessibility and input (a budget overrun, a lost tunnel).
    pub async fn reset(&mut self, reason: &str) {
        self.link.reset(reason).await
    }

    /// A reset since the last call.
    pub fn take_reset(&mut self) -> Option<Reset> {
        self.link.take_reset()
    }

    /// The number of the current (or last) tunnel.
    pub fn tunnel(&self) -> u64 {
        self.link.tunnel()
    }

    /// Housekeeping every 5 s when no command runs.
    pub async fn tick(&mut self) {
        self.link.tick().await
    }

    /// After every command (input idle 0, abandoned connections).
    pub async fn after_command(&mut self) {
        self.link.after_command().await
    }

    /// `IFA_DEBUG=1` only.
    pub async fn debug_drop_tunnel(&mut self) -> bool {
        self.link.debug_drop_tunnel().await
    }

    pub async fn debug_media_status(&mut self) -> Res<String> {
        self.link.debug_media_status().await
    }

    /// Orderly close before the daemon exits.
    pub async fn shutdown(&mut self) {
        self.link.shutdown().await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::config::Config;
    use crate::device::fake::Fake;
    use crate::device::session::Session;
    use crate::model::link::AppEntry;

    fn notes() -> AppEntry {
        AppEntry { bundle_identifier: "com.example.notes".into(), name: "Notes".into(), ..Default::default() }
    }

    #[test]
    fn a_link_keeps_no_list_of_its_own_by_default() {
        assert!(!Fake::new().link().caches_apps());
    }

    #[tokio::test]
    async fn a_session_keeps_an_uncached_links_list_until_a_refresh() {
        let fake = Fake::new();
        fake.with(|s| s.apps = vec![notes()]);
        let mut session = Session::new(fake.link(), Arc::new(Config::default()));
        assert!(!session.kept_apps());

        // First miss fetches; the next call is a hit even though the phone changed.
        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);
        assert!(session.kept_apps());
        fake.with(|s| s.apps = Vec::new());
        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);
        assert_eq!(fake.with(|s| s.app_lists), 1);

        // A refresh fetches again and replaces the kept list.
        assert_eq!(session.list_apps(true).await.unwrap(), Vec::<AppEntry>::new());
        assert_eq!(fake.with(|s| s.app_lists), 2);

        // An empty list is kept like any other.
        fake.with(|s| s.apps = vec![notes()]);
        assert_eq!(session.list_apps(false).await.unwrap(), Vec::<AppEntry>::new());
        assert_eq!(fake.with(|s| s.app_lists), 2);
    }

    // Real case: an agent asks for a refresh right after installing an app, but the
    // phone drops the request; the list it already had must still answer later calls.
    #[tokio::test]
    async fn a_failed_refresh_leaves_the_kept_list_usable() {
        let fake = Fake::new();
        fake.with(|s| s.apps = vec![notes()]);
        let mut session = Session::new(fake.link(), Arc::new(Config::default()));
        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);

        fake.with(|s| s.fail_app_list = Some(crate::reply::Fail::invalid("phone unreachable".to_string())));
        assert!(session.list_apps(true).await.is_err());
        assert_eq!(fake.with(|s| s.app_lists), 2);

        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);
        assert_eq!(fake.with(|s| s.app_lists), 2);
    }
}
