//! scripting.md acceptance tests 1–18 (19 is in `crate::scripts`).
use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::*;

/// A fake phone: answers `{"ok":true,"outcome":"done","cmd":<name>}` unless a
/// canned answer (or a delay) is set for the call name.
#[derive(Default)]
pub(crate) struct Fake {
    pub sent: Vec<(String, Value)>,
    pub answers: HashMap<String, Value>,
    pub delays: HashMap<String, Duration>,
    pub resets: Vec<String>,
    pub ended: Vec<String>,
    pub front: Option<(Vec<i64>, Vec<String>)>,
}

impl Fake {
    pub fn answer(mut self, cmd: &str, v: Value) -> Self {
        self.answers.insert(cmd.into(), v);
        self
    }
    pub fn names(&self) -> Vec<&str> {
        self.sent.iter().map(|(c, _)| c.as_str()).collect()
    }
}

#[async_trait]
impl Calls for Fake {
    async fn call(&mut self, cmd: &str, args: Value) -> Value {
        self.sent.push((cmd.to_owned(), args));
        if let Some(&pause) = self.delays.get(cmd) {
            tokio::time::sleep(pause).await;
        }
        match self.answers.get(cmd) {
            Some(scripted) => scripted.clone(),
            None => json!({"ok": true, "outcome": "done", "cmd": cmd}),
        }
    }
    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
        let (p, n) = self.front.clone().unwrap_or_default();
        Ok((p, n, json!({"apps": [], "element_count": 0, "labels": []})))
    }
    async fn end_recording(&mut self, reason: &str) -> Value {
        self.ended.push(reason.to_string());
        json!({"path": "/state/rec.mp4", "reason": reason})
    }
    async fn reset(&mut self, reason: &str) {
        self.resets.push(reason.to_string());
    }
}

async fn go(fake: &mut Fake, code: &str, args: Value) -> Res<Fields> {
    run_with(json!({"code": code, "args": args}), Duration::from_secs(20), 64, fake).await
}

fn fail_json(r: Res<Fields>) -> Value {
    r.expect_err("expected a failure").to_json(0)
}

#[tokio::test]
async fn scripting_t01_outputs_logs_counts() {
    let mut fake = Fake::default();
    let code =
        "output('seen', read().cmd);\nlog('hello', {n: 1});\nreturn { who: args.name, twice: Number(args.n) * 2 };";
    let r = go(&mut fake, code, json!({"name": "설정", "n": "21"})).await.unwrap();
    assert_eq!(r["outputs"], json!({"seen": "read", "who": "설정", "twice": 42}));
    assert_eq!(r["logs"], json!(["hello {\"n\":1}"]));
    assert_eq!(r["calls"], 1);
    assert_eq!(r["inputs_sent"], 0);
}

#[tokio::test]
async fn scripting_t02_plain_return_goes_under_result() {
    let mut fake = Fake::default();
    let r = go(&mut fake, "return 7", json!({})).await.unwrap();
    assert_eq!(r["outputs"], json!({"result": 7}));
}

#[tokio::test]
async fn scripting_t03_call_arguments_and_input_count() {
    let mut fake = Fake::default();
    let code = r#"
        tap("일반");
        tap({label:"정보",role:"button"},{long_ms:300});
        scroll("down",{until:"개발자",max:5});
        swipe("up");
        swipe({from:[1,2],to:[3,4]},{drag:true});
        type("안녕",{submit:true});
        waitFor("일반",{timeout_ms:100});
        pinch("out");
        pinch({scale:1.5,rotate:-30,at:"지도"},{duration_ms:300});
        key("return");
        button("home");
        launch("com.apple.Preferences");
        find("일반");
    "#;
    // Launch must land: answer with foreground.
    fake.answers.insert("launch".into(), json!({"ok": true, "outcome": "done", "foreground": true, "pid": 5}));
    fake.front = Some((vec![5], vec!["설정".into()]));
    let r = go(&mut fake, code, json!({})).await.unwrap();
    let s = &fake.sent;
    assert_eq!(s[0], ("tap".into(), json!({"target": "일반"})));
    assert_eq!(s[1], ("tap".into(), json!({"long_ms": 300, "target": {"label": "정보", "role": "button"}})));
    assert_eq!(s[2], ("scroll".into(), json!({"until": "개발자", "max": 5, "direction": "down"})));
    assert_eq!(s[3], ("swipe".into(), json!({"direction": "up"})));
    assert_eq!(s[4], ("swipe".into(), json!({"drag": true, "from": [1, 2], "to": [3, 4]})));
    assert_eq!(s[5], ("type".into(), json!({"submit": true, "text": "안녕"})));
    assert_eq!(s[6], ("wait_for".into(), json!({"timeout_ms": 100, "selector": "일반"})));
    assert_eq!(s[7], ("pinch".into(), json!({"direction": "out"})));
    assert_eq!(s[8], ("pinch".into(), json!({"duration_ms": 300, "scale": 1.5, "rotate": -30, "at": "지도"})));
    assert_eq!(s[9], ("key".into(), json!({"key": "return"})));
    assert_eq!(s[10], ("button".into(), json!({"button": "home"})));
    assert_eq!(s[11], ("launch".into(), json!({"app": "com.apple.Preferences"})));
    assert_eq!(s[12], ("find".into(), json!({"selector": "일반"})));
    assert_eq!(r["inputs_sent"], 11);
    assert_eq!(r["calls"], 13);
}

#[tokio::test]
async fn scripting_t04_launch_options_pass_unchanged() {
    let options = json!({
        "arguments": ["-AppleLanguages", "(ko)", "--title", "two words, \"quoted\"", "한글"],
        "environment": {"TZ": "UTC", "EMPTY": "", "QUERY": "a=b&c=d"}
    });
    let script = format!(r#"launch("com.example.notes", {options})"#);
    let launched = json!({"ok": true, "outcome": "done", "foreground": true, "pid": 41});
    let mut host = Fake::default().answer("launch", launched);

    go(&mut host, &script, json!({})).await.unwrap();

    let mut expected = options;
    expected["app"] = json!("com.example.notes");
    let (command, arguments) = &host.sent[0];
    assert_eq!(command, "launch");
    assert_eq!(arguments, &expected);
}

fn not_found() -> Value {
    let error = json!({"code": "not_found", "message": "no element matches", "hint": "scroll"});
    let screen_summary = json!({"labels": ["a", "b"]});
    json!({"ok": false, "outcome": "not_sent", "error": error, "screen_summary": screen_summary})
}

#[tokio::test]
async fn scripting_t05_uncaught_call_failure() {
    let mut fake = Fake::default().answer("tap", not_found());
    let v = fail_json(go(&mut fake, "read();\ntap('없는 것');\nread();", json!({})).await);
    assert_eq!(v["error"]["code"], "script_failed");
    assert_eq!(v["error"]["message"], "`tap` failed: no element matches");
    assert_eq!(v["outcome"], "not_sent");
    assert_eq!(v["reason"]["code"], "not_found");
    assert_eq!(v["failed_call"], json!({"cmd": "tap", "line": 2, "outcome": "not_sent"}));
    assert_eq!(v["screen_summary"]["labels"], json!(["a", "b"]));
    assert_eq!(v["error"]["hint"], "scroll");
    assert_eq!(fake.sent.len(), 2);
    assert_eq!(v["calls"], 2);
}

#[tokio::test]
async fn scripting_t06_caught_failure_goes_on() {
    let mut fake = Fake::default().answer("tap", not_found());
    let code = "try { tap('x') } catch (e) { output('code', e.code); output('outcome', e.outcome); output('name', e.name); output('cmd', e.cmd) }\nreturn { after: read().ok }";
    let r = go(&mut fake, code, json!({})).await.unwrap();
    assert_eq!(
        r["outputs"],
        json!({"code": "not_found", "outcome": "not_sent", "name": "IfaError", "cmd": "tap", "after": true})
    );
}

#[tokio::test]
async fn scripting_t07_failure_after_input_is_unknown() {
    let mut fake = Fake::default().answer("tap", not_found());
    let v = fail_json(go(&mut fake, "pinch('out');\ntap('no such label');", json!({})).await);
    assert_eq!(v["outcome"], "unknown");
    assert_eq!(v["inputs_sent"], 1);
}

#[tokio::test]
async fn scripting_t08_own_throw_with_line() {
    let mut fake = Fake::default();
    let v = fail_json(go(&mut fake, "tap('a');\n\nthrow new Error('기대한 화면이 아닙니다');", json!({})).await);
    assert_eq!(v["error"]["code"], "script_error");
    assert_eq!(v["error"]["message"], "기대한 화면이 아닙니다");
    assert_eq!(v["line"], 3);
    assert_eq!(v["outcome"], "unknown");
    assert_eq!(v["inputs_sent"], 1);
    assert!(v["error"]["hint"].is_string());
}

#[tokio::test]
async fn scripting_t09_syntax_error() {
    let mut fake = Fake::default();
    let v = fail_json(go(&mut fake, "tap('a'", json!({})).await);
    assert_eq!(v["error"]["code"], "script_error");
    assert_eq!(v["outcome"], "not_sent");
    assert_eq!(v["line"], 1);
    assert_eq!(v["calls"], 0);
    assert!(fake.sent.is_empty());
}

#[tokio::test]
async fn scripting_t10_unknown_stops_the_run() {
    let unknown = json!({"ok": false, "outcome": "unknown", "error": {"code": "input_failed", "message": "the touch may have gone out"}});
    let mut fake = Fake::default().answer("tap", unknown);
    let code = "for (let i = 0; i < 5; i++) { try { tap('a') } catch (e) {} }\nreturn 'went on'";
    let v = fail_json(go(&mut fake, code, json!({})).await);
    assert_eq!(v["error"]["code"], "script_failed");
    assert_eq!(v["outcome"], "unknown");
    assert_eq!(v["reason"]["code"], "input_failed");
    assert_eq!(v["failed_call"], json!({"cmd": "tap", "line": null, "outcome": "unknown"}));
    assert_eq!(fake.names(), ["tap"]);
}

#[tokio::test]
async fn scripting_t11_type_warning_and_type_not_verified() {
    let warned = json!({"ok": true, "outcome": "done", "sent": true, "warning": {"code": "value_unchanged", "message": "m", "hint": "h"}});
    let mut fake = Fake::default().answer("type", warned.clone());
    let r = go(&mut fake, "return type('hello')", json!({})).await.unwrap();
    assert_eq!(r["outputs"], warned);

    let tnv = json!({"ok": false, "outcome": "unknown",
        "error": {"code": "type_not_verified", "message": "the input was sent, but its effect is uncertain; Return was not sent"},
        "sent": true, "warning": {"code": "value_unchanged", "message": "m", "hint": "h"}});
    let mut fake = Fake::default().answer("type", tnv);
    let code = "try { type('hello',{submit:true}) } catch {}\nkey('return');\ntype('hello');";
    let v = fail_json(go(&mut fake, code, json!({})).await);
    assert_eq!(v["outcome"], "unknown");
    assert_eq!(v["reason"]["code"], "type_not_verified");
    assert_eq!(v["warning"]["code"], "value_unchanged");
    assert_eq!(fake.sent.len(), 1);
}

async fn timed(fake: &mut Fake, code: &str) -> (Value, Duration) {
    let t = std::time::Instant::now();
    let r = run_with(json!({"code": code}), Duration::from_millis(300), 64, fake).await;
    (fail_json(r), t.elapsed())
}

#[tokio::test]
async fn scripting_t12_time_limit() {
    let mut fake = Fake::default();
    let (v, took) = timed(&mut fake, "while (true) {}").await;
    assert_eq!(v["error"]["code"], "script_timeout");
    assert_eq!(v["error"]["message"], "the script ran longer than it is allowed to");
    assert!(v["error"]["hint"].as_str().unwrap().contains("[script] timeout_secs"));
    assert_eq!(v["outcome"], "not_sent");
    assert!(took < Duration::from_secs(5), "{took:?}");

    let (v, _) = timed(&mut Fake::default(), "tap('a'); while (true) {}").await;
    assert_eq!(v["error"]["code"], "script_timeout");
    assert_eq!(v["outcome"], "unknown");

    let (v, took) = timed(&mut Fake::default(), "sleep(60000)").await;
    assert_eq!(v["error"]["code"], "script_timeout");
    assert!(took < Duration::from_secs(5));

    let mut fake = Fake::default();
    fake.delays.insert("tap".into(), Duration::from_secs(30));
    let (v, took) = timed(&mut fake, "tap('a')").await;
    assert_eq!(v["error"]["code"], "script_timeout");
    assert_eq!(v["outcome"], "unknown");
    assert!(took < Duration::from_secs(5));
    assert_eq!(fake.resets, ["the script ran out of time during `tap`"]);
}

#[tokio::test]
async fn scripting_t12_limits_clamp() {
    let l = Limits { timeout_secs: 0, memory_mb: 1 }.clamped();
    assert_eq!((l.timeout_secs, l.memory_mb), (1, 8));
    let l = Limits { timeout_secs: 5000, memory_mb: 9999 }.clamped();
    assert_eq!((l.timeout_secs, l.memory_mb), (840, 1024));
}

#[tokio::test]
async fn scripting_t13_memory_limit() {
    let mut fake = Fake::default();
    let code = "const a = []; while (true) { a.push(new Array(1000).fill('xxxxxxxx')); }";
    let r = run_with(json!({"code": code}), Duration::from_secs(20), 8, &mut fake).await;
    let v = fail_json(r);
    assert_eq!(v["error"]["code"], "script_error");
    assert!(v["error"]["message"].as_str().unwrap().contains("memory"), "{v}");
}

#[tokio::test]
async fn scripting_t13_one_huge_allocation_fails_cleanly() {
    // Past the hard cap an allocation fails at once instead of being counted:
    // the run must end with a memory error, not take the process down.
    let mut fake = Fake::default();
    let code = "const s = 'x'.repeat(256 * 1024 * 1024); return s.length";
    let r = run_with(json!({"code": code}), Duration::from_secs(20), 8, &mut fake).await;
    let v = fail_json(r);
    assert_eq!(v["error"]["code"], "script_error");
    assert!(v["error"]["message"].as_str().unwrap().contains("memory"), "{v}");
}

#[tokio::test]
async fn scripting_t13_one_allocation_past_the_limit_fails() {
    // One allocation that would cross the limit is refused before it lands,
    // and catching the error does not save the run.
    let mut fake = Fake::default();
    for code in [
        "return new ArrayBuffer(9 * 1024 * 1024).byteLength",
        "try { new ArrayBuffer(9 * 1024 * 1024) } catch (e) {}\nreturn 1",
    ] {
        let r = run_with(json!({"code": code}), Duration::from_secs(20), 8, &mut fake).await;
        let v = fail_json(r);
        assert_eq!(v["error"]["code"], "script_error", "{code}");
        assert!(v["error"]["message"].as_str().unwrap().contains("memory"), "{v}");
    }
    // Under the limit it works.
    let r = run_with(
        json!({"code": "return new ArrayBuffer(1024 * 1024).byteLength"}),
        Duration::from_secs(20),
        8,
        &mut fake,
    )
    .await
    .unwrap();
    assert_eq!(r["outputs"]["result"], 1024 * 1024);
}

#[tokio::test]
async fn scripting_t13_memory_limit_in_promise_jobs() {
    // Real case: a script whose over-limit allocation runs in a promise job
    // (after an `await`, in a `.then` callback, a job cut off mid-loop, or one
    // that frees again before the run ends) must fail like the same
    // allocation at top level, not report success or abort the process.
    let mut fake = Fake::default();
    for code in [
        "(async () => { await Promise.resolve(); const b = new ArrayBuffer(9 * 1024 * 1024); })();\nreturn 1",
        "Promise.resolve().then(() => new ArrayBuffer(9 * 1024 * 1024));\nreturn 1",
        "Promise.resolve().then(() => { let a = []; for (let i = 0; i < 200000; i++) a.push({ i }); a = null; });\nreturn 1",
        "Promise.resolve().then(() => { let a = []; for (let i = 0; i < 150; i++) a.push(new ArrayBuffer(60 * 1024)); a = null; });\nreturn 1",
    ] {
        let r = run_with(json!({"code": code}), Duration::from_secs(20), 8, &mut fake).await;
        let v = fail_json(r);
        assert_eq!(v["error"]["code"], "script_error", "{code}");
        assert!(v["error"]["message"].as_str().unwrap().contains("memory"), "{v}");
    }
    // A job under the limit still lets the run succeed.
    let code = "Promise.resolve().then(() => new ArrayBuffer(1024 * 1024));\nreturn 1";
    let r = run_with(json!({"code": code}), Duration::from_secs(20), 8, &mut fake).await.unwrap();
    assert_eq!(r["outputs"]["result"], 1);
}

#[tokio::test]
async fn scripting_t13_memory_limit_ends_blocking_calls() {
    // Real case: a script that goes past the memory limit in a few large
    // allocations (too few steps for the interrupt check) and then sleeps or
    // calls the phone must end at once with the memory error, not wait out
    // the time limit or send the call.
    let fill = "const chunks = []; for (let i = 0; i < 150; i++) chunks.push(new ArrayBuffer(60 * 1024));";
    for code in [
        format!("Promise.resolve().then(() => {{ {fill} sleep(5000); return chunks.length; }});\nreturn 1"),
        format!("{fill} sleep(5000);\nreturn chunks.length"),
        format!("Promise.resolve().then(() => {{ {fill} tap('a'); return chunks.length; }});\nreturn 1"),
        format!("{fill} tap('a');\nreturn chunks.length"),
    ] {
        let mut fake = Fake::default();
        let t = std::time::Instant::now();
        let r = run_with(json!({"code": code}), Duration::from_secs(2), 8, &mut fake).await;
        let took = t.elapsed();
        let v = fail_json(r);
        assert_eq!(v["error"]["code"], "script_error", "{code}: {v}");
        assert!(v["error"]["message"].as_str().unwrap().contains("memory"), "{v}");
        assert!(took < Duration::from_millis(1500), "{code}: {took:?}");
        assert!(fake.sent.is_empty(), "{code}: {:?}", fake.names());
    }
}

#[tokio::test]
async fn scripting_t14_forbidden_globals_and_imports() {
    let mut fake = Fake::default();
    let names = [
        "require",
        "process",
        "fetch",
        "XMLHttpRequest",
        "std",
        "os",
        "Deno",
        "Bun",
        "WebSocket",
        "setTimeout",
        "importScripts",
        "Worker",
    ];
    let code = format!("return {{ types: {}.map(n => typeof globalThis[n]) }}", json!(names));
    let r = go(&mut fake, &code, json!({})).await.unwrap();
    assert_eq!(r["outputs"]["types"], json!(vec!["undefined"; 12]));

    let v = fail_json(go(&mut fake, "import fs from 'fs'", json!({})).await);
    assert_eq!(v["error"]["code"], "script_error");
    assert_eq!(v["outcome"], "not_sent");

    let code = "import('std').then(() => output('loaded', true), (e) => output('refused', String(e)));\nreturn 1";
    let r = go(&mut fake, code, json!({})).await.unwrap();
    assert!(r["outputs"].get("loaded").is_none(), "{r:?}");
    assert!(r["outputs"]["refused"].is_string(), "{r:?}");
}

#[tokio::test]
async fn scripting_t15_syslog_and_record_restrictions() {
    let mut fake = Fake::default();
    let code = r#"
        const out = {};
        try { syslog("start",{output:"/tmp/x.jsonl"}) } catch (e) { out.s = [e.code, e.outcome, e.message] }
        try { record("start",{path:"/tmp/x.mp4"}) } catch (e) { out.r = [e.code, e.outcome, e.message] }
        try { record("start",{path:null}) } catch (e) { out.n = e.code }
        syslog("start",{output:null});
        record("status");
        return out;
    "#;
    let r = go(&mut fake, code, json!({})).await.unwrap();
    assert_eq!(
        r["outputs"]["s"],
        json!([
            "invalid_argument",
            "not_sent",
            "a script cannot write a file; read the log back with syslog(\"read\")"
        ])
    );
    assert_eq!(
        r["outputs"]["r"],
        json!([
            "invalid_argument",
            "not_sent",
            "a script cannot choose the file; the recording goes to ifa's state directory"
        ])
    );
    assert_eq!(r["outputs"]["n"], "invalid_argument");
    assert_eq!(fake.names(), ["syslog", "record"]);
    assert_eq!(r["inputs_sent"], 0);
    assert_eq!(r["calls"], 5);
}

#[tokio::test]
async fn scripting_t16_recording_ownership() {
    let mut fake = Fake::default();
    let v = fail_json(go(&mut fake, "record('start'); throw new Error('boom')", json!({})).await);
    assert_eq!(v["recording"]["reason"], "the script ended");
    assert_eq!(fake.ended, ["the script ended"]);

    let mut fake = Fake::default().answer("tap", not_found());
    let v = fail_json(go(&mut fake, "record('start'); tap('일반')", json!({})).await);
    assert!(v["recording"].is_object());

    let mut fake = Fake::default();
    let r = go(&mut fake, "record('start'); record('stop')", json!({})).await.unwrap();
    assert!(r.get("recording").is_none());
    let r = go(&mut fake, "record('status')", json!({})).await.unwrap();
    assert!(r.get("recording").is_none());

    let refused = json!({"ok": false, "outcome": "not_sent", "error": {"code": "recording_busy", "message": "busy"}});
    let mut fake = Fake::default().answer("record", refused);
    let r = go(&mut fake, "try { record('start') } catch {}", json!({})).await.unwrap();
    assert!(r.get("recording").is_none());
    assert!(fake.ended.is_empty());
}

#[tokio::test]
async fn scripting_t17_hint_option() {
    let mut fake = Fake::default().answer("wait_for", not_found());
    let v = fail_json(go(&mut fake, "waitFor('잠금', {hint: '폰을 봐 주세요', timeout_ms: 5})", json!({})).await);
    assert_eq!(v["error"]["hint"], "폰을 봐 주세요");
    assert_eq!(fake.sent[0].1, json!({"timeout_ms": 5, "selector": "잠금"}));
}

#[tokio::test]
async fn scripting_t18_request_shape_and_names() {
    let mut fake = Fake::default();
    let e = run_with(json!({}), Duration::from_secs(5), 64, &mut fake).await.unwrap_err();
    assert_eq!(e.code, "invalid_argument");
    assert_eq!(e.message, "script needs `code`");
    let req = json!({"code": "return { n: Number(args.n) + 1 }", "args": {"n": "41"}, "script": "answer", "source": "builtin:answer"});
    let r = run_with(req, Duration::from_secs(5), 64, &mut fake).await.unwrap();
    assert_eq!(r["outputs"], json!({"n": 42}));
    assert_eq!(r["script"], "answer");
    assert_eq!(r["source"], "builtin:answer");
    // Copied into a failure too.
    let req = json!({"code": "throw new Error('x')", "script": "answer", "source": "builtin:answer"});
    let v = fail_json(run_with(req, Duration::from_secs(5), 64, &mut fake).await);
    assert_eq!(v["script"], "answer");
}

#[tokio::test]
async fn scripting_front_app_rule() {
    let mut fake =
        Fake::default().answer("launch", json!({"ok": true, "outcome": "done", "foreground": true, "pid": 7}));
    fake.front = Some((vec![9], vec!["메시지".into()]));
    let code = "launch('a.b');\nwaitFor('x');\ntry { tap('x') } catch (e) { return { code: e.code, msg: e.message } }";
    let r = go(&mut fake, code, json!({})).await.unwrap();
    assert_eq!(r["outputs"], json!({"code": "unexpected_app", "msg": "another app came to the front: 메시지"}));
    assert_eq!(fake.names(), ["launch", "wait_for"]);
}

#[tokio::test]
async fn scripting_launch_must_land() {
    let mut fake =
        Fake::default().answer("launch", json!({"ok": true, "outcome": "done", "foreground": false, "pid": 7}));
    let v = fail_json(go(&mut fake, "try { launch('a.b') } catch {}\ntap('x')", json!({})).await);
    assert_eq!(v["reason"]["code"], "launch_not_verified");
    assert_eq!(v["error"]["message"], "`launch` failed: the app was launched but is not in front");
    assert_eq!(v["outcome"], "unknown");
    assert_eq!(fake.names(), ["launch"]);
}

#[tokio::test]
async fn scripting_logs_sleep_console_readfield() {
    let mut fake = Fake::default().answer("read_field", json!({"ok": true, "outcome": "done", "value": "27.0.1"}));
    let code = "sleep('x'); sleep(1); console.warn('w', 1, null); log('x'.repeat(3000));\nfor (let i = 0; i < 300; i++) log(i);\noutput('u', undefined); output('v', 1); output('v', 2);\nreturn { ver: readField({selector: 'iOS 버전'}) }";
    let r = go(&mut fake, code, json!({})).await.unwrap();
    let logs = r["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 200);
    assert_eq!(logs[0], "w 1 null");
    assert_eq!(logs[1].as_str().unwrap().chars().count(), 2000);
    assert_eq!(r["outputs"], json!({"u": null, "v": 2, "ver": "27.0.1"}));
    assert_eq!(r["calls"], 1);
}

#[test]
fn scripting_user_line_from_stack() {
    assert_eq!(engine::user_line("    at f (prelude:3)\n    at <anonymous> (script.js:12:4)\n"), Some(12));
    assert_eq!(engine::user_line("nothing"), None);
}

#[tokio::test]
async fn scripting_builtin_examples_run_on_a_fake_phone() {
    for (name, code) in crate::scripts::BUILTINS {
        let mut fake =
            Fake::default().answer("launch", json!({"ok": true, "outcome": "done", "foreground": true, "pid": 1}));
        fake.front = Some((vec![1], vec!["앱".into()]));
        let r = go(&mut fake, code, json!({})).await;
        assert!(r.is_ok(), "{name}: {:?}", r.err().map(|f| f.to_json(0)));
        assert!(fake.names().contains(&"launch"), "{name}");
    }
    let mut fake =
        Fake::default().answer("launch", json!({"ok": true, "outcome": "done", "foreground": true, "pid": 1}));
    let code = crate::scripts::BUILTINS.iter().find(|(n, _)| *n == "calculator-multiply").unwrap().1;
    let v = fail_json(go(&mut fake, code, json!({"a": "1x"})).await);
    assert_eq!(v["error"]["code"], "script_error");
}
