//! Several phones from one agent session (mcp.md "Several phones", cli.md
//! §5): two fake phones, each with its own fake daemon, behind a fake
//! usbmuxd that lists both. Calls carry `udid`; calls to different phones
//! overlap, calls to one phone keep their order.

mod common;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use serde_json::{Value, json};

/// The two phones the fake usbmuxd lists (see `fake_usbmuxd`).
const A: &str = "00008100-000A111122223330";
const B: &str = "00008101-000A111122223331";

/// How long each fake phone takes to answer one request.
const WORK: Duration = Duration::from_millis(1500);

/// When one fake daemon began and ended each request.
type Spans = Arc<Mutex<Vec<(String, Instant, Instant)>>>;

struct Phones {
    sb: Sandbox,
    mux: PathBuf,
    a: FakeDaemon,
    b: FakeDaemon,
    spans: Spans,
}

/// A fake daemon for `udid` that works `WORK` per request and answers with
/// its own UDID, so a reply shows which phone it came from.
fn slow_phone(sb: &Sandbox, udid: &'static str, spans: Spans) -> FakeDaemon {
    std::fs::create_dir_all(sb.state()).unwrap();
    FakeDaemon::start(&sb.sock(udid), move |req| {
        let began = Instant::now();
        std::thread::sleep(WORK);
        spans.lock().unwrap().push((udid.to_string(), began, Instant::now()));
        Some(if req["cmd"] == "tap" && udid == A {
            json!({"ok": false, "outcome": "not_sent", "elapsed_ms": 1,
                   "error": {"code": "guarded_action", "message": "ifa does not press this: money action"}})
            .to_string()
        } else {
            json!({"ok": true, "outcome": "done", "elapsed_ms": 1, "phone": udid, "cmd": req["cmd"]}).to_string()
        })
    })
}

fn two_phones() -> Phones {
    let sb = Sandbox::new();
    let mux = sb.dir.path().join("mux");
    fake_usbmuxd(&mux, 2);
    let spans: Spans = Arc::new(Mutex::new(Vec::new()));
    let a = slow_phone(&sb, A, spans.clone());
    let b = slow_phone(&sb, B, spans.clone());
    Phones { sb, mux, a, b, spans }
}

impl Phones {
    /// `ifa` with no phone chosen by env, the fake usbmuxd listing both phones.
    fn cmd(&self) -> Command {
        let mut c = self.sb.cmd();
        c.env_remove("IFA_UDID").env("USBMUXD_SOCKET_ADDRESS", &self.mux);
        c
    }

    /// Run `ifa mcp` with these lines; the replies by id and the wall time.
    fn mcp(&self, extra: &[&str], lines: &[String]) -> (Vec<Value>, i32, Duration) {
        let mut child = self.cmd().arg("mcp").args(extra).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let started = Instant::now();
        {
            let mut stdin = child.stdin.take().unwrap();
            for l in lines {
                stdin.write_all(l.as_bytes()).unwrap();
                stdin.write_all(b"\n").unwrap();
            }
        }
        let out = child.wait_with_output().unwrap();
        let took = started.elapsed();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let replies = text.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"))).collect();
        (replies, out.status.code().unwrap_or(-1), took)
    }

    fn spans_of(&self, udid: &str) -> Vec<(Instant, Instant)> {
        self.spans.lock().unwrap().iter().filter(|(u, _, _)| u == udid).map(|(_, s, e)| (*s, *e)).collect()
    }
}

fn call(id: i64, name: &str, args: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}).to_string()
}

fn reply(r: &[Value], id: i64) -> &Value {
    r.iter().find(|v| v["id"] == id).unwrap_or_else(|| panic!("no reply {id}: {r:?}"))
}

/// The command result inside a tools/call reply.
fn inner(r: &[Value], id: i64) -> Value {
    serde_json::from_str(reply(r, id)["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

/// Two calls to two phones sent back to back run at the same time, each on
/// its own phone's daemon, and `udid` never reaches the daemon.
#[test]
fn mcp_calls_to_two_phones_overlap() {
    let p = two_phones();
    let (r, code, _) = p.mcp(
        &[],
        &[
            call(1, "ifa_read", json!({"udid": A, "app": true})),
            call(2, "ifa_find", json!({"udid": B, "selector": "x"})),
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(inner(&r, 1)["phone"], A);
    assert_eq!(inner(&r, 1)["cmd"], "read");
    assert_eq!(inner(&r, 2)["phone"], B);
    assert_eq!(inner(&r, 2)["cmd"], "find");
    assert_eq!(p.a.requests().len(), 1);
    assert_eq!(p.a.requests()[0]["args"], json!({"app": true}));
    assert_eq!(p.b.requests().len(), 1);
    assert_eq!(p.b.requests()[0]["args"], json!({"selector": "x"}));
    let (a, b) = (p.spans_of(A)[0], p.spans_of(B)[0]);
    assert!(a.0 < b.1 && b.0 < a.1, "the two phones' requests did not overlap");
}

/// Calls to one phone stay one at a time, in arrival order, while a call to
/// the other phone runs beside them.
#[test]
fn mcp_calls_to_one_phone_keep_their_order() {
    let p = two_phones();
    let (r, code, _) = p.mcp(
        &[],
        &[
            call(1, "ifa_read", json!({"udid": A})),
            call(2, "ifa_key", json!({"udid": A, "key": "home"})),
            call(3, "ifa_read", json!({"udid": B})),
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(r.len(), 3, "{r:?}");
    let cmds: Vec<Value> = p.a.requests().iter().map(|q| q["cmd"].clone()).collect();
    assert_eq!(cmds, [json!("read"), json!("key")]);
    let pos = |id: i64| r.iter().position(|v| v["id"] == id).unwrap();
    assert!(pos(1) < pos(2), "replies for one phone came out of order: {r:?}");
    let a = p.spans_of(A);
    assert!(a[0].1 <= a[1].0, "two calls to one phone ran at once");
    let b = p.spans_of(B)[0];
    assert!(b.0 < a[0].1, "the other phone waited behind this one");
    assert_eq!(inner(&r, 3)["phone"], B);
}

/// Several phones, no default, no `udid`: the server still starts, and the
/// call fails with `multiple_devices` listing the phones; nothing is sent.
#[test]
fn mcp_without_udid_and_several_phones_is_multiple_devices() {
    let p = two_phones();
    let (r, code, _) = p.mcp(&[], &[call(1, "ifa_tap", json!({"target": "OK"}))]);
    assert_eq!(code, 0);
    let v = inner(&r, 1);
    assert_eq!(reply(&r, 1)["result"]["isError"], true);
    assert_eq!(v["outcome"], "not_sent");
    assert_eq!(v["error"]["code"], "multiple_devices", "{v}");
    assert_eq!(v["error"]["message"], "2 iPhones are connected");
    assert!(v["error"]["hint"].as_str().unwrap().contains("`udid`"), "{v}");
    let listed: Vec<&str> = v["devices"].as_array().unwrap().iter().map(|d| d["udid"].as_str().unwrap()).collect();
    assert_eq!(listed, [A, B]);
    assert_eq!(p.a.connections() + p.b.connections(), 0);
}

/// A default from `--udid` serves calls without `udid`; a call's `udid`
/// still picks the other phone.
#[test]
fn mcp_default_phone_and_per_call_udid() {
    let p = two_phones();
    let (r, _, _) = p.mcp(&["--udid", B], &[call(1, "ifa_read", json!({})), call(2, "ifa_read", json!({"udid": A}))]);
    assert_eq!(inner(&r, 1)["phone"], B);
    assert_eq!(inner(&r, 2)["phone"], A);
    // An empty or null `udid` counts as not given.
    let (r, _, _) =
        p.mcp(&["--udid", B], &[call(3, "ifa_read", json!({"udid": ""})), call(4, "ifa_read", json!({"udid": null}))]);
    assert_eq!(inner(&r, 3)["phone"], B);
    assert_eq!(inner(&r, 4)["phone"], B);
}

/// A4: `ifa_ready` and a gated script go to the phone the call names, not
/// the session's default.
#[test]
fn ready_and_the_gate_follow_the_call_udid() {
    let p = two_phones();
    let (r, _, _) = p.mcp(
        &["--udid", B],
        &[
            call(1, "ifa_ready", json!({"udid": A})),
            call(2, "ifa_script", json!({"code": "return 1", "check_ready": true, "udid": A})),
        ],
    );
    assert_eq!(inner(&r, 1)["phone"], A);
    assert_eq!(inner(&r, 2)["phone"], A);
}

/// A malformed `udid` is refused before any daemon is contacted.
#[test]
fn mcp_malformed_udid_is_refused() {
    let p = two_phones();
    let (r, _, _) = p.mcp(
        &[],
        &[
            call(1, "ifa_tap", json!({"udid": "../x", "target": "OK"})),
            call(2, "ifa_read", json!({"udid": 7})),
            call(3, "ifa_connect", json!({"udid": "a b", "ip": "192.0.2.1"})),
        ],
    );
    for id in 1..=3 {
        let v = inner(&r, id);
        assert_eq!(v["outcome"], "not_sent", "{v}");
        assert_eq!(v["error"]["code"], "invalid_argument", "{v}");
    }
    assert_eq!(inner(&r, 1)["error"]["message"], "UDID must contain only ASCII letters, digits and hyphens");
    assert_eq!(p.a.connections() + p.b.connections(), 0);
    assert!(!p.sb.state().join("x.sock").exists());
}

/// A well-formed UDID of a phone that is not connected lands on no other
/// phone: neither fake daemon hears of it.
#[test]
fn mcp_unknown_udid_reaches_no_other_phone() {
    let p = two_phones();
    let ghost = "00008109-000A11112222333F";
    let (r, _, _) = p.mcp(&[], &[call(1, "ifa_tap", json!({"udid": ghost, "target": "OK"}))]);
    let v = inner(&r, 1);
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["outcome"], "not_sent", "{v}");
    assert_eq!(p.a.connections() + p.b.connections(), 0);
    let _ = p.cmd().args(["--udid", ghost, "stop"]).output();
}

/// `ifa_devices` lists every phone (the `ifa devices` data) and the default.
#[test]
fn mcp_devices_lists_both_phones() {
    let p = two_phones();
    let (r, _, _) = p.mcp(&[], &[call(1, "ifa_devices", json!({}))]);
    let v = inner(&r, 1);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["count"], 2);
    assert_eq!(v["default"], Value::Null);
    let listed: Vec<&str> = v["devices"].as_array().unwrap().iter().map(|d| d["udid"].as_str().unwrap()).collect();
    assert_eq!(listed, [A, B]);
    let (r, _, _) = p.mcp(&["--udid", A], &[call(1, "ifa_devices", json!({}))]);
    assert_eq!(inner(&r, 1)["default"], A);
}

/// A money-guard refusal on one phone stays that phone's result; the same
/// tap on the other phone goes through.
#[test]
fn mcp_guard_refusal_stays_on_its_phone() {
    let p = two_phones();
    let (r, _, _) = p.mcp(
        &[],
        &[
            call(1, "ifa_tap", json!({"udid": A, "target": "Buy"})),
            call(2, "ifa_tap", json!({"udid": B, "target": "Buy"})),
        ],
    );
    assert_eq!(reply(&r, 1)["result"]["isError"], true);
    assert_eq!(inner(&r, 1)["error"]["code"], "guarded_action");
    assert_eq!(inner(&r, 1)["outcome"], "not_sent");
    assert_eq!(reply(&r, 2)["result"]["isError"], false);
    assert_eq!(inner(&r, 2)["phone"], B);
}

/// A call that chooses its phone when it is read keeps its place in that
/// phone's queue: it started with two phones, B left, so a call without
/// `udid` goes to A, and A gets it before the later call that names A,
/// even though choosing the phone is slow.
#[test]
fn mcp_chosen_phone_keeps_arrival_order() {
    let sb = Sandbox::new();
    let mux = sb.dir.path().join("mux");
    // Startup sees both phones; later listings see only A, slowly.
    fake_usbmuxd_by(&mux, |n| if n == 1 { (2, Duration::ZERO) } else { (1, Duration::from_millis(400)) });
    let spans: Spans = Arc::new(Mutex::new(Vec::new()));
    let a = slow_phone(&sb, A, spans.clone());
    let p = Phones { b: slow_phone(&sb, B, spans.clone()), sb, mux, a, spans };
    let (r, _, _) =
        p.mcp(&[], &[call(1, "ifa_read", json!({})), call(2, "ifa_key", json!({"udid": A, "key": "home"}))]);
    let cmds: Vec<Value> = p.a.requests().iter().map(|q| q["cmd"].clone()).collect();
    assert_eq!(cmds, [json!("read"), json!("key")], "{r:?}");
    let pos = |id: i64| r.iter().position(|v| v["id"] == id).unwrap();
    assert!(pos(1) < pos(2), "{r:?}");
    assert_eq!(p.b.connections(), 0);
}

/// When nobody reads stdout any more, the server stops at once (exit 1)
/// instead of waiting for stdin to end.
#[test]
fn mcp_exits_when_stdout_closes() {
    let p = two_phones();
    let mut child = p
        .cmd()
        .args(["mcp", "--udid", A])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n").unwrap();
    stdin.flush().unwrap();
    let exited = wait_until(Duration::from_secs(5), || child.try_wait().unwrap().is_some());
    if !exited {
        let _ = child.kill();
    }
    assert!(exited, "the server kept running with stdout closed");
    assert_eq!(child.wait().unwrap().code(), Some(1));
    drop(stdin);
}

/// A server that started with no default does not pick up a phone from a
/// config written while it runs: a call without `udid` still fails with
/// `multiple_devices`, and nothing reaches either phone.
#[test]
fn mcp_config_edited_later_does_not_pick_a_phone() {
    use std::io::{BufRead, BufReader};
    let p = two_phones();
    let mut child = p.cmd().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n").unwrap();
    stdout.read_line(&mut line).unwrap();
    assert!(line.contains("\"id\":1"), "{line}");
    std::fs::write(p.sb.config().join("config.toml"), format!("udid = \"{B}\"\n")).unwrap();
    stdin.write_all(format!("{}\n", call(2, "ifa_key", json!({"key": "home"}))).as_bytes()).unwrap();
    drop(stdin);
    line.clear();
    stdout.read_line(&mut line).unwrap();
    let r: Value = serde_json::from_str(&line).unwrap();
    let v: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(v["error"]["code"], "multiple_devices", "{v}");
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(p.a.connections() + p.b.connections(), 0);
}

/// stdin and then stdout close while a call to A runs and another waits:
/// the waiting one is never sent once its answer cannot be written.
#[test]
fn mcp_queued_calls_are_dropped_when_stdout_closes() {
    let p = two_phones();
    let mut child = p.cmd().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for l in [call(1, "ifa_read", json!({"udid": A})), call(2, "ifa_key", json!({"udid": A, "key": "home"}))] {
            stdin.write_all(format!("{l}\n").as_bytes()).unwrap();
        }
    }
    drop(child.stdout.take());
    let exited = wait_until(WORK * 3, || child.try_wait().unwrap().is_some());
    if !exited {
        let _ = child.kill();
    }
    assert!(exited, "the server kept running with stdout closed");
    assert_eq!(child.wait().unwrap().code(), Some(1));
    let cmds: Vec<Value> = p.a.requests().iter().map(|q| q["cmd"].clone()).collect();
    assert_eq!(cmds, [json!("read")], "a call was sent after its answer could no longer be written");
}

/// Two CLI processes with different `--udid` run against their own daemons
/// at the same time.
#[test]
fn cli_calls_to_two_phones_overlap() {
    let p = two_phones();
    let ca = p.cmd().args(["--udid", A, "read"]).stdout(Stdio::piped()).spawn().unwrap();
    let cb = p.cmd().args(["--udid", B, "read"]).stdout(Stdio::piped()).spawn().unwrap();
    let (oa, ob) = (ca.wait_with_output().unwrap(), cb.wait_with_output().unwrap());
    assert_eq!(json_out(&oa)["phone"], A);
    assert_eq!(json_out(&ob)["phone"], B);
    assert_eq!((code(&oa), code(&ob)), (0, 0));
    let (a, b) = (p.spans_of(A)[0], p.spans_of(B)[0]);
    assert!(a.0 < b.1 && b.0 < a.1, "the two CLI calls did not overlap");
}
