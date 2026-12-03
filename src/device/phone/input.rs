//! Touch, button and key wire sequences (device-protocol.md §10.3–10.8),
//! independent of how the reports reach the phone, so they can be checked
//! against a fake writer.

use std::time::Duration;

use async_trait::async_trait;
use idevice::core_device::{
    DIGITIZER_SURFACE_MAIN_TOUCHSCREEN, TOUCHSCREEN_STATE_CONTACT, TOUCHSCREEN_STATE_RELEASE, TouchscreenContact,
    build_multitouch_report, build_touchscreen_report,
};
use tokio::time::{Instant, sleep, sleep_until};

use crate::i18n::t;
use crate::model::display::{ActiveDisplay, Canvas, Space};
use crate::model::gesture::{Gesture, PinchPlan};
use crate::reply::{Fail, Res};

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

/// Per-session touch state: reports written, the last release, held fingers.
#[derive(Debug, Default)]
pub struct Toucher {
    pub sent: u64,
    pub last_release: Option<Instant>,
    pub held: Option<Held>,
}

fn lifted(contacts: [TouchscreenContact; 2]) -> [TouchscreenContact; 2] {
    contacts.map(|c| TouchscreenContact { touching: false, ..c })
}

impl Toucher {
    async fn write(&mut self, wire: &mut dyn Wire, service: u64, bytes: Vec<u8>) -> Result<(), String> {
        wire.report(service, bytes).await?;
        self.sent += 1;
        Ok(())
    }

    async fn contact(&mut self, wire: &mut dyn Wire, service: u64, (x, y): (u16, u16)) -> Result<(), String> {
        self.write(wire, service, build_touchscreen_report(TOUCHSCREEN_STATE_CONTACT, x, y, None)).await
    }

    async fn release(&mut self, wire: &mut dyn Wire, service: u64, (x, y): (u16, u16)) -> Result<(), String> {
        let r = self.write(wire, service, build_touchscreen_report(TOUCHSCREEN_STATE_RELEASE, x, y, None)).await;
        self.last_release = Some(Instant::now());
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

    /// Wait until the close settle after the last release has passed.
    pub async fn settle(&self) {
        if let Some(at) = self.last_release {
            sleep_until(at + CLOSE_SETTLE).await;
        }
    }

    /// Send one gesture's reports. A button goes through `wire.button`.
    pub async fn run(&mut self, wire: &mut dyn Wire, service: u64, gesture: &Gesture) -> Result<(), String> {
        match gesture {
            Gesture::Tap { on, at, hold_ms } => {
                self.gap().await;
                let p = on.to_report(*at);
                self.contact(wire, service, p).await?;
                sleep(Duration::from_millis(*hold_ms)).await;
                self.release(wire, service, p).await
            }
            Gesture::DoubleTap { on, at } => {
                self.gap().await;
                let p = on.to_report(*at);
                self.contact(wire, service, p).await?;
                sleep(Duration::from_millis(50)).await;
                self.release(wire, service, p).await?;
                sleep(Duration::from_millis(80)).await;
                self.contact(wire, service, p).await?;
                sleep(Duration::from_millis(50)).await;
                self.release(wire, service, p).await
            }
            Gesture::Drag { on, from, to, duration_ms, flick } => {
                self.gap().await;
                let samples = crate::geometry::drag_samples(*from, *to, *duration_ms, *flick);
                self.drag(wire, service, on, &samples).await
            }
            Gesture::Pinch { plan, .. } => {
                self.gap().await;
                self.pinch(wire, service, plan).await
            }
            Gesture::Button { page, usage, hold_ms } => {
                wire.button(*page, *usage, true).await?;
                self.sent += 1;
                sleep(Duration::from_millis(*hold_ms)).await;
                wire.button(*page, *usage, false).await?;
                self.sent += 1;
                Ok(())
            }
        }
    }

    /// Contact samples at their times, then always a release at the last
    /// point sent (also after a failed sample).
    pub async fn drag(
        &mut self,
        wire: &mut dyn Wire,
        service: u64,
        on: &Canvas,
        samples: &[(f64, (f64, f64))],
    ) -> Result<(), String> {
        let start = Instant::now();
        let mut last: Option<(u16, u16)> = None;
        let mut failure = None;
        for (at_ms, point) in samples {
            sleep_until(start + Duration::from_micros((at_ms.max(0.0) * 1000.0) as u64)).await;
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
        match failure {
            Some(e) => Err(e),
            None => released,
        }
    }

    /// The two-finger frames; once any frame may have gone out the pair is
    /// lifted, and remembered until the lift goes through.
    pub async fn pinch(&mut self, wire: &mut dyn Wire, service: u64, plan: &PinchPlan) -> Result<(), String> {
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_micros((ms.max(0.0) * 1000.0) as u64);
        let mut failure = None;
        for frame in &plan.frames {
            sleep_until(at(frame.at_ms)).await;
            self.held = Some(Held { service, contacts: frame.contacts });
            let bytes = build_multitouch_report(&frame.contacts, None).map_err(|e| e.to_string())?;
            if let Err(e) = self.write(wire, service, bytes).await {
                failure = Some(e);
                break;
            }
        }
        if failure.is_none() {
            sleep_until(at(plan.lift_ms)).await;
        }
        let lift = self.lift(wire).await;
        match failure {
            Some(e) => Err(e),
            None => lift,
        }
    }

    /// Lift held fingers, if any.
    pub async fn lift(&mut self, wire: &mut dyn Wire) -> Result<(), String> {
        let Some(held) = self.held.clone() else { return Ok(()) };
        let bytes = build_multitouch_report(&lifted(held.contacts), None).map_err(|e| e.to_string())?;
        let r = self.write(wire, held.service, bytes).await;
        self.last_release = Some(Instant::now());
        if r.is_ok() {
            self.held = None;
        }
        r
    }
}

/// The touchscreen a HID product string names: `Some(uniqueId)` for
/// `CoreDevice touchscreen(<uniqueId>)` (`nil` stays as written).
pub fn touchscreen_of(product: &str) -> Option<String> {
    product.strip_prefix("CoreDevice touchscreen(")?.strip_suffix(')').map(str::to_string)
}

/// Whether the phone has several displays: the connection's own list when
/// it named touchscreens, else the saved count.
pub fn several(listed: Option<usize>, saved: usize) -> bool {
    match listed {
        Some(n) if n > 0 => n > 1,
        _ => saved > 1,
    }
}

pub(crate) fn display_unknown(why: &str) -> Fail {
    Fail::not_sent(crate::codes::DISPLAY_UNKNOWN, format!("the display in use is not known: {why}")).hint(t(
        "화면이 두 개인 이 폰에서 IFA가 활성 화면을 구분하지 못했습니다. 폰을 접거나 펴는 중일 수 있으니 잠깐 기다렸다가 다시 시도하세요.",
        "The active screen could not be identified on this two-display phone. It might be in the middle of folding or unfolding. Wait briefly, then retry.",
    ))
}

fn display_changed(read: &Canvas, now: &Canvas) -> Fail {
    Fail::not_sent(
        crate::codes::DISPLAY_CHANGED,
        format!("the screen was read as {} and is {} now", read.describe(), now.describe()),
    )
    .hint(t(
        "화면을 읽은 후 폰이 접혔거나 펴졌거나 회전했거나, 해당 읽기에서 사용 중인 화면을 확인하지 못해 아무것도 전송하지 않았습니다. `ifa read`로 새로 읽은 다음 다시 시도해 주세요.",
        "Nothing was sent because the phone was folded, unfolded or turned after the screen reading, or that reading could not determine which display was in use. Take a fresh reading with `ifa read`, then retry.",
    ))
}

/// On a phone with several displays: the touchscreen service of the display
/// in use, if the canvas the points came from is still that display
/// (device-protocol.md §10.7).
pub fn aim(touchscreens: &[(String, u64)], active: Result<ActiveDisplay, String>, on: &Canvas) -> Res<u64> {
    let active = active.map_err(|why| display_unknown(&why))?;
    let service = touchscreens
        .iter()
        .find(|(id, _)| *id == active.unique_id)
        .map(|(_, s)| *s)
        .ok_or_else(|| display_unknown(&format!("no touchscreen belongs to display {}", active.unique_id)))?;
    if !on.is_on(&active) {
        let size = if on.space == Space::Panel { active.panel } else { active.screen_size() };
        let now = Canvas { display: Some(active), size, space: on.space };
        return Err(display_changed(on, &now));
    }
    Ok(service)
}

/// The service of a one-display phone.
pub const MAIN_TOUCHSCREEN: u64 = DIGITIZER_SURFACE_MAIN_TOUCHSCREEN;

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

/// The hint for a failure after input may have gone out.
pub(crate) fn may_have_gone_out() -> String {
    t(
        "`ifa read`로 현재 화면부터 확인하고 같은 입력은 다시 보내지 마세요. 앞선 입력이 이미 전달됐을 수 있습니다.",
        "Check the screen with `ifa read` before doing anything else, and do not send the input again. It may already have gone through.",
    )
}

/// Send a gesture; when nothing went out, once more on a new session
/// (device-protocol.md §10.8).
pub async fn send(host: &mut dyn Host, gesture: &Gesture) -> Res<()> {
    host.ready().await?;
    let error = match host.attempt(gesture).await {
        Ok(()) => return Ok(()),
        Err(Attempt::Refused(f)) => return Err(f),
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
        Err(Attempt::Refused(f)) => Err(f),
        Err(Attempt::Failed { sent, error }) => {
            host.abandon().await;
            Err(failed(&error, sent))
        }
    }
}

/// Keyboard steps of one combo, after validation.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyStep {
    Down(u8),
    AllUp,
    Wait(u64),
}

/// The steps of a list of combos (§10.6): each modifier down with 20 ms
/// after it, the key down, 40 ms, everything up, 80 ms.
pub fn key_steps(combos: &[crate::model::gesture::KeyCombo]) -> Result<Vec<KeyStep>, String> {
    let mut steps = Vec::new();
    for c in combos {
        for u in c.mods().into_iter().chain([c.usage]) {
            idevice::core_device::KeyboardUsage::new(u16::from(u)).map_err(|e| format!("key usage {u:#04x}: {e}"))?;
        }
        for m in c.mods() {
            steps.push(KeyStep::Down(m));
            steps.push(KeyStep::Wait(20));
        }
        steps.push(KeyStep::Down(c.usage));
        steps.push(KeyStep::Wait(40));
        steps.push(KeyStep::AllUp);
        steps.push(KeyStep::Wait(80));
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::display::Rotation;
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

    const INNER_ID: &str = "123-456-789";
    const COVER_ID: &str = "987-654-321";

    fn display(id: &str, number: u8, panel: (f64, f64), rotation: Rotation) -> ActiveDisplay {
        ActiveDisplay { unique_id: id.into(), display_id: Some(number.into()), panel, rotation }
    }
    fn inner(rot: Rotation) -> ActiveDisplay {
        display(INNER_ID, 2, (669.0, 951.0), rot)
    }
    fn cover() -> ActiveDisplay {
        display(COVER_ID, 1, (466.0, 678.0), Rotation::R0)
    }
    fn canvas(d: ActiveDisplay) -> Canvas {
        Canvas { size: d.screen_size(), display: Some(d), space: Space::Screen }
    }

    // device-protocol.md acceptance 19 and 20.
    #[test]
    fn gestures_aim_at_the_display_in_use() {
        let services = [
            ("CoreDevice keyboard", 512),
            ("CoreDevice touchscreen(123-456-789)", 258),
            ("CoreDevice buttons", 1026),
            ("CoreDevice touchscreenGesture", 1281),
            ("CoreDevice touchscreen(987-654-321)", 257),
            ("CoreDevice avpCustom", 1280),
        ];
        let screens: Vec<(String, u64)> =
            services.iter().filter_map(|(product, service)| touchscreen_of(product).map(|id| (id, *service))).collect();
        assert_eq!(screens, [(INNER_ID.to_string(), 258), (COVER_ID.to_string(), 257)]);
        assert_eq!(touchscreen_of("CoreDevice touchscreen(nil)").as_deref(), Some("nil"));

        for (touchscreen_count, fallback_count, expected) in
            [(Some(screens.len()), 0, true), (Some(1), 2, false), (None, 0, false), (None, 2, true)]
        {
            assert_eq!(
                several(touchscreen_count, fallback_count),
                expected,
                "touchscreens={touchscreen_count:?}, fallback={fallback_count}"
            );
        }

        for (active, service) in [(inner(Rotation::R0), 258), (cover(), 257)] {
            let read = canvas(active.clone());
            assert_eq!(aim(&screens, Ok(active), &read).unwrap(), service);
        }

        let mut unlisted = cover();
        unlisted.unique_id = "000".into();
        let error = aim(&screens, Ok(unlisted.clone()), &canvas(unlisted)).unwrap_err();
        assert_eq!(error.code, "display_unknown");
        assert!(error.message.starts_with("the display in use is not known: "));
        assert!(!error.hint.unwrap().contains("doctor"));
        assert_eq!(aim(&[], Ok(cover()), &canvas(cover())).unwrap_err().code, "display_unknown");
        let error = aim(&screens, Err("folding".into()), &canvas(cover())).unwrap_err();
        assert_eq!(error.message, "the display in use is not known: folding");

        let changed = |read: Canvas, now: ActiveDisplay| aim(&screens, Ok(now), &read).unwrap_err();
        let unfolded = changed(canvas(cover()), inner(Rotation::R270));
        assert_eq!(unfolded.code, "display_changed");
        assert_eq!(unfolded.outcome, crate::reply::Outcome::NotSent);
        assert_eq!(
            unfolded.message,
            "the screen was read as 466x678 on display 987-654-321 turned rot0 and is 951x669 on display 123-456-789 turned rot270 now"
        );
        assert!(unfolded.hint.unwrap().contains("ifa read"));

        for earlier in [Rotation::R0, Rotation::R90] {
            let error = changed(canvas(inner(earlier)), inner(Rotation::R270));
            assert_eq!(error.code, "display_changed");
        }

        let mut same_id_other_geometry = inner(Rotation::R0);
        same_id_other_geometry.unique_id = COVER_ID.into();
        assert_eq!(changed(canvas(same_id_other_geometry), cover()).code, "display_changed");

        let unidentified = changed(Canvas::plain(466.0, 678.0), cover());
        assert!(unidentified.message.contains("on a display that was not known"));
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

    #[test]
    fn key_combos_become_timed_steps() {
        let cmd_v = KeyCombo { usage: 0x19, modifiers: [Some(0xE3), None, None, None] };
        let steps = key_steps(&[cmd_v, KeyCombo::plain(0x28)]).unwrap();
        assert_eq!(
            steps,
            vec![
                KeyStep::Down(0xE3),
                KeyStep::Wait(20),
                KeyStep::Down(0x19),
                KeyStep::Wait(40),
                KeyStep::AllUp,
                KeyStep::Wait(80),
                KeyStep::Down(0x28),
                KeyStep::Wait(40),
                KeyStep::AllUp,
                KeyStep::Wait(80),
            ]
        );
        assert!(key_steps(&[KeyCombo::plain(0x00)]).unwrap_err().starts_with("key usage 0x00: "));
    }
}
