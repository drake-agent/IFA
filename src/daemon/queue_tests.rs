//! The client's wait rule over the real request path: `request_at` to `serve`
//! and the session lock, in process, over one fake phone, with shortened
//! budgets. Scripts run on their own thread, so these tests use real time.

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

/// A daemon over `fake` serving in `dir`, with shortened budgets.
fn daemon_at(dir: &Path, fake: &Fake, budgets: &[(&'static str, Duration)]) -> Arc<Daemon> {
    let config = Arc::new(Config::default());
    let ctx = Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config.clone()));
    let mut d = Daemon::new("FAKE", "s".into(), config, Endpoint::in_dir(dir, "FAKE"), State { ctx: Some(ctx) });
    d.budgets = budgets.iter().copied().collect();
    let d = Arc::new(d);
    let listener = tokio::net::UnixListener::bind(&d.ep.sock).unwrap();
    tokio::spawn(accept_loop(listener, d.clone()));
    d
}

/// The client's extra time, shortened from 100 s to 1 s.
fn opts() -> Opts {
    Opts { stamp: "s".into(), extra: Duration::from_secs(1), spawn: false }
}

/// A process that is not a daemon, named in the pid file.
fn unrelated(d: &Daemon) -> std::process::Child {
    let other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    std::fs::write(&d.ep.pid, other.id().to_string()).unwrap();
    other
}

// Real case: `ifa ready` (or `ifa read`) sent while a 240 s `script` runs on a
// phone that records; under the old rule the queued client killed the daemon
// at its own budget + 100 s and the recording never published its MP4.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_queued_behind_a_long_one_waits_and_the_recording_publishes() {
    let dir = short_dir();
    let fake = recordable();
    let secs = Duration::from_secs;
    let d = daemon_at(dir.path(), &fake, &[("script", secs(5)), ("status", secs(1))]);
    let mut other = unrelated(&d);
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
    // The old rule gave up at the status budget + extra from the send: 2 s.
    assert!(waited > secs(2), "did not queue past the old patience: {waited:?}");
    assert_eq!(queued["ok"], true, "{queued}");
    assert_eq!(queued["recording"]["state"], "recording", "{queued}");

    let long = long.await.unwrap().unwrap();
    assert_eq!(long["ok"], true, "{long}");
    assert_eq!(long["outputs"]["result"], 1, "{long}");

    let fin = request_at(&ep, "record", json!({"action": "stop"}), &opts()).await.unwrap();
    assert_eq!(fin["state"], "stopped", "{fin}");
    assert!(std::fs::metadata(&mp4).unwrap().len() > 0, "no MP4");
    assert_eq!(fin["bytes"], json!(std::fs::metadata(&mp4).unwrap().len()));

    assert!(d.ep.sock.exists() && d.ep.pid.exists(), "the daemon was stopped");
    assert!(other.try_wait().unwrap().is_none());
    let _ = other.kill();
}

// Real case: the request in front hangs with the session lock held past its
// budget + 100 s (a reset or cleanup that never returns).
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_hung_on_its_running_request_is_stopped() {
    let dir = short_dir();
    let fake = recordable();
    let d = daemon_at(dir.path(), &fake, &[("read", Duration::from_secs(30))]);
    let mut other = unrelated(&d);

    let held = d.state.lock().await;
    d.running.send_replace(Some(Running { budget: Duration::from_secs(1), started: Instant::now() }));

    let sent = Instant::now();
    let e = request_at(&d.ep, "read", json!({}), &opts()).await.unwrap_err();
    let waited = sent.elapsed();
    assert_eq!(e.code, "daemon_timeout");
    assert_eq!(e.outcome, Outcome::Unknown);
    assert_eq!(e.message, "the daemon did not answer within 2 s and was stopped");
    assert!(e.hint.is_some());
    assert_eq!(crate::reply::exit_code(&e.to_json(0)), 2);
    assert!(waited >= Duration::from_millis(1900) && waited < Duration::from_secs(4), "{waited:?}");

    assert!(other.try_wait().unwrap().is_none(), "an unrelated process was killed");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
    assert_eq!(fake.with(|s| s.phone_reads), 0, "the queued read ran");
    drop(held);
    let _ = other.kill();
}
