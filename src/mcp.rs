//! `ifa mcp`: the phone as Model Context Protocol tools over stdio
//! (JSON-RPC 2.0, one message per line). Tools forward to the same daemon
//! the CLI uses; `ifa_scripts` and `ifa_connect` are answered here, and
//! `ifa_run` loads the saved script here.

pub mod tools;

use std::time::Instant;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::reply::{Fail, Res, envelope};

const DEFAULT_PROTOCOL: &str = "2025-06-18";

const INSTRUCTIONS: &str = "This server drives a real iPhone through its accessibility tree. \
Read the screen with ifa_read, then act with ifa_tap, ifa_type and ifa_scroll; every result carries \
screen_changed, so check it. After typing, also check value_changed and warning (verified only means the \
value was read back), and never retype on your own when a warning comes back. For a sequence you already \
know, prefer one ifa_script call (or a saved script through ifa_run) over many single calls. An outcome of \
\"unknown\" means input may have reached the phone: read the screen and never resend blindly.";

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

/// Serve until stdin ends.
pub async fn serve(udid: &str, filter: Option<&str>) -> Result<(), String> {
    let server = Server { udid: udid.to_string(), tools: offered(filter) };
    let mut input = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();
    loop {
        line.clear();
        // Reading zero bytes means stdin has closed.
        if input.read_line(&mut line).await.map_err(|e| e.to_string())? == 0 {
            break;
        }
        // Trim only to recognise a blank line; the parser gets every byte of
        // the rest, so whitespace JSON does not allow is a parse error.
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(&line).await {
            let text = format!("{reply}\n");
            stdout.write_all(text.as_bytes()).await.map_err(|e| e.to_string())?;
            stdout.flush().await.map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub struct Server {
    pub udid: String,
    pub tools: Vec<&'static str>,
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

impl Server {
    /// The reply to one line, or `None` (notifications, messages without a method).
    pub async fn handle_line(&self, line: &str) -> Option<Value> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(rpc_error(Value::Null, -32700, "parse error")),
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
                    return Some(rpc_error(id, -32602, "tools/call needs a tool name"));
                };
                if !self.tools.contains(&name) {
                    return Some(rpc_error(id, -32602, "this server does not offer that tool"));
                }
                let args = match params.get("arguments") {
                    None | Some(Value::Null) => json!({}),
                    Some(a) => a.clone(),
                };
                let result = self.call(name, args).await;
                let is_error = result.get("ok") != Some(&Value::Bool(true));
                rpc_result(id, json!({"content": [{"type": "text", "text": result.to_string()}], "isError": is_error}))
            }
            _ => rpc_error(id, -32601, "method not found"),
        };
        Some(reply)
    }

    /// One tool call: the command's result object.
    pub async fn call(&self, name: &str, args: Value) -> Value {
        let started = Instant::now();
        let local = |r: Res<crate::reply::Fields>| envelope(r, started.elapsed().as_millis() as u64);
        match name {
            "ifa_scripts" => local(Ok(crate::scripts::listing())),
            "ifa_connect" => match connect_ip(&args) {
                Ok(ip) => local(crate::client::connect_wifi(&self.udid, &ip).await),
                Err(f) => local(Err(f)),
            },
            "ifa_run" | "ifa_script" if args.get("phones").is_some_and(|p| !p.is_null()) => {
                let phones = match crate::client::phones::from_value(args.get("phones")) {
                    Ok(Some(p)) => p,
                    Ok(None) => unreachable!("phones is set"),
                    Err(f) => return local(Err(f)),
                };
                match forward_request(name, args) {
                    Ok((cmd, a)) => crate::client::phones::run(&phones, &cmd, a, started).await,
                    Err(f) => local(Err(f)),
                }
            }
            _ => match forward_request(name, args) {
                Ok((cmd, a)) => crate::client::forward(&self.udid, &cmd, a, started).await,
                Err(f) => local(Err(f)),
            },
        }
    }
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
            Ok((cmd, json!({"code": code, "args": script_args(m)?})))
        }
        "ifa_run" => {
            let name = m.get("name").and_then(Value::as_str).ok_or_else(|| Fail::invalid("ifa_run needs `name`"))?;
            crate::scripts::run_request(name, script_args(m)?)
        }
        _ => Ok((cmd, args)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
