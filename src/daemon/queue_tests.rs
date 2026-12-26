//! The wait and hang rules over the real request path: `request_at` to
//! `serve`, the session lock and the watchdog, in process, over one fake
//! phone, with shortened budgets and extra time. Scripts run on their own
//! thread, so these tests use real time. The watchdog records its stop here
//! instead of ending the test process.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;

use super::*;
use crate::client::{Opts, request_at, request_line};
use crate::device::fake::{Fake, keyframe, screen};
use crate::device::session::Session;
use crate::reply::{Fail, Outcome};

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
        State {
            ctx: Some(ctx),
            recovered: Vec::new(),
            request_pause: None,
            request_default_scope: false,
            unknown_hold: None,
            in_flight_hold: None,
        },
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
    Opts { stamp: "s".into(), spawn: false, pause_file: None, default_scope: false }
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

#[tokio::test]
async fn daemon_enforces_both_its_own_and_request_pause_files() {
    use tokio::io::AsyncWriteExt;

    let dir = short_dir();
    let daemon_state = dir.path().join("daemon-state.json");
    let req_state = dir.path().join("req-state.json");
    let fake = Fake::showing(screen(
        "Notes",
        402.0,
        874.0,
        vec![crate::device::fake::el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0))],
    ));
    let d = daemon_with(dir.path(), &fake, |d| {
        d.pause_file = Some(daemon_state.clone());
    });

    async fn send_tap(sock: &Path, pause_file: Option<&Path>) -> Value {
        let mut s = tokio::net::UnixStream::connect(sock).await.unwrap();
        let mut req = json!({"build": "s", "cmd": "tap", "args": {"target": "OK"}});
        if let Some(p) = pause_file {
            req["pause_file"] = json!(p);
        }
        let mut line = req.to_string();
        line.push('\n');
        s.write_all(line.as_bytes()).await.unwrap();
        let mut r = tokio::io::BufReader::new(s);
        let mut buf = String::new();
        loop {
            buf.clear();
            let n = r.read_line(&mut buf).await.unwrap();
            assert!(n > 0);
            let v: Value = serde_json::from_str(buf.trim()).unwrap();
            if v.get("ok").is_some() {
                return v;
            }
        }
    }

    // Request's pause_file pauses the phone on an already-running daemon.
    std::fs::write(&req_state, r#"{"version":1,"paused":{"fake":{"paused":true,"reason":"req pause"}}}"#).unwrap();
    let r1 = send_tap(&d.ep.sock, Some(&req_state)).await;
    assert_eq!(r1["ok"], false);
    assert_eq!(r1["error"]["code"], crate::codes::PAUSED_FOR_HUMAN);
    assert_eq!(r1["outcome"], "not_sent");

    // A client passing an unpaused pause_file cannot weaken the daemon's own pause_file.
    std::fs::write(&req_state, r#"{"version":1,"paused":{}}"#).unwrap();
    std::fs::write(&daemon_state, r#"{"version":1,"paused":{"fake":{"paused":true,"reason":"daemon pause"}}}"#)
        .unwrap();
    let r2 = send_tap(&d.ep.sock, Some(&req_state)).await;
    assert_eq!(r2["ok"], false);
    assert_eq!(r2["error"]["code"], crate::codes::PAUSED_FOR_HUMAN);
    assert_eq!(fake.with(|s| s.gestures.len()), 0);

    // request_at forwards its pause_file (as client::request does for default fleet_state_file).
    std::fs::write(&daemon_state, r#"{"version":1,"paused":{}}"#).unwrap();
    std::fs::write(&req_state, r#"{"version":1,"paused":{"fake":{"paused":true,"reason":"default path pause"}}}"#)
        .unwrap();
    let r3 = request_at(
        &d.ep,
        "tap",
        json!({"target": "OK"}),
        &Opts { stamp: "s".into(), spawn: false, pause_file: Some(req_state.clone()), default_scope: false },
    )
    .await
    .unwrap();
    assert_eq!(r3["ok"], false);
    assert_eq!(r3["error"]["code"], crate::codes::PAUSED_FOR_HUMAN);
    assert_eq!(fake.with(|s| s.gestures.len()), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_budget_timeout_preserves_pause_error_and_inputs_sent() {
    let dir = short_dir();
    let req_state = dir.path().join("req-state.json");
    let fake = Fake::showing(screen(
        "Notes",
        402.0,
        874.0,
        vec![crate::device::fake::el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0))],
    ));
    // Long enough for a loaded machine to send both taps of the second batch.
    let d = daemon_at(dir.path(), &fake, &[("batch", Duration::from_secs(4))], None);
    let ep = d.ep.clone();
    let tap_wait = Duration::from_secs(6);

    let fake_watch = fake.clone();
    let sf = req_state.clone();
    let pauser = tokio::spawn(async move {
        let until = Instant::now() + tap_wait;
        while fake_watch.with(|s| s.gestures.is_empty()) {
            assert!(Instant::now() < until, "the budget ended before the tap");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&sf, r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"during sleep"}}}"#)
            .unwrap();
    });

    let res = request_at(
        &ep,
        "batch",
        json!({"steps": [{"tap": "OK"}, {"sleep": 30000}]}),
        &Opts { stamp: "s".into(), spawn: false, pause_file: Some(req_state.clone()), default_scope: false },
    )
    .await
    .unwrap();
    pauser.await.unwrap();
    assert_eq!(res["ok"], false, "{res}");
    assert_eq!(res["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{res}");
    assert_eq!(res["reason"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{res}");
    assert_eq!(res["outcome"], "unknown", "{res}");
    assert_eq!(res["inputs_sent"], 1, "{res}");

    // P1-21: a multi-tap single step counts as 1 input step on daemon budget timeout, matching non-timeout batch exit.
    std::fs::write(&req_state, r#"{"version":1,"paused":{},"resumed":{"fake":"resume-subtest-2"}}"#).unwrap();
    let before_g = fake.with(|s| s.gestures.len());
    let fake_watch2 = fake.clone();
    let sf2 = req_state.clone();
    let pauser2 = tokio::spawn(async move {
        let until = Instant::now() + tap_wait;
        while fake_watch2.with(|s| s.gestures.len() < before_g + 2) {
            assert!(Instant::now() < until, "the budget ended before both taps");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&sf2, r#"{"version":1,"paused":{"fake":{"udid":"FAKE","paused":true,"reason":"after 2-tap"}}}"#)
            .unwrap();
    });
    let res2 = request_at(
        &ep,
        "batch",
        json!({"steps": [{"tap": ["OK", "OK"]}, {"sleep": 30000}]}),
        &Opts { stamp: "s".into(), spawn: false, pause_file: Some(req_state.clone()), default_scope: false },
    )
    .await
    .unwrap();
    pauser2.await.unwrap();
    assert_eq!(res2["ok"], false, "{res2}");
    assert_eq!(res2["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{res2}");
    assert_eq!(res2["outcome"], "unknown", "{res2}");
    assert_eq!(res2["inputs_sent"], 1, "multi-tap single batch step must count as 1 on daemon timeout: {res2}");
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_unknown_outcome_blocks_queued_client_until_pause_file_updates() {
    let dir = short_dir();
    let state = dir.path().join("state.json");
    std::fs::write(&state, r#"{"version":1,"paused":{}}"#).unwrap();
    let fake = Fake::showing(screen(
        "Notes",
        402.0,
        874.0,
        vec![crate::device::fake::el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0))],
    ));
    fake.with(|s| s.fail_gesture = Some(Fail::unknown(crate::codes::INPUT_FAILED, "link lost")));
    let d = daemon_with(dir.path(), &fake, |d| d.pause_file = Some(state.clone()));
    let ep = d.ep.clone();
    let o = Opts { pause_file: Some(state.clone()), ..opts() };
    let first =
        tokio::spawn(
            async move { request_at(&ep, "script", json!({"code": "sleep(150); tap('OK')"}), &o).await.unwrap() },
        );
    let until = Instant::now() + Duration::from_secs(3);
    while d.session.running().borrow().is_none() {
        assert!(Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let second = request_at(&d.ep, "key", json!({"key": "a"}), &Opts { pause_file: Some(state.clone()), ..opts() })
        .await
        .unwrap();
    let first = first.await.unwrap();
    assert_eq!(first["failed_call"]["outcome"], "unknown", "{first}");
    assert_eq!(first["inputs_sent"], 1, "{first}");
    assert_eq!(second["ok"], false, "{second}");
    assert_eq!(second["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{second}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);
    // Read-only commands still work while held; pausing an unrelated phone must NOT clear this phone's hold.
    let read = request_at(&d.ep, "read", json!({}), &Opts { pause_file: Some(state.clone()), ..opts() }).await.unwrap();
    assert_eq!(read["ok"], true, "{read}");
    std::fs::write(&state, r#"{"version":1,"paused":{"other-phone":{"paused":true,"reason":"B"}}}"#).unwrap();
    let still_held = request_at(&d.ep, "key", json!({"key": "a"}), &Opts { pause_file: Some(state.clone()), ..opts() })
        .await
        .unwrap();
    assert_eq!(still_held["ok"], false, "{still_held}");
    assert_eq!(still_held["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{still_held}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);
    // An explicit per-phone resume token releases the hold cleanly.
    std::fs::write(&state, r#"{"version":1,"paused":{},"resumed":{"fake":"resume-token-1"}}"#).unwrap();
    let after = request_at(&d.ep, "key", json!({"key": "a"}), &Opts { pause_file: Some(state.clone()), ..opts() })
        .await
        .unwrap();
    assert_eq!(after["ok"], true, "{after}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_unknown_hold_survives_default_owner_exit_and_idle_restart() {
    let dir = short_dir();
    let state = dir.path().join("state.json");
    std::fs::write(&state, r#"{"version":1,"paused":{}}"#).unwrap();
    let fake = Fake::showing(screen(
        "Notes",
        402.0,
        874.0,
        vec![crate::device::fake::el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0))],
    ));
    fake.with(|s| s.fail_gesture = Some(Fail::unknown(crate::codes::INPUT_FAILED, "lost")));
    let d = daemon_with(dir.path(), &fake, |d| d.pause_file = Some(state.clone()));
    let o = Opts { pause_file: Some(state.clone()), ..opts() };
    let r = request_at(&d.ep, "script", json!({"code": "tap('OK')"}), &o).await.unwrap();
    assert_eq!(r["failed_call"]["outcome"], "unknown", "{r}");

    // Temporary default pause owned by a short-lived process exiting must NOT release this phone's unknown hold.
    let mut child = std::process::Command::new("/bin/cat").stdin(std::process::Stdio::piped()).spawn().unwrap();
    std::fs::write(
        &state,
        json!({"version": 1, "paused": {"default": {"paused": true, "ownerPid": child.id()}}}).to_string(),
    )
    .unwrap();
    let read = request_at(&d.ep, "read", json!({}), &o).await.unwrap();
    assert_eq!(read["ok"], true, "{read}");
    drop(child.stdin.take());
    child.wait().unwrap();
    let still_blocked = request_at(&d.ep, "key", json!({"key": "b"}), &o).await.unwrap();
    assert_eq!(still_blocked["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{still_blocked}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);

    // Idle exit + daemon restart must keep the unknown hold active until an explicit per-phone resume.
    *d.last.lock().unwrap() = Instant::now() - Duration::from_secs(1802);
    tokio::spawn(housekeeping(d.clone()));
    tokio::time::timeout(Duration::from_secs(8), d.exit.notified()).await.expect("idle exit");
    let d2 = daemon_with(dir.path(), &fake, |d| d.pause_file = o.pause_file.clone());
    let after_restart = request_at(&d2.ep, "key", json!({"key": "b"}), &o).await.unwrap();
    assert_eq!(after_restart["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{after_restart}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);

    // Moving state.json away and recreating it with another phone's pause must NOT clear this phone's hold.
    std::fs::write(&state, r#"{"version":1,"paused":{"fake":{"paused":true}}}"#).unwrap();
    let read2 = request_at(&d2.ep, "read", json!({}), &o).await.unwrap();
    assert_eq!(read2["ok"], true, "{read2}");
    std::fs::rename(&state, dir.path().join("offline.json")).unwrap();
    let offline = request_at(&d2.ep, "key", json!({"key": "b"}), &o).await.unwrap();
    assert_eq!(offline["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{offline}");
    std::fs::write(&state, r#"{"version":1,"paused":{"phone-b":{"paused":true}}}"#).unwrap();
    let recreated = request_at(&d2.ep, "key", json!({"key": "b"}), &o).await.unwrap();
    assert_eq!(recreated["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{recreated}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);
}

#[tokio::test]
async fn paused_zero_scroll_read_list_succeeds_without_input() {
    let dir = short_dir();
    let state = dir.path().join("state.json");
    let fake = Fake::showing(screen(
        "Notes",
        402.0,
        874.0,
        vec![crate::device::fake::el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0))],
    ));
    let d = daemon_with(dir.path(), &fake, |d| d.pause_file = Some(state.clone()));
    let o = Opts { pause_file: Some(state.clone()), ..opts() };
    std::fs::write(&state, r#"{"version":1,"paused":{"fake":{"paused":true,"reason":"Face ID"}}}"#).unwrap();
    let script_v =
        request_at(&d.ep, "script", json!({"code": "return readList({row:{role:'button'},max_scrolls:0})"}), &o)
            .await
            .unwrap();
    assert_eq!(script_v["ok"], true, "{script_v}");
    assert_eq!(script_v["inputs_sent"], 0, "{script_v}");

    let row = json!({"role": "button"});
    let steps = json!({"steps": [{"read_list": {"row": row, "max_scrolls": 0}}]});
    let batch_v = request_at(&d.ep, "batch", steps, &o).await.unwrap();
    assert_eq!(batch_v["ok"], true, "{batch_v}");
    assert_eq!(fake.with(|s| s.gesture_log.len()), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_hold_blocks_stale_backup_early_resume_write_error_and_reply_loss() {
    // 1. Restoring an older backup state.json (or older timestamped token) must NOT clear UnknownHold.
    let dir = short_dir();
    let state = dir.path().join("state.json");
    let archive = dir.path().join("old-state.json");
    std::fs::write(&state, r#"{"version":1,"paused":{"phone-b":{"paused":true}},"resumed":{"fake":"1000:old-a"}}"#)
        .unwrap();
    std::fs::rename(&state, &archive).unwrap();
    // Ensure archive mtime is strictly older even on coarse-clock filesystems.
    tokio::time::sleep(Duration::from_millis(15)).await;
    std::fs::write(&state, r#"{"version":1,"paused":{},"resumed":{"fake":"2000:newer-b"}}"#).unwrap();
    let fake = recordable();
    fake.with(|s| s.fail_gesture = Some(Fail::unknown(crate::codes::INPUT_FAILED, "lost")));
    let d = daemon_with(dir.path(), &fake, |d| d.pause_file = Some(state.clone()));
    let cmd_script = "script";
    let cmd_key = "key";
    let tap_code = json!({"code": "tap({x:100,y:200})"});
    let err = request_at(&d.ep, cmd_script, tap_code, &opts()).await.unwrap();
    assert_eq!(err["outcome"], "unknown", "{err}");
    let key_b = json!({"key": "b"});
    let before = request_at(&d.ep, cmd_key, key_b.clone(), &opts()).await.unwrap();
    assert_eq!(before["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{before}");
    std::fs::rename(&state, dir.path().join("moved.json")).unwrap();
    std::fs::rename(&archive, &state).unwrap();
    let after_mv = request_at(&d.ep, cmd_key, key_b.clone(), &opts()).await.unwrap();
    assert_eq!(after_mv["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{after_mv}");
    // Even rewriting with a fresh mtime but older timestamped token must stay blocked.
    std::fs::write(&state, r#"{"version":1,"paused":{},"resumed":{"fake":"1000:copied-old"}}"#).unwrap();
    let after_cp = request_at(&d.ep, cmd_key, key_b.clone(), &opts()).await.unwrap();
    assert_eq!(after_cp["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{after_cp}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);

    // 2. Writing a resume token during sleep BEFORE the first input must NOT clear the post-input hold.
    let dir2 = short_dir();
    let state2 = dir2.path().join("state.json");
    let fake2 = Fake::showing(screen(
        "Notes",
        402.0,
        874.0,
        vec![crate::device::fake::el("ok", "button", Some("OK"), (100.0, 400.0, 200.0, 60.0))],
    ));
    let d2 = daemon_with(dir2.path(), &fake2, |d| d.pause_file = Some(state2.clone()));
    let ep2 = d2.ep.clone();
    let hold2 = unknown_hold_path(&ep2);
    let ep2_req = ep2.clone();
    let req2 = tokio::spawn(async move {
        request_at(&ep2_req, "script", json!({"code": "sleep(250); tap('OK'); sleep(250)"}), &opts()).await.unwrap()
    });
    let wait_until = Instant::now() + Duration::from_secs(3);
    while !hold2.is_file() {
        assert!(Instant::now() < wait_until, "missing in-flight hold");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    std::fs::write(&state2, r#"{"version":1,"paused":{},"resumed":{"fake":"before-first-tap"}}"#).unwrap();
    assert_eq!(fake2.with(|s| s.gesture_log.len()), 0);
    while fake2.with(|s| s.gesture_log.is_empty()) {
        assert!(Instant::now() < wait_until, "expected tap after sleep");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // Load the on-disk hold while the script is still in flight after tap: the early token must NOT clear it!
    let loaded = crate::device::pause::UnknownHold::load(&hold2);
    assert!(loaded.is_some(), "early pre-tap resume token must not clear post-tap in-flight hold");
    let _ = req2.await;

    // 3. Failing to persist UnknownHold must fail closed BEFORE sending any input.
    let dir3 = short_dir();
    let state3 = dir3.path().join("state.json");
    let fake3 = recordable();
    let d3 = daemon_with(dir3.path(), &fake3, |d| d.pause_file = Some(state3.clone()));
    let hold3 = unknown_hold_path(&d3.ep);
    std::fs::create_dir(&hold3).unwrap();
    let blocked3 = request_at(&d3.ep, cmd_key, key_b.clone(), &opts()).await.unwrap();
    assert_eq!(blocked3["ok"], false, "{blocked3}");
    assert_eq!(blocked3["outcome"], "not_sent", "{blocked3}");
    assert_eq!(blocked3["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{blocked3}");
    assert_eq!(fake3.with(|s| s.key_presses.len()), 0);

    // 4. Losing the client connection before final_reply finishes must keep the unknown hold active.
    let dir4 = short_dir();
    let state4 = dir4.path().join("state.json");
    let fake4 = recordable();
    let d4 = daemon_with(dir4.path(), &fake4, |d| d.pause_file = Some(state4.clone()));
    let hold4 = unknown_hold_path(&d4.ep);
    {
        let mut stream = tokio::net::UnixStream::connect(&d4.ep.sock).await.unwrap();
        let mut req_line = serde_json::to_string(&json!({
            "build": "s",
            "cmd": cmd_script,
            "args": {"code": "tap({x:100,y:200}); return {pad: 'x'.repeat(2 * 1024 * 1024)}"},
        }))
        .unwrap();
        req_line.push('\n');
        tokio::io::AsyncWriteExt::write_all(&mut stream, req_line.as_bytes()).await.unwrap();
        let deadline4 = Instant::now() + Duration::from_secs(4);
        while fake4.with(|s| s.gesture_log.is_empty()) {
            assert!(Instant::now() < deadline4, "expected tap to run");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // Drop the client socket immediately without reading the 2MB reply so final_reply fails.
        drop(stream);
    }
    let deadline4 = Instant::now() + Duration::from_secs(4);
    while d4.session.running().borrow().is_some() {
        assert!(Instant::now() < deadline4, "expected request turn to finish");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(hold4.is_file(), "hold file must remain on disk when final_reply fails");
    let after_drop = request_at(&d4.ep, cmd_key, key_b.clone(), &opts()).await.unwrap();
    assert_eq!(after_drop["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{after_drop}");
    assert_eq!(fake4.with(|s| s.key_presses.len()), 0);

    // 5. Round 33: resuming an EXISTING UnknownHold mid-script must still persist a fresh hold before
    //    the tap (failing closed if unwritable, and blocking follow-up input if final_reply is lost).
    let dir5 = short_dir();
    let state5 = dir5.path().join("state.json");
    let fake5 = recordable();
    fake5.with(|s| s.fail_gesture = Some(Fail::unknown(crate::codes::INPUT_FAILED, "lost")));
    let d5 = daemon_with(dir5.path(), &fake5, |d| d.pause_file = Some(state5.clone()));
    let hold5 = unknown_hold_path(&d5.ep);
    let initial5 = request_at(&d5.ep, cmd_script, json!({"code": "tap({x:100,y:200})"}), &opts()).await.unwrap();
    assert_eq!(initial5["outcome"], "unknown", "{initial5}");
    assert!(hold5.is_file());
    // Clear gesture failure and start a script that sleeps, then taps and returns 2MiB.
    fake5.with(|s| {
        s.fail_gesture = None;
        s.gesture_log.clear();
    });
    {
        let mut stream = tokio::net::UnixStream::connect(&d5.ep.sock).await.unwrap();
        let mut req_line = serde_json::to_string(&json!({
            "build": "s",
            "cmd": cmd_script,
            "args": {"code": "sleep(250); tap({x:100,y:200}); return {pad: 'x'.repeat(2 * 1024 * 1024)}"},
        }))
        .unwrap();
        req_line.push('\n');
        tokio::io::AsyncWriteExt::write_all(&mut stream, req_line.as_bytes()).await.unwrap();
        // Resume mid-sleep while existing UnknownHold is still set on state.
        tokio::time::sleep(Duration::from_millis(60)).await;
        std::fs::write(&state5, r#"{"version":1,"paused":{},"resumed":{"fake":"r33-resume-1"}}"#).unwrap();
        let deadline5 = Instant::now() + Duration::from_secs(4);
        while fake5.with(|s| s.gesture_log.is_empty()) {
            assert!(Instant::now() < deadline5, "expected tap after mid-script resume");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // Drop socket before reading the 2MiB reply.
        drop(stream);
    }
    let deadline5 = Instant::now() + Duration::from_secs(4);
    while d5.session.running().borrow().is_some() {
        assert!(Instant::now() < deadline5, "expected turn to end");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(hold5.is_file(), "fresh hold must remain on disk after mid-script resume + reply loss");
    assert!(
        crate::device::pause::UnknownHold::load(&hold5).is_some(),
        "restarted daemon must keep blocking after mid-script resume + reply loss",
    );
    let after5 = request_at(&d5.ep, cmd_key, key_b.clone(), &opts()).await.unwrap();
    assert_eq!(after5["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{after5}");
    assert_eq!(fake5.with(|s| s.key_presses.len()), 0);

    // 5b. Same mid-script resume from an existing UnknownHold when hold_path is replaced by a directory -> 0 taps!
    fake5.with(|s| s.gesture_log.clear());
    let ep5 = d5.ep.clone();
    let req5b = tokio::spawn(async move {
        request_at(&ep5, "script", json!({"code": "sleep(250); tap({x:100,y:200})"}), &opts()).await.unwrap()
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    std::fs::remove_file(&hold5).unwrap();
    std::fs::create_dir(&hold5).unwrap();
    std::fs::write(&state5, r#"{"version":1,"paused":{},"resumed":{"fake":"r33-resume-2"}}"#).unwrap();
    let res5b = req5b.await.unwrap();
    assert_eq!(res5b["ok"], false, "{res5b}");
    assert_eq!(res5b["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{res5b}");
    assert_eq!(fake5.with(|s| s.gesture_log.len()), 0, "must send 0 taps when hold cannot be saved");
}

#[tokio::test(flavor = "multi_thread")]
async fn default_scoped_unknown_hold_clears_on_default_resume_without_weakening_named_holds() {
    // 1. Unnamed (default_scope=true) request interrupted by default pause -> default resume clears hold!
    let dir = short_dir();
    let state = dir.path().join("state.json");
    let fake = recordable();
    fake.with(|s| s.fail_gesture = Some(Fail::unknown(crate::codes::INPUT_FAILED, "lost")));
    let d = daemon_with(dir.path(), &fake, |d| d.pause_file = Some(state.clone()));
    let cmd_script = "script";
    let cmd_key = "key";
    let key_a = json!({"key": "a"});
    let default_opts = Opts { pause_file: Some(state.clone()), default_scope: true, ..opts() };
    let named_opts = Opts { pause_file: Some(state.clone()), default_scope: false, ..opts() };

    let err = request_at(&d.ep, cmd_script, json!({"code": "tap({x:100,y:200})"}), &default_opts).await.unwrap();
    assert_eq!(err["outcome"], "unknown", "{err}");
    assert_eq!(err["daemon_paused"], true, "{err}");

    // Blocked before resume.
    let blocked = request_at(&d.ep, cmd_key, key_a.clone(), &default_opts).await.unwrap();
    assert_eq!(blocked["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{blocked}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);

    // If a separate named pause exists on this phone, default resume alone must NOT bypass that named pause!
    std::fs::write(
        &state,
        r#"{"version":1,"paused":{"fake":{"paused":true,"reason":"OTP"}},"resumed":{"default":"r1-default-1"}}"#,
    )
    .unwrap();
    let still_named_paused = request_at(&d.ep, cmd_key, key_a.clone(), &default_opts).await.unwrap();
    assert_eq!(still_named_paused["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{still_named_paused}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);

    // Clearing the named pause leaves the fresh default resume token -> unnamed hold clears cleanly!
    std::fs::write(&state, r#"{"version":1,"paused":{},"resumed":{"default":"r1-default-1"}}"#).unwrap();
    let ok = request_at(&d.ep, cmd_key, key_a.clone(), &default_opts).await.unwrap();
    assert_eq!(ok["ok"], true, "{ok}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 1);

    // 2. Named (default_scope=false) unknown hold must NOT clear on default resume, and an unnamed
    //    follow-up request must NOT downgrade the active named hold.
    fake.with(|s| s.fail_gesture = Some(Fail::unknown(crate::codes::INPUT_FAILED, "named-lost")));
    let err_named = request_at(&d.ep, cmd_script, json!({"code": "tap({x:100,y:200})"}), &named_opts).await.unwrap();
    assert_eq!(err_named["outcome"], "unknown", "{err_named}");
    assert_eq!(err_named["daemon_paused"], true, "{err_named}");

    // Unnamed follow-up hits the active named hold and cannot downgrade allow_default_resume.
    let blocked_unnamed = request_at(&d.ep, cmd_key, key_a.clone(), &default_opts).await.unwrap();
    assert_eq!(blocked_unnamed["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{blocked_unnamed}");

    // Writing a new default resume token must NOT release the named unknown hold.
    std::fs::write(&state, r#"{"version":1,"paused":{},"resumed":{"default":"r1-default-2"}}"#).unwrap();
    let still_blocked = request_at(&d.ep, cmd_key, key_a.clone(), &named_opts).await.unwrap();
    assert_eq!(still_blocked["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{still_blocked}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 1);

    // Explicit per-phone resume token DOES clear the named hold.
    std::fs::write(&state, r#"{"version":1,"paused":{},"resumed":{"default":"r1-default-2","fake":"r1-named-1"}}"#)
        .unwrap();
    let resumed_named = request_at(&d.ep, cmd_key, key_a.clone(), &named_opts).await.unwrap();
    assert_eq!(resumed_named["ok"], true, "{resumed_named}");
    assert_eq!(fake.with(|s| s.key_presses.len()), 2);

    // 3. An unnamed read-only script hitting watchdog or budget timeout while a named UnknownHold is
    //    active must NEVER downgrade allow_default_resume to true!
    let dir_wd = short_dir();
    let state_wd = dir_wd.path().join("state.json");
    let fake_wd = recordable();
    fake_wd.with(|s| s.fail_gesture = Some(Fail::unknown(crate::codes::INPUT_FAILED, "named-wd")));
    // Long enough for a loaded machine to reach the setup tap and the read.
    let budget_wd = Duration::from_secs(2);
    let d_wd = daemon_with(dir_wd.path(), &fake_wd, |d| {
        d.pause_file = Some(state_wd.clone());
        d.budgets.insert("script", budget_wd);
    });
    let named_wd = Opts { pause_file: Some(state_wd.clone()), default_scope: false, ..opts() };
    let default_wd = Opts { pause_file: Some(state_wd.clone()), default_scope: true, ..opts() };
    let err_wd = request_at(&d_wd.ep, cmd_script, json!({"code": "tap({x:100,y:200})"}), &named_wd).await.unwrap();
    assert_eq!(err_wd["outcome"], "unknown", "{err_wd}");
    assert_eq!(err_wd["daemon_paused"], true, "{err_wd}");

    // Hang a read-only unnamed script so watchdog fires while the named hold is active. The block
    // outlasts budget + extra, so the budget timer cannot answer before the watchdog.
    fake_wd.with(|s| s.read_blocks = budget_wd + EXTRA + Duration::from_secs(3));
    let wd_reply = request_at(&d_wd.ep, cmd_script, json!({"code": "read()"}), &default_wd).await.unwrap();
    assert_eq!(wd_reply["error"]["code"], crate::codes::DAEMON_TIMEOUT, "{wd_reply}");
    assert_eq!(wd_reply["daemon_paused"], true, "{wd_reply}");

    // Default resume alone must NOT unlock the restarted daemon!
    std::fs::write(&state_wd, r#"{"version":1,"paused":{},"resumed":{"default":"wd-default-only"}}"#).unwrap();
    fake_wd.with(|s| s.read_blocks = Duration::ZERO);
    let d_wd2 = daemon_with(dir_wd.path(), &fake_wd, |d| d.pause_file = Some(state_wd.clone()));
    let after_wd = request_at(&d_wd2.ep, cmd_key, key_a, &named_wd).await.unwrap();
    assert_eq!(after_wd["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{after_wd}");
    assert_eq!(fake_wd.with(|s| s.key_presses.len()), 0);
}

// Real case: a slow tap or long press is still going out when the script
// budget ends. Whether it reached the phone is unknown, so the daemon holds
// the phone until a human resumes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_tap_in_flight_when_the_script_budget_ends_holds_the_phone() {
    let dir = short_dir();
    let state = dir.path().join("state.json");
    let fake = recordable();
    let d = daemon_with(dir.path(), &fake, |d| {
        d.pause_file = Some(state.clone());
        d.budgets.insert("script", Duration::from_secs(2));
    });

    let ep = d.ep.clone();
    let code = json!({"code": "tap({x:100,y:200}, {long_ms:30000})"});
    let script = tokio::spawn(async move { request_at(&ep, "script", code, &opts()).await.unwrap() });
    let until = Instant::now() + Duration::from_secs(5);
    while fake.with(|s| s.gesture_log.is_empty()) {
        assert!(Instant::now() < until, "the tap never started");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let cut = script.await.unwrap();
    assert_eq!(cut["error"]["code"], crate::codes::TIMEOUT, "{cut}");
    assert_eq!(cut["outcome"], "unknown", "{cut}");
    assert_eq!(cut["daemon_paused"], true, "{cut}");
    assert!(fake.gestures().is_empty(), "the tap finished before the budget ended");

    let key_a = json!({"key": "a"});
    let blocked = request_at(&d.ep, "key", key_a, &opts()).await.unwrap();
    assert_eq!(blocked["error"]["code"], crate::codes::PAUSED_FOR_HUMAN, "{blocked}");
    assert_eq!(fake.with(|s| s.gesture_log.len()), 1);
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);
}
