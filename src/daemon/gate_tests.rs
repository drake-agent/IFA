//! The readiness gate around scripts and batches (attack cases A1, A2, A3,
//! A6, A7), run on the fake phone through the same calls the daemon makes.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::dispatch::scenario;
use super::*;
use crate::codes;
use crate::config::ScriptConfig;
use crate::device::fake::{Fake, el, screen};
use crate::device::session::Session;
use crate::model::link::Battery;
use crate::model::tree::Screen;
use crate::registry::Run;
use crate::reply::{Fields, Res, envelope};
use crate::script::Calls;

/// The daemon's calls over one fake phone.
struct Phone {
    ctx: Ctx,
    checks: usize,
}

/// The launched app (pid 1 on the fake's screens) comes to the front.
fn phone(fake: &Fake) -> Phone {
    fake.with(|s| s.launch_result = Ok(1));
    let config = Arc::new(Config::default());
    Phone { ctx: Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config)), checks: 0 }
}

#[async_trait]
impl Calls for Phone {
    async fn call(&mut self, cmd: &str, args: Value) -> Value {
        envelope(crate::registry::script_call(&mut self.ctx, cmd, args).await, 0)
    }
    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
        crate::ctx::front_apps(&mut self.ctx).await.map_err(|f| f.to_json(0))
    }
    async fn end_recording(&mut self, _reason: &str) -> Value {
        json!({})
    }
    async fn reset(&mut self, reason: &str) {
        self.ctx.session.reset(reason).await;
    }
    async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
        self.checks += 1;
        crate::ready::check(&mut self.ctx, deadline).await
    }
    fn check_pause(&self) -> Res<()> {
        self.ctx.session.check_pause()
    }
    fn session_inputs(&self) -> Option<u64> {
        Some(self.ctx.session.inputs())
    }
    fn begin_run(&mut self) {
        self.ctx.session.clear_request_state();
    }
    fn clipboard_unrestored(&self) -> bool {
        self.ctx.session.clipboard_unrestored()
    }
}

fn notes() -> Screen {
    screen("Notes", 402.0, 874.0, vec![el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0))])
}

fn alert() -> Screen {
    let mut s = notes();
    s.apps.insert(0, crate::model::tree::AppInfo { pid: 2, name: None, bundle_id: None });
    s
}

const SCRIPT: &str = r#"launch("com.example.notes"); tap("OK"); return 1"#;

fn script(extra: Value) -> (Run, Value) {
    let mut args = json!({"code": SCRIPT});
    args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    (Run::Script, args)
}

fn batch(extra: Value) -> (Run, Value) {
    let mut args = json!({"steps": [{"launch": "com.example.notes"}, {"tap": "OK"}]});
    args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    (Run::Batch, args)
}

fn far() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(900)
}

fn gate_on() -> ScriptConfig {
    ScriptConfig { check_ready: true, ..ScriptConfig::default() }
}

fn locked_and_low() -> Fake {
    let fake = Fake::showing(notes());
    fake.with(|s| {
        s.locked = Some(true);
        s.battery = Battery { level: Some(5), charging: Some(false) };
    });
    fake
}

fn sent(fake: &Fake) -> (usize, usize) {
    fake.with(|s| (s.launches.len(), s.gestures.len()))
}

/// A1: every entry point is refused before its launch, naming both rows at
/// the top level, not as a failed step.
#[tokio::test(start_paused = true)]
async fn the_gate_refuses_before_any_launch() {
    let asked = json!({"check_ready": true});
    let cases = [
        ("script", script(asked.clone()), ScriptConfig::default()),
        (
            "run (a script from a file)",
            (Run::Script, json!({"code": SCRIPT, "script": "notes.js", "check_ready": true})),
            ScriptConfig::default(),
        ),
        ("batch", batch(asked.clone()), ScriptConfig::default()),
        ("config key, script", script(json!({})), gate_on()),
        ("config key, batch", batch(json!({})), gate_on()),
    ];
    for (name, (run, args), config) in cases {
        let fake = locked_and_low();
        let mut p = phone(&fake);
        let f = scenario(run, args, &config, far(), &mut p).await.unwrap_err();
        assert_eq!(f.code, codes::PHONE_NOT_READY, "{name}: {}", f.message);
        assert_eq!(f.outcome, crate::reply::Outcome::NotSent, "{name}");
        assert!(f.message.contains("unlocked") && f.message.contains("battery"), "{name}: {}", f.message);
        let v = f.to_json(0);
        assert_eq!(v["failing"], json!(["unlocked", "battery"]), "{name}");
        assert!(v.get("step").is_none() && v.get("reason").is_none(), "{name}: {v}");
        assert_ne!(v["error"]["code"], codes::STEP_FAILED, "{name}");
        assert_eq!(sent(&fake), (0, 0), "{name}");
        assert_eq!(p.checks, 1, "{name}");
    }
}

/// A1, A7: the caller's false wins over the config; true or the config key
/// with only ok and unknown rows lets the run go. Scripts run on their own
/// thread, so these tests use real time.
#[tokio::test]
async fn the_gate_lets_ready_and_unasked_runs_go() {
    let fake = locked_and_low();
    fake.with(|s| s.locked = Some(false));
    let mut p = phone(&fake);
    scenario(Run::Script, script(json!({"check_ready": false})).1, &gate_on(), far(), &mut p).await.unwrap();
    assert_eq!((p.checks, sent(&fake).0), (0, 1));

    let fake = Fake::showing(notes());
    fake.with(|s| {
        s.locked = None;
        s.battery = Battery::default();
    });
    let mut p = phone(&fake);
    let r = scenario(Run::Batch, batch(json!({"check_ready": true})).1, &ScriptConfig::default(), far(), &mut p).await;
    assert!(r.is_ok(), "{:?}", r.err().map(|f| f.message));
    assert_eq!((p.checks, sent(&fake)), (1, (1, 1)));
}

/// A7: no readiness snapshot. The independent touch check still sees a lock.
#[tokio::test]
async fn no_gate_only_checks_the_lock_at_touch_time() {
    for (run, args) in [script(json!({})), batch(json!({})), script(json!({"check_ready": null}))] {
        let fake = locked_and_low();
        let mut p = phone(&fake);
        let f = scenario(run, args, &ScriptConfig::default(), far(), &mut p).await.unwrap_err();
        assert_eq!(p.checks, 0);
        assert_eq!(f.extra["reason"]["code"], codes::PHONE_NOT_READY);
        assert_eq!(fake.with(|s| s.probes.clone()), ["lock"]);
        assert_eq!(sent(&fake), (1, 0));
    }
}

/// A1: one snapshot per batch; a battery drop after step one changes nothing.
#[tokio::test(start_paused = true)]
async fn a_batch_is_checked_once() {
    let fake = Fake::showing(notes());
    fake.with(|s| s.on_input.push_back(Some(notes())));
    let mut p = phone(&fake);
    let low = fake.clone();
    let drop = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        low.with(|s| s.battery = Battery { level: Some(3), charging: Some(false) });
    });
    let steps =
        json!({"steps": [{"launch": "com.example.notes"}, {"sleep": 3000}, {"tap": "OK"}], "check_ready": true});
    let r = scenario(Run::Batch, steps, &ScriptConfig::default(), far(), &mut p).await;
    drop.await.unwrap();
    assert!(r.is_ok(), "{:?}", r.err().map(|f| f.message));
    assert_eq!(fake.with(|s| s.battery.level), Some(3));
    assert_eq!(p.checks, 1);
    assert_eq!(fake.with(|s| s.probes.iter().filter(|p| **p == "battery").count()), 1);
    assert_eq!(sent(&fake), (1, 1));
}

/// A2: the gate only reads, even when accessibility is silent, and an
/// ongoing recording is left alone.
#[tokio::test(start_paused = true)]
async fn the_gate_only_reads() {
    let fake = Fake::showing(notes());
    fake.with(|s| s.ax = Some(crate::model::link::AxProbe::Silent));
    let mut p = phone(&fake);
    let f = scenario(Run::Script, script(json!({"check_ready": true})).1, &ScriptConfig::default(), far(), &mut p)
        .await
        .unwrap_err();
    assert_eq!(f.to_json(0)["failing"], json!(["accessibility"]));
    fake.with(|s| {
        assert_eq!(s.phone_reads, 0);
        assert!(s.gestures.is_empty() && s.launches.is_empty() && s.key_presses.is_empty());
        assert_eq!((s.input_opens, s.attaches), (0, 0));
        assert!(s.clip_sets.is_empty() && s.resets.is_empty() && s.media_stops.is_empty());
    });
}

/// A6: the script's own timer starts after the gate; a short request
/// deadline stops the gate; a check that learns nothing sends nothing.
#[tokio::test]
async fn the_gate_clock() {
    let now = tokio::time::Instant::now;
    // A gate slower than the script's limit still lets the script run.
    let fake = Fake::showing(notes());
    fake.with(|s| s.ax_cost = Duration::from_millis(1500));
    let mut p = phone(&fake);
    let short = ScriptConfig { timeout_secs: 1, ..ScriptConfig::default() };
    let quick = json!({"code": "output('ran', true); return 1", "check_ready": true});
    let start = now();
    let r = scenario(Run::Script, quick, &short, far(), &mut p).await;
    assert!(now() - start >= Duration::from_millis(1500));
    assert_eq!(r.map(|f| f["outputs"]["ran"].clone()).ok(), Some(json!(true)));

    // A request deadline shorter than 30 s ends the gate there.
    let fake = Fake::showing(notes());
    fake.with(|s| s.ax_cost = Duration::from_secs(60));
    let mut p = phone(&fake);
    let start = now();
    let deadline = start + Duration::from_millis(800);
    let r =
        scenario(Run::Batch, batch(json!({"check_ready": true})).1, &ScriptConfig::default(), deadline, &mut p).await;
    assert!(r.is_ok(), "{:?}", r.err().map(|f| f.message));
    assert!(now() - start < Duration::from_secs(5));
    assert!(fake.with(|s| s.gesture_log.iter().all(|g| *g >= deadline)));

    // Nothing answered in time: fail closed, no call at all.
    let fake = Fake::showing(notes());
    fake.with(|s| s.route_delay = Duration::from_secs(60));
    let mut p = phone(&fake);
    let f = scenario(
        Run::Batch,
        batch(json!({"check_ready": true})).1,
        &ScriptConfig::default(),
        now() + Duration::from_millis(500),
        &mut p,
    )
    .await
    .unwrap_err();
    assert_eq!(f.code, codes::PHONE_NOT_READY);
    assert_eq!(f.to_json(0)["failing"], json!([]));
    assert_eq!(sent(&fake), (0, 0));
    assert_eq!(fake.with(|s| s.phone_reads), 0);
}

/// A3: the gate and its run hold the phone for one turn. A competing launch
/// that brings up an alert either lands first (the run is refused) or after
/// the run, never between the check and the run.
#[tokio::test(start_paused = true)]
async fn a_competing_launch_never_lands_between_check_and_run() {
    let mut seed: u64 = 0x5eed;
    let mut next = move || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % 5
    };
    let (mut refused, mut ran) = (0, 0);
    for _ in 0..200 {
        let fake = Fake::showing(notes());
        let shared = Arc::new(tokio::sync::Mutex::new(phone(&fake)));
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (a, b) = (next(), next());

        let (competitor, log) = (shared.clone(), order.clone());
        let fake2 = fake.clone();
        let other = tokio::spawn(async move {
            for _ in 0..a {
                tokio::task::yield_now().await;
            }
            let mut p = competitor.lock().await;
            fake2.with(|s| s.on_input.push_back(Some(alert())));
            let _ = p.call("launch", json!({"app": "com.example.mail"})).await;
            log.lock().unwrap().push("launch");
        });
        let (gated, log) = (shared.clone(), order.clone());
        let mine = tokio::spawn(async move {
            for _ in 0..b {
                tokio::task::yield_now().await;
            }
            let mut p = gated.lock().await;
            let r = scenario(
                Run::Batch,
                json!({"steps": [{"tap": "OK"}], "check_ready": true}),
                &ScriptConfig::default(),
                far(),
                &mut *p,
            )
            .await;
            log.lock().unwrap().push(if r.is_ok() { "ran" } else { "refused" });
            r.err().map(|f| f.code)
        });
        other.await.unwrap();
        let code = mine.await.unwrap();
        let order = order.lock().unwrap().clone();
        match order.as_slice() {
            ["launch", "refused"] => {
                assert_eq!(code.as_deref(), Some(codes::PHONE_NOT_READY));
                refused += 1;
            }
            ["ran", "launch"] => ran += 1,
            other => panic!("the launch landed inside the gated run: {other:?}"),
        }
    }
    assert!(refused > 0 && ran > 0, "both orders seen: {refused} refused, {ran} ran");
}

struct PauseAfterTap {
    inner: Phone,
    state_file: std::path::PathBuf,
    armed: bool,
}

#[async_trait]
impl Calls for PauseAfterTap {
    async fn call(&mut self, cmd: &str, args: Value) -> Value {
        let out = self.inner.call(cmd, args).await;
        if self.armed && cmd == "tap" && out.get("ok") == Some(&Value::Bool(true)) {
            self.armed = false;
            std::fs::write(
                &self.state_file,
                r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"Human takeover"}}}"#,
            )
            .unwrap();
        }
        out
    }
    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
        self.inner.front_apps().await
    }
    async fn end_recording(&mut self, reason: &str) -> Value {
        self.inner.end_recording(reason).await
    }
    async fn reset(&mut self, reason: &str) {
        self.inner.reset(reason).await;
    }
    async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
        self.inner.ready(deadline).await
    }
    fn check_pause(&self) -> Res<()> {
        self.inner.check_pause()
    }
    fn session_inputs(&self) -> Option<u64> {
        self.inner.session_inputs()
    }
}

#[tokio::test]
async fn a_pause_mid_script_stops_next_input_even_through_try_catch() {
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let mut input = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input.focused = true;
    let chat = screen("Notes", 402.0, 874.0, vec![el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0)), input]);
    let fake = Fake::showing(chat);
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let mut calls = PauseAfterTap { inner: p, state_file, armed: true };
    let code = r#"
        tap("OK");
        try { type("hello"); } catch (e) {}
        tap("OK");
        return { sent: true };
    "#;
    let err = crate::script::run(
        json!({"code": code}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut calls,
    )
    .await
    .unwrap_err();
    let body = err.to_json(0);
    assert_eq!(body["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(body["failed_call"]["cmd"], "tap");
    assert_eq!(body["failed_call"]["outcome"], "unknown");
    assert_eq!(err.outcome, crate::reply::Outcome::Unknown);
    assert_eq!(sent(&fake), (0, 1));
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);
}

#[tokio::test]
async fn a_pause_before_any_input_keeps_outcome_not_sent_while_read_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    std::fs::write(&state_file, r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"Face ID"}}}"#)
        .unwrap();
    let fake = Fake::showing(notes());
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file])));

    let read = p.call("read", json!({})).await;
    assert_eq!(read["ok"], true, "read must keep working while paused: {read}");

    let err = crate::script::run(
        json!({"code": SCRIPT}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p,
    )
    .await
    .unwrap_err();
    let body = err.to_json(0);
    assert_eq!(body["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(body["inputs_sent"], 0);
    assert_eq!(err.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(sent(&fake), (0, 0));
}

#[tokio::test]
async fn a_pause_mid_batch_stops_before_the_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let mut calls = PauseAfterTap { inner: p, state_file, armed: true };
    let err = crate::batch::run(json!({"steps": [{"tap": "OK"}, {"tap": "OK"}]}), &mut calls).await.unwrap_err();
    assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.outcome, crate::reply::Outcome::Unknown);
    assert_eq!(sent(&fake), (0, 1));
}

#[tokio::test]
async fn a_pause_during_async_input_prep_stops_key_and_tap() {
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    fake.with(|s| {
        s.input_cost = Duration::from_millis(80);
        s.read_cost = Duration::from_millis(80);
    });
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));

    // Pause while `key("a")` is awaiting input-session preparation.
    let writer = state_file.clone();
    let pause_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::write(&writer, r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"mid-prep"}}}"#)
            .unwrap();
    });
    let err = crate::script::run(
        json!({"code": r#"key("a")"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p,
    )
    .await
    .unwrap_err();
    pause_task.await.unwrap();
    assert_eq!(err.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);

    // Clear pause, then pause while `tap("OK")` is awaiting guard/read preparation.
    std::fs::write(&state_file, r#"{"version":1,"paused":{}}"#).unwrap();
    fake.with(|s| {
        s.input_open = false;
        s.latest = None;
    });
    let writer = state_file.clone();
    let pause_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::write(
            &writer,
            r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"mid-tap-prep"}}}"#,
        )
        .unwrap();
    });
    let err = crate::batch::run(json!({"steps": [{"tap": "OK"}]}), &mut p).await.unwrap_err();
    pause_task.await.unwrap();
    assert_eq!(err.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(sent(&fake), (0, 0));
}

#[tokio::test]
async fn an_already_paused_input_never_reads_screen_or_opens_input_session() {
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    std::fs::write(
        &state_file,
        r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"already paused"}}}"#,
    )
    .unwrap();
    let fake = Fake::showing(notes());
    fake.with(|s| {
        s.fail_input = Some(crate::reply::Fail::not_sent(codes::INPUT_FAILED, "should not open input"));
    });
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file])));

    let err = crate::script::run(
        json!({"code": r#"try { tap("OK"); } catch (e) {} return { ok: true };"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p,
    )
    .await
    .unwrap_err();
    assert_eq!(err.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(fake.with(|s| s.phone_reads), 0);
    assert_eq!(fake.with(|s| s.input_opens), 0);
    assert_eq!(sent(&fake), (0, 0));
}

#[tokio::test]
async fn a_zero_scroll_until_does_not_mark_a_later_pause_unknown() {
    struct PauseAfterZeroScroll {
        inner: Phone,
        state_file: std::path::PathBuf,
    }
    #[async_trait]
    impl Calls for PauseAfterZeroScroll {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            let out = self.inner.call(cmd, args).await;
            if cmd == "scroll" && out.get("ok") == Some(&Value::Bool(true)) {
                std::fs::write(
                    &self.state_file,
                    r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"after zero scroll"}}}"#,
                )
                .unwrap();
            }
            out
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            self.inner.front_apps().await
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
        fn session_inputs(&self) -> Option<u64> {
            self.inner.session_inputs()
        }
        fn begin_run(&mut self) {
            self.inner.begin_run();
        }
        fn clipboard_unrestored(&self) -> bool {
            self.inner.clipboard_unrestored()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let mut calls = PauseAfterZeroScroll { inner: p, state_file: state_file.clone() };

    let err = crate::script::run(
        json!({"code": r#"scroll("down", { until: "OK" }); key("a");"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut calls,
    )
    .await
    .unwrap_err();
    let body = err.to_json(0);
    assert_eq!(body["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(body["inputs_sent"], 0);
    assert_eq!(err.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(sent(&fake), (0, 0));

    // Same for batch: `scroll_until` that found the target with 0 scrolls keeps inputs_sent = 0.
    std::fs::write(&state_file, r#"{"version":1,"paused":{}}"#).unwrap();
    let err =
        crate::batch::run(json!({"steps": [{"scroll_until": "OK"}, {"key": "a"}]}), &mut calls).await.unwrap_err();
    let body = err.to_json(0);
    assert_eq!(body["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(body["inputs_sent"], 0);
    assert_eq!(err.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(sent(&fake), (0, 0));
}

#[tokio::test]
async fn a_pause_after_launch_stops_before_front_apps_read() {
    struct PauseAndBreakScreen {
        inner: Phone,
        fake: Fake,
        state_file: std::path::PathBuf,
        break_with_alert: bool,
        reads_at_pause: usize,
    }
    #[async_trait]
    impl Calls for PauseAndBreakScreen {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            let out = self.inner.call(cmd, args).await;
            if cmd == "tap" && out.get("ok") == Some(&Value::Bool(true)) {
                std::fs::write(
                    &self.state_file,
                    r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"post-launch"}}}"#,
                )
                .unwrap();
                self.fake.with(|s| {
                    s.latest = None;
                    if self.break_with_alert {
                        s.current = Some(alert());
                    } else {
                        s.reads.push_back(Err(crate::reply::Fail::not_sent(codes::AX_TIMEOUT, "ax stalled")));
                    }
                });
                self.reads_at_pause = self.fake.with(|s| s.phone_reads);
            }
            out
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            self.inner.front_apps().await
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
    }

    for break_with_alert in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        let fake = Fake::showing(notes());
        let mut p = phone(&fake);
        p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
        let mut calls =
            PauseAndBreakScreen { inner: p, fake: fake.clone(), state_file, break_with_alert, reads_at_pause: 0 };
        let code = r#"
            launch("com.example.notes");
            tap("OK");
            try { tap("OK"); } catch (e) {}
            return { continued: true };
        "#;
        let err = crate::script::run(
            json!({"code": code}),
            crate::script::Limits::from_config(&ScriptConfig::default()),
            &mut calls,
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
        assert_eq!(fake.with(|s| s.phone_reads), calls.reads_at_pause, "paused input must not read screen");
        assert_eq!(sent(&fake), (1, 1));
    }
}

#[tokio::test]
async fn session_preserves_paused_for_human_from_keyboard_and_clipboard_links() {
    let mut input = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input.focused = true;
    let chat = screen("Notes", 402.0, 874.0, vec![input]);

    // 1. keyboard_attach paused -> PAUSED_FOR_HUMAN, NotSent, inputs_sent == 0, uncaught by JS try/catch.
    for (mode, script) in [
        ("attach", r#"try { key("a"); } catch (e) {} return { ok: true };"#),
        ("clip", r#"try { type("hello"); } catch (e) {} return { ok: true };"#),
        ("keys", r#"try { key("a"); } catch (e) {} return { ok: true };"#),
    ] {
        let fake = Fake::showing(chat.clone());
        fake.with(|s| {
            let pf = crate::reply::Fail::not_sent(codes::PAUSED_FOR_HUMAN, format!("paused at {mode}"));
            match mode {
                "attach" => s.fail_attach = Some(pf),
                "clip" => s.fail_clip_set = Some(pf),
                "keys" => s.fail_keys = Some(pf),
                _ => unreachable!(),
            }
        });
        let mut p = phone(&fake);
        let err = crate::script::run(
            json!({"code": script}),
            crate::script::Limits::from_config(&ScriptConfig::default()),
            &mut p,
        )
        .await
        .unwrap_err();
        let body = err.to_json(0);
        assert_eq!(body["reason"]["code"], codes::PAUSED_FOR_HUMAN, "mode={mode} body={body}");
        assert_eq!(body["inputs_sent"], 0, "mode={mode} body={body}");
        assert_eq!(err.outcome, crate::reply::Outcome::NotSent, "mode={mode}");
    }
}

#[tokio::test]
async fn pause_during_front_apps_wins_over_ax_errors() {
    // Pausing inside front_apps() while ax_timeout also occurs must hard-stop QuickJS try/catch.
    struct PauseDuringFrontApps {
        inner: Phone,
        state_file: std::path::PathBuf,
    }
    #[async_trait]
    impl Calls for PauseDuringFrontApps {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            self.inner.call(cmd, args).await
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            std::fs::write(
                &self.state_file,
                r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during front_apps"}}}"#,
            )
            .unwrap();
            Err(crate::reply::Fail::not_sent(codes::AX_TIMEOUT, "ax stalled").to_json(0))
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let mut calls = PauseDuringFrontApps { inner: p, state_file };
    let err = crate::script::run(
        json!({"code": r#"launch("com.example.notes"); try { tap("OK"); } catch (e) {} return { ok: true };"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut calls,
    )
    .await
    .unwrap_err();
    assert_eq!(err.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(sent(&fake), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn pause_during_launch_settle_skips_screen_reads() {
    // Pausing during launch's 600ms settle skips post-launch screen reads and returns PAUSED_FOR_HUMAN + Unknown.
    let dir2 = tempfile::tempdir().unwrap();
    let state_file2 = dir2.path().join("state.json");
    let fake2 = Fake::showing(notes());
    let mut p2 = phone(&fake2);
    p2.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file2.clone()])));
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        std::fs::write(
            &state_file2,
            r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during launch settle"}}}"#,
        )
        .unwrap();
    });
    let res = p2.call("launch", json!({"app": "com.example.notes"})).await;
    writer.await.unwrap();
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(res["outcome"], "unknown");
    assert_eq!(fake2.with(|s| s.phone_reads), 0, "post-launch screen read must not run after pause");
}

#[tokio::test]
async fn pause_during_final_tap_and_failed_scroll_report_accurate_code_and_inputs() {
    // 1. Pausing during the final tap of a script or single-tap batch must never return ok:true.
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    fake.with(|s| s.read_cost = Duration::from_millis(20));
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let sf = state_file.clone();
    // Pause arrives after the gesture goes out while post-tap settle/read runs.
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        std::fs::write(
            &sf,
            r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during final tap"}}}"#,
        )
        .unwrap();
    });
    let err = crate::batch::run(json!({"steps": [{"tap": "OK"}]}), &mut p).await.unwrap_err();
    writer.await.unwrap();
    assert_eq!(sent(&fake), (0, 1), "gesture should have gone out before pause arrived during settle");
    assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.outcome, crate::reply::Outcome::Unknown);

    // 2. A scroll whose first screen read fails sends 0 real inputs; a later pause stays NotSent with top-level PAUSED_FOR_HUMAN.
    let dir2 = tempfile::tempdir().unwrap();
    let state_file2 = dir2.path().join("state.json");
    let fake2 = Fake::showing(notes());
    fake2.with(|s| s.reads.push_back(Err(crate::reply::Fail::not_sent(codes::AX_TIMEOUT, "ax stalled"))));
    let mut p2 = phone(&fake2);
    p2.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file2.clone()])));
    struct PauseAfterFailedScroll {
        inner: Phone,
        state_file: std::path::PathBuf,
    }
    #[async_trait]
    impl Calls for PauseAfterFailedScroll {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            let out = self.inner.call(cmd, args).await;
            if cmd == "scroll" {
                std::fs::write(
                    &self.state_file,
                    r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"after failed scroll"}}}"#,
                )
                .unwrap();
            }
            out
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            self.inner.front_apps().await
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
        fn session_inputs(&self) -> Option<u64> {
            self.inner.session_inputs()
        }
        fn begin_run(&mut self) {
            self.inner.begin_run();
        }
        fn clipboard_unrestored(&self) -> bool {
            self.inner.clipboard_unrestored()
        }
    }
    let mut calls = PauseAfterFailedScroll { inner: p2, state_file: state_file2 };
    let err = crate::script::run(
        json!({"code": r#"try { scroll("down"); } catch (e) {} key("a");"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut calls,
    )
    .await
    .unwrap_err();
    let body = err.to_json(0);
    assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(body["error"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(body["inputs_sent"], 0);
    assert_eq!(err.outcome, crate::reply::Outcome::NotSent);
}

#[tokio::test]
async fn pause_after_last_input_and_unrestored_clipboard_or_launch_timeout_stay_unknown() {
    // 1. Script pauses during read() AFTER its final tap: must fail PAUSED_FOR_HUMAN + Unknown, never ok:true.
    struct PauseDuringPostTapRead {
        inner: Phone,
        state_file: std::path::PathBuf,
    }
    #[async_trait]
    impl Calls for PauseDuringPostTapRead {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            let out = self.inner.call(cmd, args).await;
            if cmd == "read" {
                std::fs::write(
                    &self.state_file,
                    r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during verify read"}}}"#,
                )
                .unwrap();
            }
            out
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            self.inner.front_apps().await
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
        fn session_inputs(&self) -> Option<u64> {
            self.inner.session_inputs()
        }
        fn begin_run(&mut self) {
            self.inner.begin_run();
        }
        fn clipboard_unrestored(&self) -> bool {
            self.inner.clipboard_unrestored()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let mut calls = PauseDuringPostTapRead { inner: p, state_file };
    let err = crate::script::run(
        json!({"code": r#"tap("OK"); read(); return { sent: true };"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut calls,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.outcome, crate::reply::Outcome::Unknown);
    assert_eq!(err.to_json(0)["inputs_sent"], 1);
    assert_eq!(err.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);

    // 1b. Script pauses during post-tap read() that ALSO fails with ax_timeout: pause wins with reason.code.
    let dir_ax = tempfile::tempdir().unwrap();
    let sf_ax = dir_ax.path().join("state.json");
    let fake_ax = Fake::showing(notes());
    fake_ax.with(|s| {
        s.reads.push_back(Ok(notes()));
        s.reads.push_back(Ok(notes()));
        s.reads.push_back(Err(crate::reply::Fail::not_sent(codes::AX_TIMEOUT, "ax stalled")));
    });
    let mut p_ax = phone(&fake_ax);
    p_ax.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf_ax.clone()])));
    let mut calls_ax = PauseDuringPostTapRead { inner: p_ax, state_file: sf_ax };
    let err_ax = crate::script::run(
        json!({"code": r#"tap("OK"); read(); return { sent: true };"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut calls_ax,
    )
    .await
    .unwrap_err();
    assert_eq!(err_ax.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err_ax.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(err_ax.outcome, crate::reply::Outcome::Unknown);

    // 2. Clipboard write response lost (Unknown) while paused: inputs_sent=1, outcome=Unknown, no unsafe restore write.
    let dir2 = tempfile::tempdir().unwrap();
    let sf2 = dir2.path().join("state.json");
    let mut input = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input.focused = true;
    let chat = screen("Notes", 402.0, 874.0, vec![input]);
    let fake2 = Fake::showing(chat);
    fake2.with(|s| {
        s.clipboard = crate::model::link::Clip::Text("previous".into());
        s.fail_clip_set = Some(crate::reply::Fail::unknown(codes::CLIPBOARD_FAILED, "set clipboard: no answer"));
    });
    let mut p2 = phone(&fake2);
    p2.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf2.clone()])));
    let sf2_w = sf2.clone();
    let fake2_w = fake2.clone();
    // Pause right as clipboard_set runs (before it finishes or right after).
    let writer2 = tokio::spawn(async move {
        loop {
            if fake2_w.with(|s| s.attaches > 0) {
                std::fs::write(
                    &sf2_w,
                    r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during clip"}}}"#,
                )
                .unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    let err2 = crate::script::run(
        json!({"code": r#"type("hello");"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p2,
    )
    .await
    .unwrap_err();
    writer2.await.unwrap();
    assert_eq!(err2.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err2.outcome, crate::reply::Outcome::Unknown);
    assert_eq!(err2.to_json(0)["inputs_sent"], 1);
    assert_eq!(err2.to_json(0)["clipboard_restored"], false, "clipboard_restored must survive registry pause merge");
    assert_eq!(fake2.with(|s| s.clip_sets.len()), 0, "no unsafe restore write while paused");

    // 2b. Script latches pause after first input even if resumed on a later read(), and batch assert failure respects pause.
    struct PauseThenResumeReads {
        inner: Phone,
        state_file: std::path::PathBuf,
        read_calls: usize,
    }
    #[async_trait]
    impl Calls for PauseThenResumeReads {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            if cmd == "read" {
                self.read_calls += 1;
                if self.read_calls == 1 {
                    std::fs::write(
                        &self.state_file,
                        r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"transient"}}}"#,
                    )
                    .unwrap();
                    return crate::reply::Fail::not_sent(codes::AX_TIMEOUT, "ax stalled").to_json(0);
                } else {
                    std::fs::write(&self.state_file, r#"{"version":1,"paused":{}}"#).unwrap();
                }
            }
            self.inner.call(cmd, args).await
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            self.inner.front_apps().await
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
        fn session_inputs(&self) -> Option<u64> {
            self.inner.session_inputs()
        }
        fn begin_run(&mut self) {
            self.inner.begin_run();
        }
        fn clipboard_unrestored(&self) -> bool {
            self.inner.clipboard_unrestored()
        }
    }
    let dir_latch = tempfile::tempdir().unwrap();
    let sf_latch = dir_latch.path().join("state.json");
    let fake_latch = Fake::showing(notes());
    let mut p_latch = phone(&fake_latch);
    p_latch.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf_latch.clone()])));
    let mut c_latch = PauseThenResumeReads { inner: p_latch, state_file: sf_latch.clone(), read_calls: 0 };
    let err_latch = crate::script::run(
        json!({"code": r#"tap("OK"); try { read(); } catch (e) {} read(); tap("OK"); return { sent: true };"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut c_latch,
    )
    .await
    .unwrap_err();
    assert_eq!(err_latch.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err_latch.outcome, crate::reply::Outcome::Unknown);
    assert_eq!(sent(&fake_latch), (0, 1), "second tap must never run after latched pause");

    // Batch tap -> assert where assert fails with ax_timeout while paused must return PAUSED_FOR_HUMAN.
    struct PauseDuringAssert {
        inner: Phone,
        state_file: std::path::PathBuf,
    }
    #[async_trait]
    impl Calls for PauseDuringAssert {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            if cmd == "wait_for" {
                std::fs::write(
                    &self.state_file,
                    r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during assert"}}}"#,
                )
                .unwrap();
                return crate::reply::Fail::not_sent(codes::AX_TIMEOUT, "ax stalled").to_json(0);
            }
            self.inner.call(cmd, args).await
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            self.inner.front_apps().await
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
        fn session_inputs(&self) -> Option<u64> {
            self.inner.session_inputs()
        }
        fn begin_run(&mut self) {
            self.inner.begin_run();
        }
        fn clipboard_unrestored(&self) -> bool {
            self.inner.clipboard_unrestored()
        }
    }
    let dir_ba = tempfile::tempdir().unwrap();
    let sf_ba = dir_ba.path().join("state.json");
    let fake_ba = Fake::showing(notes());
    let mut p_ba = phone(&fake_ba);
    p_ba.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf_ba.clone()])));
    let mut c_ba = PauseDuringAssert { inner: p_ba, state_file: sf_ba };
    let err_batch =
        crate::batch::run(json!({"steps": [{"tap": "OK"}, {"assert": "OK"}]}), &mut c_ba).await.unwrap_err();
    assert_eq!(err_batch.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err_batch.to_json(0)["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(err_batch.outcome, crate::reply::Outcome::Unknown);

    // 3. Input prep takes 2s, pause arrives at 0.3s, script timeout is 1s -> PAUSED_FOR_HUMAN, NotSent, inputs_sent=0.
    let dir3 = tempfile::tempdir().unwrap();
    let sf3 = dir3.path().join("state.json");
    let fake3 = Fake::showing(notes());
    fake3.with(|s| s.input_cost = Duration::from_secs(2));
    let mut p3 = phone(&fake3);
    p3.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf3.clone()])));
    let sf3_w = sf3.clone();
    let writer3 = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::write(&sf3_w, r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"User OTP"}}}"#)
            .unwrap();
    });
    let err3 = crate::script::run(
        json!({"code": r#"tap("OK");"#}),
        crate::script::Limits { timeout_secs: 1, memory_mb: 64 },
        &mut p3,
    )
    .await
    .unwrap_err();
    writer3.await.unwrap();
    let b3 = err3.to_json(0);
    assert_eq!(err3.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(b3["reason"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(b3["inputs_sent"], 0);
    assert_eq!(err3.outcome, crate::reply::Outcome::NotSent);
}

#[tokio::test(start_paused = true)]
async fn launch_timeout_during_pause_stays_unknown_with_one_input() {
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    fake.with(|s| s.launch_delay = Duration::from_secs(31));
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        std::fs::write(
            &state_file,
            r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during slow launch"}}}"#,
        )
        .unwrap();
    });
    let res = p.call("launch", json!({"app": "com.example.notes"})).await;
    writer.await.unwrap();
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], codes::PAUSED_FOR_HUMAN);
    assert_eq!(res["outcome"], "unknown");
    assert_eq!(p.ctx.session.inputs(), 1);
}

#[tokio::test]
async fn pause_during_clipboard_restore_latches_and_keeps_clipboard_restored_false() {
    // 1. Paused during restore_clipboard and resumed before type returns: latch stops script and preserves clipboard_restored=false.
    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let mut input = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input.focused = true;
    input.value = Some(String::new());
    let chat = screen("Notes", 402.0, 874.0, vec![el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0)), input]);
    let fake = Fake::showing(chat);
    fake.with(|s| s.clipboard = crate::model::link::Clip::Text("user-clip".into()));
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));

    let sf = state_file.clone();
    let fake_watch = fake.clone();
    let flipper = tokio::spawn(async move {
        // Wait until paste wrote the clipboard, then pause during restore_clipboard's 150ms sleep.
        while fake_watch.with(|s| s.clip_sets.is_empty()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::write(
            &sf,
            r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"restore pause"}}}"#,
        )
        .unwrap();
        // Wait until keyboard detached (after restore_clipboard saw pause), then resume before type finishes its 200ms post-settle.
        while fake_watch.with(|s| s.detaches == 0) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::write(&sf, r#"{"version":1,"paused":{}}"#).unwrap();
    });

    let err = crate::script::run(
        json!({"code": r#"type("hello"); tap("OK"); return { done: true };"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p,
    )
    .await
    .unwrap_err();
    flipper.await.unwrap();
    let body = err.to_json(0);
    assert_eq!(err.code, codes::PAUSED_FOR_HUMAN, "{body}");
    assert_eq!(err.outcome, crate::reply::Outcome::Unknown, "{body}");
    assert_eq!(body["clipboard_restored"], false, "{body}");
    assert_eq!(sent(&fake), (0, 0), "tap after latched restore pause must never run");

    // 2. Delayed clipboard_set cut off by 1s script timeout during pause reports clipboard_restored=false.
    let dir2 = tempfile::tempdir().unwrap();
    let sf2 = dir2.path().join("state.json");
    let mut input2 = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input2.focused = true;
    let fake2 = Fake::showing(screen("Notes", 402.0, 874.0, vec![input2]));
    fake2.with(|s| s.clip_set_delay = Duration::from_secs(3));
    let mut p2 = phone(&fake2);
    p2.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf2.clone()])));
    let sf2_w = sf2.clone();
    let fake2_w = fake2.clone();
    let flipper2 = tokio::spawn(async move {
        while fake2_w.with(|s| s.clip_sets.is_empty()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::write(
            &sf2_w,
            r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"clip stall"}}}"#,
        )
        .unwrap();
    });
    let err2 = crate::script::run(
        json!({"code": r#"type("hello");"#}),
        crate::script::Limits { timeout_secs: 1, memory_mb: 64 },
        &mut p2,
    )
    .await
    .unwrap_err();
    flipper2.await.unwrap();
    let body2 = err2.to_json(0);
    assert_eq!(err2.code, codes::PAUSED_FOR_HUMAN, "{body2}");
    assert_eq!(err2.outcome, crate::reply::Outcome::Unknown, "{body2}");
    assert_eq!(body2["inputs_sent"], 1, "{body2}");
    assert_eq!(body2["clipboard_restored"], false, "{body2}");
}

#[tokio::test]
async fn batch_checks_pause_after_succeeding_read_step() {
    struct PauseOnFirstReadResumeOnSecond {
        inner: Phone,
        state_file: std::path::PathBuf,
        reads: usize,
    }
    #[async_trait]
    impl Calls for PauseOnFirstReadResumeOnSecond {
        async fn call(&mut self, cmd: &str, args: Value) -> Value {
            let out = self.inner.call(cmd, args).await;
            if cmd == "wait_for" {
                self.reads += 1;
                if self.reads == 1 {
                    std::fs::write(
                        &self.state_file,
                        r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during assert"}}}"#,
                    )
                    .unwrap();
                } else {
                    std::fs::write(&self.state_file, r#"{"version":1,"paused":{}}"#).unwrap();
                }
            }
            out
        }
        async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
            self.inner.front_apps().await
        }
        async fn end_recording(&mut self, reason: &str) -> Value {
            self.inner.end_recording(reason).await
        }
        async fn reset(&mut self, reason: &str) {
            self.inner.reset(reason).await;
        }
        async fn ready(&mut self, deadline: tokio::time::Instant) -> Fields {
            self.inner.ready(deadline).await
        }
        fn check_pause(&self) -> Res<()> {
            self.inner.check_pause()
        }
        fn session_inputs(&self) -> Option<u64> {
            self.inner.session_inputs()
        }
        fn begin_run(&mut self) {
            self.inner.begin_run();
        }
        fn clipboard_unrestored(&self) -> bool {
            self.inner.clipboard_unrestored()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let state_file = dir.path().join("state.json");
    let fake = Fake::showing(notes());
    let mut p = phone(&fake);
    p.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![state_file.clone()])));
    let mut calls = PauseOnFirstReadResumeOnSecond { inner: p, state_file, reads: 0 };
    let err = crate::batch::run(
        json!({"steps": [{"tap": "OK"}, {"assert": "OK"}, {"assert": "OK"}, {"tap": "OK"}]}),
        &mut calls,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err.outcome, crate::reply::Outcome::Unknown);
    assert_eq!(err.to_json(0)["inputs_sent"], 1);
    assert_eq!(sent(&fake), (0, 1), "second tap must never run after pause during succeeding assert");
}

#[tokio::test]
async fn clipboard_restore_after_unknown_write_keeps_unknown_and_unrestored_persists_across_read() {
    // 1. P1-11: clipboard_set returns Unknown after writing, restore succeeds while paused -> stays Unknown & inputs_sent=1.
    let dir1 = tempfile::tempdir().unwrap();
    let sf1 = dir1.path().join("state.json");
    let mut input1 = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input1.focused = true;
    let fake1 = Fake::showing(screen("Notes", 402.0, 874.0, vec![input1]));
    fake1.with(|s| {
        s.clipboard = crate::model::link::Clip::Text("old".into());
        s.fail_clip_set = Some(crate::reply::Fail::unknown(codes::CLIPBOARD_FAILED, "set clipboard: timed out"));
    });
    let mut p1 = phone(&fake1);
    p1.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf1.clone()])));
    let err1 = crate::script::run(
        json!({"code": r#"type("hello");"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p1,
    )
    .await
    .unwrap_err();
    let b1 = err1.to_json(0);
    assert_eq!(err1.outcome, crate::reply::Outcome::Unknown, "{b1}");
    assert_eq!(b1["inputs_sent"], 1, "{b1}");

    // 2. P1-12: earlier paste whose restore failed keeps clipboard_restored=false across read()+sleep()+pause.
    let dir2 = tempfile::tempdir().unwrap();
    let sf2 = dir2.path().join("state.json");
    let mut input2 = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input2.focused = true;
    let chat2 =
        screen("Notes", 402.0, 874.0, vec![el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0)), input2]);
    let fake2 = Fake::showing(chat2);
    // AppContent cannot be restored (restore_clipboard returns (false, true)); clipboard_unrestored must stay true across read().
    fake2.with(|s| s.clipboard = crate::model::link::Clip::AppContent);
    let mut p2 = phone(&fake2);
    p2.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf2.clone()])));
    let sf2_w = sf2.clone();
    let fake2_w = fake2.clone();
    let pauser = tokio::spawn(async move {
        // Wait until type() detached keyboard and read() ran once, then pause during sleep().
        while fake2_w.with(|s| s.detaches == 0) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(260)).await;
        std::fs::write(
            &sf2_w,
            r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"after read"}}}"#,
        )
        .unwrap();
    });
    let err2 = crate::script::run(
        json!({"code": r#"type("hello"); read(); sleep(300); tap("OK");"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p2,
    )
    .await
    .unwrap_err();
    pauser.await.unwrap();
    let b2 = err2.to_json(0);
    assert_eq!(err2.code, codes::PAUSED_FOR_HUMAN, "{b2}");
    assert_eq!(err2.outcome, crate::reply::Outcome::Unknown, "{b2}");
    assert_eq!(b2["clipboard_restored"], false, "unrestored clipboard from earlier type must survive read(): {b2}");
    assert_eq!(sent(&fake2), (0, 0), "tap after pause must not run");

    // 3. P1-15: a subsequent clear-only or normal type() must not erase an earlier clipboard restore failure.
    let dir3 = tempfile::tempdir().unwrap();
    let sf3 = dir3.path().join("state.json");
    let mut input3 = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
    input3.focused = true;
    let chat3 =
        screen("Notes", 402.0, 874.0, vec![el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0)), input3]);
    let fake3 = Fake::showing(chat3);
    fake3.with(|s| s.clipboard = crate::model::link::Clip::AppContent);
    let mut p3 = phone(&fake3);
    p3.ctx.session.set_pause(Some(crate::device::pause::PauseWatch::new("FAKE", vec![sf3.clone()])));
    let sf3_w = sf3.clone();
    let fake3_w = fake3.clone();
    let pauser3 = tokio::spawn(async move {
        // Wait until both type() calls have detached the keyboard, then pause during sleep().
        while fake3_w.with(|s| s.detaches < 2) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(260)).await;
        std::fs::write(&sf3_w, r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"after 2nd"}}}"#)
            .unwrap();
    });
    let err3 = crate::script::run(
        json!({"code": r#"type("hello"); type("", { clear: true }); sleep(300); tap("OK");"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p3,
    )
    .await
    .unwrap_err();
    pauser3.await.unwrap();
    let b3 = err3.to_json(0);
    assert_eq!(err3.code, codes::PAUSED_FOR_HUMAN, "{b3}");
    assert_eq!(err3.outcome, crate::reply::Outcome::Unknown, "{b3}");
    assert_eq!(b3["inputs_sent"], 2, "{b3}");
    assert_eq!(b3["clipboard_restored"], false, "second type must not clear prior clipboard restore failure: {b3}");

    // 4. P1-30: a script that returns Ok after a failed clipboard restore still reports clipboard_restored=false at top level.
    let fake4 = Fake::showing(screen(
        "Notes",
        402.0,
        874.0,
        vec![{
            let mut i = el("msg", "text_field", Some("Message"), (20.0, 700.0, 300.0, 44.0));
            i.focused = true;
            i
        }],
    ));
    fake4.with(|s| s.clipboard = crate::model::link::Clip::AppContent);
    let mut p4 = phone(&fake4);
    let ok4 = crate::script::run(
        json!({"code": r#"type("hello"); return { ok: true };"#}),
        crate::script::Limits::from_config(&ScriptConfig::default()),
        &mut p4,
    )
    .await
    .unwrap();
    assert_eq!(
        ok4.get("clipboard_restored"),
        Some(&json!(false)),
        "successful script must surface clipboard_restored=false: {ok4:?}"
    );
}
