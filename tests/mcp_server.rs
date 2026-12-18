//! mcp.md acceptance tests (and guard.md 8) against fake daemons.

mod common;

use std::io::Write;
use std::process::Stdio;

use common::*;
use serde_json::{Value, json};

/// Run `ifa mcp` with these input lines; every output line as JSON.
fn session(sb: &Sandbox, extra: &[&str], lines: &[String]) -> (Vec<Value>, i32) {
    session_in(sb, extra, lines, None)
}

fn session_in(sb: &Sandbox, extra: &[&str], lines: &[String], cwd: Option<&std::path::Path>) -> (Vec<Value>, i32) {
    let mut c = sb.cmd();
    c.arg("mcp").args(extra).stdin(Stdio::piped()).stdout(Stdio::piped());
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let mut child = c.spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for l in lines {
            stdin.write_all(l.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let replies = text.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"))).collect();
    (replies, out.status.code().unwrap_or(-1))
}

fn call(id: i64, name: &str, args: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}).to_string()
}

/// The command result inside a tools/call reply.
fn inner(reply: &Value) -> Value {
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn mcp1_5_protocol_basics() {
    let sb = Sandbox::new();
    let lines = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{}}}"#
            .to_string(),
        r#"{"jsonrpc":"2.0","id":"two","method":"initialize","params":{}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        "   ".to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"nope"}"#.to_string(),
        "not json".to_string(),
        r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":4,"method":"resources/list","params":7}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":5,"method":"prompts/list"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":6}"#.to_string(),
    ];
    let (r, code) = session(&sb, &[], &lines);
    assert_eq!(code, 0);
    assert_eq!(r.len(), 7, "{r:?}");
    assert_eq!(r[0]["id"], 1);
    assert_eq!(r[0]["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(r[0]["result"]["serverInfo"]["name"], "ifa");
    assert_eq!(r[0]["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(r[0]["result"]["capabilities"], json!({"tools": {}}));
    assert!(!r[0]["result"]["instructions"].as_str().unwrap().is_empty());
    assert_eq!(r[1]["id"], "two");
    assert_eq!(r[1]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(r[2], json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32601, "message": "method not found"}}));
    assert_eq!(r[3], json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}));
    assert_eq!(r[4]["result"], json!({}));
    assert_eq!(r[5]["result"], json!({"resources": []}));
    assert_eq!(r[6]["result"], json!({"prompts": []}));
}

/// Only blank lines are skipped: a no-break space or vertical tab before the
/// JSON is a parse error (not JSON whitespace), while a CRLF ending is allowed.
#[test]
fn mcp_line_whitespace_reaches_the_parser() {
    let sb = Sandbox::new();
    let ping = |id: i64| json!({"jsonrpc": "2.0", "id": id, "method": "ping"}).to_string();
    let lines = vec![ping(1), format!("\u{a0}{}", ping(2)), format!("\u{b}{}", ping(3)), format!("{}\r", ping(4))];
    let (r, code) = session(&sb, &[], &lines);
    assert_eq!(code, 0);
    assert_eq!(r.len(), 4, "{r:?}");
    assert_eq!(r[0], json!({"jsonrpc": "2.0", "id": 1, "result": {}}));
    let parse_error = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}});
    assert_eq!(r[1], parse_error);
    assert_eq!(r[2], parse_error);
    assert_eq!(r[3], json!({"jsonrpc": "2.0", "id": 4, "result": {}}));
}

fn strip(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !matches!(k.as_str(), "description" | "title"))
                .map(|(k, v)| (k.clone(), strip(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(strip).collect()),
        other => other.clone(),
    }
}

fn tools_list(sb: &Sandbox, extra: &[&str]) -> Vec<Value> {
    let (r, _) = session(sb, extra, &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_string()]);
    r[0]["result"]["tools"].as_array().unwrap().clone()
}

#[test]
fn mcp6_16_19_tool_schemas() {
    let sandbox = Sandbox::new();
    let advertised = tools_list(&sandbox, &[]);
    let contract: Value = serde_json::from_str(include_str!("../spec/acceptance-data/mcp_tools_schema.json")).unwrap();
    assert_eq!(strip(&Value::Array(advertised.clone())), strip(&contract));

    for tool in &advertised {
        let name = &tool["name"];
        assert!(!tool["description"].as_str().unwrap().is_empty(), "{name}");
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
    }

    let schema = |name: &str| &advertised.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"];
    let pinch_fields: std::collections::BTreeSet<&str> =
        schema("ifa_pinch")["properties"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        pinch_fields.into_iter().collect::<Vec<_>>(),
        ["at", "direction", "duration_ms", "rotate", "scale", "udid"]
    );

    // mcp.md 21: every phone tool takes an optional string `udid`.
    for tool in &advertised {
        let name = tool["name"].as_str().unwrap();
        let udid = tool["inputSchema"].pointer("/properties/udid");
        if matches!(name, "ifa_devices" | "ifa_scripts") {
            assert!(udid.is_none(), "{name}");
        } else {
            assert_eq!(udid.map(|u| &u["type"]), Some(&json!("string")), "{name}");
            assert!(!tool["inputSchema"]["required"].as_array().unwrap().contains(&json!("udid")), "{name}");
        }
    }

    for (tool, pointer, expected) in [
        ("ifa_pinch", "/required", json!([])),
        ("ifa_pinch", "/properties/direction/enum", json!(["in", "out"])),
        ("ifa_syslog", "/required", json!(["action"])),
        ("ifa_syslog", "/properties/action/enum", json!(["start", "read", "stop", "status"])),
        ("ifa_syslog", "/properties/app/items/type", json!("string")),
        ("ifa_record", "/required", json!(["action"])),
        ("ifa_record", "/properties/display/type", json!("integer")),
        ("ifa_launch", "/properties/arguments/items/type", json!("string")),
        ("ifa_launch", "/properties/environment/additionalProperties/type", json!("string")),
    ] {
        assert_eq!(schema(tool).pointer(pointer), Some(&expected), "{tool}{pointer}");
    }
}

#[test]
fn mcp7_8_tool_filter_and_call_errors() {
    let sb = Sandbox::new();
    let names: Vec<Value> = tools_list(&sb, &["--tools", "read,ifa_find"]).iter().map(|t| t["name"].clone()).collect();
    assert_eq!(names, vec![json!("ifa_read"), json!("ifa_find")]);
    let (r, _) = session(
        &sb,
        &["--tools", "read,ifa_find"],
        &[
            call(1, "ifa_tap", json!({"target": "x"})),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{}}"#.to_string(),
            call(3, "ifa_nope", json!({})),
        ],
    );
    assert_eq!(r[0]["error"], json!({"code": -32602, "message": "this server does not offer that tool"}));
    assert_eq!(r[1]["error"], json!({"code": -32602, "message": "tools/call needs a tool name"}));
    assert_eq!(r[2]["error"]["code"], -32602);
}

#[test]
fn mcp9_10_server_side_argument_checks() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let (r, _) = session(
        &sb,
        &[],
        &[
            call(1, "ifa_connect", json!({})),
            call(2, "ifa_connect", json!({"ip": "not-an-ip"})),
            call(3, "ifa_connect", json!({"ip": "192.0.2.1", "submit": true})),
            call(4, "ifa_syslog", json!({"action": "start", "output": "log.jsonl"})),
            call(5, "ifa_script", json!({})),
            call(6, "ifa_script", json!({"code": 1})),
            call(7, "ifa_script", json!({"code": "x", "args": [1]})),
        ],
    );
    for reply in &r {
        assert_eq!(reply["result"]["isError"], true);
        let v = inner(reply);
        assert_eq!(v["ok"], false);
        assert_eq!(v["outcome"], "not_sent");
        assert_eq!(v["error"]["code"], "invalid_argument", "{v}");
    }
    assert_eq!(inner(&r[3])["error"]["message"], "`output` must be an absolute path");
    assert_eq!(fake.connections(), 0);
}

#[test]
fn mcp11_12_15_forwarded_requests() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let cwd = tempfile::Builder::new().prefix("iphm").tempdir_in("/tmp").unwrap();
    let (r, code) = session_in(
        &sb,
        &[],
        &[
            call(1, "ifa_screenshot", json!({"path": "shot.png"})),
            call(2, "ifa_script", json!({"code": "return 1", "args": {"n": 2}})),
            call(3, "ifa_script", json!({"script": "return 2"})),
            call(4, "ifa_apps", json!({"junk": true})),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "ifa_read"}}).to_string(),
        ],
        Some(cwd.path()),
    );
    assert_eq!(code, 0);
    let req = fake.requests();
    let real = cwd.path().canonicalize().unwrap();
    assert_eq!(req[0]["cmd"], "screenshot");
    assert_eq!(req[0]["args"]["path"], json!(real.join("shot.png").to_str().unwrap()));
    assert_eq!(req[1]["cmd"], "script");
    assert_eq!(req[1]["args"], json!({"code": "return 1", "args": {"n": 2}}));
    assert_eq!(req[2]["args"]["code"], "return 2");
    assert_eq!(req[3]["cmd"], "apps");
    assert_eq!(req[3]["args"], Value::Null);
    assert_eq!(req[4]["cmd"], "read");
    assert_eq!(req[4]["args"], json!({}));
    for reply in &r {
        assert_eq!(reply["result"]["content"][0]["type"], "text");
        assert_eq!(reply["result"]["isError"], false);
        assert_eq!(inner(reply)["ok"], true);
    }
}

/// guard.md 8, and the `done` failure: a refused tap is a result, not an RPC error.
#[test]
fn guard8_refusal_is_a_tool_result() {
    let sb = Sandbox::new();
    let _fake = sb.fake_daemon(|req| {
        Some(if req["cmd"] == "tap" {
            r#"{"ok":false,"outcome":"not_sent","error":{"code":"guarded_action","message":"ifa does not press this: money action `구매`"},"elapsed_ms":3}"#.into()
        } else {
            r#"{"ok":false,"outcome":"done","error":{"code":"not_found","message":"x"},"found":false,"elapsed_ms":3}"#.into()
        })
    });
    let (r, _) = session(
        &sb,
        &[],
        &[
            call(1, "ifa_tap", json!({"target": "구매하기"})),
            call(2, "ifa_scroll", json!({"direction": "down", "until": "x"})),
        ],
    );
    assert!(r[0].get("error").is_none());
    assert_eq!(r[0]["result"]["isError"], true);
    assert_eq!(inner(&r[0])["error"]["code"], "guarded_action");
    assert_eq!(r[1]["result"]["isError"], true);
    assert_eq!(inner(&r[1])["outcome"], "done");
}

/// `ifa_run` sends a built-in script's code; `ifa_scripts` lists the built-ins.
#[test]
fn mcp13_14_saved_scripts() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let (r, _) = session(
        &sb,
        &[],
        &[
            call(1, "ifa_run", json!({"name": "settings-version"})),
            call(2, "ifa_run", json!({"name": "nope"})),
            call(3, "ifa_scripts", json!({})),
        ],
    );
    let req = fake.requests();
    assert_eq!(req[0]["cmd"], "script");
    assert_eq!(req[0]["args"]["script"], "settings-version");
    assert_eq!(req[0]["args"]["source"], "builtin:settings-version");
    assert!(req[0]["args"]["code"].as_str().unwrap().contains("launch("));
    // `ifa_scripts` needs no phone, so its reply may come before the phone calls'.
    let by_id = |id: i64| r.iter().find(|v| v["id"] == id).unwrap();
    assert_eq!(inner(by_id(2))["error"]["code"], "script_not_found");
    let list = inner(by_id(3));
    assert!(list["count"].as_u64().unwrap() >= 4);
    for name in ["settings-version", "calculator-multiply", "clock-world-list", "settings-list"] {
        let s = list["scripts"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap();
        assert!(!s["description"].as_str().unwrap().is_empty());
    }
}

/// An environment name with `=` is refused before anything is sent.
#[test]
fn mcp20_launch_environment_names() {
    let sb = Sandbox::new();
    let (r, _) = session(&sb, &[], &[call(1, "ifa_launch", json!({"app": "x", "environment": {"A=B": "1"}}))]);
    let v = inner(&r[0]);
    assert_eq!(v["error"]["code"], "invalid_argument", "{v}");
    assert_eq!(v["outcome"], "not_sent");
    sb.stop();
}

#[test]
fn mcp_selection_failure_prints_the_envelope() {
    let sb = Sandbox::new();
    std::fs::write(sb.config().join("config.toml"), "udid = 5").unwrap();
    let o = sb.cmd().env_remove("IFA_UDID").arg("mcp").output().unwrap();
    assert_eq!(json_out(&o)["error"]["code"], "config_invalid");
    assert_eq!(code(&o), 1);
}

/// A7: `check_ready` true and false reach the daemon for `ifa_script`,
/// `ifa_run` and `ifa_batch`; left out, the request has no such key (the
/// config decides).
#[test]
fn check_ready_reaches_the_daemon() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let steps = json!([{"tap": "OK"}]);
    let mut lines = Vec::new();
    let mut id = 0;
    for v in [json!(true), json!(false), Value::Null] {
        for (tool, mut args) in [
            ("ifa_script", json!({"code": "return 1"})),
            ("ifa_run", json!({"name": "settings-version"})),
            ("ifa_batch", json!({"steps": steps})),
        ] {
            if !v.is_null() {
                args["check_ready"] = v.clone();
            }
            id += 1;
            lines.push(call(id, tool, args));
        }
    }
    let (r, code) = session(&sb, &[], &lines);
    assert_eq!(code, 0);
    assert!(r.iter().all(|reply| reply["result"]["isError"] == false), "{r:?}");
    let req = fake.requests();
    assert_eq!(req.len(), 9);
    for (i, want) in [json!(true), json!(false), Value::Null].iter().enumerate() {
        for (j, cmd) in ["script", "script", "batch"].iter().enumerate() {
            let r = &req[i * 3 + j];
            assert_eq!(r["cmd"], *cmd);
            assert_eq!(r["args"].get("check_ready").cloned().unwrap_or(Value::Null), *want, "{r}");
        }
    }
}

/// `ifa_ready` takes no arguments but `udid` and sends `ready`.
#[test]
fn ifa_ready_sends_ready() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let (r, _) = session(&sb, &[], &[call(1, "ifa_ready", json!({}))]);
    assert_eq!(r[0]["result"]["isError"], false);
    assert_eq!(fake.requests()[0]["cmd"], "ready");
}
