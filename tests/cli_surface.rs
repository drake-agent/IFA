//! cli.md acceptance tests (and the config-env / guard items about files
//! the CLI writes), against fake daemons in a sandbox.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::*;
use serde_json::{Value, json};

const ORDER: &[&str] = &[
    "devices",
    "connect",
    "diagnose",
    "setup",
    "doctor",
    "ready",
    "read",
    "find",
    "tap",
    "swipe",
    "pinch",
    "scroll",
    "type",
    "key",
    "button",
    "launch",
    "apps",
    "screenshot",
    "record",
    "view",
    "batch",
    "script",
    "run",
    "scripts",
    "mcp",
    "dnd",
    "syslog",
    "stop",
    "help",
];

#[test]
fn cli1_help_lists_commands_in_order() {
    let sb = Sandbox::new();
    let o = sb.run(&["--help"]);
    assert_eq!(code(&o), 0);
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let section = text.split("Commands:").nth(1).unwrap().split("Options:").next().unwrap();
    let names: Vec<&str> = section.lines().filter_map(|l| l.split_whitespace().next()).collect();
    assert_eq!(names, ORDER);
    assert!(!names.contains(&"daemon") && !names.contains(&"debug"));
    assert!(text.contains("JSON") && text.contains("--human"));
    for c in ["0", "1", "2"] {
        assert!(text.contains(&format!("  {c}  ")), "exit code {c} not explained");
    }
}

/// Every option line of a help text, as `-o, --output <OUTPUT>` / `--wifi`.
fn options(help: &str) -> BTreeSet<String> {
    let section = help.split("Options:").nth(1).unwrap_or("");
    section
        .lines()
        .map(str::trim_start)
        .filter(|l| l.starts_with('-'))
        .map(|l| l.split("  ").next().unwrap().trim().to_string())
        .collect()
}

#[test]
fn cli2_every_command_shows_its_flags() {
    let table: &[(&str, &str, &[&str])] = &[
        ("devices", "ifa devices [OPTIONS]", &[]),
        ("connect", "ifa connect [OPTIONS] --ip <IP>", &["--ip <IP>"]),
        (
            "diagnose",
            "ifa diagnose [OPTIONS] [-- <IFA_COMMAND>...]",
            &["-o, --output <OUTPUT>", "--wifi", "--duration <DURATION>", "--command-timeout <COMMAND_TIMEOUT>"],
        ),
        ("setup", "ifa setup [OPTIONS]", &["--fix-wifi"]),
        ("doctor", "ifa doctor [OPTIONS]", &["--no-touch-test", "--fix-wifi"]),
        ("ready", "ifa ready [OPTIONS]", &[]),
        ("read", "ifa read [OPTIONS]", &["--app", "--all", "--full", "--raw", "--max-age <MAX_AGE>"]),
        ("find", "ifa find [OPTIONS] <SELECTOR>", &["--all"]),
        ("tap", "ifa tap [OPTIONS] <TARGET>", &["--long <LONG>", "--double", "--no-wait"]),
        ("swipe", "ifa swipe [OPTIONS] <DIRECTION>", &["--duration <DURATION>", "--drag"]),
        (
            "pinch",
            "ifa pinch [OPTIONS] [DIRECTION]",
            &["--scale <SCALE>", "--rotate <ROTATE>", "--at <AT>", "--duration <DURATION>"],
        ),
        ("scroll", "ifa scroll [OPTIONS] <DIRECTION>", &["--until <UNTIL>", "--max <MAX>"]),
        ("type", "ifa type [OPTIONS] <TEXT>", &["--clear", "--submit"]),
        ("key", "ifa key [OPTIONS] <KEY>", &[]),
        ("button", "ifa button [OPTIONS] <BUTTON>", &[]),
        ("launch", "ifa launch [OPTIONS] <APP> [-- <ARGUMENTS>...]", &["--restart", "--env <K=V>"]),
        ("apps", "ifa apps [OPTIONS]", &[]),
        ("screenshot", "ifa screenshot [OPTIONS]", &["-o, --output <OUTPUT>"]),
        ("record", "ifa record [OPTIONS] <ACTION>", &["-o, --output <OUTPUT>", "--display <DISPLAY>"]),
        ("view", "ifa view [OPTIONS]", &["--port <PORT>", "--display <DISPLAY>"]),
        ("batch", "ifa batch [OPTIONS] <FILE>", &["--check-ready"]),
        ("script", "ifa script [OPTIONS] <FILE>", &["--arg <K=V>", "--check-ready"]),
        ("run", "ifa run [OPTIONS] <NAME>", &["--arg <K=V>", "--check-ready"]),
        ("scripts", "ifa scripts [OPTIONS]", &[]),
        ("mcp", "ifa mcp [OPTIONS]", &["--tools <TOOLS>"]),
        ("dnd", "ifa dnd [OPTIONS] <ACTION>", &[]),
        (
            "syslog",
            "ifa syslog [OPTIONS] <ACTION>",
            &[
                "--process <PROCESS>",
                "--app <APP>",
                "--pid <PID>",
                "--level <LEVEL>",
                "-o, --output <OUTPUT>",
                "--max-mb <MAX_MB>",
                "--buffer-entries <BUFFER_ENTRIES>",
                "--buffer-mb <BUFFER_MB>",
                "--after <AFTER>",
                "--grep <GREP>",
                "--max <MAX>",
            ],
        ),
        ("stop", "ifa stop [OPTIONS]", &[]),
    ];
    let sb = Sandbox::new();
    for (cmd, usage, flags) in table {
        let o = sb.run(&[cmd, "--help"]);
        assert_eq!(code(&o), 0, "{cmd}");
        let help = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(help.contains(&format!("Usage: {usage}")), "{cmd}: {help}");
        let mut want: BTreeSet<String> = flags.iter().map(|s| s.to_string()).collect();
        for g in ["--udid <UDID>", "--human", "-h, --help"] {
            want.insert(g.to_string());
        }
        assert_eq!(options(&help), want, "{cmd}");
    }
    let d = String::from_utf8_lossy(&sb.run(&["diagnose", "--help"]).stdout).to_string();
    assert!(d.contains("[default: 30]") && d.contains("[default: 120]"));
    // Hidden commands are still accepted.
    assert_eq!(code(&sb.run(&["daemon", "--help"])), 0);
    assert_eq!(code(&sb.run(&["debug", "--help"])), 0);
}

#[test]
fn cli3_version() {
    let o = Sandbox::new().run(&["--version"]);
    assert_eq!(code(&o), 0);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), format!("ifa {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn cli4_parse_errors_exit_2_with_empty_stdout() {
    let sb = Sandbox::new();
    for args in [&["diagnose", "--duration", "0"][..], &["connect", "--ip", "0.0.0.0"], &["read", "--bogus"]] {
        let o = sb.run(args);
        assert_eq!(code(&o), 2, "{args:?}");
        assert!(o.stdout.is_empty(), "{args:?}");
        assert!(!o.stderr.is_empty());
    }
    let o = sb.run(&["connect", "--ip", "fe80::1"]);
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains("a link-local IPv6 address needs a numeric interface, e.g. fe80::1%12")
    );
}

/// A batch step `batch::run` does not know fails before anything is sent.
#[test]
fn cli5_batch_bad_step_is_not_sent() {
    let sb = Sandbox::new();
    let f = sb.dir.path().join("f.json");
    std::fs::write(&f, r#"[{"fly":"away"}]"#).unwrap();
    let o = sb.run(&["batch", f.to_str().unwrap()]);
    let v = json_out(&o);
    assert_eq!(v["outcome"], "not_sent", "{v}");
    assert_eq!(code(&o), 1);
    sb.stop();
}

/// A script that throws before any call is reported as not sent.
#[test]
fn cli6_script_throw_is_not_sent() {
    let sb = Sandbox::new();
    let f = sb.dir.path().join("f.js");
    std::fs::write(&f, r#"throw new Error("stop here")"#).unwrap();
    let o = sb.run(&["script", f.to_str().unwrap()]);
    let v = json_out(&o);
    assert_eq!(v["outcome"], "not_sent", "{v}");
    assert_eq!(code(&o), 1);
    sb.stop();
}

/// A script's returned object comes back under `outputs`.
#[test]
fn cli7_script_return_value() {
    let sb = Sandbox::new();
    let f = sb.dir.path().join("f.js");
    std::fs::write(&f, "return { n: 1 + 1 }").unwrap();
    let o = sb.run(&["script", f.to_str().unwrap()]);
    let v = json_out(&o);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["outputs"]["n"], 2);
    assert_eq!(code(&o), 0);
    sb.stop();
}

#[test]
fn cli8_lost_reply_is_unknown_and_never_resent() {
    let sb = Sandbox::new();
    let js = sb.dir.path().join("x.js");
    std::fs::write(&js, "return 1").unwrap();
    for args in [vec!["type", "test"], vec!["tap", "1,1"], vec!["script", js.to_str().unwrap()]] {
        let fake = sb.fake_daemon(|_| None);
        let o = sb.run(&args);
        let v = json_out(&o);
        assert_eq!(v["outcome"], "unknown", "{args:?} {v}");
        assert_eq!(v["error"]["code"], "daemon_connection_lost");
        assert_eq!(v["error"]["message"], "the daemon closed the connection before answering");
        assert_eq!(code(&o), 2);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(fake.requests().len(), 1, "{args:?}");
        assert_eq!(fake.connections(), 1, "{args:?}");
    }
}

#[test]
fn cli9_bad_swipe_sends_nothing() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let o = sb.run(&["swipe", "1,2,3"]);
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "invalid_argument");
    assert_eq!(v["error"]["message"], "swipe takes a direction or x1,y1,x2,y2");
    assert_eq!(v["outcome"], "not_sent");
    assert_eq!(code(&o), 1);
    assert_eq!(fake.connections(), 0);
}

#[test]
fn cli10_launch_environment() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    for bad in ["NOEQUALS", "=v", ""] {
        let o = sb.run(&["launch", "a", "--env", bad]);
        assert_eq!(json_out(&o)["error"]["code"], "invalid_argument", "{bad}");
        assert_eq!(code(&o), 1);
    }
    assert_eq!(fake.connections(), 0);
    let o = sb.run(&["launch", "a", "--env", "TZ=UTC", "--env", "TOKEN=a=b", "--env", "EMPTY=", "--", "-k", "v"]);
    assert_eq!(code(&o), 0);
    let r = &fake.requests()[0];
    assert_eq!(r["cmd"], "launch");
    assert_eq!(r["args"]["environment"], json!({"TZ": "UTC", "TOKEN": "a=b", "EMPTY": ""}));
    assert_eq!(r["args"]["arguments"], json!(["-k", "v"]));
    assert_eq!(r["args"]["restart"], false);
}

/// `run` takes the name of a saved script, never a file or a path.
#[test]
fn cli11_run_names() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let v = json_out(&sb.run(&["run", "foo.js"]));
    assert_eq!(v["error"]["code"], "invalid_argument");
    assert_eq!(v["error"]["message"], "\"foo.js\" is a file, not the name of a saved script");
    assert_eq!(json_out(&sb.run(&["run", "../x"]))["error"]["code"], "invalid_argument");
    let v = json_out(&sb.run(&["run", "nosuch"]));
    assert_eq!(v["error"]["code"], "script_not_found");
    assert_eq!(v["error"]["message"], "no script named \"nosuch\"");
    assert_eq!(fake.connections(), 0);
}

/// `run` of a built-in script forwards its code, name, source and the
/// `--arg` pairs to the daemon as one `script` request.
#[test]
fn cli11b_run_forwards_saved_script_and_args() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let o = sb.run(&["run", "settings-version", "--arg", "a=1", "--arg", "b=x=y"]);
    assert_eq!(code(&o), 0);
    let r = &fake.requests()[0];
    assert_eq!(r["cmd"], "script");
    assert_eq!(r["args"]["script"], "settings-version");
    assert_eq!(r["args"]["source"], "builtin:settings-version");
    assert_eq!(r["args"]["args"], json!({"a": "1", "b": "x=y"}));
    assert!(r["args"]["code"].as_str().unwrap().contains("launch("));
    assert_eq!(r["args"].as_object().unwrap().len(), 4);
}

/// No phone, two phones, and the ways to name one, through the binary and a
/// fake usbmuxd on a unix socket.
#[test]
fn cli12_17_phone_selection_failures() {
    let sb = Sandbox::new();
    let none = sb.dir.path().join("mux0");
    let two = sb.dir.path().join("mux2");
    fake_usbmuxd(&none, 0);
    fake_usbmuxd(&two, 2);
    let o = sb.cmd().env_remove("IFA_UDID").env("USBMUXD_SOCKET_ADDRESS", &none).arg("read").output().unwrap();
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "no_device", "{v}");
    assert_eq!(v["error"]["message"], "no iPhone is connected");
    assert_eq!(code(&o), 1);
    let o = sb
        .cmd()
        .env_remove("IFA_UDID")
        .env("IFA_LANG", "ko")
        .env("USBMUXD_SOCKET_ADDRESS", &none)
        .arg("read")
        .output()
        .unwrap();
    let v = json_out(&o);
    assert_eq!(v["error"]["message"], "no iPhone is connected");
    assert!(v["error"]["hint"].as_str().unwrap().chars().any(|c| ('가'..='힣').contains(&c)), "{v}");
    let o = sb.cmd().env_remove("IFA_UDID").env("USBMUXD_SOCKET_ADDRESS", &two).arg("read").output().unwrap();
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "multiple_devices", "{v}");
    assert_eq!(v["error"]["message"], "2 iPhones are connected");
    assert_eq!(v["devices"].as_array().unwrap().len(), 2);
}

#[test]
fn cli13_syslog_arguments() {
    let sandbox = Sandbox::new();
    let daemon = sandbox.fake_daemon(ok_reply);

    let read = sandbox.run(&["syslog", "read", "--after", "37", "--grep", "timeout", "--max", "25"]);
    assert_eq!(code(&read), 0, "{}", String::from_utf8_lossy(&read.stderr));
    let sent = daemon.requests()[0]["args"].clone();
    for (field, expected) in [
        ("action", json!("read")),
        ("after", json!(37)),
        ("grep", json!("timeout")),
        ("max", json!(25)),
        ("process", Value::Null),
    ] {
        assert_eq!(sent[field], expected, "read: {field}");
    }

    let workspace = tempfile::Builder::new().prefix("iphw").tempdir_in("/tmp").unwrap();
    let start = sandbox
        .cmd()
        .current_dir(workspace.path())
        .args(["syslog", "start"])
        .args(["--process", "SpringBoard", "--process", "backboardd"])
        .args(["--app", "com.example.notes", "--app", "지도"])
        .args(["-o", "session.jsonl", "--max-mb", "12", "--buffer-entries", "750", "--buffer-mb", "3"])
        .output()
        .unwrap();
    assert_eq!(code(&start), 0, "{}", String::from_utf8_lossy(&start.stderr));
    let sent = daemon.requests()[1]["args"].clone();
    let output = workspace.path().canonicalize().unwrap().join("session.jsonl");
    for (field, expected) in [
        ("process", json!(["SpringBoard", "backboardd"])),
        ("app", json!(["com.example.notes", "지도"])),
        ("output", json!(output.to_str().unwrap())),
        ("max_mb", json!(12)),
        ("buffer_entries", json!(750)),
        ("buffer_mb", json!(3)),
    ] {
        assert_eq!(sent[field], expected, "start: {field}");
    }
}

#[test]
fn cli14_stop_without_daemon() {
    let sb = Sandbox::new();
    let o = sb.run(&["stop"]);
    let v = json_out(&o);
    assert_eq!(v["ok"], true);
    assert_eq!(v["outcome"], "done");
    assert_eq!(v["stopped"], false);
    assert!(v["elapsed_ms"].is_u64());
    assert_eq!(code(&o), 0);
}

#[test]
fn cli15_human_tap() {
    let sb = Sandbox::new();
    let _fake = sb
        .fake_daemon(|_| Some(r#"{"ok":true,"element":{"role":"search_field","value":"검색"},"elapsed_ms":5}"#.into()));
    let o = sb.run(&["--human", "tap", "검색"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "✓  element=\"검색\"  5 ms\n");
    assert_eq!(code(&o), 0);
}

#[test]
fn cli16_diagnose_refuses_nesting() {
    let sb = Sandbox::new();
    let cwd = tempfile::Builder::new().prefix("iphw").tempdir_in("/tmp").unwrap();
    let o = sb.cmd().current_dir(cwd.path()).args(["diagnose", "--", "setup"]).output().unwrap();
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "invalid_argument");
    assert_eq!(
        v["error"]["message"],
        "diagnose can capture a finite ifa command; diagnose, daemon, mcp and setup cannot be nested"
    );
    assert_eq!(code(&o), 1);
    assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0);
}

#[test]
fn cli18_screenshot_path_is_absolute() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    let cwd = tempfile::Builder::new().prefix("iphx").tempdir_in("/tmp").unwrap();
    let o = sb.cmd().current_dir(cwd.path()).args(["screenshot", "-o", "shot.png"]).output().unwrap();
    assert_eq!(code(&o), 0);
    let real = cwd.path().canonicalize().unwrap();
    assert_eq!(fake.requests()[0]["args"]["path"], json!(real.join("shot.png").to_str().unwrap()));
    // Without -o: a default name in the working directory.
    sb.cmd().current_dir(cwd.path()).args(["screenshot"]).output().unwrap();
    let p = fake.requests()[1]["args"]["path"].as_str().unwrap().to_string();
    let name = std::path::Path::new(&p).file_name().unwrap().to_str().unwrap().to_string();
    assert!(name.starts_with("ifa-screenshot-") && name.ends_with("Z.png"), "{name}");
    // record start gets a 19-character stamp; stop sends no path.
    sb.cmd().current_dir(cwd.path()).args(["record", "start"]).output().unwrap();
    let p = fake.requests()[2]["args"]["path"].as_str().unwrap().to_string();
    let stamp = p.rsplit("ifa-record-").next().unwrap().strip_suffix(".mp4").unwrap().to_string();
    assert_eq!(stamp.len(), 19);
    sb.cmd().current_dir(cwd.path()).args(["record", "stop"]).output().unwrap();
    assert_eq!(fake.requests()[3]["args"]["path"], Value::Null);
}

#[test]
fn cli19_piped_output_is_one_line() {
    let sb = Sandbox::new();
    let o = sb.run(&["stop"]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert_eq!(text.lines().count(), 1);
    assert!(text.ends_with('\n'));
}

#[test]
fn request_shapes_for_simple_commands() {
    let sb = Sandbox::new();
    let fake = sb.fake_daemon(ok_reply);
    sb.run(&["read", "--app", "--max-age", "500"]);
    sb.run(&["tap", "OK", "--long", "800"]);
    sb.run(&["pinch", "--rotate", "-45"]);
    sb.run(&["apps"]);
    sb.run(&["debug", "status"]);
    let r = fake.requests();
    assert_eq!(r[0]["args"], json!({"app": true, "all": false, "full": false, "raw": false, "max_age_ms": 500}));
    assert_eq!(r[1]["args"], json!({"target": "OK", "long_ms": 800, "double": false, "no_wait": false}));
    assert_eq!(r[2]["args"]["rotate"], -45.0);
    assert_eq!(r[2]["args"]["direction"], Value::Null);
    assert_eq!(r[3]["cmd"], "apps");
    assert_eq!(r[3]["args"], Value::Null);
    assert_eq!(r[4]["cmd"], "status");
    assert!(r[0]["build"].as_str().unwrap().starts_with(env!("CARGO_PKG_VERSION")));
}

/// device-protocol.md 16: setup and doctor send `fix_wifi`.
#[test]
fn setup_and_doctor_send_fix_wifi() {
    let sb = Sandbox::new();
    let fake =
        sb.fake_daemon(|_| Some(r#"{"ok":true,"outcome":"done","elapsed_ms":1,"ready":true,"checks":[]}"#.into()));
    for flag in [false, true] {
        let mut args = vec!["setup"];
        if flag {
            args.push("--fix-wifi");
        }
        let o = sb.run(&args);
        assert_eq!(code(&o), 0);
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert_eq!(out.contains("--fix-wifi:"), flag, "{out}");
        assert!(out.contains("ready"));
        let mut args = vec!["doctor"];
        if flag {
            args.push("--fix-wifi");
        }
        assert_eq!(code(&sb.run(&args)), 0);
    }
    let r = fake.requests();
    assert_eq!(r.len(), 4);
    for (i, want) in [false, false, true, true].iter().enumerate() {
        assert_eq!(r[i]["cmd"], "doctor");
        assert_eq!(r[i]["args"]["fix_wifi"], *want);
    }
    assert_eq!(r[0]["args"], json!({"fix_wifi": false}));
}

#[test]
fn setup_not_ready_without_terminal_exits_1() {
    let sb = Sandbox::new();
    let _fake = sb.fake_daemon(|_| Some(r#"{"ok":true,"outcome":"done","elapsed_ms":1,"ready":false,"checks":[{"check":"pairing","status":"fail","required":true,"user_action":"trust it"}]}"#.into()));
    let o = sb.run(&["setup"]);
    assert_eq!(code(&o), 1);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(out.contains("✗ pairing") && out.contains("    → trust it") && out.contains("not ready"), "{out}");
}

/// config-env.md 6 (first half) and 13.
#[test]
fn config_invalid_and_language() {
    let sb = Sandbox::new();
    std::fs::write(sb.config().join("config.toml"), "udid = 5").unwrap();
    let o = sb.cmd().env_remove("IFA_UDID").arg("read").output().unwrap();
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "config_invalid");
    assert!(v["error"]["message"].as_str().unwrap().starts_with(sb.config().join("config.toml").to_str().unwrap()));
    assert_eq!(code(&o), 1);

    let _fake = sb.fake_daemon(|_| None);
    let ko = json_out(&sb.cmd().env("IFA_LANG", "ko").args(["tap", "1,1"]).output().unwrap());
    assert!(ko["error"]["hint"].as_str().unwrap().chars().any(|c| ('가'..='힣').contains(&c)));
    let en = json_out(&sb.cmd().env("IFA_LANG", "en-US").args(["tap", "1,1"]).output().unwrap());
    assert!(en["error"]["hint"].as_str().unwrap().is_ascii());
}

/// config-env.md 11: a broken events folder never fails a command.
#[test]
fn events_failures_are_ignored() {
    let sb = Sandbox::new();
    let _fake = sb.fake_daemon(ok_reply);
    std::fs::write(sb.state().join("events"), "not a folder").unwrap();
    let o = sb.run(&["apps"]);
    assert_eq!(code(&o), 0);
    std::fs::remove_file(sb.state().join("events")).unwrap();
    std::fs::create_dir(sb.state().join("events")).unwrap();
    let _ = std::process::Command::new("chmod").args(["0500", sb.state().join("events").to_str().unwrap()]).status();
    assert_eq!(code(&sb.run(&["apps"])), 0);
}

#[test]
fn events_record_requests() {
    let sb = Sandbox::new();
    let _fake = sb.fake_daemon(ok_reply);
    sb.run(&["apps"]);
    let ev = sb.state().join("events");
    let files: Vec<_> = std::fs::read_dir(&ev).unwrap().filter_map(Result::ok).collect();
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(files[0].path()).unwrap();
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert!(lines.iter().any(|l| l["stage"] == "request" && l["status"] == "ok" && l["details"]["command"] == "apps"));
    assert_eq!(mode(&ev), 0o700);
    assert_eq!(mode(&files[0].path()), 0o600);
}

const NOT_READY: &str = r#"{"ok":false,"outcome":"not_sent","elapsed_ms":3,"failing":["unlocked","battery"],"error":{"code":"phone_not_ready","message":"the phone is not ready: unlocked, battery","hint":"Run ifa ready."}}"#;

/// A7: `--check-ready` reaches the daemon as `check_ready: true` for script,
/// run and batch; without it the request leaves the key out (the config
/// decides).
#[test]
fn check_ready_flag_reaches_the_daemon() {
    let sb = Sandbox::new();
    let js = sb.dir.path().join("s.js");
    let steps = sb.dir.path().join("b.json");
    std::fs::write(&js, "return 1").unwrap();
    std::fs::write(&steps, r#"[{"tap": "OK"}]"#).unwrap();
    let (js, steps) = (js.to_str().unwrap(), steps.to_str().unwrap());
    let fake = sb.fake_daemon(ok_reply);
    for (args, cmd) in [
        (vec!["script", js, "--check-ready"], "script"),
        (vec!["run", "settings-version", "--check-ready"], "script"),
        (vec!["batch", steps, "--check-ready"], "batch"),
        (vec!["script", js], "script"),
        (vec!["run", "settings-version"], "script"),
        (vec!["batch", steps], "batch"),
    ] {
        let o = sb.run(&args);
        assert_eq!(code(&o), 0, "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        let r = fake.requests().pop().unwrap();
        assert_eq!(r["cmd"], cmd, "{args:?}");
        let want = if args.contains(&"--check-ready") { json!(true) } else { Value::Null };
        assert_eq!(r["args"].get("check_ready").cloned().unwrap_or(Value::Null), want, "{args:?}");
    }
}

/// A1: a `phone_not_ready` reply exits 1 with the failing rows at the top.
#[test]
fn phone_not_ready_exits_1() {
    let sb = Sandbox::new();
    let js = sb.dir.path().join("s.js");
    std::fs::write(&js, "return 1").unwrap();
    let _fake = sb.fake_daemon(|_| Some(NOT_READY.into()));
    let o = sb.run(&["script", js.to_str().unwrap(), "--check-ready"]);
    assert_eq!(code(&o), 1);
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "phone_not_ready");
    assert_eq!(v["failing"], json!(["unlocked", "battery"]));
    assert_eq!(v["outcome"], "not_sent");
}

/// `ifa ready` exits like doctor: a phone that is not ready is still exit 0.
#[test]
fn ready_reports_and_exits_0() {
    let sb = Sandbox::new();
    let reply = r#"{"ok":true,"outcome":"done","elapsed_ms":4,"ready":false,"failing":["unlocked"],"rows":[{"id":"connected","status":"ok","reason":"the phone answered"},{"id":"unlocked","status":"fail","reason":"the phone is locked","hint":"Unlock the phone."},{"id":"uncovered","status":"unknown","reason":"the phone is locked"},{"id":"battery","status":"ok","reason":"80%"},{"id":"accessibility","status":"unknown","reason":"the phone is locked"}]}"#;
    let fake = sb.fake_daemon(move |_| Some(reply.into()));
    let o = sb.run(&["ready"]);
    assert_eq!(code(&o), 0);
    let v = json_out(&o);
    assert_eq!((&v["ready"], &v["failing"]), (&json!(false), &json!(["unlocked"])));
    let r = &fake.requests()[0];
    assert_eq!(r["cmd"], "ready");
    let o = sb.cmd().arg("--human").arg("ready").output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(out.contains("✗ unlocked") && out.contains("Unlock the phone.") && out.contains("not ready"), "{out}");
}

/// The gate end to end through the real daemon: with no phone attached the
/// check fails `connected`, and the config key turns it on.
#[test]
fn the_gate_refuses_without_a_phone() {
    let sb = Sandbox::new();
    let js = sb.dir.path().join("s.js");
    std::fs::write(&js, r#"launch("com.example.notes"); return 1"#).unwrap();
    let o = sb.run(&["script", js.to_str().unwrap(), "--check-ready"]);
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "phone_not_ready", "{v}");
    assert_eq!(v["failing"], json!(["connected"]));
    assert_eq!(code(&o), 1);

    std::fs::write(sb.config().join("config.toml"), "[script]\ncheck_ready = true\n").unwrap();
    sb.stop();
    let v = json_out(&sb.run(&["script", js.to_str().unwrap()]));
    assert_eq!(v["error"]["code"], "phone_not_ready", "{v}");
    sb.stop();
}
