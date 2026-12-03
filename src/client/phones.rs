//! One script request on several phones at once (cli.md §5.1, mcp.md `phones`):
//! each named phone gets the ready check `ifa devices` makes, then, when
//! ready, the request to its own daemon, all side by side. One result holds a
//! row per phone and the counts per status.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::{Endpoint, forward_within, patience};
use crate::codes;
use crate::i18n::t;
use crate::reply::{Fail, Outcome, Res, obj, success};
use crate::usbmux::{self, Listing};

/// The phones a `--phones` / `phones` value names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phones {
    /// Every phone usbmuxd lists (`ifa devices`).
    All,
    /// These udids, in the order given, each once.
    Listed(Vec<String>),
}

/// A row's status. `failed` is spelled like the code `failed` but is a status.
const PASSED: &str = "passed";
const STATUS_FAILED: &str = "failed";
const SKIPPED: &str = "skipped";

const USAGE: &str = "phones takes `all` or a comma-separated list of udids";

/// `all`, or udids separated by commas: spaces around an entry and empty
/// entries are dropped, a repeat (any case) counts once, and `all` cannot be
/// mixed with udids.
pub fn parse(text: &str) -> Res<Phones> {
    parse_entries(text.split(','))
}

fn parse_entries<'a>(entries: impl Iterator<Item = &'a str>) -> Res<Phones> {
    let mut udids: Vec<String> = Vec::new();
    let mut all = false;
    for e in entries.map(str::trim).filter(|e| !e.is_empty()) {
        if e.eq_ignore_ascii_case("all") {
            all = true;
        } else if !udids.iter().any(|u| u.eq_ignore_ascii_case(e)) {
            udids.push(e.to_string());
        }
    }
    match (all, udids.is_empty()) {
        (true, true) => Ok(Phones::All),
        (true, false) => Err(Fail::invalid("phones takes `all` or udids, not both")),
        (false, true) => Err(Fail::invalid(USAGE)),
        (false, false) => Ok(Phones::Listed(udids)),
    }
}

/// The MCP `phones` argument: absent or null = not given; a string as on
/// the command line; or a list of strings (each may hold commas too).
pub fn from_value(v: Option<&Value>) -> Res<Option<Phones>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => parse(s).map(Some),
        Some(Value::Array(items)) => {
            let texts: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
            let texts = texts.ok_or_else(|| Fail::invalid(USAGE))?;
            parse_entries(texts.iter().flat_map(|t| t.split(','))).map(Some)
        }
        Some(_) => Err(Fail::invalid(USAGE)),
    }
}

/// Run `cmd` on every named phone; the combined result.
pub async fn run(phones: &Phones, cmd: &str, args: Value, since: Instant) -> Value {
    run_within(phones, cmd, args, since, patience(cmd)).await
}

/// `run` with each phone's client wait given (tests shorten it).
pub async fn run_within(phones: &Phones, cmd: &str, args: Value, since: Instant, wait: Duration) -> Value {
    let ms = || since.elapsed().as_millis() as u64;
    let listing = match usbmux::list_devices().await {
        Ok(l) => l,
        Err(e) => return Fail::not_sent(codes::USBMUXD_UNREACHABLE, e).to_json(ms()),
    };
    let targets: Vec<String> = match phones {
        Phones::All => listing.summary().into_iter().map(|(u, _)| u).collect(),
        Phones::Listed(u) => u.clone(),
    };
    if targets.is_empty() {
        return Fail::not_sent(codes::NO_DEVICE, "no iPhone is connected").hint(usbmux::no_device_hint()).to_json(ms());
    }
    let listing = Arc::new(listing);
    let tasks: Vec<_> = targets
        .iter()
        .map(|udid| {
            let (listing, udid, cmd, args) = (listing.clone(), udid.clone(), cmd.to_string(), args.clone());
            tokio::spawn(async move { one(&listing, &udid, &cmd, args, wait).await })
        })
        .collect();
    let mut rows = Vec::with_capacity(tasks.len());
    for (udid, task) in targets.iter().zip(tasks) {
        rows.push(task.await.unwrap_or_else(|e| stopped_row(udid, &e.to_string())));
    }
    combine(rows, ms())
}

/// One phone: the ready check, then the request when ready.
async fn one(listing: &Listing, named: &str, cmd: &str, args: Value, wait: Duration) -> Value {
    let Some(entry) = crate::devices::check(listing, named).await else {
        return skipped(named, &Map::new(), "not listed", "usbmuxd does not list this phone");
    };
    let udid = entry.get("udid").and_then(Value::as_str).unwrap_or(named).to_string();
    if entry.get("ready") != Some(&Value::Bool(true)) {
        let state = entry.get("state").and_then(Value::as_str).unwrap_or("unreachable").to_string();
        let reason = ["ready_error", "connection_error"]
            .iter()
            .find_map(|k| entry.get(*k).and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| format!("the phone is {state}"));
        return skipped(&udid, &entry, &state, &reason);
    }
    let started = Instant::now();
    let result = forward_within(&udid, cmd, args, started, wait).await;
    ran(&udid, &entry, result, started.elapsed().as_millis() as u64)
}

fn log_path(udid: &str) -> Value {
    json!(Endpoint::for_udid(udid).log.display().to_string())
}

fn base_row(udid: &str, entry: &Map<String, Value>, status: &str, outcome: &str) -> Map<String, Value> {
    let field = |k: &str| entry.get(k).cloned().unwrap_or(Value::Null);
    obj([
        ("udid", json!(udid)),
        ("model", field("model")),
        ("ios_version", field("ios_version")),
        ("status", json!(status)),
        ("outcome", json!(outcome)),
    ])
}

fn skipped(udid: &str, entry: &Map<String, Value>, state: &str, reason: &str) -> Value {
    let mut row = base_row(udid, entry, SKIPPED, Outcome::NotSent.as_str());
    row.insert("state".into(), json!(state));
    row.insert("reason".into(), json!(reason));
    row.insert("log".into(), log_path(udid));
    Value::Object(row)
}

/// A phone that got the request: passed, or failed with the script's error
/// code, message and failing line (scripting.md §1.5).
fn ran(udid: &str, entry: &Map<String, Value>, result: Value, elapsed_ms: u64) -> Value {
    let ok = result.get("ok") == Some(&Value::Bool(true));
    let outcome = result.get("outcome").and_then(Value::as_str).unwrap_or(Outcome::Unknown.as_str());
    let mut row = base_row(udid, entry, if ok { PASSED } else { STATUS_FAILED }, outcome);
    if !ok {
        let err = result.get("error").cloned().unwrap_or(Value::Null);
        let mut error = Map::new();
        for k in ["code", "message", "hint"] {
            if let Some(v) = err.get(k) {
                error.insert(k.into(), v.clone());
            }
        }
        row.insert("error".into(), Value::Object(error));
        let line = result.get("line").or_else(|| result.pointer("/failed_call/line")).cloned().unwrap_or(Value::Null);
        row.insert("line".into(), line);
    }
    row.insert("elapsed_ms".into(), json!(elapsed_ms));
    row.insert("result".into(), result);
    row.insert("log".into(), log_path(udid));
    Value::Object(row)
}

/// A phone whose run stopped inside ifa itself: failed, outcome unknown.
fn stopped_row(udid: &str, why: &str) -> Value {
    let fail = Fail::unknown(codes::FAILED, format!("the run on this phone stopped: {why}"));
    ran(udid, &Map::new(), fail.to_json(0), 0)
}

/// The one result: ok only when every phone passed.
fn combine(rows: Vec<Value>, elapsed_ms: u64) -> Value {
    let status = |r: &Value| r.get("status").and_then(Value::as_str).unwrap_or("").to_string();
    let count = |s: &str| rows.iter().filter(|r| status(r) == s).count();
    let (passed, failed, skipped) = (count(PASSED), count(STATUS_FAILED), count(SKIPPED));
    let outcome_of = |o: &str| rows.iter().any(|r| r.get("outcome").and_then(Value::as_str) == Some(o));
    let outcome = if outcome_of("unknown") {
        Outcome::Unknown
    } else if outcome_of("done") {
        Outcome::Done
    } else {
        Outcome::NotSent
    };
    let n = rows.len();
    let mut fields = obj([
        ("count", json!(n)),
        (
            "counts",
            Value::Object(obj([(PASSED, json!(passed)), (STATUS_FAILED, json!(failed)), (SKIPPED, json!(skipped))])),
        ),
        ("phones", Value::Array(rows)),
    ]);
    if passed == n {
        return success(fields, elapsed_ms);
    }
    let mut fail = Fail::new(
        outcome,
        codes::PHONES_FAILED,
        format!("{passed} of {n} phones passed ({failed} failed, {skipped} skipped)"),
    );
    if outcome == Outcome::Unknown {
        fail = fail.hint(t(
            "입력이 이미 폰에 닿았을 수 있습니다. 다시 실행하기 전에 outcome이 unknown인 폰의 화면을 `ifa --udid <UDID> read`로 확인하세요.",
            "Input may have reached a phone. Before running again, check the screen of each phone whose outcome is unknown with `ifa --udid <UDID> read`.",
        ));
    }
    fail.extra = std::mem::take(&mut fields);
    fail.to_json(elapsed_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_forms() {
        assert_eq!(parse("all").unwrap(), Phones::All);
        assert_eq!(parse(" ALL ,").unwrap(), Phones::All);
        assert_eq!(parse("A, b,,a ,B").unwrap(), Phones::Listed(vec!["A".into(), "b".into()]));
        assert_eq!(parse("").unwrap_err().code, "invalid_argument");
        assert_eq!(parse(" , ").unwrap_err().message, USAGE);
        assert_eq!(parse("all,A").unwrap_err().message, "phones takes `all` or udids, not both");
        assert_eq!(from_value(None).unwrap(), None);
        assert_eq!(from_value(Some(&Value::Null)).unwrap(), None);
        assert_eq!(from_value(Some(&json!("all"))).unwrap(), Some(Phones::All));
        assert_eq!(
            from_value(Some(&json!(["A", "B,C"]))).unwrap(),
            Some(Phones::Listed(vec!["A".into(), "B".into(), "C".into()]))
        );
        assert!(from_value(Some(&json!([]))).is_err());
        assert!(from_value(Some(&json!([1]))).is_err());
        assert!(from_value(Some(&json!(true))).is_err());
    }

    #[test]
    fn combined_outcome_and_counts() {
        let row = |status: &str, outcome: &str| json!({"status": status, "outcome": outcome});
        let ok = combine(vec![row("passed", "done"), row("passed", "done")], 3);
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["counts"], json!({"passed": 2, "failed": 0, "skipped": 0}));
        let one_failed = combine(vec![row("passed", "done"), row("failed", "not_sent"), row("skipped", "not_sent")], 3);
        assert_eq!(one_failed["ok"], false);
        assert_eq!(one_failed["outcome"], "done");
        assert_eq!(one_failed["error"]["code"], "phones_failed");
        assert_eq!(one_failed["error"]["message"], "1 of 3 phones passed (1 failed, 1 skipped)");
        assert_eq!(crate::reply::exit_code(&one_failed), 1);
        let hung = combine(vec![row("passed", "done"), row("failed", "unknown")], 3);
        assert_eq!(hung["outcome"], "unknown");
        assert_eq!(crate::reply::exit_code(&hung), 2);
        let none_ran = combine(vec![row("skipped", "not_sent")], 3);
        assert_eq!(none_ran["outcome"], "not_sent");
        assert_eq!(crate::reply::exit_code(&none_ran), 1);
    }

    #[test]
    fn a_failed_row_carries_the_script_error_and_line() {
        let result = json!({"ok": false, "outcome": "not_sent", "error": {"code": "script_error", "message": "boom"}, "line": 4});
        let r = ran("A", &Map::new(), result.clone(), 5);
        assert_eq!(r["status"], "failed");
        assert_eq!(r["error"], json!({"code": "script_error", "message": "boom"}));
        assert_eq!(r["line"], 4);
        assert_eq!(r["result"], result);
        let call = json!({"ok": false, "outcome": "done", "error": {"code": "script_failed", "message": "m"}, "failed_call": {"cmd": "tap", "line": 7}});
        assert_eq!(ran("A", &Map::new(), call, 1)["line"], 7);
        assert!(r["log"].as_str().unwrap().ends_with("A.log"));
    }
}
