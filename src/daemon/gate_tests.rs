//! The readiness gate around scripts and batches (attack cases A1, A2, A3,
//! A6, A7), run on the fake phone through the same calls the daemon makes.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::*;
use crate::codes;
use crate::config::ScriptConfig;
use crate::device::fake::{Fake, el, screen};
use crate::device::session::Session;
use crate::model::link::Battery;
use crate::model::tree::Screen;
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

/// A7: with the gate off nothing is probed.
#[tokio::test]
async fn no_gate_no_probe() {
    for (run, args) in [script(json!({})), batch(json!({})), script(json!({"check_ready": null}))] {
        let fake = locked_and_low();
        let mut p = phone(&fake);
        let _ = scenario(run, args, &ScriptConfig::default(), far(), &mut p).await;
        assert_eq!(p.checks, 0);
        assert_eq!(fake.with(|s| s.probes.clone()), Vec::<&str>::new());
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
