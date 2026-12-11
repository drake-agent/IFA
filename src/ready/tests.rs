//! The readiness rows and probes against the fake phone (attack cases A2,
//! A5, A8–A12; the gate around scripts and batches is in the daemon's tests).

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::*;
use crate::config::Config;
use crate::device::fake::{Fake, el, screen};
use crate::device::session::Session;
use crate::model::tree::AppInfo;

fn ctx(fake: &Fake) -> Ctx {
    let config = Arc::new(Config::default());
    Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config))
}

fn home() -> Screen {
    let mut s = screen("x", 402.0, 874.0, vec![]);
    s.apps[0].name = None;
    s
}

/// A system surface (a banner, an alert, a Center) over a named app.
fn over_app(label: &str) -> Screen {
    let mut s = screen("Mail", 402.0, 874.0, vec![el("b", "button", Some(label), (8.0, 40.0, 386.0, 90.0))]);
    s.apps.insert(0, AppInfo { pid: 2, name: None, bundle_id: None });
    s
}

fn control_center() -> Screen {
    let mut s = home();
    let mut focus = el("f", "button", Some("Focus"), (20.0, 300.0, 150.0, 60.0));
    focus.on_screen = true;
    s.elements.push(focus);
    s
}

fn healthy() -> Facts {
    Facts {
        route: Some(Ok(())),
        locked: Some(Some(false)),
        battery: Some(Battery { level: Some(80), charging: Some(false) }),
        ax: Some(AxProbe::Answered(Some(screen("Notes", 402.0, 874.0, vec![])))),
        control_center: false,
    }
}

fn statuses(rows: &[Row]) -> Vec<(&'static str, Status)> {
    rows.iter().map(|r| (r.id, r.status)).collect()
}

fn status(rows: &[Row], id: &str) -> Status {
    rows.iter().find(|r| r.id == id).unwrap().status
}

fn failing(f: &Fields) -> Vec<String> {
    f["failing"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
}

#[test]
fn all_good_is_ready_with_every_row_ok_in_order() {
    let rows = rows(&healthy(), false);
    use Status::Ok;
    assert_eq!(
        statuses(&rows),
        [("connected", Ok), ("unlocked", Ok), ("uncovered", Ok), ("battery", Ok), ("accessibility", Ok)]
    );
    let r = result(&rows);
    assert_eq!(r["ready"], true);
    assert_eq!(failing(&r), Vec::<String>::new());
    assert!(rows.iter().all(|r| r.hint.is_none() && !r.reason.is_empty()));
}

#[test]
fn one_failure_at_a_time_fails_only_that_row() {
    let cases: Vec<(&str, Facts)> = vec![
        ("unlocked", Facts { locked: Some(Some(true)), ax: None, ..healthy() }),
        ("uncovered", Facts { ax: Some(AxProbe::Answered(Some(over_app("New message")))), ..healthy() }),
        ("battery", Facts { battery: Some(Battery { level: Some(5), charging: Some(false) }), ..healthy() }),
        ("accessibility", Facts { ax: Some(AxProbe::Silent), ..healthy() }),
        ("connected", Facts { route: Some(Err("refused".into())), ..Facts::default() }),
    ];
    for (id, facts) in cases {
        let rows = rows(&facts, false);
        let r = result(&rows);
        assert_eq!(r["ready"], false, "{id}");
        assert_eq!(failing(&r), [id], "{id}");
        let row = rows.iter().find(|r| r.id == id).unwrap();
        assert!(row.hint.as_deref().is_some_and(|h| !h.is_empty()), "{id} needs a hint");
    }
}

#[test]
fn unreadable_lock_and_battery_are_unknown_and_still_ready() {
    let facts = Facts { locked: Some(None), battery: Some(Battery::default()), ..healthy() };
    let rows = rows(&facts, false);
    assert_eq!(status(&rows, "unlocked"), Status::Unknown);
    assert_eq!(status(&rows, "battery"), Status::Unknown);
    assert_eq!(result(&rows)["ready"], true);
}

/// A9: a phone that does not answer fails `connected` alone; the rest are
/// unknown "phone not connected".
#[test]
fn unreachable_phone_leaves_the_other_rows_unknown() {
    let rows = rows(&Facts { route: Some(Err("closed before the first reply".into())), ..healthy() }, false);
    assert_eq!(status(&rows, "connected"), Status::Fail);
    for r in &rows[1..] {
        assert_eq!((r.status, r.reason.as_str()), (Status::Unknown, "phone not connected"), "{}", r.id);
    }
}

/// A11: what covers the screen, apart from lock state and ordinary app text.
#[test]
fn covering_ui_is_told_from_the_screen_alone() {
    let mut ordinary =
        screen("Notes", 402.0, 874.0, vec![el("c", "button", Some("Control Center"), (0.0, 0.0, 10.0, 10.0))]);
    ordinary.elements[1].on_screen = true;
    let cases: Vec<(&str, Facts, Status)> = vec![
        (
            "banner over an app",
            Facts { ax: Some(AxProbe::Answered(Some(over_app("Banner")))), ..healthy() },
            Status::Fail,
        ),
        (
            "Notification Center over an app",
            Facts { ax: Some(AxProbe::Answered(Some(over_app("Notification Center")))), ..healthy() },
            Status::Fail,
        ),
        (
            "Control Center",
            Facts { ax: Some(AxProbe::Answered(Some(control_center()))), control_center: true, ..healthy() },
            Status::Fail,
        ),
        // R3: Control Center on a page without the Focus control, or Notification
        // Center, over the Home Screen reads like the Home Screen itself.
        (
            "Home Screen or a panel over it",
            Facts { ax: Some(AxProbe::Answered(Some(home()))), ..healthy() },
            Status::Unknown,
        ),
        (
            "app text saying Control Center",
            Facts { ax: Some(AxProbe::Answered(Some(ordinary))), ..healthy() },
            Status::Ok,
        ),
        (
            "locked with a stale banner tree",
            Facts { locked: Some(Some(true)), ax: Some(AxProbe::Answered(Some(over_app("Banner")))), ..healthy() },
            Status::Unknown,
        ),
        ("unreadable screen", Facts { ax: Some(AxProbe::Answered(None)), ..healthy() }, Status::Unknown),
    ];
    for (name, facts, want) in cases {
        assert_eq!(status(&rows(&facts, false), "uncovered"), want, "{name}");
    }
    // A readable tree never stands in for the lock report.
    let rows = rows(&Facts { locked: Some(None), ax: Some(AxProbe::Answered(Some(home()))), ..healthy() }, false);
    assert_eq!(status(&rows, "unlocked"), Status::Unknown);
    assert_eq!(status(&rows, "uncovered"), Status::Unknown);
}

/// A11: Control Center is found on the fake's screen through the dnd names.
#[tokio::test(start_paused = true)]
async fn control_center_is_found_by_the_probe() {
    let fake = Fake::showing(control_center());
    let mut c = ctx(&fake);
    let f = facts(&mut c, Instant::now() + LIMIT).await;
    assert!(f.control_center);
    assert_eq!(status(&rows(&f, false), "uncovered"), Status::Fail);
}

/// A12: the threshold and the charging evidence.
#[test]
fn battery_uses_the_threshold_and_charging_evidence() {
    let cases = [
        (Some(11), None, Status::Ok),
        (Some(10), Some(false), Status::Fail),
        (Some(10), Some(true), Status::Ok),
        (Some(5), None, Status::Unknown),
        (None, Some(true), Status::Ok),
        (None, Some(false), Status::Unknown),
        (None, None, Status::Unknown),
    ];
    for (level, charging, want) in cases {
        let rows = rows(&Facts { battery: Some(Battery { level, charging }), ..healthy() }, false);
        assert_eq!(status(&rows, "battery"), want, "{level:?} {charging:?}");
    }
}

/// A10: how each accessibility probe outcome reads.
#[test]
fn accessibility_fails_only_on_silence() {
    let cases = [
        (Some(AxProbe::Silent), Status::Fail),
        (Some(AxProbe::Closed), Status::Unknown),
        (Some(AxProbe::NotStarted), Status::Unknown),
        (None, Status::Unknown),
        (Some(AxProbe::Answered(None)), Status::Ok),
    ];
    for (ax, want) in cases {
        let rows = rows(&Facts { ax: ax.clone(), ..healthy() }, false);
        assert_eq!(status(&rows, "accessibility"), want, "{ax:?}");
    }
}

/// A5: no phone id and no screen text in any reason or hint, in either
/// language; hints come in the language asked for.
#[test]
fn reasons_and_hints_quote_neither_ids_nor_screen_text() {
    const ROUTE_CANARY: &str = "00008110-CANARY0ROUTE0001";
    const SCREEN_CANARY: &str = "canary-banner-private-text";
    let route = Facts { route: Some(Err(format!("no phone {ROUTE_CANARY}"))), ..Facts::default() };
    let banner = Facts {
        locked: Some(Some(true)),
        battery: Some(Battery { level: Some(3), charging: Some(false) }),
        ..healthy()
    };
    let covered = Facts { ax: Some(AxProbe::Answered(Some(over_app(SCREEN_CANARY)))), ..healthy() };
    for facts in [route, banner, covered] {
        let ko = Value::Object(result(&rows(&facts, true))).to_string();
        let en = Value::Object(result(&rows(&facts, false))).to_string();
        for text in [&ko, &en] {
            assert!(!text.contains(ROUTE_CANARY) && !text.contains(SCREEN_CANARY), "{text}");
        }
        assert!(ko.chars().any(|c| ('가'..='힣').contains(&c)), "{ko}");
        assert!(en.is_ascii(), "{en}");
    }
}

/// A2: a check only reads, even when accessibility is silent or cannot
/// start: no input, launch, key, clipboard, reset or stream stop, and no
/// phone read (the path that may restart accessibility).
#[tokio::test(start_paused = true)]
async fn a_check_only_reads() {
    for ax in [AxProbe::Silent, AxProbe::NotStarted] {
        let fake = Fake::new();
        fake.with(|s| s.ax = Some(ax.clone()));
        let mut c = ctx(&fake);
        let r = check(&mut c, Instant::now() + LIMIT).await;
        assert!(r["rows"].is_array());
        fake.with(|s| {
            assert_eq!(s.probes, ["route", "lock", "battery", "ax"]);
            assert_eq!(s.phone_reads, 0);
            assert!(s.gestures.is_empty() && s.launches.is_empty() && s.key_presses.is_empty());
            assert_eq!((s.input_opens, s.attaches), (0, 0));
            assert!(s.clip_sets.is_empty() && s.resets.is_empty() && s.media_stops.is_empty());
        });
    }
}

/// A9: no other probe runs once the phone does not answer.
#[tokio::test(start_paused = true)]
async fn an_unreachable_phone_is_probed_once() {
    let fake = Fake::new();
    fake.with(|s| s.route = Err("the connection closed before the first reply".into()));
    let r = check(&mut ctx(&fake), Instant::now() + LIMIT).await;
    assert_eq!(failing(&r), ["connected"]);
    assert_eq!(fake.with(|s| s.probes.clone()), ["route"]);
}

/// A locked phone skips the accessibility read.
#[tokio::test(start_paused = true)]
async fn a_locked_phone_is_not_read() {
    let fake = Fake::showing(home());
    fake.with(|s| s.locked = Some(true));
    let r = check(&mut ctx(&fake), Instant::now() + LIMIT).await;
    assert_eq!(failing(&r), ["unlocked"]);
    assert_eq!(fake.with(|s| s.probes.clone()), ["route", "lock", "battery"]);
}

/// A8: the limit keeps rows already found; the pending accessibility read
/// is unknown "no answer in time"; the check ends at the limit.
#[tokio::test(start_paused = true)]
async fn the_limit_keeps_finished_rows() {
    for (level, ready) in [(5, false), (80, true)] {
        let fake = Fake::showing(home());
        fake.with(|s| {
            s.ax_cost = Duration::from_secs(40);
            s.battery = Battery { level: Some(level), charging: Some(false) };
        });
        let start = Instant::now();
        let r = check(&mut ctx(&fake), start + LIMIT).await;
        assert_eq!(Instant::now() - start, LIMIT);
        assert_eq!(r["ready"], ready);
        let ids: Vec<&str> = r["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["connected", "unlocked", "uncovered", "battery", "accessibility"]);
        let ax = &r["rows"][4];
        assert_eq!((ax["status"].as_str(), ax["reason"].as_str()), (Some("unknown"), Some("no answer in time")));
        assert_eq!(r["rows"][3]["status"], if ready { "ok" } else { "fail" });
    }
}

/// A7 (daemon side): omission follows the config; true and false decide.
#[test]
fn the_gate_setting() {
    for (asked, config_on, want) in [
        (None, false, false),
        (None, true, true),
        (Some(Value::Null), true, true),
        (Some(Value::Bool(true)), false, true),
        (Some(Value::Bool(false)), true, false),
    ] {
        let mut args = serde_json::json!({"code": "return 1"});
        if let Some(v) = asked.clone() {
            args["check_ready"] = v;
        }
        let (rest, on) = wanted(args, config_on).unwrap();
        assert_eq!(on, want, "{asked:?} {config_on}");
        assert_eq!(rest, serde_json::json!({"code": "return 1"}), "check_ready is taken out");
    }
    let bad = wanted(serde_json::json!({"check_ready": "yes"}), false).unwrap_err();
    assert_eq!(bad.code, codes::INVALID_ARGUMENT);
}

/// A6: the gate ends at 30 s or the request's deadline, whichever is first.
#[tokio::test(start_paused = true)]
async fn the_gate_deadline_is_the_earlier_one() {
    let now = Instant::now();
    assert_eq!(gate_deadline(now + Duration::from_secs(900)), now + LIMIT);
    assert_eq!(gate_deadline(now + Duration::from_secs(5)), now + Duration::from_secs(5));
}

#[test]
fn the_verdict_names_every_failing_row_at_the_top_level() {
    let facts = Facts {
        locked: Some(Some(true)),
        battery: Some(Battery { level: Some(5), charging: Some(false) }),
        ..healthy()
    };
    let f = verdict(&result(&rows(&facts, false))).unwrap_err();
    assert_eq!(f.code, codes::PHONE_NOT_READY);
    assert_eq!(f.outcome, crate::reply::Outcome::NotSent);
    assert!(f.message.contains("unlocked") && f.message.contains("battery"), "{}", f.message);
    let v = f.to_json(0);
    assert_eq!(v["failing"], serde_json::json!(["unlocked", "battery"]));
    assert!(v["error"].get("failing").is_none());
    assert!(verdict(&result(&rows(&healthy(), false))).is_ok());
}

/// A6: a check that learned nothing fails closed and says why.
#[test]
fn a_check_with_no_answer_fails_closed() {
    let nothing = verdict(&result(&rows(&Facts::default(), false))).unwrap_err();
    assert_eq!(nothing.code, codes::PHONE_NOT_READY);
    assert!(nothing.message.contains("no answer"), "{}", nothing.message);
    assert!(verdict(&Fields::new()).is_err());
}
