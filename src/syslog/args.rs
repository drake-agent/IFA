//! The `syslog` command's arguments: which keys each action takes, their
//! checks (messages exact, syslog.md §2) and defaults.

use regex::Regex;
use serde_json::{Map, Value};

use super::entry::Level;
use crate::reply::{Fail, Res};

pub const DEFAULT_BUFFER_ENTRIES: u64 = 100_000;
pub const DEFAULT_BUFFER_MB: u64 = 64;
pub const DEFAULT_MAX_MB: u64 = 64;
pub const DEFAULT_MAX: usize = 50;
pub const MAX_CAP: usize = 1000;

#[derive(Debug, Clone, PartialEq)]
pub struct StartArgs {
    pub process: Vec<String>,
    pub app: Vec<String>,
    pub pid: Option<u32>,
    pub level: Option<Level>,
    /// Absolute path of the JSON Lines file.
    pub output: Option<String>,
    /// File part size in MiB (used only with `output`).
    pub max_mb: u64,
    pub buffer_entries: u64,
    pub buffer_mb: u64,
}

#[derive(Debug, Clone)]
pub struct ReadArgs {
    pub after: u64,
    pub grep: Option<Regex>,
    pub max: usize,
}

#[derive(Debug, Clone)]
pub struct StopArgs {
    /// With `grep` or `max`: the filter and how many entries to return.
    pub query: Option<(Option<Regex>, usize)>,
}

#[derive(Debug, Clone)]
pub enum Request {
    Start(StartArgs),
    Read(ReadArgs),
    Stop(StopArgs),
    Status,
}

const START_KEYS: &[&str] = &["process", "app", "pid", "level", "output", "max_mb", "buffer_entries", "buffer_mb"];
const READ_KEYS: &[&str] = &["after", "grep", "max"];
const STOP_KEYS: &[&str] = &["grep", "max"];

fn whole(key: &str, v: &Value) -> Res<u64> {
    v.as_u64().ok_or_else(|| Fail::invalid(format!("`{key}` takes a whole number")))
}

fn in_range(key: &str, v: &Value, lo: u64, hi: u64) -> Res<u64> {
    let n = whole(key, v)?;
    if (lo..=hi).contains(&n) {
        Ok(n)
    } else {
        Err(Fail::invalid(format!("`{key}` takes a whole number from {lo} to {hi}")))
    }
}

fn names(key: &str, v: &Value) -> Res<Vec<String>> {
    match v {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(items) => items
            .iter()
            .map(|i| i.as_str().map(str::to_string).ok_or_else(|| Fail::invalid(format!("`{key}` takes names"))))
            .collect(),
        _ => Err(Fail::invalid(format!("`{key}` takes a name or a list of names"))),
    }
}

fn grep(v: Option<&Value>) -> Res<Option<Regex>> {
    let Some(v) = v else { return Ok(None) };
    let s = v.as_str().ok_or_else(|| Fail::invalid("`grep` takes a regular expression"))?;
    Regex::new(s).map(Some).map_err(|e| Fail::invalid(format!("`grep`: {e}")))
}

fn max_of(v: &Value) -> Res<usize> {
    Ok(whole("max", v)?.min(MAX_CAP as u64) as usize)
}

/// Parse the daemon command's arguments. `null` values count as absent.
pub fn parse(args: &Value) -> Res<Request> {
    let mut map: Map<String, Value> = match args {
        Value::Null => Map::new(),
        Value::Object(m) => m.clone(),
        _ => return Err(Fail::invalid("syslog takes an object of arguments")),
    };
    map.retain(|_, v| !v.is_null());
    let action = match map.get("action") {
        None => return Err(Fail::invalid("syslog needs an action: start, read, stop or status")),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    let allowed: &[&str] = match action.as_str() {
        "start" => START_KEYS,
        "read" => READ_KEYS,
        "stop" => STOP_KEYS,
        "status" => &[],
        _ => return Err(Fail::invalid(format!("unknown syslog action `{action}` (start, read, stop, status)"))),
    };
    if let Some(key) = map.keys().find(|k| k.as_str() != "action" && !allowed.contains(&k.as_str())) {
        return Err(Fail::invalid(format!("`syslog {action}` takes no `{key}`")));
    }
    match action.as_str() {
        "start" => parse_start(&map).map(Request::Start),
        "read" => {
            let after = map.get("after").map(|v| whole("after", v)).transpose()?.unwrap_or(0);
            let max = map.get("max").map(max_of).transpose()?.unwrap_or(DEFAULT_MAX);
            if max == 0 {
                return Err(Fail::invalid("`max` must be at least 1"));
            }
            Ok(Request::Read(ReadArgs { after, grep: grep(map.get("grep"))?, max }))
        }
        "stop" => {
            let g = grep(map.get("grep"))?;
            let max = map.get("max").map(max_of).transpose()?;
            let query = (g.is_some() || max.is_some()).then(|| (g, max.unwrap_or(DEFAULT_MAX)));
            Ok(Request::Stop(StopArgs { query }))
        }
        _ => Ok(Request::Status),
    }
}

/// An optional list of names under `key`, rejected with `message` if any name is `bad`.
fn checked_names(map: &Map<String, Value>, key: &str, bad: fn(&str) -> bool, message: &str) -> Res<Vec<String>> {
    let list = map.get(key).map(|v| names(key, v)).transpose()?.unwrap_or_default();
    if list.iter().any(|n| bad(n)) {
        return Err(Fail::invalid(message));
    }
    Ok(list)
}

fn parse_start(map: &Map<String, Value>) -> Res<StartArgs> {
    let process = checked_names(
        map,
        "process",
        |p| p.is_empty() || p.contains('/'),
        "`process` takes executable names such as Preferences, not paths",
    )?;
    let app = checked_names(
        map,
        "app",
        |a| a.trim().is_empty(),
        "`app` takes a bundle id or an app's name, as `ifa launch` does",
    )?;
    let pid = match map.get("pid") {
        None => None,
        Some(v) => Some(u32::try_from(whole("pid", v)?).map_err(|_| Fail::invalid("`pid` is out of range"))?),
    };
    let level = map
        .get("level")
        .map(|v| {
            v.as_str()
                .and_then(Level::parse)
                .ok_or_else(|| Fail::invalid("`level` takes debug, info, notice, error or fault"))
        })
        .transpose()?;
    let output = match map.get("output") {
        None => None,
        Some(Value::String(s)) if std::path::Path::new(s).is_absolute() => Some(s.clone()),
        Some(Value::String(_)) => return Err(Fail::invalid("`output` must be an absolute path")),
        Some(_) => return Err(Fail::invalid("`output` takes a path")),
    };
    let max_mb = match map.get("max_mb") {
        None => DEFAULT_MAX_MB,
        Some(v) => {
            whole("max_mb", v)?;
            if output.is_none() {
                return Err(Fail::invalid("`max_mb` sizes the file that `output` names"));
            }
            in_range("max_mb", v, 1, 4096)?
        }
    };
    let buffer_entries = map.get("buffer_entries").map(|v| in_range("buffer_entries", v, 1, 1_000_000)).transpose()?;
    let buffer_mb = map.get("buffer_mb").map(|v| in_range("buffer_mb", v, 1, 1024)).transpose()?;
    Ok(StartArgs {
        process,
        app,
        pid,
        level,
        output,
        max_mb,
        buffer_entries: buffer_entries.unwrap_or(DEFAULT_BUFFER_ENTRIES),
        buffer_mb: buffer_mb.unwrap_or(DEFAULT_BUFFER_MB),
    })
}

/// A script may not name a file: refuse a non-null `output` (exact message).
pub fn refuse_script_output(args: &Map<String, Value>) -> Res<()> {
    match args.get("output") {
        Some(v) if !v.is_null() => {
            Err(Fail::invalid("a script cannot write a file; read the log back with syslog(\"read\")"))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn start(v: Value) -> StartArgs {
        match parse(&v).unwrap() {
            Request::Start(s) => s,
            other => panic!("{other:?}"),
        }
    }

    fn bad(v: Value) -> Fail {
        let f = parse(&v).expect_err(&v.to_string());
        assert_eq!(f.code, "invalid_argument", "{v}");
        assert_eq!(f.outcome, crate::reply::Outcome::NotSent);
        f
    }

    /// An absolute path on every platform (`/tmp/…` has no drive on Windows).
    fn abs(name: &str) -> String {
        std::env::temp_dir().join(name).to_string_lossy().into_owned()
    }

    #[test]
    fn start_level_filter_contract() {
        assert_eq!(start(json!({"action": "start"})).level, None);
        for (level, expected) in [
            (json!(null), None),
            (json!(" \tDeBuG\n"), Some(Level::Debug)),
            (json!("INFO  "), Some(Level::Info)),
            (json!("  DeFaUlT\r\n"), Some(Level::Notice)),
            (json!("\nFault"), Some(Level::Fault)),
        ] {
            assert_eq!(start(json!({"action": "start", "level": level})).level, expected, "{level}");
        }
        for level in [
            json!(3),
            json!(false),
            json!(["error"]),
            json!({"name": "info"}),
            json!(""),
            json!("warning"),
            json!("no tice"),
        ] {
            let message = bad(json!({"action": "start", "level": level})).message;
            assert_eq!(message, "`level` takes debug, info, notice, error or fault", "{level}");
        }
    }

    #[test]
    fn syslog_t30_start_defaults() {
        let s = start(json!({"action": "start", "process": "Preferences", "level": "default", "pid": null}));
        assert_eq!(s.process, ["Preferences"]);
        assert_eq!(s.level, Some(Level::Notice));
        assert_eq!(s.output, None);
        assert_eq!(s.pid, None);
        assert_eq!((s.buffer_entries, s.buffer_mb), (100_000, 64));
        let s =
            start(json!({"action": "start", "process": ["A", "B"], "pid": 7, "output": abs("a.jsonl"), "max_mb": 2}));
        assert_eq!(s.process, ["A", "B"]);
        assert_eq!((s.pid, s.max_mb), (Some(7), 2));
        assert_eq!(start(json!({"action": "start", "output": abs("a.jsonl")})).max_mb, 64);
        assert_eq!(start(json!({"action": "start", "output": abs("a"), "max_mb": 4096})).max_mb, 4096);
        let s = start(json!({"action": "start", "buffer_entries": 500, "buffer_mb": 2}));
        assert_eq!((s.buffer_entries, s.buffer_mb), (500, 2));
    }

    #[test]
    fn syslog_t31_app_values() {
        let fixture = json!({
            "single": "org.example.lantern",
            "several": ["지도 노트", "org.example.ferry", "Café Journal"]
        });
        let single = start(json!({"action": "start", "app": fixture["single"].clone()}));
        assert_eq!(single.app, ["org.example.lantern"]);
        let several = start(json!({"action": "start", "app": fixture["several"].clone()}));
        assert_eq!(several.app, ["지도 노트", "org.example.ferry", "Café Journal"]);

        let invalid_name = "`app` takes a bundle id or an app's name, as `ifa launch` does";
        for value in [json!("   "), json!(["지도 노트", ""])] {
            assert_eq!(bad(json!({"action": "start", "app": value})).message, invalid_name);
        }
        for value in [json!(false), json!({"name": "Café Journal"})] {
            assert_eq!(bad(json!({"action": "start", "app": value})).message, "`app` takes a name or a list of names");
        }
        for value in [json!(["org.example.ferry", false]), json!(["Café Journal", {"id": 4}]), json!([["지도 노트"]])]
        {
            assert_eq!(bad(json!({"action": "start", "app": value})).message, "`app` takes names");
        }
        assert_eq!(
            bad(json!({"action": "read", "app": fixture["several"].clone()})).message,
            "`syslog read` takes no `app`"
        );
        assert_eq!(
            bad(json!({"action": "stop", "app": fixture["single"].clone()})).message,
            "`syslog stop` takes no `app`"
        );
    }

    #[test]
    fn syslog_t32_read_stop_defaults() {
        let Request::Read(r) = parse(&json!({"action": "read"})).unwrap() else { panic!() };
        assert_eq!((r.after, r.max, r.grep.is_none()), (0, 50, true));
        let Request::Read(r) = parse(&json!({"action": "read", "after": 120, "grep": "a+", "max": 5000})).unwrap()
        else {
            panic!()
        };
        assert_eq!((r.after, r.max, r.grep.unwrap().as_str()), (120, 1000, "a+"));
        let Request::Stop(s) = parse(&json!({"action": "stop"})).unwrap() else { panic!() };
        assert!(s.query.is_none());
        let Request::Stop(s) = parse(&json!({"action": "stop", "grep": "x", "max": 5000})).unwrap() else { panic!() };
        assert_eq!(s.query.as_ref().unwrap().1, 1000);
        let Request::Stop(s) = parse(&json!({"action": "stop", "max": 0})).unwrap() else { panic!() };
        assert_eq!(s.query.unwrap().1, 0);
        let Request::Stop(s) = parse(&json!({"action": "stop", "grep": "x"})).unwrap() else { panic!() };
        assert_eq!(s.query.unwrap().1, 50);
        assert!(matches!(parse(&json!({"action": "status"})).unwrap(), Request::Status));
    }

    #[test]
    fn syslog_t33_invalid_arguments() {
        assert_eq!(bad(json!({})).message, "syslog needs an action: start, read, stop or status");
        assert_eq!(bad(json!(null)).message, "syslog needs an action: start, read, stop or status");
        assert_eq!(bad(json!([1])).message, "syslog takes an object of arguments");
        assert_eq!(
            bad(json!({"action": "pause"})).message,
            "unknown syslog action `pause` (start, read, stop, status)"
        );
        assert_eq!(bad(json!({"action": "stop", "process": "A"})).message, "`syslog stop` takes no `process`");
        assert_eq!(bad(json!({"action": "stop", "after": 1})).message, "`syslog stop` takes no `after`");
        assert_eq!(bad(json!({"action": "read", "process": "A"})).message, "`syslog read` takes no `process`");
        assert_eq!(bad(json!({"action": "read", "output": "/x"})).message, "`syslog read` takes no `output`");
        assert_eq!(bad(json!({"action": "start", "after": 1})).message, "`syslog start` takes no `after`");
        assert_eq!(bad(json!({"action": "start", "grep": "x"})).message, "`syslog start` takes no `grep`");
        assert_eq!(bad(json!({"action": "status", "grep": "x"})).message, "`syslog status` takes no `grep`");
        assert_eq!(bad(json!({"action": "read", "after": "three"})).message, "`after` takes a whole number");
        assert_eq!(bad(json!({"action": "read", "after": -1})).message, "`after` takes a whole number");
        assert_eq!(bad(json!({"action": "read", "max": 0})).message, "`max` must be at least 1");
        assert!(bad(json!({"action": "read", "grep": "("})).message.starts_with("`grep`: "));
        assert!(bad(json!({"action": "stop", "grep": "("})).message.starts_with("`grep`: "));
        assert_eq!(bad(json!({"action": "read", "grep": 3})).message, "`grep` takes a regular expression");
        assert_eq!(bad(json!({"action": "start", "output": "rel.jsonl"})).message, "`output` must be an absolute path");
        assert_eq!(bad(json!({"action": "start", "output": 3})).message, "`output` takes a path");
        assert_eq!(
            bad(json!({"action": "start", "level": "loud"})).message,
            "`level` takes debug, info, notice, error or fault"
        );
        let path_msg = "`process` takes executable names such as Preferences, not paths";
        assert_eq!(bad(json!({"action": "start", "process": "/usr/libexec/backboardd"})).message, path_msg);
        assert_eq!(bad(json!({"action": "start", "process": ""})).message, path_msg);
        assert_eq!(bad(json!({"action": "start", "pid": 4_294_967_296u64})).message, "`pid` is out of range");
    }

    #[test]
    fn syslog_t34_ranges() {
        let mm = "`max_mb` takes a whole number from 1 to 4096";
        for v in [json!(0), json!(4097), json!(u64::MAX)] {
            assert_eq!(bad(json!({"action": "start", "output": abs("x"), "max_mb": v})).message, mm);
        }
        assert_eq!(bad(json!({"action": "start", "max_mb": 2})).message, "`max_mb` sizes the file that `output` names");
        let be = "`buffer_entries` takes a whole number from 1 to 1000000";
        for v in [0u64, 1_000_001] {
            assert_eq!(bad(json!({"action": "start", "buffer_entries": v})).message, be);
        }
        let bm = "`buffer_mb` takes a whole number from 1 to 1024";
        for v in [0u64, 1025, u64::MAX] {
            assert_eq!(bad(json!({"action": "start", "buffer_mb": v})).message, bm);
        }
        let s = start(json!({"action": "start", "buffer_entries": 1_000_000, "buffer_mb": 1024}));
        assert_eq!((s.buffer_entries, s.buffer_mb), (1_000_000, 1024));
    }

    #[test]
    fn syslog_t35_script_refuses_output() {
        let refuse = |v: Value| refuse_script_output(v.as_object().unwrap());
        let f = refuse(json!({"action": "start", "output": "/tmp/x.jsonl"})).unwrap_err();
        assert_eq!(f.code, "invalid_argument");
        assert_eq!(f.message, "a script cannot write a file; read the log back with syslog(\"read\")");
        assert!(refuse(json!({"action": "start", "output": null})).is_ok());
        assert!(refuse(json!({"action": "start"})).is_ok());
    }
}
