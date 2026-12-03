//! The ready gate on the daemon's own script and batch path, against the
//! fake phone: a failing row stops the scenario before any input or launch.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::*;
use crate::device::fake::{Fake, screen};
use crate::device::session::Session;
use crate::model::link::Battery;

const SCRIPT: &str = "launch('com.example.demo'); tap('OK'); return 1;";

fn daemon(check_ready: bool) -> Daemon {
    let mut config = Config::default();
    config.script.check_ready = check_ready;
    let dir = std::env::temp_dir();
    Daemon {
        udid: "FAKE".into(),
        stamp: "test".into(),
        config: Arc::new(config),
        debug: false,
        ep: Endpoint {
            udid: "FAKE".into(),
            dir: dir.clone(),
            sock: dir.join("ifa-gate-test.sock"),
            pid: dir.join("ifa-gate-test.pid"),
            log: dir.join("ifa-gate-test.log"),
        },
        state: Mutex::new(State { ctx: None }),
        last: std::sync::Mutex::new(Instant::now()),
        exit: Notify::new(),
    }
}

/// An unlocked phone showing an app; a launch lands on that app.
fn phone() -> Fake {
    let fake = Fake::showing(screen("Demo", 402.0, 874.0, vec![]));
    fake.with(|s| s.launch_result = Ok(1));
    fake
}

fn locked() -> Fake {
    let fake = phone();
    fake.with(|s| s.locked = Some(true));
    fake
}

/// Dispatch one request on a daemon whose phone is `fake`.
async fn send(d: &Daemon, fake: &Fake, run: Run, args: Value) -> Res<Fields> {
    let mut state =
        State { ctx: Some(Ctx::new("FAKE".into(), d.config.clone(), Session::new(fake.link(), d.config.clone()))) };
    dispatch(d, &mut state, run, args).await
}

fn script(check_ready: Option<bool>) -> Value {
    let mut v = json!({"code": SCRIPT, "args": {}});
    if let Some(b) = check_ready {
        v["check_ready"] = json!(b);
    }
    v
}

fn batch(check_ready: Option<bool>) -> Value {
    let mut v = json!({"steps": [{"launch": {"app": "com.example.demo"}}, {"tap": "OK"}]});
    if let Some(b) = check_ready {
        v["check_ready"] = json!(b);
    }
    v
}

/// The saved script `ifa run settings-version` sends (it launches Settings).
fn saved(check_ready: Option<bool>) -> Value {
    let (_, mut v) = crate::scripts::run_request("settings-version", Map::new()).unwrap();
    assert!(v["code"].as_str().unwrap().contains("launch("));
    if let Some(b) = check_ready {
        v["check_ready"] = json!(b);
    }
    v
}

fn assert_stopped(r: Res<Fields>, fake: &Fake, rows: &[&str]) {
    let e = r.expect_err("the scenario ran");
    assert_eq!(e.code, crate::codes::PHONE_NOT_READY, "{e:?}");
    assert_eq!(e.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(e.extra["failing"], json!(rows));
    for id in rows {
        assert!(e.message.contains(id), "{}", e.message);
    }
    fake.with(|s| {
        assert!(s.gestures.is_empty(), "gestures were sent: {:?}", s.gestures);
        assert!(s.launches.is_empty(), "an app was launched");
        assert!(s.key_presses.is_empty());
    });
}

fn launched(fake: &Fake) -> usize {
    fake.with(|s| s.launches.len())
}

#[tokio::test]
async fn locked_phone_with_the_flag_stops_script_run_and_batch() {
    let d = daemon(false);
    for (run, args) in
        [(Run::Script, script(Some(true))), (Run::Script, saved(Some(true))), (Run::Batch, batch(Some(true)))]
    {
        let fake = locked();
        assert_stopped(send(&d, &fake, run, args).await, &fake, &["unlocked"]);
    }
}

#[tokio::test]
async fn the_config_key_turns_the_gate_on_without_a_flag() {
    let d = daemon(true);
    for (run, args) in [(Run::Script, script(None)), (Run::Script, saved(None)), (Run::Batch, batch(None))] {
        let fake = locked();
        assert_stopped(send(&d, &fake, run, args).await, &fake, &["unlocked"]);
    }
}

#[tokio::test]
async fn locked_and_flat_names_both_rows() {
    let d = daemon(false);
    let fake = locked();
    fake.with(|s| s.battery = Some(Battery { level: 5, charging: Some(false) }));
    assert_stopped(send(&d, &fake, Run::Script, script(Some(true))).await, &fake, &["unlocked", "battery"]);
}

#[tokio::test]
async fn ok_and_unknown_rows_let_the_scenario_run() {
    let d = daemon(true);
    let fake = phone();
    // Lock state and battery cannot be read: unknown, not a failure.
    fake.with(|s| {
        s.locked = None;
        s.battery = None;
    });
    let r = send(&d, &fake, Run::Script, script(Some(true))).await;
    assert!(r.as_ref().err().is_none_or(|e| e.code != crate::codes::PHONE_NOT_READY), "{r:?}");
    assert_eq!(launched(&fake), 1);

    let fake = phone();
    let r = send(&d, &fake, Run::Batch, batch(None)).await;
    assert!(r.as_ref().err().is_none_or(|e| e.code != crate::codes::PHONE_NOT_READY), "{r:?}");
    assert_eq!(launched(&fake), 1);
}

#[tokio::test]
async fn an_explicit_false_turns_the_config_key_off() {
    let d = daemon(true);
    for (run, args) in [(Run::Script, script(Some(false))), (Run::Batch, batch(Some(false)))] {
        let fake = locked();
        let r = send(&d, &fake, run, args).await;
        assert!(r.as_ref().err().is_none_or(|e| e.code != crate::codes::PHONE_NOT_READY), "{r:?}");
        assert_eq!(launched(&fake), 1, "the scenario did not run");
    }
}

#[tokio::test]
async fn without_flag_or_key_nothing_is_checked() {
    let d = daemon(false);
    let fake = locked();
    fake.with(|s| s.reachable = Err("gone".into()));
    let r = send(&d, &fake, Run::Batch, batch(None)).await;
    assert!(r.as_ref().err().is_none_or(|e| e.code != crate::codes::PHONE_NOT_READY), "{r:?}");
    assert_eq!(launched(&fake), 1);
}

#[tokio::test]
async fn a_bad_check_ready_is_refused_before_anything_runs() {
    let d = daemon(false);
    let fake = phone();
    let mut args = script(None);
    args["check_ready"] = json!("yes");
    let e = send(&d, &fake, Run::Script, args).await.unwrap_err();
    assert_eq!(e.code, crate::codes::INVALID_ARGUMENT);
    assert_eq!(launched(&fake), 0);
}
