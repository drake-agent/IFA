//! `ifa ready` on the fake phone: one failure at a time, unreadable facts,
//! the time limit, and that the check sends nothing.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::config::Config;
use crate::device::fake::{Fake, screen};
use crate::device::session::Session;
use crate::model::tree::AppInfo;

fn ctx_on(fake: &Fake) -> Ctx {
    let config = Arc::new(Config::default());
    Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config))
}

/// A phone with an app in front, unlocked, charged and readable.
fn good() -> Fake {
    Fake::showing(screen("Demo", 402.0, 874.0, vec![]))
}

/// A system surface (no name) listed in front of the app.
fn covered() -> Screen {
    let mut s = screen("Demo", 402.0, 874.0, vec![]);
    s.apps.insert(0, AppInfo { pid: 2, name: None, bundle_id: None });
    s
}

async fn ready(fake: &Fake) -> Value {
    let mut ctx = ctx_on(fake);
    Value::Object(run(&mut ctx, Value::Null).await.unwrap())
}

fn statuses(v: &Value) -> Vec<(String, String)> {
    v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["check"].as_str().unwrap().to_string(), c["status"].as_str().unwrap().to_string()))
        .collect()
}

fn status_of(v: &Value, id: &str) -> String {
    statuses(v).into_iter().find(|(c, _)| c == id).unwrap().1
}

/// Exactly `id` fails; the others are `ok` or `unknown`.
fn only_fails(v: &Value, id: &str) {
    assert_eq!(v["ready"], false, "{v}");
    assert_eq!(v["failing"], json!([id]), "{v}");
    for (c, s) in statuses(v) {
        if c == id {
            assert_eq!(s, "fail", "{v}");
        } else {
            assert!(s == "ok" || s == "unknown", "{c} is {s}: {v}");
        }
    }
    let row = v["checks"].as_array().unwrap().iter().find(|c| c["check"] == id).unwrap();
    assert!(!row["hint"].as_str().unwrap().is_empty());
}

fn nothing_sent(fake: &Fake) {
    fake.with(|s| {
        assert!(s.gestures.is_empty(), "gestures were sent");
        assert!(s.launches.is_empty(), "an app was launched");
        assert!(s.key_presses.is_empty(), "keys were pressed");
        assert!(s.clip_sets.is_empty(), "the clipboard was written");
        assert_eq!(s.input_opens, 0, "the input session was opened");
    });
}

#[tokio::test]
async fn all_good_is_ready_with_every_row_ok() {
    let fake = good();
    let v = ready(&fake).await;
    assert_eq!(v["ready"], true, "{v}");
    assert_eq!(v["failing"], json!([]));
    let ids: Vec<String> = statuses(&v).into_iter().map(|(c, _)| c).collect();
    assert_eq!(ids, ROWS);
    for (c, s) in statuses(&v) {
        assert_eq!(s, "ok", "{c}: {v}");
    }
    for c in v["checks"].as_array().unwrap() {
        assert!(c.get("hint").is_none(), "{c}");
        assert!(!c["reason"].as_str().unwrap().is_empty());
    }
    nothing_sent(&fake);
}

#[tokio::test]
async fn locked_fails_only_unlocked() {
    let fake = good();
    fake.with(|s| s.locked = Some(true));
    let v = ready(&fake).await;
    only_fails(&v, "unlocked");
    assert_eq!(status_of(&v, "uncovered"), "unknown");
    assert_eq!(status_of(&v, "accessibility"), "unknown");
    // A locked phone is not read at all.
    assert_eq!(fake.with(|s| s.phone_reads), 0);
    nothing_sent(&fake);
}

#[tokio::test]
async fn a_system_surface_in_front_of_the_app_fails_uncovered() {
    let fake = Fake::showing(covered());
    let v = ready(&fake).await;
    only_fails(&v, "uncovered");
    // The reason says what kind of thing is in front, never its text.
    let row = &v["checks"][2];
    assert_eq!(row["reason"], "a system alert, banner or panel is in front of the app");
    nothing_sent(&fake);
}

#[tokio::test]
async fn low_battery_not_charging_fails_battery() {
    let fake = good();
    fake.with(|s| s.battery = Some(Battery { level: 5, charging: Some(false) }));
    let v = ready(&fake).await;
    only_fails(&v, "battery");
    assert_eq!(v["checks"][3]["reason"], "the battery is at 5% and not charging");
}

#[tokio::test]
async fn silent_reading_fails_accessibility() {
    let fake = good();
    fake.with(|s| s.silent = true);
    let v = ready(&fake).await;
    only_fails(&v, "accessibility");
    assert_eq!(status_of(&v, "uncovered"), "unknown");
}

#[tokio::test]
async fn unreachable_fails_only_connected() {
    let fake = good();
    fake.with(|s| s.reachable = Err("no route to the phone".into()));
    let v = ready(&fake).await;
    only_fails(&v, "connected");
    for id in &ROWS[1..] {
        let row = v["checks"].as_array().unwrap().iter().find(|c| c["check"] == *id).unwrap();
        assert_eq!(row["status"], "unknown");
        assert_eq!(row["reason"], "phone not connected");
    }
    // The route's own error (which may name the phone) is not quoted.
    assert!(!v.to_string().contains("no route to the phone"));
    assert_eq!(fake.with(|s| s.phone_reads), 0);
}

#[tokio::test]
async fn unreadable_lock_and_battery_are_unknown_and_still_ready() {
    let fake = good();
    fake.with(|s| {
        s.locked = None;
        s.battery = None;
    });
    let v = ready(&fake).await;
    assert_eq!(v["ready"], true, "{v}");
    assert_eq!(status_of(&v, "unlocked"), "unknown");
    assert_eq!(status_of(&v, "battery"), "unknown");
    assert_eq!(status_of(&v, "uncovered"), "ok");
}

#[test]
fn battery_rows() {
    let row = |b: Option<Battery>| {
        let f = Facts {
            connected: Some(Ok(())),
            locked: Some(Some(false)),
            battery: Some(b),
            look: Some(Look::Failed("x".into())),
        };
        rows(&f, false)[3].status
    };
    let b = |level, charging| Some(Battery { level, charging });
    assert_eq!(row(b(10, Some(false))), Status::Fail, "the cutoff is inclusive");
    assert_eq!(row(b(11, Some(false))), Status::Ok);
    assert_eq!(row(b(5, Some(true))), Status::Ok, "charging is never fail");
    assert_eq!(row(b(5, None)), Status::Ok, "charging not known is never fail");
    assert_eq!(row(None), Status::Unknown);
}

#[test]
fn cover_kinds() {
    assert_eq!(cover(&screen("Demo", 1.0, 1.0, vec![])), Cover::Clear);
    assert_eq!(cover(&covered()), Cover::Covered);
    let mut home = screen("x", 1.0, 1.0, vec![]);
    home.apps = vec![AppInfo { pid: 2, name: None, bundle_id: None }];
    assert_eq!(cover(&home), Cover::Unsure, "the home screen does not count as covering");
    assert_eq!(cover(&Screen::default()), Cover::Unsure);
}

#[test]
fn late_rows_are_unknown_and_ready() {
    let r = rows(&Facts::default(), false);
    assert!(r.iter().all(|r| r.status == Status::Unknown && r.reason == "no answer in time"), "{r:?}");
    assert!(failing(&r).is_empty());
    let f = Facts { connected: Some(Ok(())), locked: Some(Some(false)), ..Facts::default() };
    let r = rows(&f, false);
    assert_eq!(r[0].status, Status::Ok);
    assert!(r[2..].iter().all(|r| r.status == Status::Unknown && r.reason == "no answer in time"), "{r:?}");
}

#[tokio::test(start_paused = true)]
async fn the_check_keeps_to_its_time() {
    let fake = good();
    // The reading would take longer than the whole check.
    fake.with(|s| s.read_cost = Duration::from_secs(60));
    let mut ctx = ctx_on(&fake);
    let started = tokio::time::Instant::now();
    let f = facts(&mut ctx, LIMIT).await;
    assert!(started.elapsed() <= LIMIT, "{:?}", started.elapsed());
    let r = rows(&f, false);
    assert_eq!(r[4].status, Status::Unknown);
    assert_eq!(r[4].reason, "no answer in time");
    assert!(failing(&r).is_empty());
}

#[tokio::test]
async fn ready_takes_no_arguments() {
    let mut ctx = ctx_on(&good());
    let e = run(&mut ctx, json!({"x": 1})).await.unwrap_err();
    assert_eq!(e.code, crate::codes::INVALID_ARGUMENT);
    assert!(run(&mut ctx, json!({})).await.is_ok());
}

#[test]
fn gate_wanted_reads_and_removes_the_argument() {
    let mut a = json!({"code": "x", "check_ready": true});
    assert!(gate_wanted(&mut a, false).unwrap());
    assert_eq!(a, json!({"code": "x"}));
    let mut a = json!({"code": "x", "check_ready": false});
    assert!(!gate_wanted(&mut a, true).unwrap(), "an explicit false wins over the config key");
    let mut a = json!({"code": "x"});
    assert!(gate_wanted(&mut a, true).unwrap());
    assert!(!gate_wanted(&mut a, false).unwrap());
    let mut a = json!({"check_ready": "yes"});
    assert_eq!(gate_wanted(&mut a, false).unwrap_err().code, crate::codes::INVALID_ARGUMENT);
}

#[test]
fn not_ready_names_every_failing_row() {
    let f = Facts {
        connected: Some(Ok(())),
        locked: Some(Some(true)),
        battery: Some(Some(Battery { level: 5, charging: Some(false) })),
        look: None,
    };
    let e = not_ready(&rows(&f, false));
    assert_eq!(e.code, crate::codes::PHONE_NOT_READY);
    assert_eq!(e.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(e.message, "the phone is not ready: unlocked, battery");
    assert_eq!(e.extra["failing"], json!(["unlocked", "battery"]));
    assert_eq!(e.extra["checks"].as_array().unwrap().len(), 5);
    let hint = e.hint.unwrap();
    assert!(hint.contains("Unlock") && hint.contains("charger"), "{hint}");
}
