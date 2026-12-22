//! The input gate: every touch, button, key, text and launch passes one
//! check here before it can reach the phone. The money guard (`guard`) and
//! then the app rules (`rules`) are judged here and nowhere else, so a new input path is covered by going
//! through `Session::check` or `Session::press`. The phone link is private
//! to `device::session`, whose input methods each call `check` first
//! (`tests/input_gate.rs`).

use std::sync::Arc;
use std::time::Duration;

use crate::{
    device::session::Session,
    env::reuse,
    model::display::Canvas,
    model::gesture::Gesture,
    model::link::{Fresh, Reading},
    model::tree::{BuildOptions, Screen},
    reply::Res,
    rules::{Applied, Rules, cannot_judge},
};

pub use super::session::Intent;

/// What the money guard judged a gesture on.
enum Judged {
    /// It read nothing (off, or a hardware button).
    NotRead,
    /// The screen could not be read and it let the touch through.
    Unreadable,
    Read(Reading),
}

/// The canvas a touch is aimed on and its points there: where it starts,
/// where it ends and a pinch's second finger. `None` for a button.
type Aim<'a> = (&'a Canvas, (f64, f64), (f64, f64), Option<(f64, f64)>);

fn aim(gesture: &Gesture) -> Option<Aim<'_>> {
    Some(match gesture {
        Gesture::Tap { on, at, .. } | Gesture::DoubleTap { on, at } => (on, *at, *at, None),
        Gesture::Drag { on, from, to, .. } => (on, *from, *to, None),
        // Both fingers come down where the first frame puts them; the
        // plan's contacts are normalized on `on`.
        Gesture::Pinch { on, plan } => {
            let [a, b] = plan.frames[0].contacts;
            let at = |c: idevice::core_device::TouchscreenContact| {
                (f64::from(c.x) / 65535.0 * on.size.0, f64::from(c.y) / 65535.0 * on.size.1)
            };
            (on, at(a), at(a), Some(at(b)))
        }
        Gesture::Button { .. } => return None,
    })
}

impl Session {
    /// Whether this input may go out. Call it before anything reaches the
    /// phone.
    pub async fn check(&mut self, intent: Intent<'_>) -> Res<()> {
        match intent {
            Intent::Gesture(gesture) => {
                let judged = self.guard_gesture(gesture).await?;
                if let Some(aim) = aim(gesture) {
                    self.rules_gesture(gesture, aim, judged).await?;
                }
                // A button changes the screen too.
                self.guard_touched();
                Ok(())
            }
            Intent::Typing { screen, submit } => {
                self.guard_typing(screen).await?;
                if submit {
                    self.guard_submit(screen).await?;
                }
                self.rules_typing(screen, submit).await
            }
            Intent::Submit { screen } => {
                self.guard_submit(screen).await?;
                self.rules_typing(screen, true).await
            }
            Intent::Launch(req) => {
                if req.url.is_some() {
                    self.guard_link(&req.bundle_id).await?;
                }
                self.guard_touched();
                Ok(())
            }
        }
    }

    /// What a link makes an app do cannot be seen before it is sent, so a
    /// finance app and an app with rules open none.
    async fn guard_link(&mut self, bundle: &str) -> Res<()> {
        let installed = self.list_apps(false).await?;
        let name = installed.iter().find(|a| a.bundle_identifier.eq_ignore_ascii_case(bundle)).map(|a| a.name.as_str());
        crate::guard::check_link(&self.config.guard, bundle, name)?;
        self.app_rules()?.for_app(Some(bundle))?.check_link()
    }

    /// Check a gesture and send it: the only way a gesture reaches the phone.
    pub async fn press(&mut self, gesture: Gesture) -> Res<()> {
        self.check(Intent::Gesture(&gesture)).await?;
        self.send_gesture(gesture).await
    }

    /// The money guard: judge what this gesture would press on the screen as
    /// it is now, and give back the reading it judged. The caller marks
    /// earlier readings stale once the gesture passes, so the next check
    /// reads the screen the last touch left, not the one before it.
    async fn guard_gesture(&mut self, gesture: &Gesture) -> Res<Judged> {
        let cfg = self.config.guard.clone();
        if !cfg.enabled {
            return Ok(Judged::NotRead);
        }
        if matches!(gesture, Gesture::DoubleTap { .. }) {
            crate::guard::check_double(&cfg)?;
        }
        let Some((on, from, to, second)) = aim(gesture) else {
            return Ok(Judged::NotRead);
        };
        let aimed: Vec<(f64, f64)> = [Some(from), Some(to), second].into_iter().flatten().collect();
        crate::guard::check_numbers(&cfg, &aimed)?;
        let reading = match self.gesture_reading().await {
            Ok(reading) => reading,
            Err(_) => {
                let recent = self.guard_system_seen.is_some_and(|t| t.elapsed() < Duration::from_secs(30));
                crate::guard::check_blind(&cfg, recent)?;
                return Ok(Judged::Unreadable);
            }
        };
        let screen = &reading.screen;
        crate::guard::check_aim(&cfg, screen, on, &aimed)?;
        let finance = self.front_is_finance(screen).await;
        let chat_send_app = !finance && self.front_is_chat_send_app(screen).await;
        // The guard judges on the panel, where the frames of both spaces
        // compare and where the touch lands.
        let point = |p: (f64, f64)| screen.panel_point(on, p);
        let (from, to) = (point(from), point(to));
        match gesture {
            Gesture::Drag { .. } => crate::guard::check_drag(&cfg, screen, finance, from, to)?,
            _ => crate::guard::check_point_ctx(&cfg, screen, finance, chat_send_app, from.0, from.1)?,
        }
        if let Some(second) = second.map(point) {
            crate::guard::check_point_ctx(&cfg, screen, finance, chat_send_app, second.0, second.1)?;
        }
        Ok(Judged::Read(reading))
    }

    /// The reading a gesture is judged on. On a phone with several displays
    /// a cached reading may be from before a fold or a turn, so it is read
    /// anew there. With app rules whose selectors need identifiers, it is a
    /// full reading.
    async fn gesture_reading(&mut self) -> Res<Reading> {
        let fresh = if self.several_displays() { Fresh::Force } else { Fresh::MaxAge(reuse()) };
        let full = self.rules.as_ref().is_ok_and(|r| r.0.iter().any(|r| r.needs_ids()));
        self.reading(fresh, full, BuildOptions::default()).await
    }

    /// The loaded app rules; rules that failed to compile refuse every
    /// judged input.
    fn app_rules(&self) -> Res<Arc<Rules>> {
        self.rules.clone().map_err(|e| cannot_judge(&format!("the [[rules]] in config.toml failed to load: {e}")))
    }

    /// The app rules for the app in front of `screen`.
    async fn rules_for<'r>(&mut self, rules: &'r Rules, screen: &Screen) -> Res<Applied<'r>> {
        let app = self.front_app_id(screen).await;
        rules.for_app(app.as_deref())
    }

    /// The bundle id of the app in front. The reading names the app but
    /// carries no bundle id, so the name is looked up in a fresh list of the
    /// installed apps (a kept one may miss an app installed since); a name
    /// that more than one app (or none) has is not known.
    async fn front_app_id(&mut self, screen: &Screen) -> Option<String> {
        let (bundle, name) = crate::guard::front_app(screen);
        if let Some(b) = bundle.filter(|b| !b.is_empty()) {
            return Some(b.to_string());
        }
        let name = name?.to_string();
        let installed = self.list_apps(true).await.ok()?;
        let mut same = installed.iter().filter(|a| a.name == name);
        match (same.next(), same.next()) {
            (Some(a), None) => Some(a.bundle_identifier.clone()),
            _ => None,
        }
    }

    /// The app rules for a gesture, judged on the reading the money guard
    /// judged. Where it read nothing the rules read the same way; where it
    /// let through a touch on an unreadable screen they refuse.
    async fn rules_gesture(&mut self, gesture: &Gesture, aim: Aim<'_>, judged: Judged) -> Res<()> {
        let rules = self.app_rules()?;
        if rules.is_empty() {
            return Ok(());
        }
        let (on, from, to, second) = aim;
        if [Some(from), Some(to), second].into_iter().flatten().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
            return Err(cannot_judge("a touch at a point that is not a number"));
        }
        let reading = match judged {
            Judged::Read(reading) => reading,
            Judged::Unreadable => return Err(cannot_judge("a touch on a screen ifa cannot read")),
            Judged::NotRead => {
                self.gesture_reading().await.map_err(|_| cannot_judge("a touch on a screen ifa cannot read"))?
            }
        };
        let screen = &reading.screen;
        if !crate::guard::aimed_on(screen, on) {
            return Err(cannot_judge("a touch aimed on a display other than the one checked"));
        }
        let applied = self.rules_for(&rules, screen).await?;
        if applied.is_empty() {
            return Ok(());
        }
        if applied.needs_ids() && !reading.full {
            return Err(cannot_judge("a rule's selector needs identifiers this reading does not have"));
        }
        let point = |p: (f64, f64)| screen.panel_point(on, p);
        match gesture {
            Gesture::DoubleTap { .. } => applied.check_double(),
            Gesture::Drag { .. } => applied.check_drag(screen, point(from), point(to)),
            _ => {
                let (x, y) = point(from);
                applied.check_touch(screen, x, y)?;
                match second.map(point) {
                    Some((x, y)) => applied.check_touch(screen, x, y),
                    None => Ok(()),
                }
            }
        }
    }

    /// The app rules for keys or text typed on `screen` (`submit` when
    /// Return, Enter or Space goes with them). A selector that needs
    /// identifiers is judged on a full reading taken now.
    async fn rules_typing(&mut self, screen: &Screen, submit: bool) -> Res<()> {
        let rules = self.app_rules()?;
        if rules.is_empty() {
            return Ok(());
        }
        let applied = self.rules_for(&rules, screen).await?;
        if applied.is_empty() {
            return Ok(());
        }
        let full;
        let screen = if applied.needs_ids() {
            full = self
                .reading(Fresh::MaxAge(reuse()), true, BuildOptions::default())
                .await
                .ok()
                .filter(|r| r.full)
                .ok_or_else(|| cannot_judge("a rule's selector needs identifiers the screen does not show"))?;
            &full.screen
        } else {
            screen
        };
        if submit { applied.check_submit(screen) } else { applied.check_typing(screen) }
    }

    /// From here a touch may reach the phone, whether or not it then
    /// completes: earlier readings no longer show the screen, and a system
    /// panel seen before no longer allows a blind touch.
    fn guard_touched(&mut self) {
        self.invalidate_readings();
        self.guard_system_seen = None;
    }

    /// Whether the app in front is a finance app. The reading names the app
    /// but carries no bundle id, so the name is also looked up among the
    /// installed apps.
    pub(crate) async fn front_is_finance(&mut self, screen: &Screen) -> bool {
        let cfg = &self.config.guard;
        let (bundle, name) = crate::guard::front_app(screen);
        if cfg.is_finance_app(bundle, name) {
            return true;
        }
        let Some(name) = name.map(str::to_string) else {
            return false;
        };
        let installed = self.list_apps(false).await.unwrap_or_default();
        let cfg = &self.config.guard;
        installed.iter().filter(|a| a.name == name).any(|a| cfg.is_finance_app(Some(&a.bundle_identifier), None))
    }

    /// Whether the app in front is listed in `[guard] allow_chat_send_apps`.
    async fn front_is_chat_send_app(&mut self, screen: &Screen) -> bool {
        let cfg = &self.config.guard;
        if cfg.allow_chat_send_apps.is_empty() {
            return false;
        }
        let (bundle, name) = crate::guard::front_app(screen);
        if cfg.is_chat_send_app(bundle, name) {
            return true;
        }
        let Some(name) = name.map(str::to_string) else {
            return false;
        };
        let installed = self.list_apps(false).await.unwrap_or_default();
        let cfg = &self.config.guard;
        installed.iter().filter(|a| a.name == name).any(|a| cfg.is_chat_send_app(Some(&a.bundle_identifier), None))
    }

    /// Before Return, Enter or Space goes out.
    async fn guard_submit(&mut self, screen: &Screen) -> Res<()> {
        let finance = self.front_is_finance(screen).await;
        let chat_send_app = !finance && self.front_is_chat_send_app(screen).await;
        crate::guard::check_submit_ctx(&self.config.guard, screen, finance, chat_send_app)
    }

    /// Before text is typed.
    async fn guard_typing(&mut self, screen: &Screen) -> Res<()> {
        let finance = self.front_is_finance(screen).await;
        crate::guard::check_typing(&self.config.guard, finance)
    }
}
