//! The input gate: every touch, button, key, text and launch passes one
//! check here before it can reach the phone. The money guard (`guard`) and
//! then the app rules (`rules`) are judged here and nowhere else, so a new
//! input path is covered by going
//! through `Session::check` or `Session::press`. The phone link is private
//! to `device::session`, whose input methods each call `check` first
//! (`tests/input_gate.rs`).

use std::time::Duration;

use crate::{
    device::session::Session,
    env::reuse,
    model::display::Canvas,
    model::gesture::Gesture,
    model::link::Fresh,
    model::tree::{BuildOptions, Screen},
    reply::Res,
};

/// Where a gesture lands on its canvas: the first touch, where it ends, and
/// a second finger's first touch.
type Aimed = ((f64, f64), (f64, f64), Option<(f64, f64)>);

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

    /// The money guard, then the app rules: judge what this gesture would
    /// press on the screen as it is now, both on one reading. Every gesture
    /// marks earlier readings stale, so the next check reads the screen the
    /// last touch left, not the one before it.
    async fn guard_gesture(&mut self, gesture: &Gesture) -> Res<()> {
        let cfg = self.config.guard.clone();
        let ruled = !self.config.rules.is_empty();
        if !cfg.enabled && !ruled {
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
        if ruled && aimed.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
            crate::rules::blind(&self.config.rules, "a touch at a point that is not a number")?;
        }
        // On a phone with several displays a cached reading may be from
        // before a fold or a turn, so the guard reads anew there.
        let fresh = if self.several_displays() { Fresh::Force } else { Fresh::MaxAge(reuse()) };
        let screen = match self.reading(fresh, false, BuildOptions::default()).await {
            Ok(reading) => reading.screen,
            Err(_) => {
                let recent = self.guard_system_seen.is_some_and(|t| t.elapsed() < Duration::from_secs(30));
                crate::guard::check_blind(&cfg, recent)?;
                crate::rules::blind(&self.config.rules, "the screen cannot be read")?;
                self.guard_touched();
                return Ok(());
            }
        };
        if cfg.enabled {
            self.money_gesture(&cfg, gesture, &screen, on, (from, to, second)).await?;
        }
        if ruled {
            self.rules_gesture(gesture, &screen, on, (from, to, second)).await?;
        }
        self.guard_touched();
        Ok(())
    }

    /// The money guard's checks of a gesture on `screen`.
    async fn money_gesture(
        &mut self,
        cfg: &crate::config::GuardConfig,
        gesture: &Gesture,
        screen: &Screen,
        on: &Canvas,
        (from, to, second): Aimed,
    ) -> Res<()> {
        let aimed: Vec<(f64, f64)> = [Some(from), Some(to), second].into_iter().flatten().collect();
        crate::guard::check_aim(cfg, screen, on, &aimed)?;
        let finance = self.front_is_finance(screen).await;
        // The guard judges on the panel, where the frames of both spaces
        // compare and where the touch lands.
        let point = |p: (f64, f64)| screen.panel_point(on, p);
        let (from, to) = (point(from), point(to));
        match gesture {
            Gesture::Drag { .. } => crate::guard::check_drag(cfg, screen, finance, from, to)?,
            _ => crate::guard::check_point(cfg, screen, finance, from.0, from.1)?,
        }
        if let Some(second) = second.map(point) {
            crate::guard::check_point(cfg, screen, finance, second.0, second.1)?;
        }
        Ok(())
    }

    /// The app rules' checks of a gesture on `screen` (guard.md §4).
    async fn rules_gesture(
        &mut self,
        gesture: &Gesture,
        screen: &Screen,
        on: &Canvas,
        (from, to, second): Aimed,
    ) -> Res<()> {
        let config = self.config.clone();
        let front = self.front_for_rules(screen).await;
        let judge = crate::rules::Judge::new(&config.rules, &front)?;
        if judge.is_empty() {
            return Ok(());
        }
        judge.read_only()?;
        if matches!(gesture, Gesture::DoubleTap { .. }) {
            judge.double()?;
        }
        if !crate::guard::aimed_on(screen, on) {
            judge.cannot("a touch aimed on a display other than the one read")?;
        }
        let point = |p: (f64, f64)| screen.panel_point(on, p);
        match gesture {
            Gesture::Drag { .. } => judge.drag(screen, point(from), point(to))?,
            _ => judge.point(screen, point(from))?,
        }
        if let Some(second) = second {
            judge.point(screen, point(second))?;
        }
        Ok(())
    }

    /// The app in front for the rules: its bundle id when the reading has
    /// one, else the installed apps of the shown name, found as
    /// `front_is_finance` finds them, in a list fetched anew when the kept one
    /// has no app of that name (it may be from before the app was installed).
    /// Unknown when there is no name or the app list cannot be had; no lookup
    /// when every rule is for `*`.
    async fn front_for_rules(&mut self, screen: &Screen) -> crate::rules::Front {
        let (bundle, name) = crate::guard::front_app(screen);
        let shown = bundle.or(name).map(str::to_string);
        let bundles = match (bundle, name) {
            (Some(b), _) => Some(vec![b.to_string()]),
            _ if !crate::rules::names_an_app(&self.config.rules) => Some(Vec::new()),
            (None, Some(name)) => {
                let name = name.to_string();
                let named = |installed: Vec<crate::model::link::AppEntry>| -> Vec<String> {
                    installed.into_iter().filter(|a| a.name == name).map(|a| a.bundle_identifier).collect()
                };
                match self.list_apps(false).await {
                    Ok(kept) if !named(kept.clone()).is_empty() => Some(named(kept)),
                    Ok(_) => self.list_apps(true).await.ok().map(named),
                    Err(_) => None,
                }
            }
            (None, None) => None,
        };
        crate::rules::Front { shown, bundles }
    }

    /// The rules for the app in front of `screen`, before text or Return.
    async fn rules_judge(&mut self, screen: &Screen, submit: bool) -> Res<()> {
        if self.config.rules.is_empty() {
            return Ok(());
        }
        let config = self.config.clone();
        let front = self.front_for_rules(screen).await;
        let judge = crate::rules::Judge::new(&config.rules, &front)?;
        if submit { judge.submit(screen) } else { judge.typing(screen) }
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

    /// Before Return, Enter or Space goes out.
    async fn guard_submit(&mut self, screen: &Screen) -> Res<()> {
        let finance = self.front_is_finance(screen).await;
        crate::guard::check_submit(&self.config.guard, screen, finance)?;
        self.rules_judge(screen, true).await
    }

    /// Before text is typed.
    async fn guard_typing(&mut self, screen: &Screen) -> Res<()> {
        let finance = self.front_is_finance(screen).await;
        crate::guard::check_typing(&self.config.guard, finance)?;
        self.rules_judge(screen, false).await
    }
}
