//! Touch and button wire sequences and the rule for sending a gesture again
//! (device-protocol.md §10.3–10.5, §10.8), independent of how the reports
//! reach the phone, so they can be checked against a fake writer.

use std::time::Duration;

use async_trait::async_trait;
use idevice::core_device::{
    TOUCHSCREEN_STATE_CONTACT, TOUCHSCREEN_STATE_RELEASE, TouchscreenContact, build_multitouch_report,
    build_touchscreen_report,
};
use tokio::time::{Instant, sleep_until};

use crate::model::display::Canvas;
use crate::model::gesture::{Gesture, PinchPlan};
use crate::reply::{Fail, Res, may_have_gone_out};

/// Least time between a release and the next touch.
pub const TOUCH_GAP: Duration = Duration::from_millis(150);
/// Settle after the last release before the touch connection is closed.
pub const CLOSE_SETTLE: Duration = Duration::from_millis(300);
/// How long held fingers may take to lift when a session is given up.
pub const LIFT_LIMIT: Duration = Duration::from_secs(2);

/// Where touch and button reports go.
#[async_trait]
pub trait Wire: Send {
    async fn report(&mut self, service: u64, bytes: Vec<u8>) -> Result<(), String>;
    async fn button(&mut self, page: u16, usage: u16, down: bool) -> Result<(), String>;
}

/// Two fingers that are down until a lift goes through.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    pub service: u64,
    pub contacts: [TouchscreenContact; 2],
}

/// Per-session touch state: reports written, the last release, held fingers or buttons.
#[derive(Debug, Default)]
pub struct Toucher {
    pub sent: u64,
    pub last_release: Option<Instant>,
    pub held: Option<Held>,
    pub held_touch: Option<(u64, (u16, u16))>,
    pub held_button: Option<(u16, u16)>,
}

fn lifted(contacts: [TouchscreenContact; 2]) -> [TouchscreenContact; 2] {
    contacts.map(|c| TouchscreenContact { touching: false, ..c })
}

const PAUSE_POLL: Duration = Duration::from_millis(25);

pub(super) fn may_have_sent(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("timed out") || lower.contains(crate::codes::TIMEOUT) || lower.contains("no answer")
}

async fn sleep_until_checked(deadline: Instant, check: &(dyn Fn() -> Res<()> + Sync)) -> Res<()> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return check();
        }
        sleep_until((now + PAUSE_POLL).min(deadline)).await;
        check()?;
    }
}

pub(super) async fn sleep_checked(duration: Duration, check: &(dyn Fn() -> Res<()> + Sync)) -> Res<()> {
    sleep_until_checked(Instant::now() + duration, check).await
}

impl Toucher {
    async fn write(&mut self, wire: &mut dyn Wire, service: u64, bytes: Vec<u8>) -> Result<(), String> {
        match wire.report(service, bytes).await {
            Ok(()) => {
                self.sent += 1;
                Ok(())
            }
            Err(e) => {
                if may_have_sent(&e) {
                    self.sent += 1;
                }
                Err(e)
            }
        }
    }

    async fn contact(&mut self, wire: &mut dyn Wire, service: u64, (x, y): (u16, u16)) -> Result<(), String> {
        self.held_touch = Some((service, (x, y)));
        self.write(wire, service, build_touchscreen_report(TOUCHSCREEN_STATE_CONTACT, x, y, None)).await
    }

    async fn release(&mut self, wire: &mut dyn Wire, service: u64, (x, y): (u16, u16)) -> Result<(), String> {
        let r = self.write(wire, service, build_touchscreen_report(TOUCHSCREEN_STATE_RELEASE, x, y, None)).await;
        self.last_release = Some(Instant::now());
        if r.is_ok() {
            self.held_touch = None;
        }
        r
    }

    /// The primer: a finger up far away, which presses nothing.
    pub async fn prime(&mut self, wire: &mut dyn Wire, service: u64) -> Result<(), String> {
        wire.report(service, build_touchscreen_report(TOUCHSCREEN_STATE_RELEASE, 65535, 65535, None)).await
    }

    /// Wait out the touch gap after the previous release.
    pub async fn gap(&self) {
        if let Some(at) = self.last_release {
            sleep_until(at + TOUCH_GAP).await;
        }
    }

    async fn gap_checked(&self, check: &(dyn Fn() -> Res<()> + Sync)) -> Res<()> {
        match self.last_release {
            Some(at) => sleep_until_checked(at + TOUCH_GAP, check).await,
            None => check(),
        }
    }

    /// Wait until the close settle after the last release has passed.
    pub async fn settle(&self) {
        if let Some(at) = self.last_release {
            sleep_until(at + CLOSE_SETTLE).await;
        }
    }

    /// Send one gesture's reports. A button goes through `wire.button`.
    #[cfg(test)]
    pub async fn run(&mut self, wire: &mut dyn Wire, service: u64, gesture: &Gesture) -> Result<(), String> {
        match self.run_checked(wire, service, gesture, &|| Ok(())).await {
            Ok(()) => Ok(()),
            Err(Attempt::Failed { error, .. }) => Err(error),
            Err(Attempt::Refused(f)) => Err(f.message),
        }
    }

    /// Send one gesture's reports, running `before_input` after waits and right
    /// before each new hardware contact/press leaves. Once a finger or button is
    /// pressed, its release always runs.
    pub async fn run_checked(
        &mut self,
        wire: &mut dyn Wire,
        service: u64,
        gesture: &Gesture,
        before_input: &(dyn Fn() -> Res<()> + Sync),
    ) -> Result<(), Attempt> {
        let before = self.sent;
        let map_err = |sent: u64, error: String| Attempt::Failed { sent: sent > before, error };
        match gesture {
            Gesture::Tap { on, at, hold_ms } => {
                self.gap_checked(before_input).await.map_err(Attempt::Refused)?;
                let p = on.to_report(*at);
                if let Err(e) = self.contact(wire, service, p).await {
                    return Err(map_err(self.sent, e));
                }
                let paused = sleep_checked(Duration::from_millis(*hold_ms), before_input).await.err();
                let released = self.release(wire, service, p).await;
                if let Some(f) = paused {
                    return Err(Attempt::Refused(f.after_input()));
                }
                released.map_err(|e| map_err(self.sent, e))
            }
            Gesture::DoubleTap { on, at } => {
                self.gap_checked(before_input).await.map_err(Attempt::Refused)?;
                let p = on.to_report(*at);
                if let Err(e) = self.contact(wire, service, p).await {
                    return Err(map_err(self.sent, e));
                }
                let paused1 = sleep_checked(Duration::from_millis(50), before_input).await.err();
                let rel1 = self.release(wire, service, p).await;
                if let Some(f) = paused1 {
                    return Err(Attempt::Refused(f.after_input()));
                }
                if let Err(e) = rel1 {
                    return Err(map_err(self.sent, e));
                }
                if let Err(f) = sleep_checked(Duration::from_millis(80), before_input).await {
                    return Err(Attempt::Refused(f.after_input()));
                }
                if let Err(e) = self.contact(wire, service, p).await {
                    return Err(map_err(self.sent, e));
                }
                let paused2 = sleep_checked(Duration::from_millis(50), before_input).await.err();
                let rel2 = self.release(wire, service, p).await;
                if let Some(f) = paused2 {
                    return Err(Attempt::Refused(f.after_input()));
                }
                rel2.map_err(|e| map_err(self.sent, e))
            }
            Gesture::Drag { on, from, to, duration_ms, flick } => {
                self.gap_checked(before_input).await.map_err(Attempt::Refused)?;
                let samples = crate::geometry::drag_samples(*from, *to, *duration_ms, *flick);
                self.drag_checked(wire, service, on, &samples, before_input, before).await
            }
            Gesture::Pinch { plan, .. } => {
                self.gap_checked(before_input).await.map_err(Attempt::Refused)?;
                self.pinch_checked(wire, service, plan, before_input, before).await
            }
            Gesture::Button { page, usage, hold_ms } => {
                before_input().map_err(Attempt::Refused)?;
                self.held_button = Some((*page, *usage));
                if let Err(e) = wire.button(*page, *usage, true).await {
                    if may_have_sent(&e) {
                        self.sent += 1;
                    }
                    return Err(map_err(self.sent, e));
                }
                self.sent += 1;
                let paused = sleep_checked(Duration::from_millis(*hold_ms), before_input).await.err();
                let released = wire.button(*page, *usage, false).await;
                if released.is_ok() {
                    self.held_button = None;
                    self.sent += 1;
                }
                if let Some(f) = paused {
                    return Err(Attempt::Refused(f.after_input()));
                }
                released.map_err(|e| map_err(self.sent, e))
            }
        }
    }

    /// Contact samples at their times, then always a release at the last
    /// point sent (also after a failed sample).
    #[cfg(test)]
    pub async fn drag(
        &mut self,
        wire: &mut dyn Wire,
        service: u64,
        on: &Canvas,
        samples: &[(f64, (f64, f64))],
    ) -> Result<(), String> {
        let before = self.sent;
        match self.drag_checked(wire, service, on, samples, &|| Ok(()), before).await {
            Ok(()) => Ok(()),
            Err(Attempt::Failed { error, .. }) => Err(error),
            Err(Attempt::Refused(f)) => Err(f.message),
        }
    }

    async fn drag_checked(
        &mut self,
        wire: &mut dyn Wire,
        service: u64,
        on: &Canvas,
        samples: &[(f64, (f64, f64))],
        before_input: &(dyn Fn() -> Res<()> + Sync),
        before: u64,
    ) -> Result<(), Attempt> {
        let start = Instant::now();
        let mut last: Option<(u16, u16)> = None;
        let mut failure = None;
        let mut paused = None;
        for (at_ms, point) in samples {
            if let Err(f) =
                sleep_until_checked(start + Duration::from_micros((at_ms.max(0.0) * 1000.0) as u64), before_input).await
            {
                paused = Some(if self.sent > before { f.after_input() } else { f });
                break;
            }
            let p = on.to_report(*point);
            last = Some(p);
            if let Err(e) = self.contact(wire, service, p).await {
                failure = Some(e);
                break;
            }
        }
        let released = match last {
            Some(p) => self.release(wire, service, p).await,
            None => Ok(()),
        };
        if let Some(f) = paused {
            return Err(Attempt::Refused(f));
        }
        match failure {
            Some(error) => Err(Attempt::Failed { sent: self.sent > before, error }),
            None => released.map_err(|error| Attempt::Failed { sent: self.sent > before, error }),
        }
    }

    /// The two-finger frames; once any frame may have gone out the pair is
    /// lifted, and remembered until the lift goes through.
    #[cfg(test)]
    pub async fn pinch(&mut self, wire: &mut dyn Wire, service: u64, plan: &PinchPlan) -> Result<(), String> {
        let before = self.sent;
        match self.pinch_checked(wire, service, plan, &|| Ok(()), before).await {
            Ok(()) => Ok(()),
            Err(Attempt::Failed { error, .. }) => Err(error),
            Err(Attempt::Refused(f)) => Err(f.message),
        }
    }

    async fn pinch_checked(
        &mut self,
        wire: &mut dyn Wire,
        service: u64,
        plan: &PinchPlan,
        before_input: &(dyn Fn() -> Res<()> + Sync),
        before: u64,
    ) -> Result<(), Attempt> {
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_micros((ms.max(0.0) * 1000.0) as u64);
        let mut failure = None;
        let mut paused = None;
        for frame in &plan.frames {
            if let Err(f) = sleep_until_checked(at(frame.at_ms), before_input).await {
                paused = Some(if self.sent > before { f.after_input() } else { f });
                break;
            }
            self.held = Some(Held { service, contacts: frame.contacts });
            let bytes = match build_multitouch_report(&frame.contacts, None) {
                Ok(b) => b,
                Err(e) => {
                    failure = Some(e.to_string());
                    break;
                }
            };
            if let Err(e) = self.write(wire, service, bytes).await {
                failure = Some(e);
                break;
            }
        }
        if failure.is_none()
            && paused.is_none()
            && let Err(f) = sleep_until_checked(at(plan.lift_ms), before_input).await
        {
            paused = Some(if self.sent > before { f.after_input() } else { f });
        }
        let lift = self.lift(wire).await;
        if let Some(f) = paused {
            return Err(Attempt::Refused(f));
        }
        match failure {
            Some(error) => Err(Attempt::Failed { sent: self.sent > before, error }),
            None => lift.map_err(|error| Attempt::Failed { sent: self.sent > before, error }),
        }
    }

    /// Lift any held fingers or release any held button.
    pub async fn lift(&mut self, wire: &mut dyn Wire) -> Result<(), String> {
        let mut first_err = None;
        if let Some(held) = self.held.clone() {
            let bytes = build_multitouch_report(&lifted(held.contacts), None).map_err(|e| e.to_string())?;
            let r = self.write(wire, held.service, bytes).await;
            self.last_release = Some(Instant::now());
            if r.is_ok() {
                self.held = None;
            } else if first_err.is_none() {
                first_err = r.err();
            }
        }
        if let Some((service, p)) = self.held_touch {
            let r = self.release(wire, service, p).await;
            if r.is_err() && first_err.is_none() {
                first_err = r.err();
            }
        }
        if let Some((page, usage)) = self.held_button {
            let r = wire.button(page, usage, false).await;
            if r.is_ok() {
                self.held_button = None;
                self.sent += 1;
            } else if first_err.is_none() {
                first_err = r.err();
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// One try at sending a gesture.
#[derive(Debug, Clone, PartialEq)]
pub enum Attempt {
    /// Refused before anything was written (display checks).
    Refused(Fail),
    /// Writing failed; `sent` says whether any report went out.
    Failed { sent: bool, error: String },
}

/// What sending needs from the phone.
#[async_trait]
pub trait Host: Send {
    /// Open the input session if needed.
    async fn ready(&mut self) -> Res<()>;
    async fn attempt(&mut self, gesture: &Gesture) -> Result<(), Attempt>;
    /// Give the session up (lift held fingers; its streams are stopped later).
    async fn abandon(&mut self);
}

fn failed(error: &str, sent: bool) -> Fail {
    let f = Fail::new(
        if sent { crate::reply::Outcome::Unknown } else { crate::reply::Outcome::NotSent },
        crate::codes::INPUT_FAILED,
        error.to_string(),
    );
    if sent { f.hint(may_have_gone_out()) } else { f }
}

/// Send a gesture; when nothing went out, once more on a new session
/// (device-protocol.md §10.8).
pub async fn send(host: &mut dyn Host, gesture: &Gesture) -> Res<()> {
    host.ready().await?;
    let error = match host.attempt(gesture).await {
        Ok(()) => return Ok(()),
        Err(Attempt::Refused(f)) => {
            if f.outcome != crate::reply::Outcome::NotSent {
                host.abandon().await;
            }
            return Err(f);
        }
        Err(Attempt::Failed { sent: true, error }) => {
            host.abandon().await;
            return Err(failed(&error, true));
        }
        Err(Attempt::Failed { sent: false, error }) => error,
    };
    host.abandon().await;
    crate::log::line(&format!("input connection was closed ({error}); sending again on a new session"));
    host.ready().await?;
    match host.attempt(gesture).await {
        Ok(()) => Ok(()),
        Err(Attempt::Refused(f)) => {
            if f.outcome != crate::reply::Outcome::NotSent {
                host.abandon().await;
            }
            Err(f)
        }
        Err(Attempt::Failed { sent, error }) => {
            host.abandon().await;
            Err(failed(&error, sent))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::aim::MAIN_TOUCHSCREEN;
    use super::super::keyboard::{KeyWire, key_steps, press_steps};
    use super::*;
    use crate::model::gesture::{KeyCombo, PinchFrame};

    #[derive(Default)]
    struct Fake {
        out: Vec<(u64, Vec<u8>, Instant)>,
        /// Fail the n-th write (0-based) and every one after it until cleared.
        fail_from: Option<usize>,
        fail_once_at: Option<usize>,
        writes: usize,
    }

    #[async_trait]
    impl Wire for Fake {
        async fn report(&mut self, service: u64, bytes: Vec<u8>) -> Result<(), String> {
            let n = self.writes;
            self.writes += 1;
            if self.fail_from.is_some_and(|f| n >= f) || self.fail_once_at == Some(n) {
                return Err("connection reset by peer".into());
            }
            self.out.push((service, bytes, Instant::now()));
            Ok(())
        }
        async fn button(&mut self, _page: u16, _usage: u16, _down: bool) -> Result<(), String> {
            Ok(())
        }
    }

    fn xy(r: &[u8]) -> (u8, u16, u16) {
        (r[3], u16::from_le_bytes([r[4], r[5]]), u16::from_le_bytes([r[6], r[7]]))
    }

    #[tokio::test(start_paused = true)]
    async fn drag_samples_go_out_in_time_and_end_with_a_release() {
        let mut fake = Fake::default();
        let mut t = Toucher::default();
        let on = Canvas::plain(100.0, 200.0);
        let samples: Vec<(f64, (f64, f64))> =
            (0..=4).map(|i| (i as f64 * 25.0, (50.0, 200.0 - i as f64 * 25.0))).collect();
        let started = Instant::now();
        t.drag(&mut fake, MAIN_TOUCHSCREEN, &on, &samples).await.unwrap();
        assert_eq!(fake.out.len(), 6);
        assert!(fake.out.iter().all(|(s, b, _)| *s == 257 && b.len() == 58 && b[0] == 0x09));
        for (i, (_, b, at)) in fake.out.iter().take(5).enumerate() {
            assert_eq!(xy(b).0, TOUCHSCREEN_STATE_CONTACT);
            assert_eq!(*at - started, Duration::from_millis(25 * i as u64));
        }
        let (state, x, y) = xy(&fake.out[5].1);
        assert_eq!((state, x, y), (TOUCHSCREEN_STATE_RELEASE, 32768, 32768));
        assert_eq!(t.sent, 6);

        // A failing sample still sends a release at the last point sent.
        let mut fake = Fake { fail_once_at: Some(2), ..Default::default() };
        let mut t = Toucher::default();
        assert!(t.drag(&mut fake, 257, &on, &samples).await.is_err());
        let last = fake.out.last().unwrap();
        assert_eq!(xy(&last.1), (TOUCHSCREEN_STATE_RELEASE, 32768, norm(150.0, 200.0)));
    }

    fn norm(v: f64, e: f64) -> u16 {
        crate::model::display::norm(v, e)
    }

    #[tokio::test(start_paused = true)]
    async fn taps_wait_for_the_gap_and_double_taps_keep_their_rhythm() {
        let mut fake = Fake::default();
        let mut t = Toucher::default();
        let on = Canvas::plain(100.0, 100.0);
        t.run(&mut fake, 257, &Gesture::Tap { on: on.clone(), at: (50.0, 50.0), hold_ms: 50 }).await.unwrap();
        t.run(&mut fake, 257, &Gesture::DoubleTap { on, at: (10.0, 10.0) }).await.unwrap();
        let times: Vec<Instant> = fake.out.iter().map(|o| o.2).collect();
        assert_eq!(times[1] - times[0], Duration::from_millis(50));
        assert_eq!(times[2] - times[1], TOUCH_GAP);
        assert_eq!(times[3] - times[2], Duration::from_millis(50));
        assert_eq!(times[4] - times[3], Duration::from_millis(80));
        assert_eq!(times[5] - times[4], Duration::from_millis(50));
    }

    fn contact(identity: u8, x: u16, y: u16) -> TouchscreenContact {
        TouchscreenContact { identity, touching: true, x, y }
    }

    fn plan() -> PinchPlan {
        let frames = (0..4)
            .map(|i| PinchFrame {
                at_ms: [0.0, 40.0, 100.0, 160.0][i],
                contacts: [contact(0, 100 + i as u16, 100), contact(1, 200, 200)],
            })
            .collect();
        PinchPlan { frames, lift_ms: 160.0 }
    }

    #[tokio::test(start_paused = true)]
    async fn pinch_frames_carry_both_fingers_and_a_failing_frame_still_lifts() {
        let mut fake = Fake::default();
        let mut t = Toucher::default();
        let started = Instant::now();
        t.pinch(&mut fake, 258, &plan()).await.unwrap();
        assert_eq!(fake.out.len(), 5);
        assert_eq!(fake.out[1].2 - started, Duration::from_millis(40));
        assert_eq!(fake.out[4].2 - started, Duration::from_millis(160));
        assert!(fake.out.iter().all(|o| o.0 == 258));
        assert!(t.held.is_none());

        let mut fake = Fake { fail_once_at: Some(2), ..Default::default() };
        let mut t = Toucher::default();
        assert!(t.pinch(&mut fake, 258, &plan()).await.is_err());
        // Frames 0 and 1, then the lift (frame 2 failed).
        assert_eq!(fake.out.len(), 3);
        assert!(t.held.is_none());

        // A lift that does not go through is remembered for the close.
        let mut fake = Fake { fail_from: Some(1), ..Default::default() };
        let mut t = Toucher::default();
        assert!(t.pinch(&mut fake, 258, &plan()).await.is_err());
        assert!(t.held.is_some());
        fake.fail_from = None;
        t.lift(&mut fake).await.unwrap();
        assert!(t.held.is_none());
    }

    struct FakeHost {
        attempts: Vec<Result<(), Attempt>>,
        readies: usize,
        abandons: usize,
        tried: usize,
    }

    #[async_trait]
    impl Host for FakeHost {
        async fn ready(&mut self) -> Res<()> {
            self.readies += 1;
            Ok(())
        }
        async fn attempt(&mut self, _g: &Gesture) -> Result<(), Attempt> {
            self.tried += 1;
            self.attempts.remove(0)
        }
        async fn abandon(&mut self) {
            self.abandons += 1;
        }
    }

    // device-protocol.md acceptance 22.
    #[tokio::test]
    async fn only_a_gesture_that_sent_nothing_is_sent_again() {
        let g = Gesture::Button { page: 0x0C, usage: 0x40, hold_ms: 80 };
        let mut h = FakeHost {
            attempts: vec![Err(Attempt::Failed { sent: false, error: "connection reset".into() }), Ok(())],
            readies: 0,
            abandons: 0,
            tried: 0,
        };
        send(&mut h, &g).await.unwrap();
        assert_eq!((h.tried, h.readies, h.abandons), (2, 2, 1));

        let mut h = FakeHost {
            attempts: vec![Err(Attempt::Failed { sent: true, error: "broken pipe".into() })],
            readies: 0,
            abandons: 0,
            tried: 0,
        };
        let e = send(&mut h, &g).await.unwrap_err();
        assert_eq!((e.code.as_str(), e.outcome), ("input_failed", crate::reply::Outcome::Unknown));
        assert!(e.hint.as_ref().unwrap().contains("ifa read"));
        assert_eq!(h.tried, 1);

        let refused = Fail::not_sent("display_changed", "x");
        let mut h =
            FakeHost { attempts: vec![Err(Attempt::Refused(refused.clone()))], readies: 0, abandons: 0, tried: 0 };
        assert_eq!(send(&mut h, &g).await.unwrap_err(), refused);
        assert_eq!(h.abandons, 0);
    }

    // A resend through a real toucher: the first write fails before any
    // report went out, the second session sends the whole tap.
    #[tokio::test(start_paused = true)]
    async fn the_resend_rule_counts_written_reports() {
        struct Phoneish {
            wire: Fake,
            toucher: Toucher,
            sessions: usize,
        }
        #[async_trait]
        impl Host for Phoneish {
            async fn ready(&mut self) -> Res<()> {
                self.sessions += 1;
                Ok(())
            }
            async fn attempt(&mut self, g: &Gesture) -> Result<(), Attempt> {
                let before = self.toucher.sent;
                self.toucher
                    .run(&mut self.wire, 257, g)
                    .await
                    .map_err(|error| Attempt::Failed { sent: self.toucher.sent > before, error })
            }
            async fn abandon(&mut self) {
                self.toucher = Toucher::default();
            }
        }
        let tap = Gesture::Tap { on: Canvas::plain(10.0, 10.0), at: (5.0, 5.0), hold_ms: 50 };
        let mut p = Phoneish {
            wire: Fake { fail_once_at: Some(0), ..Default::default() },
            toucher: Toucher::default(),
            sessions: 0,
        };
        send(&mut p, &tap).await.unwrap();
        assert_eq!(p.sessions, 2);
        assert_eq!(p.wire.out.len(), 2);

        let mut p = Phoneish {
            wire: Fake { fail_once_at: Some(1), ..Default::default() },
            toucher: Toucher::default(),
            sessions: 0,
        };
        let e = send(&mut p, &tap).await.unwrap_err();
        assert_eq!(e.outcome, crate::reply::Outcome::Unknown);
        assert_eq!(p.sessions, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn run_checked_blocks_second_tap_paused_during_touch_gap() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut wire = Fake::default();
        let mut toucher = Toucher::default();
        let tap = Gesture::Tap { on: Canvas::plain(10.0, 10.0), at: (5.0, 5.0), hold_ms: 50 };
        let paused = Arc::new(AtomicBool::new(false));
        let check_flag = paused.clone();
        let check = move || {
            if check_flag.load(Ordering::SeqCst) {
                Err(Fail::not_sent(crate::codes::PAUSED_FOR_HUMAN, "paused during touch gap"))
            } else {
                Ok(())
            }
        };

        toucher.run_checked(&mut wire, 257, &tap, &check).await.unwrap();
        assert_eq!(wire.out.len(), 2);

        let flip = paused.clone();
        let flipper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            flip.store(true, Ordering::SeqCst);
        });
        let err = toucher.run_checked(&mut wire, 257, &tap, &check).await.unwrap_err();
        flipper.await.unwrap();
        match err {
            Attempt::Refused(f) => {
                assert_eq!(f.code, crate::codes::PAUSED_FOR_HUMAN);
                assert_eq!(f.outcome, crate::reply::Outcome::NotSent);
            }
            other => panic!("expected Refused(PAUSED_FOR_HUMAN), got {other:?}"),
        }
        assert_eq!(wire.out.len(), 2, "no touch report may leave after pause during TOUCH_GAP");
    }

    #[tokio::test(start_paused = true)]
    async fn mid_gesture_pause_blocks_double_tap_drag_pinch_and_keys() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let make_check = |flag: Arc<AtomicBool>| {
            move || {
                if flag.load(Ordering::SeqCst) {
                    Err(Fail::not_sent(crate::codes::PAUSED_FOR_HUMAN, "paused mid gesture"))
                } else {
                    Ok(())
                }
            }
        };

        // 1. DoubleTap paused at 70ms (between tap 1 release and tap 2 contact at 130ms).
        let paused = Arc::new(AtomicBool::new(false));
        let check = make_check(paused.clone());
        let mut wire = Fake::default();
        let mut toucher = Toucher::default();
        let dt = Gesture::DoubleTap { on: Canvas::plain(10.0, 10.0), at: (5.0, 5.0) };
        let flip = paused.clone();
        let flipper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(70)).await;
            flip.store(true, Ordering::SeqCst);
        });
        let err = toucher.run_checked(&mut wire, 257, &dt, &check).await.unwrap_err();
        flipper.await.unwrap();
        assert!(
            matches!(err, Attempt::Refused(ref f) if f.code == crate::codes::PAUSED_FOR_HUMAN && f.outcome == crate::reply::Outcome::Unknown)
        );
        assert_eq!(wire.out.len(), 2, "only tap 1 down+up should be sent, never tap 2");

        // 2. Drag paused at 70ms stops subsequent contacts and still lifts the finger.
        let paused = Arc::new(AtomicBool::new(false));
        let check = make_check(paused.clone());
        let mut wire = Fake::default();
        let mut toucher = Toucher::default();
        let drag = Gesture::Drag {
            on: Canvas::plain(400.0, 800.0),
            from: (200.0, 600.0),
            to: (200.0, 200.0),
            duration_ms: 200,
            flick: false,
        };
        let flip = paused.clone();
        let flipper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(70)).await;
            flip.store(true, Ordering::SeqCst);
        });
        let err = toucher.run_checked(&mut wire, 257, &drag, &check).await.unwrap_err();
        flipper.await.unwrap();
        assert!(
            matches!(err, Attempt::Refused(ref f) if f.code == crate::codes::PAUSED_FOR_HUMAN && f.outcome == crate::reply::Outcome::Unknown)
        );
        let full_samples = crate::geometry::drag_samples((200.0, 600.0), (200.0, 200.0), 200, false).len();
        assert!(wire.out.len() < full_samples, "drag must stop early on pause");
        assert_eq!(
            xy(&wire.out.last().unwrap().1).0,
            TOUCHSCREEN_STATE_RELEASE,
            "drag must still send release on pause"
        );

        // 3. Pinch paused at 70ms stops remaining frames (100ms, 160ms) and lifts held fingers.
        let paused = Arc::new(AtomicBool::new(false));
        let check = make_check(paused.clone());
        let mut wire = Fake::default();
        let mut toucher = Toucher::default();
        let pinch = Gesture::Pinch { on: Canvas::plain(400.0, 800.0), plan: plan() };
        let flip = paused.clone();
        let flipper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(70)).await;
            flip.store(true, Ordering::SeqCst);
        });
        let err = toucher.run_checked(&mut wire, 257, &pinch, &check).await.unwrap_err();
        flipper.await.unwrap();
        assert!(
            matches!(err, Attempt::Refused(ref f) if f.code == crate::codes::PAUSED_FOR_HUMAN && f.outcome == crate::reply::Outcome::Unknown)
        );
        assert_eq!(wire.out.len(), 3, "frames at 0ms and 40ms + immediate lift only");
        assert!(toucher.held.is_none(), "held pinch fingers must be lifted");

        // 4. Clear+paste key sequence paused at 70ms stops before backspace and Cmd+V.
        #[derive(Default)]
        struct FakeKeyWire(Vec<Option<u8>>);
        #[async_trait]
        impl KeyWire for FakeKeyWire {
            async fn key_down(&mut self, usage: u8) -> Result<(), String> {
                self.0.push(Some(usage));
                Ok(())
            }
            async fn all_up(&mut self) -> Result<(), String> {
                self.0.push(None);
                Ok(())
            }
        }
        let paused = Arc::new(AtomicBool::new(false));
        let check = make_check(paused.clone());
        let mut kw = FakeKeyWire::default();
        let combos = [
            KeyCombo { usage: 0x04, modifiers: [Some(0xE3), None, None, None] },
            KeyCombo::plain(0x2A),
            KeyCombo { usage: 0x19, modifiers: [Some(0xE3), None, None, None] },
        ];
        let steps = key_steps(&combos).unwrap();
        let flip = paused.clone();
        let flipper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(70)).await;
            flip.store(true, Ordering::SeqCst);
        });
        let err = press_steps(&mut kw, &steps, &check).await.unwrap_err();
        flipper.await.unwrap();
        assert_eq!(err.code, crate::codes::PAUSED_FOR_HUMAN);
        assert_eq!(err.outcome, crate::reply::Outcome::Unknown);
        assert_eq!(kw.0, vec![Some(0xE3), Some(0x04), None], "backspace and Cmd+V must not fire");
    }

    #[tokio::test(start_paused = true)]
    async fn lift_releases_single_touch_and_button_after_cancellation() {
        // 1. Long press cancelled after 1s leaves held_touch tracked; lift() sends release.
        let mut wire = Fake::default();
        let mut toucher = Toucher::default();
        let hold = Gesture::Tap { on: Canvas::plain(100.0, 100.0), at: (50.0, 50.0), hold_ms: 2000 };
        let timed =
            tokio::time::timeout(Duration::from_secs(1), toucher.run_checked(&mut wire, 257, &hold, &|| Ok(()))).await;
        assert!(timed.is_err(), "long press should have timed out while held");
        assert_eq!(wire.out.len(), 1);
        assert_eq!(xy(&wire.out[0].1).0, TOUCHSCREEN_STATE_CONTACT);
        assert!(toucher.held_touch.is_some());
        toucher.lift(&mut wire).await.unwrap();
        assert!(toucher.held_touch.is_none());
        assert_eq!(wire.out.len(), 2);
        assert_eq!(xy(&wire.out[1].1).0, TOUCHSCREEN_STATE_RELEASE);

        // 2. Button press cancelled after 100ms leaves held_button tracked; lift() sends button up.
        #[derive(Default)]
        struct BtnWire(Vec<(u16, u16, bool)>);
        #[async_trait]
        impl Wire for BtnWire {
            async fn report(&mut self, _service: u64, _bytes: Vec<u8>) -> Result<(), String> {
                Ok(())
            }
            async fn button(&mut self, page: u16, usage: u16, down: bool) -> Result<(), String> {
                self.0.push((page, usage, down));
                Ok(())
            }
        }
        let mut bwire = BtnWire::default();
        let mut btoucher = Toucher::default();
        let btn = Gesture::Button { page: 12, usage: 0xE9, hold_ms: 200 };
        let timed_b =
            tokio::time::timeout(Duration::from_millis(100), btoucher.run_checked(&mut bwire, 0, &btn, &|| Ok(())))
                .await;
        assert!(timed_b.is_err());
        assert_eq!(bwire.0, vec![(12, 0xE9, true)]);
        assert!(btoucher.held_button.is_some());
        btoucher.lift(&mut bwire).await.unwrap();
        assert!(btoucher.held_button.is_none());
        assert_eq!(bwire.0, vec![(12, 0xE9, true), (12, 0xE9, false)]);
    }

    #[tokio::test(start_paused = true)]
    async fn first_write_timeout_counts_as_sent_without_retrying() {
        #[derive(Default)]
        struct TimeoutWire {
            reports: usize,
            buttons: usize,
            lifted_reports: usize,
            lifted_buttons: usize,
            timeout_first: bool,
        }
        #[async_trait]
        impl Wire for TimeoutWire {
            async fn report(&mut self, _service: u64, bytes: Vec<u8>) -> Result<(), String> {
                if xy(&bytes).0 == TOUCHSCREEN_STATE_RELEASE {
                    self.lifted_reports += 1;
                    return Ok(());
                }
                self.reports += 1;
                if self.timeout_first {
                    self.timeout_first = false;
                    return Err("timed out after 5000 ms".into());
                }
                Ok(())
            }
            async fn button(&mut self, _page: u16, _usage: u16, down: bool) -> Result<(), String> {
                if !down {
                    self.lifted_buttons += 1;
                    return Ok(());
                }
                self.buttons += 1;
                if self.timeout_first {
                    self.timeout_first = false;
                    return Err("timed out after 5000 ms".into());
                }
                Ok(())
            }
        }
        struct HostWithWire {
            wire: TimeoutWire,
            toucher: Toucher,
            readies: usize,
        }
        #[async_trait]
        impl Host for HostWithWire {
            async fn ready(&mut self) -> Res<()> {
                self.readies += 1;
                Ok(())
            }
            async fn attempt(&mut self, g: &Gesture) -> Result<(), Attempt> {
                self.toucher.run_checked(&mut self.wire, 257, g, &|| Ok(())).await
            }
            async fn abandon(&mut self) {
                let _ = self.toucher.lift(&mut self.wire).await;
                self.toucher = Toucher::default();
            }
        }

        let tap = Gesture::Tap { on: Canvas::plain(10.0, 10.0), at: (5.0, 5.0), hold_ms: 50 };
        let mut h = HostWithWire {
            wire: TimeoutWire { timeout_first: true, ..Default::default() },
            toucher: Toucher::default(),
            readies: 0,
        };
        let err = send(&mut h, &tap).await.unwrap_err();
        assert_eq!(err.outcome, crate::reply::Outcome::Unknown);
        assert_eq!(h.readies, 1, "timed-out first touch must not retry");
        assert_eq!(h.wire.reports, 1);
        assert_eq!(h.wire.lifted_reports, 1, "abandon must still lift timed-out touch");

        let btn = Gesture::Button { page: 12, usage: 0xE9, hold_ms: 80 };
        let mut hb = HostWithWire {
            wire: TimeoutWire { timeout_first: true, ..Default::default() },
            toucher: Toucher::default(),
            readies: 0,
        };
        let err_b = send(&mut hb, &btn).await.unwrap_err();
        assert_eq!(err_b.outcome, crate::reply::Outcome::Unknown);
        assert_eq!(hb.readies, 1, "timed-out first button must not retry");
        assert_eq!(hb.wire.buttons, 1);
        assert_eq!(hb.wire.lifted_buttons, 1, "abandon must still release timed-out button");

        struct TimeoutKeyWire;
        #[async_trait]
        impl KeyWire for TimeoutKeyWire {
            async fn key_down(&mut self, _usage: u8) -> Result<(), String> {
                Err("timed out after 5000 ms".into())
            }
            async fn all_up(&mut self) -> Result<(), String> {
                Ok(())
            }
        }
        let steps = key_steps(&[KeyCombo::plain(0x04)]).unwrap();
        let err_k = press_steps(&mut TimeoutKeyWire, &steps, &|| Ok(())).await.unwrap_err();
        assert_eq!(err_k.outcome, crate::reply::Outcome::Unknown);
    }

    #[tokio::test(start_paused = true)]
    async fn long_press_releases_promptly_when_paused_mid_hold() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut wire = Fake::default();
        let mut toucher = Toucher::default();
        let paused = Arc::new(AtomicBool::new(false));
        let flag = paused.clone();
        let check = move || {
            if flag.load(Ordering::SeqCst) {
                Err(Fail::not_sent(crate::codes::PAUSED_FOR_HUMAN, "paused during hold"))
            } else {
                Ok(())
            }
        };
        let started = Instant::now();
        let flip = paused.clone();
        let flipper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flip.store(true, Ordering::SeqCst);
        });
        let hold = Gesture::Tap { on: Canvas::plain(100.0, 100.0), at: (50.0, 50.0), hold_ms: 60_000 };
        let err = toucher.run_checked(&mut wire, 257, &hold, &check).await.unwrap_err();
        flipper.await.unwrap();
        assert!(
            matches!(err, Attempt::Refused(ref f) if f.code == crate::codes::PAUSED_FOR_HUMAN && f.outcome == crate::reply::Outcome::Unknown)
        );
        assert_eq!(wire.out.len(), 2, "contact and immediate release must both be sent");
        assert_eq!(xy(&wire.out[1].1).0, TOUCHSCREEN_STATE_RELEASE);
        let release_at = wire.out[1].2 - started;
        assert!(
            release_at <= Duration::from_millis(150),
            "60s long press must release promptly after pause at 100ms, got {release_at:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn paused_gesture_with_failed_release_still_abandons_and_lifts() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FailFirstReleaseHost {
            wire: Fake,
            toucher: Toucher,
            paused: Arc<AtomicBool>,
            abandons: usize,
        }
        #[async_trait]
        impl Host for FailFirstReleaseHost {
            async fn ready(&mut self) -> Res<()> {
                Ok(())
            }
            async fn attempt(&mut self, g: &Gesture) -> Result<(), Attempt> {
                let flag = self.paused.clone();
                let check = move || {
                    if flag.load(Ordering::SeqCst) {
                        Err(Fail::not_sent(crate::codes::PAUSED_FOR_HUMAN, "paused mid hold"))
                    } else {
                        Ok(())
                    }
                };
                self.toucher.run_checked(&mut self.wire, 257, g, &check).await
            }
            async fn abandon(&mut self) {
                self.abandons += 1;
                let _ = self.toucher.lift(&mut self.wire).await;
            }
        }

        let paused = Arc::new(AtomicBool::new(false));
        let flip = paused.clone();
        let flipper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            flip.store(true, Ordering::SeqCst);
        });
        let mut host = FailFirstReleaseHost {
            // Write 0 = contact (succeeds), Write 1 = first release (fails), Write 2 = lift release (succeeds).
            wire: Fake { fail_once_at: Some(1), ..Default::default() },
            toucher: Toucher::default(),
            paused,
            abandons: 0,
        };
        let hold = Gesture::Tap { on: Canvas::plain(100.0, 100.0), at: (50.0, 50.0), hold_ms: 500 };
        let err = send(&mut host, &hold).await.unwrap_err();
        flipper.await.unwrap();
        assert_eq!(err.code, crate::codes::PAUSED_FOR_HUMAN);
        assert_eq!(err.outcome, crate::reply::Outcome::Unknown);
        assert_eq!(host.abandons, 1, "must abandon session when pause happens after input");
        assert!(host.toucher.held_touch.is_none(), "lift in abandon must release stuck finger");
        assert_eq!(host.wire.out.len(), 2);
        assert_eq!(xy(&host.wire.out[1].1).0, TOUCHSCREEN_STATE_RELEASE);

        // P1-29: drag where sample 2 contact and inline release both fail still keeps held_touch so lift() releases it.
        let mut wire_d = Fake { fail_from: Some(1), ..Default::default() };
        let mut toucher_d = Toucher::default();
        let drag = Gesture::Drag {
            on: Canvas::plain(400.0, 800.0),
            from: (200.0, 600.0),
            to: (200.0, 200.0),
            duration_ms: 100,
            flick: false,
        };
        assert!(toucher_d.run_checked(&mut wire_d, 257, &drag, &|| Ok(())).await.is_err());
        assert!(
            toucher_d.held_touch.is_some(),
            "held_touch must remain set after failed sample + failed inline release"
        );
        wire_d.fail_from = None;
        toucher_d.lift(&mut wire_d).await.unwrap();
        assert!(toucher_d.held_touch.is_none());
        assert_eq!(xy(&wire_d.out.last().unwrap().1).0, TOUCHSCREEN_STATE_RELEASE);
    }
}
