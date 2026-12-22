//! The wait and hang rules over the real request path: `request_at` to
//! `serve`, the session lock and the watchdog, in process, over one fake
//! phone, with shortened budgets and extra time. Scripts run on their own
//! thread, so these tests use real time. The watchdog records its stop here
//! instead of ending the test process.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::client::{Opts, request_at, request_line};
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
    daemon_with(dir, fake, |d| {
        d.budgets = budgets.iter().copied().collect();
        d.stall = stall;
    })
}

/// [`daemon_at`] with the daemon set up by `tune`.
fn daemon_with(dir: &Path, fake: &Fake, tune: impl FnOnce(&mut Daemon)) -> Arc<Daemon> {
    let config = Arc::new(Config::default());
    let ctx = Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config.clone()));
    let mut d = Daemon::new(
        "FAKE",
        "s".into(),
        config,
        Endpoint::in_dir(dir, "FAKE"),
        State { ctx: Some(ctx), recovered: Vec::new() },
    );
    d.extra = EXTRA;
    tune(&mut d);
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
    let script = ("script", secs(8));
    let status = ("status", secs(1));
    let d = daemon_at(dir.path(), &fake, &[script, status], Some(("status", silence)));
    let ep = d.ep.clone();

    let mp4 = dir.path().join("rec.mp4");
    let rec = request_at(&ep, "record", json!({"action": "start", "path": mp4}), &opts()).await.unwrap();
    assert_eq!(rec["state"], "recording", "{rec}");

    let long_ep = ep.clone();
    let code = "sleep(3000); return 1";
    let long = tokio::spawn(async move { request_at(&long_ep, "script", json!({"code": code}), &opts()).await });
    let until = Instant::now() + secs(5);
    while d.session.running().borrow().is_none() {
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
    assert_eq!(e.code, crate::codes::DAEMON_TIMEOUT, "{v}");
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

// Real case (R1): an `ifa ready` queued behind a `read` stops reading, so its
// `queued` line cannot be written. When the read ends, the turn is still
// taken and watched at `ready`'s budget (1 s) + extra (1 s), so the daemon
// stops instead of holding the session unwatched.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_client_that_stops_reading_is_watched_when_its_turn_comes() {
    let dir = short_dir();
    let fake = recordable();
    fake.with(|s| s.read_blocks = Duration::from_millis(500));
    let d = daemon_with(dir.path(), &fake, |d| {
        d.budgets = [("ready", Duration::from_secs(1))].into_iter().collect();
        d.queued_stall = Duration::from_secs(30);
    });

    let read_ep = d.ep.clone();
    let read = tokio::spawn(async move { request_at(&read_ep, "read", json!({}), &opts()).await });
    let until = Instant::now() + Duration::from_secs(5);
    while d.session.running().borrow().is_none() {
        assert!(Instant::now() < until, "the read never held the session");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut client = std::os::unix::net::UnixStream::connect(&d.ep.sock).unwrap();
    std::io::Write::write_all(&mut client, request_line("s", "ready", &json!({})).as_bytes()).unwrap();

    assert_eq!(read.await.unwrap().unwrap()["ok"], true);
    let budget = d.session.running().borrow().as_ref().map(|r| r.budget);
    assert_eq!(stop_within(&d, Duration::from_secs(4)).await, vec![2], "the turn was held unwatched ({budget:?})");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
    drop(client);
}

/// Wait up to `within` for the watchdog's stop; its recorded cutoffs.
async fn stop_within(d: &Daemon, within: Duration) -> Vec<u64> {
    let until = Instant::now() + within;
    while stops(d).is_empty() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stops(d)
}

/// A log sink that never returns in time.
fn stuck_log(_: &str) {
    std::thread::sleep(Duration::from_secs(30));
}

/// A raw client: sends `line`, then reads lines until the connection ends or
/// `within`.
async fn every_line(sock: &Path, line: &str, within: Duration) -> Vec<Value> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut s = tokio::net::UnixStream::connect(sock).await.unwrap();
    s.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    let mut r = tokio::io::BufReader::new(s);
    let mut out = Vec::new();
    let until = tokio::time::Instant::now() + within;
    loop {
        let mut buf = String::new();
        match tokio::time::timeout_at(until, r.read_line(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => out.push(serde_json::from_str::<Value>(buf.trim()).unwrap()),
            _ => return out,
        }
    }
}

/// A raw client: sends `line`, then reads lines until a reply or `within`.
async fn raw_lines(sock: &Path, line: &str, within: Duration) -> Vec<Value> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut s = tokio::net::UnixStream::connect(sock).await.unwrap();
    s.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    let mut r = tokio::io::BufReader::new(s);
    let mut out = Vec::new();
    let until = tokio::time::Instant::now() + within;
    loop {
        let mut buf = String::new();
        match tokio::time::timeout_at(until, r.read_line(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => {}
            _ => return out,
        }
        let Ok(v) = serde_json::from_str::<Value>(buf.trim()) else { return out };
        let done = v.get("ok").is_some();
        out.push(v);
        if done {
            return out;
        }
    }
}

// Real case (R1): the daemon's log is a pipe nobody drains, and the hung
// request's client stopped reading with its socket full. The watchdog still
// stops the daemon at the hold's budget (1 s) + extra (1 s) and removes its
// files: nothing on its path waits on the log or the client.
#[tokio::test(flavor = "multi_thread")]
async fn a_hung_daemon_stops_with_its_log_and_its_client_blocked() {
    let dir = short_dir();
    let fake = recordable();
    fake.with(|s| s.read_blocks = Duration::from_secs(5));
    let d = daemon_with(dir.path(), &fake, |d| {
        d.budgets = [("read", Duration::from_secs(1))].into_iter().collect();
        d.log_sink = stuck_log;
    });

    // The client sends `read` and never reads again.
    let mut client = std::os::unix::net::UnixStream::connect(&d.ep.sock).unwrap();
    std::io::Write::write_all(&mut client, request_line("s", "read", &json!({})).as_bytes()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let back = loop {
        if let Some(b) = d.session.running().borrow().as_ref().and_then(|r| r.back.clone()) {
            break b;
        }
        assert!(Instant::now() < until, "the read never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    // Fill the daemon's side of that connection until a write would block.
    let junk = vec![b'x'; 64 * 1024];
    let mut filled = 0;
    while let Ok(n) = std::io::Write::write(&mut &back.s, &junk) {
        filled += n;
    }
    assert!(filled > 0);

    assert_eq!(stop_within(&d, Duration::from_secs(4)).await, vec![2], "the hung daemon did not stop");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
    drop(client);
}

// Real case (R1): `ifa stop` reaches a daemon whose phone link never lets go
// while it shuts down, and the log pipe is stuck. `shutdown` holds the
// session with its client, which keeps reading; at the `shutdown` budget
// (1 s) + extra (1 s) the watchdog sends that client one `daemon_timeout`
// line, removes the files and stops the daemon.
#[tokio::test(flavor = "multi_thread")]
async fn a_hung_shutdown_is_watched_and_its_client_told() {
    let dir = short_dir();
    let fake = recordable();
    fake.with(|s| s.shutdown_blocks = Duration::from_secs(6));
    let d = daemon_with(dir.path(), &fake, |d| {
        d.budgets = [("shutdown", Duration::from_secs(1))].into_iter().collect();
        d.log_sink = stuck_log;
    });

    let stop = request_line("s", "shutdown", &Value::Null);
    // Read on past the first reply, until the phone lets go (6 s) and the
    // connection ends: the client gets one reply only.
    let lines = every_line(&d.ep.sock, stop.trim(), Duration::from_secs(9)).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].pointer("/error/code"), Some(&json!(crate::codes::DAEMON_TIMEOUT)), "{lines:?}");
    assert_eq!(stop_within(&d, Duration::from_secs(2)).await, vec![2], "the hung shutdown did not stop the daemon");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
}

// Real case (R2): `ifa view` whose video start hangs on the phone holds the
// session; an `ifa ready` sent behind it is told the view holds it, and the
// watchdog stops the daemon at the view's budget (1 s) + extra (1 s).
#[tokio::test(flavor = "multi_thread")]
async fn a_view_hung_at_start_is_watched_and_named_to_the_queue() {
    let dir = short_dir();
    let fake = recordable();
    fake.with(|s| s.video_blocks = Duration::from_secs(6));
    let d = daemon_at(dir.path(), &fake, &[("view", Duration::from_secs(1))], None);

    let view_ep = d.ep.clone();
    let view = tokio::spawn(async move { request_at(&view_ep, "view", json!({}), &opts()).await });
    let until = Instant::now() + Duration::from_secs(5);
    while d.session.running().borrow().is_none() {
        assert!(Instant::now() < until, "the view never held the session");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let ready = json!({"build": "s", "cmd": "ready", "args": {}}).to_string();
    let sock = d.ep.sock.clone();
    let queued = tokio::spawn(async move { raw_lines(&sock, &ready, Duration::from_secs(3)).await });

    assert_eq!(stop_within(&d, Duration::from_secs(4)).await, vec![2], "the hung view did not stop the daemon");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
    let v = view.await.unwrap().unwrap();
    assert_eq!(v.pointer("/error/code"), Some(&json!(crate::codes::DAEMON_TIMEOUT)), "{v}");

    let lines = queued.await.unwrap();
    let first = lines.first().expect("a queued line");
    assert_eq!(first["queued"], true, "{lines:?}");
    assert_eq!(first["running"]["budget_ms"], 1000, "{lines:?}");
}

// Real case (R2): a browser opens `ifa view` and stops reading before the
// daemon answers, so the view's reply cannot be written. The view start holds
// the session until that reply is written, so the watchdog stops the daemon at
// the view's budget (1 s) + extra (1 s).
#[tokio::test(flavor = "multi_thread")]
async fn a_view_whose_client_stops_reading_before_its_reply_is_watched() {
    let dir = short_dir();
    let fake = recordable();
    fake.with(|s| s.video_blocks = Duration::from_millis(500));
    let d = daemon_at(dir.path(), &fake, &[("view", Duration::from_secs(1))], None);

    let mut client = std::os::unix::net::UnixStream::connect(&d.ep.sock).unwrap();
    std::io::Write::write_all(&mut client, request_line("s", "view", &json!({})).as_bytes()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let back = loop {
        if let Some(b) = d.session.running().borrow().as_ref().and_then(|r| r.back.clone()) {
            break b;
        }
        assert!(Instant::now() < until, "the view never held the session");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    // Fill the daemon's side of that connection before the view opens.
    let junk = vec![b'x'; 64 * 1024];
    while std::io::Write::write(&mut &back.s, &junk).is_ok() {}

    assert_eq!(stop_within(&d, Duration::from_secs(4)).await, vec![2], "the view's blocked reply was not watched");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
    drop(client);
}

// Real case (R2): the view ends and the phone cleanup after it hangs; it
// holds the session with no client to tell, and the watchdog stops the
// daemon at the view's budget (1 s) + extra (1 s).
#[tokio::test(flavor = "multi_thread")]
async fn a_view_hung_in_its_close_cleanup_is_watched() {
    let dir = short_dir();
    let fake = recordable();
    // Only the stop on the phone after a view asks the media status.
    fake.with(|s| s.media_status_blocks = Duration::from_secs(6));
    let d = daemon_at(dir.path(), &fake, &[("view", Duration::from_secs(1))], None);

    let view = json!({"build": "s", "cmd": "view", "args": {}}).to_string();
    // The client reads the reply line and leaves.
    let lines = raw_lines(&d.ep.sock, &view, Duration::from_secs(5)).await;
    assert_eq!(lines.last().map(|v| v["ok"].clone()), Some(json!(true)), "{lines:?}");
    let until = Instant::now() + Duration::from_secs(5);
    while d.session.running().borrow().is_none() {
        assert!(Instant::now() < until, "the cleanup never held the session");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let ready = json!({"build": "s", "cmd": "ready", "args": {}}).to_string();
    let sock = d.ep.sock.clone();
    let queued = tokio::spawn(async move { raw_lines(&sock, &ready, Duration::from_secs(3)).await });

    assert_eq!(stop_within(&d, Duration::from_secs(5)).await, vec![2], "the hung cleanup did not stop the daemon");
    assert!(!d.ep.pid.exists() && !d.ep.sock.exists(), "the stopped daemon's files stayed");
    let lines = queued.await.unwrap();
    let first = lines.first().expect("a queued line");
    assert_eq!(first["queued"], true, "{lines:?}");
    assert_eq!(first["running"]["budget_ms"], 1000, "{lines:?}");
}

// Real case (R2): `ifa view` opened while another client's long `script`
// runs. The view waits in the queue (time queued never counts), gets its
// first reply once the script ends, and then streams; nothing is stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_view_queued_behind_a_healthy_long_request_replies_and_streams() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    let dir = short_dir();
    let fake = recordable();
    let secs = Duration::from_secs;
    let script = ("script", secs(8));
    let view = ("view", secs(1));
    let d = daemon_at(dir.path(), &fake, &[script, view], None);
    let ep = d.ep.clone();

    let long_ep = ep.clone();
    let code = "sleep(3000); return 1";
    let long = tokio::spawn(async move { request_at(&long_ep, "script", json!({"code": code}), &opts()).await });
    let until = Instant::now() + secs(5);
    while d.session.running().borrow().is_none() {
        assert!(Instant::now() < until, "the script never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let mut s = tokio::net::UnixStream::connect(&ep.sock).await.unwrap();
    s.write_all(request_line("s", "view", &json!({})).as_bytes()).await.unwrap();
    let mut r = tokio::io::BufReader::new(s);
    let mut lines = Vec::new();
    let reply = loop {
        let mut buf = String::new();
        let n = tokio::time::timeout(secs(8), r.read_line(&mut buf)).await.expect("no line in time").unwrap();
        assert!(n > 0, "closed before the reply: {lines:?}");
        let v: Value = serde_json::from_str(buf.trim()).unwrap();
        if v.get("ok").is_some() {
            break v;
        }
        lines.push(v);
    };
    assert_eq!(reply["ok"], true, "{reply} after {lines:?}");
    assert_eq!(lines.first().map(|v| v["queued"].clone()), Some(json!(true)), "{lines:?}");
    assert_eq!(lines.last().map(|v| v["started"].clone()), Some(json!(true)), "{lines:?}");

    let mut first = [0u8; 1];
    let n = tokio::time::timeout(secs(3), r.read(&mut first)).await.expect("no frame in time").unwrap();
    assert_eq!(n, 1, "the view sent no frame after its reply");

    let long = long.await.unwrap().unwrap();
    assert_eq!(long["ok"], true, "{long}");
    assert!(stops(&d).is_empty(), "the watchdog stopped a healthy daemon");
    assert!(d.ep.sock.exists() && d.ep.pid.exists(), "the daemon's files were removed");
}

// Real case: the script-recording watcher polls on the same beat as
// housekeeping, so it can hold the session for an instant at every tick; an
// idle daemon must still exit right after, not lose the tick each time.
#[tokio::test(start_paused = true)]
async fn housekeeping_that_finds_the_session_busy_runs_soon_after() {
    let dir = short_dir();
    let d = daemon_with(dir.path(), &recordable(), |d| {
        d.last = std::sync::Mutex::new(Instant::now().checked_sub(Duration::from_secs(3600)).unwrap());
    });
    let keeping = tokio::spawn(housekeeping(d.clone()));
    let held = d.session.take(Duration::from_secs(90), None).await;
    tokio::time::sleep(TICK + Duration::from_millis(10)).await;
    assert!(!keeping.is_finished(), "ran while the session was held");
    drop(held);
    tokio::time::timeout(TICK / 5, keeping).await.expect("the busy tick was lost").unwrap();
    assert!(!d.ep.sock.exists(), "the idle daemon left its socket");
}
