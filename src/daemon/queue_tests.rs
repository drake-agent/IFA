//! The wait and hang rules over the real request path: `request_at` to
//! `serve`, the session lock and the watchdog, in process, over one fake
//! phone, with shortened budgets and extra time. Scripts run on their own
//! thread, so these tests use real time. The watchdog records its stop here
//! instead of ending the test process.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::client::{Opts, request_at};
use crate::device::fake::{Fake, keyframe, screen};
use crate::device::session::Session;
use crate::reply::Outcome;

fn short_dir() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("iphq").tempdir_in("/tmp").unwrap()
}

/// A phone whose display 1 sends a keyframe, so a recording can start.
fn recordable() -> Fake {
    let fake = Fake::showing(screen("App", 402.0, 874.0, vec![]));
    fake.with(|s| {
        s.read_cost = Duration::ZERO;
        s.feeds.insert(1, vec![keyframe(1, 1000, 1206, 2622)]);
    });
    fake
}

/// The watchdog's extra time, shortened from 100 s.
const EXTRA: Duration = Duration::from_secs(1);

/// A daemon over `fake` serving in `dir` with its watchdog, the extra time
/// [`EXTRA`], shortened budgets and an optional stall; its pid file names it.
fn daemon_at(
    dir: &Path,
    fake: &Fake,
    budgets: &[(&'static str, Duration)],
    stall: Option<(&'static str, Duration)>,
) -> Arc<Daemon> {
    let config = Arc::new(Config::default());
    let ctx = Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config.clone()));
    let mut d = Daemon::new("FAKE", "s".into(), config, Endpoint::in_dir(dir, "FAKE"), State { ctx: Some(ctx) });
    d.budgets = budgets.iter().copied().collect();
    d.extra = EXTRA;
    d.stall = stall;
    let d = Arc::new(d);
    let listener = tokio::net::UnixListener::bind(&d.ep.sock).unwrap();
    std::fs::write(&d.ep.pid, std::process::id().to_string()).unwrap();
    start_watchdog(&d);
    tokio::spawn(accept_loop(listener, d.clone()));
    d
}

fn opts() -> Opts {
    Opts { stamp: "s".into(), spawn: false }
}

fn stops(d: &Daemon) -> Vec<u64> {
    d.stops.lock().unwrap().clone()
}

// Real case: `ifa ready` (or `ifa read`) sent while a 240 s `script` runs on a
// phone that records, and the daemon says nothing to it for longer than the
// extra time; under the old rule the queued client killed the daemon and the
// recording never published its MP4. Here: extra 1 s, a 2 s silence before
// the queued `status` hears its first line, a 3 s script with an 8 s budget
// (more than 3 + 2 + 1).
#[tokio::test(flavor = "multi_thread")]
async fn a_request_queued_behind_a_long_one_waits_through_silence_and_the_recording_publishes() {
    let dir = short_dir();
    let fake = recordable();
    let secs = Duration::from_secs;
    let silence = secs(2);
    assert!(silence >= EXTRA * 3 / 2);
    let d = daemon_at(dir.path(), &fake, &[("script", secs(8)), ("status", secs(1))], Some(("status", silence)));
    let ep = d.ep.clone();

    let mp4 = dir.path().join("rec.mp4");
    let rec = request_at(&ep, "record", json!({"action": "start", "path": mp4}), &opts()).await.unwrap();
    assert_eq!(rec["state"], "recording", "{rec}");

    let long_ep = ep.clone();
    let code = "sleep(3000); return 1";
    let long = tokio::spawn(async move { request_at(&long_ep, "script", json!({"code": code}), &opts()).await });
    let until = Instant::now() + secs(5);
    while d.running.borrow().is_none() {
        assert!(Instant::now() < until, "the script never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let sent = Instant::now();
    let queued = request_at(&ep, "status", Value::Null, &opts()).await.unwrap();
    let waited = sent.elapsed();
    assert!(waited > secs(2), "did not wait through the silence and the queue: {waited:?}");
    assert_eq!(queued["ok"], true, "{queued}");
    assert_eq!(queued["recording"]["state"], "recording", "{queued}");

    let long = long.await.unwrap().unwrap();
    assert_eq!(long["ok"], true, "{long}");
    assert_eq!(long["outputs"]["result"], 1, "{long}");

    let fin = request_at(&ep, "record", json!({"action": "stop"}), &opts()).await.unwrap();
    assert_eq!(fin["state"], "stopped", "{fin}");
    assert!(std::fs::metadata(&mp4).unwrap().len() > 0, "no MP4");
    assert_eq!(fin["bytes"], json!(std::fs::metadata(&mp4).unwrap().len()));

    assert!(stops(&d).is_empty(), "the watchdog stopped a busy daemon");
    assert!(d.ep.sock.exists() && d.ep.pid.exists(), "the daemon's files were removed");
}

// Real case: the running request's phone call never returns and blocks its
// thread, so the budget timer cannot end it. At its budget (1 s) + the extra
// time (1 s) the daemon's own watchdog answers that request's client and
// stops the daemon.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_hung_on_its_running_request_stops_itself() {
    let dir = short_dir();
    let fake = recordable();
    fake.with(|s| s.read_blocks = Duration::from_secs(4));
    let d = daemon_at(dir.path(), &fake, &[("read", Duration::from_secs(1))], None);

    let sent = Instant::now();
    let v = request_at(&d.ep, "read", json!({}), &opts()).await.unwrap();
    let waited = sent.elapsed();
    let e = Fail::from_json(&v).expect("a failure");
    assert_eq!(e.code, "daemon_timeout", "{v}");
    assert_eq!(e.outcome, Outcome::Unknown);
    assert_eq!(e.message, "the daemon did not answer within 2 s and was stopped");
    assert!(e.hint.is_some());
    assert_eq!(crate::reply::exit_code(&v), 2);
    assert!(waited >= Duration::from_millis(1900) && waited < Duration::from_millis(3500), "{waited:?}");

    // The reply goes out just before the stop is recorded.
    let until = Instant::now() + Duration::from_secs(1);
    while stops(&d).is_empty() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(stops(&d), vec![2], "the watchdog did not stop the daemon");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
}
