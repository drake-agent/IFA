//! `ifa mcp`: the phone as Model Context Protocol tools over stdio
//! (JSON-RPC 2.0, one message per line). Tools forward to the same daemon
//! the CLI uses; `ifa_scripts`, `ifa_devices` and `ifa_connect` are answered
//! here, and `ifa_run` loads the saved script here.
//!
//! One server can drive several phones: a phone tool takes an optional
//! `udid`. Calls are queued per phone, so calls to one phone run one at a
//! time in arrival order while calls to different phones run side by side.

mod rows;
pub mod tools;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::i18n::t;
use crate::reply::{Fail, Res, envelope};

const DEFAULT_PROTOCOL: &str = "2025-06-18";

const INSTRUCTIONS: &str = "This server drives a real iPhone through its accessibility tree. \
Read the screen with ifa_read, then act with ifa_tap, ifa_type and ifa_scroll; each entry of `elements` \
is one element: [id] role \"label\" value=\"...\" #identifier hint=\"...\" x,y widthxheight, then its flags; every result carries \
screen_changed, so check it. After typing, also check value_changed and warning (verified only means the \
value was read back), and never retype on your own when a warning comes back. For a sequence you already \
know, prefer one ifa_script call (or a saved script through ifa_run) over many single calls. An outcome of \
\"unknown\" means input may have reached the phone: read the screen and never resend blindly. With several \
iPhones connected, list them with ifa_devices and pass `udid` on every phone call; calls to different phones \
run at the same time.";

/// Tools that never address a phone (no `udid` argument).
pub const PHONELESS: &[&str] = &["ifa_devices", "ifa_scripts"];

/// The offered tools for a `--tools` list (canonical order kept).
pub fn offered(filter: Option<&str>) -> Vec<&'static str> {
    let wanted: Vec<String> =
        filter.unwrap_or("").split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    crate::registry::TOOLS
        .iter()
        .copied()
        .filter(|t| wanted.is_empty() || wanted.iter().any(|w| w == t || Some(w.as_str()) == t.strip_prefix("ifa_")))
        .collect()
}

/// Serve until stdin ends. `default` is the phone a call without `udid`
/// uses; `None` when the server started with several phones and no choice.
pub async fn serve(default: Option<String>, filter: Option<&str>) -> Result<(), String> {
    let server = Arc::new(Server { default, tools: offered(filter) });
    // A reply, and who to tell once it is on stdout.
    let (out, mut out_rx) = mpsc::unbounded_channel::<(Value, Option<oneshot::Sender<()>>)>();
    // Plain blocking writes, so a closed stdout fails on the very write
    // that hits it and the server stops reading at once.
    let writer = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut stdout = std::io::stdout().lock();
        while let Some((reply, written)) = out_rx.blocking_recv() {
            let text = format!("{reply}\n");
            stdout.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
            if let Some(w) = written {
                let _ = w.send(());
            }
        }
        Ok::<(), String>(())
    });
    let mut lanes: HashMap<String, mpsc::UnboundedSender<Call>> = HashMap::new();
    let mut tasks = JoinSet::new();
    let mut input = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    let read_error = loop {
        line.clear();
        // Reading zero bytes means stdin has closed.
        // Stop reading as soon as the writer stops (stdout failed).
        let read = tokio::select! {
            r = input.read_line(&mut line) => r,
            _ = out.closed() => break None,
        };
        match read {
            Ok(0) => break None,
            Ok(_) => {}
            Err(e) => break Some(e.to_string()),
        }
        // Trim only to recognise a blank line; the parser gets every byte of
        // the rest, so whitespace JSON does not allow is a parse error.
        if line.trim().is_empty() {
            continue;
        }
        let sent = match server.route(&line) {
            None => true,
            Some(Routed::Reply(v)) => out.send((v, None)).is_ok(),
            Some(Routed::Call(mut call)) => {
                // Choose the phone now, so the call joins that phone's queue
                // in arrival order with calls that name it.
                if call.phone == Phone::Select {
                    call.phone = select(&Phone::Select).await;
                }
                match call.lane() {
                    None => {
                        let (server, out) = (server.clone(), out.clone());
                        tasks.spawn(async move {
                            let _ = out.send((server.run(*call).await, None));
                        });
                        true
                    }
                    Some(key) => {
                        let lane = lanes.entry(key).or_insert_with(|| {
                            let (tx, mut rx) = mpsc::unbounded_channel::<Call>();
                            let (server, out) = (server.clone(), out.clone());
                            tasks.spawn(async move {
                                while let Some(call) = rx.recv().await {
                                    let reply = server.run(call).await;
                                    // The next call to this phone goes out only once
                                    // this answer is on stdout; if it cannot be
                                    // written, nothing more is sent to the phone.
                                    let (written, ack) = oneshot::channel();
                                    if out.send((reply, Some(written))).is_err() || ack.await.is_err() {
                                        break;
                                    }
                                }
                            });
                            tx
                        });
                        let _ = lane.send(*call);
                        true
                    }
                }
            }
        };
        // The writer stopped (stdout failed): stop reading.
        if !sent {
            break None;
        }
    };
    drop(lanes);
    // Let every queued and running call finish and answer, unless stdout
    // fails meanwhile: then nobody can read the answers, so stop them all.
    loop {
        tokio::select! {
            joined = tasks.join_next() => if joined.is_none() { break },
            _ = out.closed() => {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                break;
            }
        }
    }
    drop(out);
    let written = writer.await.map_err(|e| e.to_string())?;
    written?;
    match read_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

pub struct Server {
    /// The phone a call without `udid` uses.
    pub default: Option<String>,
    pub tools: Vec<&'static str>,
}

/// Which phone a tool call addresses.
#[derive(Debug, Clone, PartialEq)]
pub enum Phone {
    /// A tool that needs no phone.
    None,
    /// The call's `udid`, or the server's default.
    Udid(String),
    /// No `udid` and no default: chosen when the call runs.
    Select,
    /// The call's `udid` argument was malformed, or no phone could be chosen.
    Bad(Fail),
}

/// One `tools/call` waiting to run.
pub struct Call {
    pub id: Value,
    pub name: &'static str,
    pub args: Value,
    pub phone: Phone,
    pub default_scope: bool,
}

impl Call {
    /// The queue the call waits in: one per phone (by UDID, any case), one
    /// for calls still to choose their phone; `None` runs at once.
    pub fn lane(&self) -> Option<String> {
        match &self.phone {
            Phone::Udid(u) => Some(u.to_ascii_lowercase()),
            Phone::Select => Some(String::new()),
            Phone::None | Phone::Bad(_) => None,
        }
    }
}

/// What one input line turns into.
pub enum Routed {
    /// An answer ready now.
    Reply(Value),
    /// A tool call to run.
    Call(Box<Call>),
}

/// A JSON-RPC 2.0 response with `body` under `key` (`result` or `error`).
fn rpc_response(id: Value, key: &str, body: Value) -> Value {
    let mut m = Map::new();
    m.insert("jsonrpc".into(), Value::from("2.0"));
    m.insert("id".into(), id);
    m.insert(key.into(), body);
    Value::Object(m)
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    rpc_response(id, "error", json!({"code": code, "message": message}))
}

fn rpc_result(id: Value, result: Value) -> Value {
    rpc_response(id, "result", result)
}

/// The `multiple_devices` hint for an MCP client.
fn pass_udid_hint() -> String {
    t(
        "ifa_devices로 폰 목록을 보고, 호출마다 `udid` 인자로 폰 하나를 지정하세요. 서버를 `ifa mcp --udid <UDID>`로 시작하면 기본 폰이 정해집니다.",
        "List the phones with ifa_devices and pass `udid` on each call to pick one. Starting the server with `ifa mcp --udid <UDID>` sets a default phone.",
    )
}

/// The `udid` argument of a phone tool: absent, null or empty = not given.
/// Taken out of `args`, so the daemon never sees it.
pub fn take_udid(args: &mut Value) -> Res<Option<String>> {
    let Some(m) = args.as_object_mut() else { return Ok(None) };
    match m.remove("udid") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(u)) if u.is_empty() => Ok(None),
        Some(Value::String(u)) if crate::paths::valid_udid(&u) => Ok(Some(u)),
        Some(Value::String(_)) => Err(Fail::invalid("UDID must contain only ASCII letters, digits and hyphens")),
        Some(_) => Err(Fail::invalid("`udid` takes a string")),
    }
}

impl Server {
    /// The reply to one line, or `None` (notifications, messages without a
    /// method). A tool call runs to the end before this returns.
    pub async fn handle_line(&self, line: &str) -> Option<Value> {
        match self.route(line)? {
            Routed::Reply(v) => Some(v),
            Routed::Call(call) => Some(self.run(*call).await),
        }
    }

    /// Parse one line: an answer now, a tool call to queue, or nothing.
    pub fn route(&self, line: &str) -> Option<Routed> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(Routed::Reply(rpc_error(Value::Null, -32700, "parse error"))),
        };
        let method = msg.get("method").and_then(Value::as_str)?;
        let id = msg.get("id")?.clone();
        let params = msg.get("params").filter(|p| p.is_object()).cloned().unwrap_or_else(|| json!({}));
        let reply = match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(DEFAULT_PROTOCOL);
                rpc_result(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "ifa", "version": env!("CARGO_PKG_VERSION")},
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => rpc_result(id, json!({})),
            "tools/list" => rpc_result(id, json!({ "tools": tools::listing(&self.tools) })),
            "resources/list" => rpc_result(id, json!({"resources": []})),
            "prompts/list" => rpc_result(id, json!({"prompts": []})),
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(Routed::Reply(rpc_error(id, -32602, "tools/call needs a tool name")));
                };
                let Some(&name) = self.tools.iter().find(|t| **t == name) else {
                    return Some(Routed::Reply(rpc_error(id, -32602, "this server does not offer that tool")));
                };
                let mut args = match params.get("arguments") {
                    None | Some(Value::Null) => json!({}),
                    Some(a) => a.clone(),
                };
                let mut default_scope = false;
                let phone = if PHONELESS.contains(&name) {
                    Phone::None
                } else {
                    match take_udid(&mut args) {
                        Ok(Some(u)) => Phone::Udid(u),
                        Ok(None) => {
                            default_scope = true;
                            self.default.clone().map_or(Phone::Select, Phone::Udid)
                        }
                        Err(f) => Phone::Bad(f),
                    }
                };
                return Some(Routed::Call(Box::new(Call { id, name, args, phone, default_scope })));
            }
            _ => rpc_error(id, -32601, "method not found"),
        };
        Some(Routed::Reply(reply))
    }

    /// Run one tool call; its JSON-RPC reply (always a `result`).
    pub async fn run(&self, call: Call) -> Value {
        let started = Instant::now();
        let phone = match call.phone {
            Phone::None => None,
            Phone::Udid(u) => Some(u),
            Phone::Bad(f) => return tool_reply(call.id, envelope(Err(f), started.elapsed().as_millis() as u64)),
            Phone::Select => match select(&Phone::Select).await {
                Phone::Udid(u) => Some(u),
                Phone::Bad(f) => return tool_reply(call.id, envelope(Err(f), started.elapsed().as_millis() as u64)),
                _ => None,
            },
        };
        let result = self.call(phone.as_deref(), call.name, call.args, call.default_scope, started).await;
        tool_reply(call.id, result)
    }

    /// One tool call on `udid` (`None` only for a phone-less tool): the
    /// command's result object.
    pub async fn call(
        &self,
        udid: Option<&str>,
        name: &str,
        args: Value,
        default_scope: bool,
        started: Instant,
    ) -> Value {
        let local = |r: Res<crate::reply::Fields>| envelope(r, started.elapsed().as_millis() as u64);
        match (name, udid) {
            ("ifa_scripts", _) => local(Ok(crate::scripts::listing())),
            ("ifa_devices", _) => {
                let r = crate::devices::run(None).await.map(|mut f| {
                    f.insert("default".into(), json!(self.default));
                    f
                });
                local(r)
            }
            (_, None) => local(Err(Fail::invalid(format!("{name} needs a phone")))),
            ("ifa_connect", Some(udid)) => match connect_ip(&args) {
                Ok(ip) => local(crate::client::connect_wifi(udid, &ip).await),
                Err(f) => local(Err(f)),
            },
            (_, Some(udid)) => match forward_request(name, args) {
                Ok((cmd, a)) => crate::client::forward(udid, &cmd, a, default_scope, started).await,
                Err(f) => local(Err(f)),
            },
        }
    }
}

/// `Phone::Select` resolved the way `cli.md` §5 step 4 picks a phone: the
/// one connected phone, or the failure (with a hint to pass `udid`). Any
/// other `phone` is returned as is.
async fn select(phone: &Phone) -> Phone {
    if *phone != Phone::Select {
        return phone.clone();
    }
    // Only the listing: the server's choice from flag, env and config was
    // made at start, and a config edited since must not pick a phone.
    match crate::usbmux::only_phone().await {
        Ok(u) => Phone::Udid(u),
        Err(f) if f.code == crate::codes::MULTIPLE_DEVICES => Phone::Bad(f.hint(pass_udid_hint())),
        Err(f) => Phone::Bad(f),
    }
}

/// The `tools/call` reply around a result object, its screen elements as rows.
fn tool_reply(id: Value, mut result: Value) -> Value {
    rows::compact(&mut result);
    let is_error = result.get("ok") != Some(&Value::Bool(true));
    rpc_result(id, json!({"content": [{"type": "text", "text": result.to_string()}], "isError": is_error}))
}

/// `ifa_connect` arguments, parsed strictly: only `ip`, a valid address.
pub fn connect_ip(args: &Value) -> Res<String> {
    let m = args.as_object().ok_or_else(|| Fail::invalid("ifa_connect takes an object"))?;
    if let Some(k) = m.keys().find(|k| k.as_str() != "ip") {
        return Err(Fail::invalid(format!("ifa_connect takes no `{k}`")));
    }
    let ip = m.get("ip").and_then(Value::as_str).ok_or_else(|| Fail::invalid("ifa_connect needs `ip`"))?;
    crate::addr::parse_ip(ip).map_err(Fail::invalid)
}

/// `args` of a script request: an object, null or absent.
fn script_args(m: &Map<String, Value>) -> Res<Map<String, Value>> {
    match m.get("args") {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(o)) => Ok(o.clone()),
        Some(_) => Err(Fail::invalid("`args` takes an object")),
    }
}

/// A rebuilt script request keeps the caller's `check_ready`, `false` too.
fn keep_check_ready(m: &Map<String, Value>, (cmd, mut args): (String, Value)) -> (String, Value) {
    if let (Some(v), Some(out)) = (m.get("check_ready"), args.as_object_mut()) {
        out.insert("check_ready".into(), v.clone());
    }
    (cmd, args)
}

/// The daemon request a forwarded tool sends, after the server's own checks.
pub fn forward_request(name: &str, args: Value) -> Res<(String, Value)> {
    let cmd = name.strip_prefix("ifa_").unwrap_or(name).to_string();
    let empty = Map::new();
    let m = args.as_object().unwrap_or(&empty);
    match name {
        "ifa_apps" => Ok((cmd, Value::Null)),
        "ifa_syslog" => {
            let output = m.get("output").and_then(Value::as_str);
            if output.is_some_and(|o| !std::path::Path::new(o).is_absolute()) {
                return Err(Fail::invalid("`output` must be an absolute path"));
            }
            Ok((cmd, args))
        }
        "ifa_screenshot" => {
            let mut m = m.clone();
            if let Some(p) = m.get("path").and_then(Value::as_str).map(crate::paths::absolute) {
                m.insert("path".into(), json!(p));
            }
            Ok((cmd, Value::Object(m)))
        }
        "ifa_script" => {
            let code = match (m.get("code"), m.get("script")) {
                (Some(Value::String(c)), _) => c.clone(),
                (None, Some(Value::String(c))) => c.clone(),
                _ => return Err(Fail::invalid("ifa_script needs `code`")),
            };
            Ok(keep_check_ready(m, (cmd, json!({"code": code, "args": script_args(m)?}))))
        }
        "ifa_run" => {
            let name = m.get("name").and_then(Value::as_str).ok_or_else(|| Fail::invalid("ifa_run needs `name`"))?;
            crate::scripts::run_request(name, script_args(m)?).map(|r| keep_check_ready(m, r))
        }
        _ => Ok((cmd, args)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_reply_keeps_each_element_on_one_line_after_decoding() {
        let text = "App A\n\"App B\"\\\r\n\u{2028}\u{2029}";
        let element = json!({
            "id": "e1", "role": "button", "label": text, "value": text, "identifier": text, "hint": text
        });
        let reply = tool_reply(json!(1), json!({"ok": true, "elements": [element]}));
        let result: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let elements = result["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 1);
        let row = elements[0].as_str().unwrap();
        assert_eq!(row.lines().count(), 1);
        assert!(!row.contains(['\n', '\r', '\u{2028}', '\u{2029}']));
        let quoted = r#""App A\n\"App B\"\\\r\n\u2028\u2029""#;
        assert_eq!(row, format!("[e1] button {quoted} value={quoted} #{quoted} hint={quoted}"));
    }

    #[test]
    fn tool_filter_keeps_canonical_order() {
        assert_eq!(offered(Some("ifa_find,read")), vec!["ifa_read", "ifa_find"]);
        assert_eq!(offered(None).len(), crate::registry::TOOLS.len());
        assert_eq!(offered(Some("")).len(), crate::registry::TOOLS.len());
    }

    #[test]
    fn script_argument_checks() {
        let (c, a) = forward_request("ifa_script", json!({"code": "return 1", "args": {"n": 2}})).unwrap();
        assert_eq!(c, "script");
        assert_eq!(a, json!({"code": "return 1", "args": {"n": 2}}));
        let (_, a) = forward_request("ifa_script", json!({"script": "return 2"})).unwrap();
        assert_eq!(a["code"], "return 2");
        // `code` takes precedence when both spellings are given.
        let both = json!({"script": "return 'old'", "code": "return 'new'"});
        let (_, a) = forward_request("ifa_script", both).unwrap();
        assert_eq!(a["code"], "return 'new'");
        let bad_inputs = [
            json!({"args": {"n": 1}}),
            json!({"code": false}),
            json!({"code": 7, "script": "return 7"}),
            json!({"script": "return 1", "args": ["n"]}),
        ];
        for bad in bad_inputs {
            let e = forward_request("ifa_script", bad).unwrap_err();
            assert_eq!(e.code, "invalid_argument");
        }
        assert_eq!(forward_request("ifa_run", json!({})).unwrap_err().message, "ifa_run needs `name`");
    }

    /// mcp.md acceptance 21.
    #[test]
    fn record_script_is_forwarded_unchanged() {
        let args = json!({"action": "stop", "name": "정보-보기"});
        assert_eq!(forward_request("ifa_record_script", args.clone()).unwrap(), ("record_script".to_string(), args));
    }

    #[test]
    fn paths_and_apps() {
        let e = forward_request("ifa_syslog", json!({"action": "start", "output": "log.jsonl"})).unwrap_err();
        assert_eq!(e.message, "`output` must be an absolute path");
        let (_, a) = forward_request("ifa_screenshot", json!({"path": "shot.png"})).unwrap();
        assert!(std::path::Path::new(a["path"].as_str().unwrap()).is_absolute());
        assert_eq!(forward_request("ifa_apps", json!({"x": 1})).unwrap(), ("apps".to_string(), Value::Null));
    }

    #[test]
    fn connect_arguments_are_strict() {
        assert!(connect_ip(&json!({})).is_err());
        assert!(connect_ip(&json!({"ip": "not-an-ip"})).is_err());
        assert!(connect_ip(&json!({"ip": "192.0.2.1", "submit": true})).is_err());
        assert_eq!(connect_ip(&json!({"ip": "192.0.2.1"})).unwrap(), "192.0.2.1");
    }
}
