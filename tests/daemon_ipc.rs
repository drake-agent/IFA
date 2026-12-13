//! daemon.md acceptance tests against the real `ifa daemon` (no phone is
//! needed for any of these), plus config-env.md 6, 7, 12 and guard.md 27.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{Value, json};

/// Send one raw line to the daemon's socket and read one reply line.
fn raw(sock: &Path, line: &str) -> Option<Value> {
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(line.as_bytes()).unwrap();
    s.write_all(b"\n").unwrap();
    let mut out = String::new();
    BufReader::new(s).read_line(&mut out).ok()?;
    serde_json::from_str(out.trim()).ok()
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

    // status needs no phone.
    let v = raw(&sock, &json!({"build": build, "cmd": "status", "args": null}).to_string()).unwrap();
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

    // A recording the CLI started is the one MCP's status shows.
    let sb = Sandbox::new();
    let recording = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = recording.clone();
    let _daemon = sb.fake_daemon(move |req| {
        use std::sync::atomic::Ordering::SeqCst;
        if req["cmd"] != "record_script" {
            return None;
        }
        if req["args"]["action"] == "start" {
            seen.store(true, SeqCst);
            return Some(r#"{"ok":true,"state":"recording","name":"r5","screen":"설정","elapsed_ms":1}"#.into());
        }
        Some(if seen.load(SeqCst) {
            r#"{"ok":true,"state":"recording","name":"r5","steps":1,"elapsed_ms":1}"#.into()
        } else {
            r#"{"ok":true,"state":"idle","elapsed_ms":1}"#.into()
        })
    });
    assert!(sb.sock(UDID).ends_with("fake-0001.sock"));
    let o = sb.run(&["--udid", "FAKE-0001", "record-script", "start", "--name", "r5"]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stdout));
    assert!(recording.load(std::sync::atomic::Ordering::SeqCst));
    let r = mcp(&sb, &[mcp_call(1, "ifa_record_script", json!({"udid": "fake-0001", "action": "status"}))]);
    assert_eq!((&r[0]["state"], &r[0]["name"]), (&json!("recording"), &json!("r5")), "{r:?}");
}
