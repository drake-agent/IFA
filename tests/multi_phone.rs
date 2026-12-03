//! One script on several phones at once (cli.md §5.1, mcp.md `phones`), against
//! a fake usbmuxd that lists the phones and answers their ready check, and
//! one fake daemon per phone.

mod common;

use std::io::Write;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use plist::{Dictionary, Value as P};
use serde_json::{Value, json};

const A: &str = "FAKE-PHONE-A";
const B: &str = "FAKE-PHONE-B";
const C: &str = "FAKE-PHONE-C";

/// A usbmuxd listing `udids` over USB; every phone is paired except those in
/// `unpaired`, and answers its ready check with a model and an iOS version.
async fn phones(udids: &[&str], unpaired: &[&str]) -> FakeMux {
    let rows: Vec<P> = udids.iter().enumerate().map(|(i, u)| row(i as u64 + 1, u, "USB", None)).collect();
    let unpaired: Vec<String> = unpaired.iter().map(|u| u.to_string()).collect();
    let handler: Handler = Arc::new(move |kind: &str, req: &Dictionary, _| match kind {
        "ListDevices" => Reply::Plist(list(rows.clone())),
        "ReadPairRecord" => {
            let id = req.get("PairRecordID").and_then(P::as_string).unwrap_or("");
            if unpaired.iter().any(|u| u == id) { number(2) } else { pair_record_reply() }
        }
        "Connect" => Reply::Lockdown,
        _ => Reply::Silent,
    });
    let lockdown: LockdownHandler = Arc::new(|req: &Dictionary| {
        if req.get("Request").and_then(P::as_string) != Some("GetValue") {
            return None;
        }
        let value = match req.get("Key").and_then(P::as_string) {
            Some("ProductVersion") => "18.0",
            Some("ProductType") => "iPhone99,1",
            _ => return Some(dict(&[("Error", "MissingValue".into())])),
        };
        Some(dict(&[("Value", value.into())]))
    });
    fake_mux(handler, Some(lockdown)).await
}

/// A script result as a daemon sends it.
fn passed(_: &Value) -> Option<String> {
    Some(
        json!({"ok": true, "outcome": "done", "elapsed_ms": 1, "outputs": {"version": "18.0"}, "logs": [], "calls": [], "inputs_sent": 0})
            .to_string(),
    )
}

fn script_error(_: &Value) -> Option<String> {
    Some(
        json!({"ok": false, "outcome": "not_sent", "elapsed_ms": 1,
               "error": {"code": "script_error", "message": "boom"}, "line": 3,
               "outputs": {}, "logs": [], "calls": [], "inputs_sent": 0})
        .to_string(),
    )
}

fn daemon(sb: &Sandbox, udid: &str, reply: impl Fn(&Value) -> Option<String> + Send + 'static) -> FakeDaemon {
    std::fs::create_dir_all(sb.state()).unwrap();
    FakeDaemon::start(&sb.sock(udid), reply)
}

/// `ifa <args>` against the fake usbmuxd; the output and how long it took.
async fn ifa(sb: &Sandbox, mux: &FakeMux, args: &[&str]) -> (Output, Duration) {
    let mut c = sb.cmd();
    c.env("USBMUXD_SOCKET_ADDRESS", &mux.addr).args(args);
    tokio::task::spawn_blocking(move || {
        let t = Instant::now();
        let o = c.output().unwrap();
        (o, t.elapsed())
    })
    .await
    .unwrap()
}

fn phone_row<'a>(v: &'a Value, udid: &str) -> &'a Value {
    v["phones"].as_array().unwrap().iter().find(|r| r["udid"] == udid).unwrap_or_else(|| panic!("no row {udid}: {v}"))
}

fn script_requests(d: &FakeDaemon) -> usize {
    d.requests().iter().filter(|r| r["cmd"] == "script").count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_phone_passes_with_two_and_three_phones() {
    for set in [&[A, B][..], &[A, B, C][..]] {
        let sb = Sandbox::new();
        let mux = phones(set, &[]).await;
        let fakes: Vec<FakeDaemon> = set.iter().map(|u| daemon(&sb, u, passed)).collect();
        let (o, _) = ifa(&sb, &mux, &["run", "settings-version", "--phones", "all"]).await;
        let v = json_out(&o);
        assert_eq!(code(&o), 0, "{v}");
        assert_eq!(v["ok"], true);
        assert_eq!(v["count"], set.len());
        assert_eq!(v["counts"], json!({"passed": set.len(), "failed": 0, "skipped": 0}));
        let rows = v["phones"].as_array().unwrap();
        assert_eq!(rows.iter().map(|r| r["udid"].as_str().unwrap()).collect::<Vec<_>>(), set.to_vec());
        for r in rows {
            assert_eq!(r["status"], "passed", "{r}");
            assert_eq!(r["model"], "iPhone99,1");
            assert_eq!(r["ios_version"], "18.0");
            assert_eq!(r["result"]["outputs"]["version"], "18.0");
            let log = r["log"].as_str().unwrap();
            assert!(log.ends_with(&format!("{}.log", r["udid"].as_str().unwrap())), "{log}");
        }
        for f in &fakes {
            assert_eq!(script_requests(f), 1);
            let req = &f.requests()[0];
            assert_eq!(req["args"]["script"], "settings-version");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_phone_fails_and_the_others_pass() {
    for set in [&[A, B][..], &[A, B, C][..]] {
        let sb = Sandbox::new();
        let mux = phones(set, &[]).await;
        let _fakes: Vec<FakeDaemon> =
            set.iter().map(|u| if *u == B { daemon(&sb, u, script_error) } else { daemon(&sb, u, passed) }).collect();
        let (o, _) = ifa(&sb, &mux, &["run", "settings-version", "--phones", "all"]).await;
        let v = json_out(&o);
        assert_eq!(code(&o), 1, "{v}");
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "phones_failed");
        assert_eq!(v["counts"], json!({"passed": set.len() - 1, "failed": 1, "skipped": 0}));
        let b = phone_row(&v, B);
        assert_eq!(b["status"], "failed");
        assert_eq!(b["error"], json!({"code": "script_error", "message": "boom"}));
        assert_eq!(b["line"], 3);
        assert_eq!(b["result"]["error"]["code"], "script_error");
        for u in set.iter().filter(|u| **u != B) {
            assert_eq!(phone_row(&v, u)["status"], "passed");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unready_and_unlisted_phones_are_skipped_without_a_request() {
    // C is listed but not paired; "FAKE-PHONE-X" is not listed at all.
    let sb = Sandbox::new();
    let mux = phones(&[A, B, C], &[C]).await;
    let (a, b, c) = (daemon(&sb, A, passed), daemon(&sb, B, passed), daemon(&sb, C, passed));
    let x = daemon(&sb, "FAKE-PHONE-X", passed);
    let (o, _) =
        ifa(&sb, &mux, &["run", "settings-version", "--phones", "fake-phone-a,FAKE-PHONE-X,FAKE-PHONE-C,B-NOPE"]).await;
    let v = json_out(&o);
    assert_eq!(code(&o), 1, "{v}");
    assert_eq!(v["counts"], json!({"passed": 1, "failed": 0, "skipped": 3}));
    // Rows follow the order given; a listed phone carries its listed spelling.
    let order: Vec<&str> = v["phones"].as_array().unwrap().iter().map(|r| r["udid"].as_str().unwrap()).collect();
    assert_eq!(order, vec![A, "FAKE-PHONE-X", C, "B-NOPE"]);
    assert_eq!(phone_row(&v, A)["status"], "passed");
    let skipped_c = phone_row(&v, C);
    assert_eq!(skipped_c["status"], "skipped");
    assert_eq!(skipped_c["state"], "not paired");
    assert_eq!(skipped_c["outcome"], "not_sent");
    let skipped_x = phone_row(&v, "FAKE-PHONE-X");
    assert_eq!(skipped_x["state"], "not listed");
    assert_eq!(script_requests(&a), 1);
    assert_eq!((b.connections(), c.connections(), x.connections()), (0, 0, 0), "a skipped phone got a request");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runs_overlap_in_time() {
    const DELAY: Duration = Duration::from_millis(1500);
    let set = [A, B, C];
    let sb = Sandbox::new();
    let mux = phones(&set, &[]).await;
    let _fakes: Vec<FakeDaemon> = set
        .iter()
        .map(|u| {
            daemon(&sb, u, |r| {
                std::thread::sleep(DELAY);
                passed(r)
            })
        })
        .collect();
    let (o, took) = ifa(&sb, &mux, &["run", "settings-version", "--phones", "all"]).await;
    assert_eq!(code(&o), 0, "{}", json_out(&o));
    let sum = DELAY * set.len() as u32;
    assert!(took + Duration::from_millis(1500) < sum, "took {took:?}; the delays add up to {sum:?}");
}

/// One phone's daemon never answers: the others' rows are complete and
/// passed, the hung one fails with a timeout within its own wait (shortened
/// here), and the run's outcome is unknown (exit 2).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hung_phone_does_not_hold_up_the_others() {
    let mux = phones(&[A, B, C], &[]).await;
    let sb = Sandbox::with_env(&mux.addr);
    let _a = daemon(&sb, A, passed);
    let _b = daemon(&sb, B, |_| {
        std::thread::sleep(Duration::from_secs(20));
        None
    });
    let _c = daemon(&sb, C, passed);
    let wait = Duration::from_secs(2);
    let t = Instant::now();
    let v = ifa::client::phones::run_within(
        &ifa::client::phones::Phones::All,
        "script",
        json!({"code": "return 1", "args": {}}),
        t,
        wait,
    )
    .await;
    let took = t.elapsed();
    assert!(took < ifa::devices::READY_LIMIT + wait, "took {took:?}");
    assert!(took < wait + Duration::from_secs(3), "took {took:?}");
    assert_eq!(v["outcome"], "unknown", "{v}");
    assert_eq!(ifa::reply::exit_code(&v), 2);
    assert_eq!(v["counts"], json!({"passed": 2, "failed": 1, "skipped": 0}));
    let b = phone_row(&v, B);
    assert_eq!(b["status"], "failed");
    assert_eq!(b["outcome"], "unknown");
    assert_eq!(b["error"]["code"], "daemon_timeout");
    for u in [A, C] {
        let r = phone_row(&v, u);
        assert_eq!(r["status"], "passed");
        assert_eq!(r["result"]["outputs"]["version"], "18.0");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn script_files_and_human_lines() {
    let sb = Sandbox::new();
    let mux = phones(&[A, B], &[]).await;
    let (a, b) = (daemon(&sb, A, passed), daemon(&sb, B, script_error));
    let file = sb.dir.path().join("check.js");
    std::fs::write(&file, "return 1").unwrap();
    let (o, _) = ifa(&sb, &mux, &["script", file.to_str().unwrap(), "--phones", &format!("{A},{B}"), "--human"]).await;
    assert_eq!(code(&o), 1);
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("✓ passed") && lines[0].contains(A), "{text}");
    assert!(lines[1].starts_with("✗ failed") && lines[1].contains(B), "{text}");
    assert!(lines[1].contains("script_error: boom (line 3)"), "{text}");
    assert!(lines[2].contains("1 of 2 phones passed (1 failed, 0 skipped)"), "{text}");
    assert_eq!(a.requests()[0]["args"]["code"], "return 1");
    assert_eq!(b.requests()[0]["args"]["code"], "return 1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phones_selection_is_checked_before_anything_is_sent() {
    let sb = Sandbox::new();
    let mux = phones(&[A], &[]).await;
    let a = daemon(&sb, A, passed);
    for args in [
        &["run", "settings-version", "--phones", "all", "--udid", A][..],
        &["run", "settings-version", "--phones", " , "][..],
        &["run", "settings-version", "--phones", "all,FAKE-PHONE-A"][..],
        &["run", "no-such-script", "--phones", "all"][..],
    ] {
        let (o, _) = ifa(&sb, &mux, args).await;
        let v = json_out(&o);
        assert_eq!(code(&o), 1, "{args:?}: {v}");
        assert_eq!(v["outcome"], "not_sent");
        assert!(v.get("phones").is_none(), "{v}");
    }
    assert_eq!(a.connections(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_tools_take_phones() {
    let sb = Sandbox::new();
    let mux = phones(&[A, B], &[]).await;
    let (a, b) = (daemon(&sb, A, passed), daemon(&sb, B, script_error));
    let call = |id: i64, name: &str, args: Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})
            .to_string()
    };
    let lines = [
        call(1, "ifa_run", json!({"name": "settings-version", "phones": "all"})),
        call(2, "ifa_script", json!({"code": "return 1", "phones": [A]})),
        call(3, "ifa_run", json!({"name": "settings-version", "phones": 5})),
    ];
    let mut c = sb.cmd();
    c.env("USBMUXD_SOCKET_ADDRESS", &mux.addr).arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped());
    let out = tokio::task::spawn_blocking(move || {
        let mut child = c.spawn().unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            for l in &lines {
                stdin.write_all(l.as_bytes()).unwrap();
                stdin.write_all(b"\n").unwrap();
            }
        }
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let replies: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let inner =
        |r: &Value| -> Value { serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap() };
    let first = inner(&replies[0]);
    assert_eq!(replies[0]["result"]["isError"], true);
    assert_eq!(first["counts"], json!({"passed": 1, "failed": 1, "skipped": 0}));
    assert_eq!(phone_row(&first, B)["error"]["code"], "script_error");
    let second = inner(&replies[1]);
    assert_eq!(replies[1]["result"]["isError"], false, "{second}");
    assert_eq!(second["count"], 1);
    assert_eq!(phone_row(&second, A)["status"], "passed");
    assert_eq!(inner(&replies[2])["error"]["code"], "invalid_argument");
    // The daemon request carries no `phones`: it is the plain script request.
    assert_eq!(script_requests(&a), 2);
    assert_eq!(script_requests(&b), 1);
    for r in a.requests() {
        assert!(r["args"].get("phones").is_none(), "{r}");
    }
}
