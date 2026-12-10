//! The input gate: every touch, button, key, text and launch passes one
//! check here before it can reach the phone. The money guard (`guard`) is
//! judged here and nowhere else, so a new input path is covered by going
//! through `Session::check` or `Session::press`. The phone link is private
//! to `device::session`, whose input methods each call `check` first
//! (`tests/input_gate.rs`).

use std::time::Duration;

use crate::{
    device::session::Session,
    env::reuse,
    model::gesture::Gesture,
    model::link::Fresh,
    model::tree::{BuildOptions, Screen},
    reply::Res,
};

/// What is about to go out to the phone.
pub enum Intent<'a> {
    /// A touch or a hardware button.
    Gesture(&'a Gesture),
    /// Keys or text typed on `screen`; `submit` when Return, Enter or Space
    /// goes with it.
    Typing { screen: &'a Screen, submit: bool },
    /// Return after text, judged on the screen the text left.
    Submit { screen: &'a Screen },
    /// An app brought to the front.
    Launch,
}

impl Session {
    /// Whether this input may go out. Call it before anything reaches the
    /// phone.
    pub async fn check(&mut self, intent: Intent<'_>) -> Res<()> {
        match intent {
            Intent::Gesture(gesture) => self.guard_gesture(gesture).await,
            Intent::Typing { screen, submit } => {
                self.guard_typing(screen).await?;
                if submit {
                    self.guard_submit(screen).await?;
                }
                Ok(())
            }
            Intent::Submit { screen } => self.guard_submit(screen).await,
            Intent::Launch => {
                self.guard_touched();
                Ok(())
            }
        }
    }

    /// Check a gesture and send it: the only way a gesture reaches the phone.
    pub async fn press(&mut self, gesture: Gesture) -> Res<()> {
        self.check(Intent::Gesture(&gesture)).await?;
        self.send_gesture(gesture).await
    }

    /// The money guard: judge what this gesture would press on the screen as
    /// it is now. Every gesture marks earlier readings stale, so the next
    /// check reads the screen the last touch left, not the one before it.
    async fn guard_gesture(&mut self, gesture: &Gesture) -> Res<()> {
        let cfg = self.config.guard.clone();
        if !cfg.enabled {
            return Ok(());
        }
        if matches!(gesture, Gesture::DoubleTap { .. }) {
            crate::guard::check_double(&cfg)?;
        }
        // The canvas the gesture was aimed on and its points there.
        let (on, from, to, second) = match gesture {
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
            Gesture::Button { .. } => {
                // A button changes the screen too.
                self.guard_touched();
                return Ok(());
            }
        };
        let aimed: Vec<(f64, f64)> = [Some(from), Some(to), second].into_iter().flatten().collect();
        crate::guard::check_numbers(&cfg, &aimed)?;
        // On a phone with several displays a cached reading may be from
        // before a fold or a turn, so the guard reads anew there.
        let fresh = if self.several_displays() { Fresh::Force } else { Fresh::MaxAge(reuse()) };
        let screen = match self.reading(fresh, false, BuildOptions::default()).await {
            Ok(reading) => reading.screen,
            Err(_) => {
                let recent = self.guard_system_seen.is_some_and(|t| t.elapsed() < Duration::from_secs(30));
                crate::guard::check_blind(&cfg, recent)?;
                self.guard_touched();
                return Ok(());
            }
        };
        crate::guard::check_aim(&cfg, &screen, on, &aimed)?;
        let finance = self.front_is_finance(&screen).await;
        let chat_send_app = !finance && self.front_is_chat_send_app(&screen).await;
        // The guard judges on the panel, where the frames of both spaces
        // compare and where the touch lands.
        let point = |p: (f64, f64)| screen.panel_point(on, p);
        let (from, to) = (point(from), point(to));
        match gesture {
            Gesture::Drag { .. } => crate::guard::check_drag(&cfg, &screen, finance, from, to)?,
            _ => crate::guard::check_point_ctx(&cfg, &screen, finance, chat_send_app, from.0, from.1)?,
        }
        if let Some(second) = second.map(point) {
            crate::guard::check_point_ctx(&cfg, &screen, finance, chat_send_app, second.0, second.1)?;
        }
        self.guard_touched();
        Ok(())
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
