//! daemon.md acceptance tests against the real `ifa daemon` (no phone is
//! needed for any of these), plus config-env.md 6, 7, 12 and guard.md 27.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{Value, json};

/// Send one raw line to the daemon's socket; the status lines before the
/// reply, then the reply line.
fn raw_lines(sock: &Path, line: &str) -> (Vec<Value>, Option<Value>) {
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(line.as_bytes()).unwrap();
    s.write_all(b"\n").unwrap();
    let mut reader = BufReader::new(s);
    let mut statuses = Vec::new();
    loop {
        let mut out = String::new();
        if reader.read_line(&mut out).is_err() {
            return (statuses, None);
        }
        let Ok(v) = serde_json::from_str::<Value>(out.trim()) else { return (statuses, None) };
        if v.get("ok").is_some() {
            return (statuses, Some(v));
        }
        statuses.push(v);
    }
}

/// Send one raw line to the daemon's socket and read the reply line.
fn raw(sock: &Path, line: &str) -> Option<Value> {
    raw_lines(sock, line).1
}

fn ping(sb: &Sandbox) -> Value {
    let o = sb.run(&["debug", "ping"]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stdout));
    json_out(&o)
}

#[test]
fn d1_started_once_then_reused() {
    let sb = Sandbox::new();
    let a = ping(&sb);
    assert_eq!(a["ok"], true);
    assert_eq!(a["udid"], UDID);
    assert!(a.get("outcome").is_none());
    let b = ping(&sb);
    assert_eq!(a["pid"], b["pid"]);
    let pid_file = std::fs::read_to_string(sb.file(UDID, "pid")).unwrap();
    assert_eq!(pid_file.trim(), a["pid"].to_string());
    let log = std::fs::read_to_string(sb.file(UDID, "log")).unwrap();
    assert!(log.contains(&format!("daemon for {UDID} listening, build ")), "{log}");
    assert!(log.starts_with("[20"), "{log}");
    sb.stop();
}

#[test]
fn d2_second_daemon_refused() {
    let sb = Sandbox::new();
    ping(&sb);
    let o = sb.run(&["daemon", "--udid", UDID]);
    assert_eq!(code(&o), 1);
    assert_eq!(
        String::from_utf8_lossy(&o.stderr).trim(),
        format!("ifa daemon: a daemon for {UDID} is already running")
    );
    sb.stop();
}

#[test]
fn d3_4_6_7_wire_contract() {
    let sb = Sandbox::new();
    let p = ping(&sb);
    let build = p["build"].as_str().unwrap().to_string();
    let sock = sb.sock(UDID);

    let v = raw(&sock, r#"{"cmd":"read"}"#).unwrap();
    assert_eq!(v["error"]["code"], "invalid_argument");
    assert!(v["error"]["message"].as_str().unwrap().starts_with("bad request: "), "{v}");

    let v = raw(&sock, r#"{"build":"0.0.0-old","cmd":"read","args":{}}"#).unwrap();
    assert_eq!(v["error"]["code"], "daemon_outdated");
    assert_eq!(v["outcome"], "not_sent");
    let v = raw(&sock, r#"{"build":"0.0.0-old","cmd":"ping"}"#).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["pid"], p["pid"]);

    let v = raw(&sock, &json!({"build": build, "cmd": "no_such_command"}).to_string()).unwrap();
    assert_eq!(v["error"]["code"], "invalid_argument");
    assert_eq!(v["error"]["message"], "unknown command `no_such_command`");

    let v = raw(&sock, &json!({"build": build, "cmd": "debug_drop_tunnel", "args": null}).to_string()).unwrap();
    assert_eq!(v["error"]["message"], "unknown command `debug_drop_tunnel`");
    let v = raw(&sock, &json!({"build": build, "cmd": "debug_media_status"}).to_string()).unwrap();
    assert_eq!(v["error"]["message"], "unknown command `debug_media_status`");

    // A blank line or EOF: closed with no reply.
    assert!(raw(&sock, "   ").is_none());

    // status needs no phone; it takes the session, so a `started` line comes first.
    let (statuses, v) = raw_lines(&sock, &json!({"build": build, "cmd": "status", "args": null}).to_string());
    let v = v.unwrap();
    assert_eq!(statuses.last(), Some(&json!({"started": true, "budget_ms": 90_000, "pid": p["pid"]})));
    assert!(statuses[..statuses.len() - 1].iter().all(|s| s["queued"] == true), "{statuses:?}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["udid"], UDID);
    assert_eq!(v["tunnel"], false);
    assert_eq!(v["build"], build.as_str());
    sb.stop();
}

#[test]
fn d5_replaced_binary_replaces_the_daemon() {
    let sb = Sandbox::new();
    let bin_dir = sb.dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bin = bin_dir.join("ifa");
    std::fs::copy(env!("CARGO_BIN_EXE_ifa"), &bin).unwrap();
    let o = sb.cmd_bin(&bin).args(["debug", "ping"]).output().unwrap();
    let first = json_out(&o)["pid"].clone();
    // A newer mtime is a new build stamp.
    std::thread::sleep(Duration::from_millis(1100));
    // (`touch`, not an open for writing: macOS refuses to run a binary
    // that was opened for writing after it was signed.)
    assert!(std::process::Command::new("touch").arg(&bin).status().unwrap().success());
    let o = sb.cmd_bin(&bin).args(["debug", "status"]).output().unwrap();
    let v = json_out(&o);
    assert_eq!(v["ok"], true, "{v}");
    assert_ne!(v["pid"], first);
    let _ = sb.cmd_bin(&bin).arg("stop").output();
}

#[test]
fn d11_stop_removes_files() {
    let sb = Sandbox::new();
    ping(&sb);
    let o = sb.run(&["stop"]);
    let v = json_out(&o);
    assert_eq!(v["stopped"], true);
    assert!(wait_until(Duration::from_secs(5), || { !sb.sock(UDID).exists() && !sb.file(UDID, "pid").exists() }));
    let log = std::fs::read_to_string(sb.file(UDID, "log")).unwrap();
    assert!(log.contains("shutdown requested"));
    assert_eq!(json_out(&sb.run(&["stop"]))["stopped"], false);
}

/// `ping` answers while a long script holds the phone; `debug status` waits for it.
#[test]
fn d12_ping_answers_while_a_script_runs() {
    let sb = Sandbox::new();
    ping(&sb);
    let js = sb.dir.path().join("long.js");
    std::fs::write(&js, "sleep(3000); return 1").unwrap();
    let mut script =
        sb.cmd().args(["script", js.to_str().unwrap()]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let t = Instant::now();
    ping(&sb);
    assert!(t.elapsed() < Duration::from_millis(1500), "ping waited for the script");
    let t = Instant::now();
    let o = sb.run(&["debug", "status"]);
    assert_eq!(code(&o), 0);
    assert!(t.elapsed() > Duration::from_millis(1500), "status did not wait for the script");
    let out = read_all(script.stdout.take().unwrap());
    script.wait().unwrap();
    assert!(out.contains("\"ok\":true"), "{out}");

    // Queued behind a script, the daemon names the script's budget and how
    // long it has run, then says when the queued request starts.
    let build = ping(&sb)["build"].as_str().unwrap().to_string();
    let mut script =
        sb.cmd().args(["script", js.to_str().unwrap()]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let (statuses, v) = raw_lines(&sb.sock(UDID), &json!({"build": build, "cmd": "status"}).to_string());
    assert_eq!(v.unwrap()["ok"], true);
    let (first, last) = (&statuses[0], statuses.last().unwrap());
    assert_eq!(first["queued"], true, "{statuses:?}");
    assert_eq!(first["running"]["budget_ms"], 900_000, "{statuses:?}");
    assert!(first["running"]["running_ms"].as_u64().unwrap() >= 300, "{statuses:?}");
    assert_eq!(*last, json!({"started": true, "budget_ms": 90_000, "pid": first["pid"]}));
    let out = read_all(script.stdout.take().unwrap());
    script.wait().unwrap();
    assert!(out.contains("\"ok\":true"), "{out}");
    sb.stop();
}

/// About 35 s: the idle floor is 30 s.
#[test]
fn d13_idle_exit_has_a_30_s_floor() {
    let sb = Sandbox::new();
    std::fs::write(sb.config().join("config.toml"), "[daemon]\nidle_exit_secs = 10\n").unwrap();
    ping(&sb);
    let t = Instant::now();
    std::thread::sleep(Duration::from_secs(20));
    assert!(sb.sock(UDID).exists(), "exited before the floor");
    assert!(wait_until(Duration::from_secs(25), || !sb.sock(UDID).exists()));
    let gone = t.elapsed();
    assert!(gone >= Duration::from_secs(29), "{gone:?}");
    let log = std::fs::read_to_string(sb.file(UDID, "log")).unwrap();
    assert!(log.contains("idle, exiting"), "{log}");
    assert!(!sb.file(UDID, "pid").exists());
}

#[test]
fn d15_guard27_private_files() {
    let sb = Sandbox::new();
    ping(&sb);
    assert_eq!(mode(&sb.state()), 0o700);
    assert_eq!(mode(&sb.sock(UDID)), 0o600);
    assert_eq!(mode(&sb.file(UDID, "log")), 0o600);
    let ev = sb.state().join("events");
    assert_eq!(mode(&ev), 0o700);
    for f in std::fs::read_dir(&ev).unwrap().filter_map(Result::ok) {
        assert_eq!(mode(&f.path()), 0o600, "{:?}", f.path());
    }
    sb.stop();
}

/// config-env.md 6 (second half): a bad config stops the daemon before it binds.
#[test]
fn config_invalid_daemon_never_comes_up() {
    let sb = Sandbox::new();
    std::fs::write(sb.config().join("config.toml"), "udid = 5").unwrap();
    let o = sb.run(&["--udid", "X", "apps"]);
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "daemon_unreachable");
    let log = sb.state().join("x.log");
    assert_eq!(v["error"]["message"], format!("the daemon did not come up; see {}", log.display()));
    assert_eq!(code(&o), 1);
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains(&format!("ifa daemon: {}", sb.config().join("config.toml").display())), "{text}");
}

/// config-env.md 17: a rule whose selector does not parse stops the daemon
/// before it binds, and `ifa doctor` names the file and the rule itself.
#[test]
fn broken_rule_selector_doctor_reports_it_without_a_daemon() {
    // Real case: a person writes `label_regex = "("` in config.toml and runs `ifa doctor` to see why commands fail.
    let sb = Sandbox::new();
    let path = sb.config().join("config.toml");
    std::fs::write(&path, "[[rules]]\napp = \"com.example.notes\"\ndeny = [{ label_regex = \"(\" }]\n").unwrap();
    let o = sb.run(&["doctor", "--no-touch-test"]);
    let v = json_out(&o);
    assert_eq!((&v["ready"], &v["failing"]), (&json!(false), &json!(["app_rules"])), "{v}");
    let check = &v["checks"][0];
    assert_eq!((&check["check"], &check["status"]), (&json!("app_rules"), &json!("fail")), "{v}");
    let detail = check["detail"].as_str().unwrap();
    assert!(detail.contains(&path.display().to_string()) && detail.contains("rules[0].deny[0]"), "{detail}");
    assert!(!sb.sock(UDID).exists() && !sb.file(UDID, "log").exists(), "doctor dialed the daemon");

    let o = sb.run(&["apps"]);
    assert_eq!(json_out(&o)["error"]["code"], "daemon_unreachable");
    let log = std::fs::read_to_string(sb.file(UDID, "log")).unwrap();
    assert!(log.contains("rules[0].deny[0]"), "{log}");
    assert!(!sb.sock(UDID).exists());
}

/// config-env.md 7: everything under the sandbox folders.
#[test]
fn state_and_config_dirs_are_honoured() {
    let sb = Sandbox::new();
    ping(&sb);
    assert!(sb.sock(UDID).exists());
    assert!(sb.state().join("events").is_dir());
    sb.stop();
}

/// One `tools/call` line for `ifa mcp`.
fn mcp_call(id: i64, name: &str, args: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}).to_string()
}

/// Run `ifa mcp` with `lines` on stdin; the command result of each reply.
fn mcp(sb: &Sandbox, lines: &[String]) -> Vec<Value> {
    let mut child =
        sb.cmd().arg("mcp").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for l in lines {
            stdin.write_all(l.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .map(|r| serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap())
        .collect()
}

/// R5: the daemon's files are named by the ASCII-lowercased UDID, so the
/// CLI and MCP reach one daemon however the UDID is spelled.
#[test]
fn udid_spellings_reach_one_daemon() {
    // Real case: a person runs `ifa --udid FAKE-0001 record-script start` and an agent then calls `ifa_record_script` with `udid: fake-0001`.
    let sb = Sandbox::new();
    let o = sb.run(&["--udid", "FAKE-0001", "debug", "ping"]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stdout));
    let pid = json_out(&o)["pid"].clone();
    let r = mcp(&sb, &[mcp_call(1, "ifa_record_script", json!({"udid": "fake-0001", "action": "status"}))]);
    assert_eq!((&r[0]["ok"], &r[0]["state"]), (&json!(true), &json!("idle")), "{r:?}");
    assert_eq!(json_out(&sb.run(&["--udid", "fake-0001", "debug", "ping"]))["pid"], pid);
    assert_eq!(std::fs::read_to_string(sb.file("fake-0001", "pid")).unwrap().trim(), pid.to_string());
    let log = std::fs::read_to_string(sb.file(UDID, "log")).unwrap();
    assert_eq!(log.matches(" listening, build ").count(), 1, "{log}");
    let on_disk: Vec<String> = std::fs::read_dir(sb.state())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.to_ascii_lowercase().starts_with("fake-0001."))
        .collect();
    for ext in ["sock", "pid", "log", "lock"] {
        assert!(on_disk.contains(&format!("fake-0001.{ext}")), "{on_disk:?}");
    }
    assert!(on_disk.iter().all(|n| n.starts_with("fake-0001.")), "{on_disk:?}");
    sb.stop();
}

fn signal(pid: &Value, sig: &str) {
    let pid = pid.as_u64().unwrap().to_string();
    assert!(std::process::Command::new("kill").args([sig, &pid]).status().unwrap().success());
}

/// A frozen daemon (SIGSTOP) is waited for, never killed or cleaned up by a
/// client; once it resumes (SIGCONT) the client gets its reply from it.
#[test]
fn d16_a_frozen_daemon_is_waited_for_and_never_killed() {
    let sb = Sandbox::new();
    let p = ping(&sb);
    signal(&p["pid"], "-STOP");
    let mut status = sb.cmd().args(["debug", "status"]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_secs(3));
    assert!(status.try_wait().unwrap().is_none(), "the client gave up on a frozen daemon");
    assert!(sb.sock(UDID).exists() && sb.file(UDID, "pid").exists());
    signal(&p["pid"], "-CONT");
    let out = read_all(status.stdout.take().unwrap());
    assert!(status.wait().unwrap().success(), "{out}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["pid"], p["pid"], "the daemon was replaced");
    sb.stop();
}

/// Real case: two clients each found a daemon that took `shutdown` and never
/// answered; one cleaned up, then the next command started a new daemon, and
/// the late cleanup of the other must not touch it. The new daemon holds the
/// real lock, so neither late cleanup removes its socket or pid file, and it
/// keeps answering from the same pid.
#[tokio::test(flavor = "multi_thread")]
async fn d17_a_late_cleanup_never_touches_the_replacement_daemon() {
    let sb = Sandbox::new();
    std::fs::create_dir_all(sb.state()).unwrap();
    let ep = ifa::client::Endpoint::in_dir(&sb.state(), UDID);
    let pid_file = sb.file(UDID, "pid");

    // The old daemon: takes connections and never answers; its pid file names
    // a process that is not a daemon.
    let old = std::os::unix::net::UnixListener::bind(sb.sock(UDID)).unwrap();
    let held = std::thread::spawn(move || old.incoming().take(2).filter_map(Result::ok).collect::<Vec<_>>());
    let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    std::fs::write(&pid_file, other.id().to_string()).unwrap();

    // Both clients ask it to stop at once; nobody owns the phone, so its files go.
    let wait = Duration::from_millis(300);
    let (a, b) = tokio::join!(ifa::client::stop_with(&ep, wait), ifa::client::stop_with(&ep, wait));
    assert!(a == ifa::client::Stop::Stopped || b == ifa::client::Stop::Stopped, "{a:?} {b:?}");
    assert!(!sb.sock(UDID).exists() && !pid_file.exists());
    assert!(other.try_wait().unwrap().is_none(), "a process was killed");

    // The next command starts the replacement.
    let new = ping(&sb);
    let named = std::fs::read_to_string(&pid_file).unwrap();
    assert_eq!(named.trim(), new["pid"].to_string());

    // The late cleanups, from two clients at once.
    let (ep1, ep2) = (ep.clone(), ep.clone());
    let late = [
        std::thread::spawn(move || ifa::client::clear_stale(&ep1)),
        std::thread::spawn(move || ifa::client::clear_stale(&ep2)),
    ];
    for t in late {
        assert_eq!(
            t.join().unwrap(),
            ifa::client::Stop::StillRunning,
            "a cleanup ran while the new daemon owns the phone"
        );
    }
    assert!(sb.sock(UDID).exists(), "the new daemon's socket was removed");
    assert_eq!(std::fs::read_to_string(&pid_file).unwrap(), named, "the new daemon's pid file changed");
    assert_eq!(ping(&sb)["pid"], new["pid"], "the new daemon was stopped");

    // While it owns the phone, a second daemon refuses to start.
    let o = sb.run(&["daemon", "--udid", UDID]);
    assert_eq!(code(&o), 1);

    let _ = other.kill();
    drop(held);
    sb.stop();
}

/// A pid no process has: a child that has already ended and been reaped.
fn dead_pid() -> u32 {
    let mut c = std::process::Command::new("true").spawn().unwrap();
    let pid = c.id();
    c.wait().unwrap();
    pid
}

/// A socket file nobody listens on, plus a pid file naming `pid`.
fn crashed_files(sb: &Sandbox, pid: u32) -> std::path::PathBuf {
    std::fs::create_dir_all(sb.state()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(sb.sock(UDID)).unwrap());
    let pid_file = sb.file(UDID, "pid");
    std::fs::write(&pid_file, pid.to_string()).unwrap();
    pid_file
}

// Real case (R4): a daemon crashed and left its socket and pid files. `ifa
// stop` clears them when nobody holds the lock, removes nothing while another
// process holds it, and with nothing there says it was not running.
#[test]
fn r4_stop_clears_a_crashed_daemons_files_only_when_nobody_owns_the_phone() {
    let sb = Sandbox::new();
    let pid_file = crashed_files(&sb, dead_pid());
    let lock = sb.file(UDID, "lock");
    let held = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).unwrap();
    held.try_lock().unwrap();
    let v = json_out(&sb.run(&["stop"]));
    assert_eq!(v["stopped"], false, "{v}");
    assert_eq!(v["still_running"], true, "{v}");
    assert!(sb.sock(UDID).exists() && pid_file.exists(), "files removed while another process holds the lock");
    drop(held);

    let v = json_out(&sb.run(&["stop"]));
    assert_eq!(v["stopped"], true, "{v}");
    assert!(!sb.sock(UDID).exists() && !pid_file.exists(), "the crashed daemon's files stayed");

    let v = json_out(&sb.run(&["stop"]));
    assert_eq!(v["stopped"], false, "{v}");
    assert!(v.get("still_running").is_none(), "{v}");
}

// Real case (R4): the pid file names a live `ifa daemon` started without
// `--udid` (it chose its phone by `IFA_UDID`); it may own this phone, so
// `ifa stop` leaves its files and says it still runs.
#[test]
fn r4_stop_leaves_a_live_daemon_started_without_udid() {
    let sb = Sandbox::new();
    const OTHER: &str = "FAKE-0002";
    let mut other = sb.cmd().env("IFA_UDID", OTHER).arg("daemon").spawn().unwrap();
    assert!(wait_until(Duration::from_secs(10), || sb.sock(OTHER).exists()), "the other daemon never came up");
    let pid_file = crashed_files(&sb, other.id());

    let v = json_out(&sb.run(&["stop"]));
    assert_eq!(v["stopped"], false, "{v}");
    assert_eq!(v["still_running"], true, "{v}");
    assert!(sb.sock(UDID).exists() && pid_file.exists(), "a live daemon's files were removed");
    assert!(other.try_wait().unwrap().is_none(), "the live daemon was stopped");

    std::fs::remove_file(&pid_file).unwrap();
    let _ = sb.cmd().env("IFA_UDID", OTHER).arg("stop").output();
    let _ = other.wait();
}

// Real case (review pass 5 R1): an older IFA started as `ifa --udid A daemon
// --udid B` serves the trailing phone B and takes no lock. With B's lock
// free and no shutdown reply, `ifa --udid B stop` keeps B's files and says
// it still runs, for both the `--udid B` and `--udid=B` spellings.
#[test]
fn stop_keeps_live_legacy_daemon_with_repeated_udid() {
    const OTHER: &str = "FAKE-0002";
    let joined = format!("--udid={UDID}");
    for trailing in [vec!["--udid", UDID], vec![joined.as_str()]] {
        let sb = Sandbox::new();
        // Its own state folder: it holds no lock on, and answers nothing
        // from, the endpoint checked here, like a build without the lock.
        let elsewhere = sb.dir.path().join("o");
        let mut args = vec!["--udid", OTHER, "daemon"];
        args.extend(trailing);
        let mut legacy = sb.cmd().env("IFA_STATE_DIR", &elsewhere).args(&args).spawn().unwrap();
        assert!(
            wait_until(Duration::from_secs(10), || elsewhere
                .join(format!("{}.sock", UDID.to_ascii_lowercase()))
                .exists()),
            "{args:?}: the legacy daemon never came up"
        );
        let pid_file = crashed_files(&sb, legacy.id());

        let v = json_out(&sb.run(&["--udid", UDID, "stop"]));
        assert_eq!(v["stopped"], false, "{args:?} {v}");
        assert_eq!(v["still_running"], true, "{args:?} {v}");
        assert!(sb.sock(UDID).exists() && pid_file.exists(), "{args:?}: a live daemon's files were removed");
        assert!(legacy.try_wait().unwrap().is_none(), "{args:?}: the live daemon was stopped");

        std::fs::remove_file(&pid_file).unwrap();
        let _ = sb.cmd().env("IFA_STATE_DIR", &elsewhere).args(["--udid", UDID, "stop"]).output();
        let _ = legacy.wait();
    }
}

// Real case (R5): a UDID with a path in it is refused before any daemon file
// is named after it.
#[test]
fn r5_a_udid_with_a_path_is_refused_and_touches_no_file() {
    let sb = Sandbox::new();
    let o = sb.run(&["--udid", "../x", "stop"]);
    let v = json_out(&o);
    assert_eq!(v.pointer("/error/code"), Some(&json!("invalid_argument")), "{v}");
    assert!(!sb.state().exists(), "the state folder was touched");
    assert!(!sb.dir.path().join("x.lock").exists() && !sb.dir.path().join("x.sock").exists());
}

// Real case (R1): a daemon is started with stderr on a pipe nobody reads,
// already full, and a state path it cannot use (a file). Whether `IFA_LOG`
// is a valid filter or not, it gives up with exit 1 instead of waiting on
// the log.
#[test]
fn a_daemon_that_cannot_start_exits_1_with_its_stderr_full() {
    use std::os::fd::AsRawFd;
    for filter in ["warn", "not[a=filter"] {
        let sb = Sandbox::new();
        let not_a_dir = sb.dir.path().join("file");
        std::fs::write(&not_a_dir, b"").unwrap();
        let (unread, mut full) = std::io::pipe().unwrap();
        let fd = full.as_raw_fd();
        // SAFETY: fcntl on a pipe end this test owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0);
        while full.write(&[b'x'; 4096]).is_ok() {}
        // The daemon gets a blocking pipe that is full.
        assert!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) } == 0);

        let mut child = sb
            .cmd()
            .env("IFA_STATE_DIR", &not_a_dir)
            .env("IFA_LOG", filter)
            .args(["daemon", "--udid", UDID])
            .stdout(std::process::Stdio::null())
            .stderr(full)
            .spawn()
            .unwrap();
        let mut status = None;
        assert!(
            wait_until(Duration::from_secs(10), || {
                status = child.try_wait().unwrap();
                status.is_some()
            }),
            "IFA_LOG={filter}: the daemon hung on its full stderr"
        );
        assert_eq!(status.unwrap().code(), Some(1), "IFA_LOG={filter}");
        drop(unread);
    }
}
