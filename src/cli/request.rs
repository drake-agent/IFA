//! The request each daemon command sends, built from its flags, with the
//! checks the CLI makes before anything is sent.

use serde_json::{Map, Value, json};

use super::args::Command;
use crate::reply::{Fail, Res};

/// A daemon command name and its `args`.
pub type Request = (String, Value);

fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map_or(Value::Null, Into::into)
}

/// `ifa-screenshot-<YYYYMMDDTHHMMSSZ>.png`.
pub fn default_screenshot_name(now: std::time::Duration) -> String {
    format!("ifa-screenshot-{}.png", crate::clock::stamp_utc(now))
}

/// `ifa-record-<YYYYMMDDTHHMMSSmmmZ>.mp4`.
pub fn default_record_name(now: std::time::Duration) -> String {
    format!("ifa-record-{}.mp4", crate::clock::stamp_utc_ms(now))
}

/// `ifa-diagnostics-<YYYYMMDDTHHMMSSZ>-<pid>.txt`.
pub fn default_diagnose_name(now: std::time::Duration, pid: u32) -> String {
    format!("ifa-diagnostics-{}-{pid}.txt", crate::clock::stamp_utc(now))
}

/// Swipe target: a direction word, or exactly four numbers.
pub fn swipe_args(direction: &str, duration: Option<u64>, drag: bool) -> Res<Value> {
    let mut m = Map::new();
    if direction.contains(',') {
        let nums: Vec<f64> = direction.split(',').flat_map(|p| p.trim().parse::<f64>()).collect();
        let Ok([x1, y1, x2, y2]) = <[f64; 4]>::try_from(nums) else {
            return Err(Fail::invalid("swipe takes a direction or x1,y1,x2,y2"));
        };
        m.insert("from".into(), json!([x1, y1]));
        m.insert("to".into(), json!([x2, y2]));
    } else {
        m.insert("direction".into(), json!(direction));
    }
    if let Some(d) = duration {
        m.insert("duration_ms".into(), json!(d));
    }
    m.insert("drag".into(), json!(drag));
    Ok(Value::Object(m))
}

/// `--env NAME=value` pairs, split at the first `=`.
pub fn env_pairs(values: &[String]) -> Res<Map<String, Value>> {
    let mut m = Map::new();
    for v in values {
        match v.split_once('=') {
            Some((k, val)) if !k.is_empty() => {
                m.insert(k.to_string(), json!(val));
            }
            _ => return Err(Fail::invalid(format!("--env takes NAME=value, got \"{v}\""))),
        }
    }
    Ok(m)
}

/// `--arg name=value` pairs, split at the first `=`; values stay strings.
pub fn arg_pairs(values: &[String]) -> Res<Map<String, Value>> {
    let mut m = Map::new();
    for v in values {
        match v.split_once('=') {
            Some((k, val)) => {
                m.insert(k.to_string(), json!(val));
            }
            None => return Err(Fail::invalid(format!("--arg expects name=value, got `{v}`"))),
        }
    }
    Ok(m)
}

/// A file's text, or stdin for `-`.
pub fn read_source(file: &str) -> Res<String> {
    let r = if file == "-" { std::io::read_to_string(std::io::stdin()) } else { std::fs::read_to_string(file) };
    r.map_err(|e| Fail::invalid(format!("{file}: {e}")))
}

/// The steps of a batch file.
pub fn batch_steps(file: &str, text: &str) -> Res<Value> {
    let v: Value = serde_json::from_str(text).map_err(|e| Fail::invalid(format!("{file}: not JSON: {e}")))?;
    if !v.is_array() {
        return Err(Fail::invalid("batch needs a JSON array of steps"));
    }
    Ok(json!({ "steps": v }))
}

fn syslog_list(v: &[String]) -> Value {
    if v.is_empty() { Value::Null } else { json!(v) }
}

/// `--check-ready` only turns the gate on: without it the request leaves
/// `check_ready` out and the daemon's config decides.
fn gated((cmd, mut args): Request, check_ready: bool) -> Request {
    if check_ready && let Some(m) = args.as_object_mut() {
        m.insert("check_ready".into(), json!(true));
    }
    (cmd, args)
}

/// The request for a daemon command. `None` for a command that is not one.
pub fn build(command: &Command, now: std::time::Duration) -> Option<Res<Request>> {
    use crate::paths::absolute;
    let r: Res<Request> = match command {
        Command::Doctor { no_touch_test, fix_wifi } => {
            Ok(("doctor".to_string(), json!({"no_touch_test": no_touch_test, "fix_wifi": fix_wifi})))
        }
        Command::Read { app, all, full, raw, max_age } => Ok((
            "read".to_string(),
            json!({"app": app, "all": all, "full": full, "raw": raw, "max_age_ms": opt(*max_age)}),
        )),
        Command::Find { selector, all } => Ok(("find".to_string(), json!({"selector": selector, "all": all}))),
        Command::Tap { target, long, double, no_wait } => Ok((
            "tap".to_string(),
            json!({"target": target, "long_ms": opt(*long), "double": double, "no_wait": no_wait}),
        )),
        Command::Swipe { direction, duration, drag } => {
            swipe_args(direction, *duration, *drag).map(|a| ("swipe".to_string(), a))
        }
        Command::Pinch { direction, scale, rotate, at, duration } => Ok((
            "pinch".to_string(),
            json!({
                "direction": opt(direction.clone()),
                "scale": opt(*scale),
                "rotate": opt(*rotate),
                "at": opt(at.clone()),
                "duration_ms": opt(*duration),
            }),
        )),
        Command::Scroll { direction, until, max } => {
            Ok(("scroll".to_string(), json!({"direction": direction, "until": opt(until.clone()), "max": opt(*max)})))
        }
        Command::Type { text, clear, submit } => {
            Ok(("type".to_string(), json!({"text": text, "clear": clear, "submit": submit})))
        }
        Command::Key { key } => Ok(("key".to_string(), json!({"key": key}))),
        Command::Button { button } => Ok(("button".to_string(), json!({"button": button}))),
        Command::Launch { app, restart, url, env, arguments } => env_pairs(env).map(|environment| {
            let mut args = json!({"app": app, "restart": restart, "arguments": arguments, "environment": environment});
            if let Some(url) = url {
                args["url"] = json!(url);
            }
            ("launch".to_string(), args)
        }),
        Command::Apps => Ok(("apps".to_string(), Value::Null)),
        Command::Screenshot { output } => {
            let p = output.clone().unwrap_or_else(|| default_screenshot_name(now));
            Ok(("screenshot".to_string(), json!({"path": absolute(&p)})))
        }
        Command::Record { action, output, display } => {
            let path = match (output, action.as_str()) {
                (Some(p), _) => json!(absolute(p)),
                (None, "start") => json!(absolute(&default_record_name(now))),
                (None, _) => Value::Null,
            };
            Ok(("record".to_string(), json!({"action": action, "path": path, "display": opt(*display)})))
        }
        Command::RecordScript { action, name } => {
            Ok(("record_script".to_string(), json!({"action": action, "name": opt(name.clone())})))
        }
        Command::Dnd { action } => Ok(("dnd".to_string(), json!({"action": action}))),
        Command::Syslog {
            action,
            process,
            app,
            pid,
            level,
            output,
            max_mb,
            buffer_entries,
            buffer_mb,
            after,
            grep,
            max,
        } => Ok((
            "syslog".to_string(),
            json!({
                "action": action,
                "process": syslog_list(process),
                "app": syslog_list(app),
                "pid": opt(*pid),
                "level": opt(level.clone()),
                "output": opt(output.as_deref().map(absolute)),
                "max_mb": opt(*max_mb),
                "buffer_entries": opt(*buffer_entries),
                "buffer_mb": opt(*buffer_mb),
                "after": opt(*after),
                "grep": opt(grep.clone()),
                "max": opt(*max),
            }),
        )),
        Command::Ready => Ok(("ready".to_string(), Value::Null)),
        Command::Batch { file, check_ready } => {
            read_source(file).and_then(|t| batch_steps(file, &t)).map(|a| gated(("batch".to_string(), a), *check_ready))
        }
        Command::Script { file, arg, check_ready } => arg_pairs(arg).and_then(|args| {
            read_source(file)
                .map(|code| gated(("script".to_string(), json!({"code": code, "args": args})), *check_ready))
        }),
        Command::Run { name, arg, check_ready, .. } => {
            arg_pairs(arg).and_then(|args| crate::scripts::run_request(name, args)).map(|r| gated(r, *check_ready))
        }
        Command::Debug { command } => Ok((command.clone(), Value::Null)),
        _ => return None,
    };
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every request the CLI builds names a daemon command of the registry
    /// and only argument keys that command takes.
    #[test]
    fn requests_use_the_registry_arguments() {
        use clap::Parser;
        let lines: &[&[&str]] = &[
            &["doctor"],
            &["ready"],
            &["read"],
            &["find", "x"],
            &["tap", "x"],
            &["swipe", "up"],
            &["swipe", "1,2,3,4"],
            &["pinch"],
            &["scroll", "down"],
            &["type", "x"],
            &["key", "a"],
            &["button", "home"],
            &["launch", "x", "--env", "A=1"],
            &["apps"],
            &["screenshot"],
            &["record", "start"],
            &["record-script", "start", "--name", "x"],
            &["record-script", "stop"],
            &["dnd", "status"],
            &["syslog", "start"],
        ];
        for line in lines {
            let cli =
                super::super::args::Cli::try_parse_from(std::iter::once("ifa").chain(line.iter().copied())).unwrap();
            let (cmd, args) = build(&cli.command, std::time::Duration::ZERO).unwrap().unwrap();
            let c =
                crate::registry::daemon_command(&cmd, false).unwrap_or_else(|| panic!("{cmd} is no daemon command"));
            for key in args.as_object().map(|m| m.keys().collect::<Vec<_>>()).unwrap_or_default() {
                assert!(c.args.contains(&key.as_str()), "{cmd} sends `{key}`, which the registry does not list");
            }
        }
    }

    /// cli.md acceptance 18.
    #[test]
    fn record_script_requests() {
        use clap::Parser;
        let build_of = |line: &[&str]| {
            let cli =
                super::super::args::Cli::try_parse_from(std::iter::once("ifa").chain(line.iter().copied())).unwrap();
            build(&cli.command, std::time::Duration::ZERO).unwrap().unwrap()
        };
        assert_eq!(
            build_of(&["record-script", "start", "--name", "정보-보기"]),
            ("record_script".to_string(), json!({"action": "start", "name": "정보-보기"}))
        );
        assert_eq!(
            build_of(&["record-script", "stop"]),
            ("record_script".to_string(), json!({"action": "stop", "name": null}))
        );
    }

    #[test]
    fn swipe_points() {
        assert_eq!(
            swipe_args("1,2,3,4", None, false).unwrap(),
            json!({"from": [1.0, 2.0], "to": [3.0, 4.0], "drag": false})
        );
        assert_eq!(
            swipe_args("up", Some(300), true).unwrap(),
            json!({"direction": "up", "duration_ms": 300, "drag": true})
        );
        let e = swipe_args("1,2,3", None, false).unwrap_err();
        assert_eq!(e.message, "swipe takes a direction or x1,y1,x2,y2");
        assert!(swipe_args("1,x,2,3,4", None, false).is_ok());
        assert!(swipe_args("nonsense,1", None, false).is_err());
    }

    #[test]
    fn env_and_args() {
        let m = env_pairs(&["TZ=UTC".into(), "TOKEN=a=b".into(), "EMPTY=".into()]).unwrap();
        assert_eq!(Value::Object(m), json!({"TZ": "UTC", "TOKEN": "a=b", "EMPTY": ""}));
        assert_eq!(env_pairs(&["NOEQUALS".into()]).unwrap_err().message, "--env takes NAME=value, got \"NOEQUALS\"");
        assert!(env_pairs(&["=v".into()]).is_err());
        assert!(env_pairs(&["".into()]).is_err());
        assert_eq!(arg_pairs(&["x".into()]).unwrap_err().message, "--arg expects name=value, got `x`");
        assert_eq!(Value::Object(arg_pairs(&["n=1=2".into()]).unwrap()), json!({"n": "1=2"}));
    }

    #[test]
    fn batch_checks() {
        assert_eq!(batch_steps("f", "[1]").unwrap(), json!({"steps": [1]}));
        assert_eq!(batch_steps("f", "{}").unwrap_err().message, "batch needs a JSON array of steps");
        assert!(batch_steps("f", "nope").unwrap_err().message.starts_with("f: not JSON: "));
        assert!(read_source("/no/such/file").unwrap_err().message.starts_with("/no/such/file: "));
    }

    #[test]
    fn default_names() {
        let t = std::time::Duration::from_millis(1_763_514_123_004);
        let r = default_record_name(t);
        assert_eq!(r.strip_prefix("ifa-record-").unwrap().strip_suffix(".mp4").unwrap().len(), 19);
        assert!(default_screenshot_name(t).starts_with("ifa-screenshot-2025"));
        assert!(default_diagnose_name(t, 7).ends_with("-7.txt"));
    }
}
