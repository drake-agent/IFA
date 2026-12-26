//! `ifa run --phones`: one saved script on several phones at once, one
//! result with a row per phone (cli.md §3.10). Everything that can be wrong
//! with the command itself fails before the first phone is contacted.

use serde_json::{Value, json};

use super::args::Command;
use super::{fail_json, local, process_start, request};
use crate::codes;
use crate::i18n::t;
use crate::paths::{udid_key, valid_udid};
use crate::reply::{Fail, Fields, Outcome, Res, obj};

/// Which phones `--phones` names.
#[derive(Debug, PartialEq)]
enum Selection {
    All,
    /// In the order given, one spelling per UDID.
    Listed(Vec<String>),
}

fn parse(list: &str) -> Res<Selection> {
    if list.eq_ignore_ascii_case("all") {
        return Ok(Selection::All);
    }
    let mut udids: Vec<String> = Vec::new();
    for udid in list.split(',') {
        if !valid_udid(udid) || udid.eq_ignore_ascii_case("all") {
            return Err(Fail::invalid(format!("--phones takes `all` or UDIDs separated by commas, not {list:?}"))
                .hint(t(
                    "연결된 폰의 UDID는 `ifa devices`로 확인하세요.",
                    "List the connected phones' UDIDs with `ifa devices`.",
                )));
        }
        if !udids.iter().any(|u| udid_key(u) == udid_key(udid)) {
            udids.push(udid.to_string());
        }
    }
    Ok(Selection::Listed(udids))
}

/// Run `command` (a `run`) on the phones `list` names; `flag` is `--udid`.
pub async fn run(flag: Option<&str>, list: &str, command: &Command) -> Value {
    let (udids, cmd, args) = match prepare(flag, list, command).await {
        Ok(ready) => ready,
        Err(f) => return fail_json(&f),
    };
    // One task per phone, so no phone waits for another; `forward` never
    // fails, it answers with the client's own failure.
    let runs: Vec<_> = udids
        .into_iter()
        .map(|udid| {
            let (phone, cmd, args) = (udid.clone(), cmd.clone(), args.clone());
            let task =
                tokio::spawn(async move { crate::client::forward(&phone, &cmd, args, false, process_start()).await });
            (udid, task)
        })
        .collect();
    let mut rows = Vec::with_capacity(runs.len());
    for (udid, task) in runs {
        let result =
            task.await.unwrap_or_else(|e| fail_json(&Fail::unknown(codes::FAILED, format!("the run stopped: {e}"))));
        rows.push((udid, result));
    }
    local(summary(rows))
}

async fn prepare(flag: Option<&str>, list: &str, command: &Command) -> Res<(Vec<String>, String, Value)> {
    if flag.is_some() {
        return Err(Fail::invalid("--phones and --udid cannot be used together"));
    }
    let selection = parse(list)?;
    let (cmd, args) = request::build(command, crate::clock::unix_now())
        .unwrap_or_else(|| Err(Fail::invalid(format!("`{}` is not a phone command", command.name()))))?;
    let udids = match selection {
        Selection::All => crate::usbmux::all_phones().await?,
        Selection::Listed(udids) => udids,
    };
    Ok((udids, cmd, args))
}

/// True when this phone's reply rules out that any input reached it.
fn sent_nothing(result: &Value) -> bool {
    let outcome = result["outcome"].as_str().and_then(Outcome::parse).unwrap_or(Outcome::Unknown);
    match result["inputs_sent"].as_u64() {
        Some(n) => n == 0 && outcome != Outcome::Unknown,
        None => outcome == Outcome::NotSent,
    }
}

fn summary(rows: Vec<(String, Value)>) -> Res<Fields> {
    let count = rows.len();
    let passed = rows.iter().filter(|(_, r)| r["ok"] == true).count();
    let failed = count - passed;
    let outcome = if rows.iter().all(|(_, r)| sent_nothing(r)) { Outcome::NotSent } else { Outcome::Unknown };
    let phones: Value = rows.into_iter().map(|(udid, result)| json!({"udid": udid, "result": result})).collect();
    let fields =
        obj([("count", json!(count)), ("passed", json!(passed)), ("failed", json!(failed)), ("phones", phones)]);
    if failed == 0 {
        return Ok(fields);
    }
    let mut fail = Fail::new(outcome, codes::PHONES_FAILED, format!("{failed} of {count} phones failed")).hint(t(
        "다시 실행하기 전에 `phones`에서 폰마다 결과를 확인하세요. 이미 입력을 받은 폰이 있을 수 있습니다.",
        "Read each phone's result in `phones` before running this again. Some phones may already have received input.",
    ));
    fail.extra = fields;
    Err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real case: the values people and scripts type after `--phones`.
    #[test]
    fn selection_forms() {
        assert_eq!(parse("ALL").unwrap(), Selection::All);
        assert_eq!(parse("B-1,a-2,b-1").unwrap(), Selection::Listed(vec!["B-1".into(), "a-2".into()]));
        for bad in ["", ",", "A,", "A, B", "all,A", "../x"] {
            assert_eq!(parse(bad).unwrap_err().code, codes::INVALID_ARGUMENT, "{bad:?}");
        }
    }

    // Real case: the replies a daemon and the client give for one phone.
    #[test]
    fn what_counts_as_nothing_sent() {
        for (reply, nothing) in [
            (json!({"ok": true, "outcome": "done", "inputs_sent": 0}), true),
            (json!({"ok": true, "outcome": "done", "inputs_sent": 2}), false),
            (json!({"ok": true, "outcome": "done"}), false),
            (json!({"ok": false, "outcome": "not_sent"}), true),
            (json!({"ok": false, "outcome": "unknown", "inputs_sent": 0}), false),
            (json!({"ok": false}), false),
        ] {
            assert_eq!(sent_nothing(&reply), nothing, "{reply}");
        }
    }
}
