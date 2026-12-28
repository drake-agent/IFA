//! scripting.md acceptance tests 20–25, plus the per-kind calls.
use serde_json::{Value, json};

use super::steps::{parse, substitute_text, when_holds};
use super::*;
use crate::clock::Date;
use crate::script::tests::Fake;

async fn go(fake: &mut Fake, steps: Value) -> Res<Fields> {
    run(json!({ "steps": steps }), fake).await
}

fn shape_error(step: Value) -> String {
    match parse(&step) {
        Ok(s) => panic!("{step} parsed as {s:?}"),
        Err(bad) => {
            assert_eq!(bad.fail.code, "invalid_argument");
            assert_eq!(bad.fail.outcome, Outcome::NotSent);
            bad.fail.message
        }
    }
}

#[test]
fn scripting_t20_step_kinds_match_the_list() {
    let text = include_str!("../../spec/acceptance-data/step_kinds.txt");
    let kinds: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(kinds, crate::registry::STEPS.iter().map(|s| s.kind).collect::<Vec<_>>());
    for k in kinds {
        assert!(parse(&json!({ k: "x" })).is_ok(), "{k}");
    }
}

#[test]
fn scripting_t21_step_shapes() {
    assert!(shape_error(json!({"fly": "away"})).starts_with("unknown step kind `fly` (launch, wait_for, tap, type,"));
    assert_eq!(
        shape_error(json!({"fly": "away"})),
        "unknown step kind `fly` (launch, wait_for, tap, type, swipe, pinch, scroll_until, read_field, read_list, assert, button, key, sleep)"
    );
    assert_eq!(
        shape_error(json!({"tap": "a", "type": "b"})),
        "a step has exactly one kind (plus optional `when`, `hint`)"
    );
    assert!(parse(&json!({"tap": "a", "hint": "look"})).is_ok());
    assert!(shape_error(json!({"tap": "a", "confirm": true})).contains("exactly one kind"));
    assert!(shape_error(json!({"record": "start"})).starts_with("unknown step kind `record`"));
    assert!(shape_error(json!({"tap": "a", "when": "maybe"})).contains("`when`"));
    assert_eq!(shape_error(json!("tap")), "a step is a map like `tap: {...}`");
    assert_eq!(shape_error(json!({"tap": "a", "when": 1})), "`when` must be text");
    assert_eq!(shape_error(json!({"tap": "a", "hint": 1})), "`hint` must be text");
    assert_eq!(shape_error(json!({"hint": "x"})), "a step needs a kind");
}

#[tokio::test]
async fn scripting_t22_pinch_bodies() {
    let mut fake = Fake::default();
    go(&mut fake, json!([{"pinch": "out"}, {"pinch": {"scale": 1.5, "rotate": 30, "at": "Map", "duration_ms": 300}}]))
        .await
        .unwrap();
    assert_eq!(fake.sent[0].1, json!({"direction": "out"}));
    assert_eq!(fake.sent[1].1, json!({"scale": 1.5, "rotate": 30, "at": "Map", "duration_ms": 300}));

    let mut fake = Fake::default();
    let e = go(&mut fake, json!([{"pinch": {"zoom": 2}}])).await.unwrap_err();
    assert_eq!(e.outcome, Outcome::NotSent);
    assert_eq!(e.extra["reason"]["code"], "invalid_argument");
    assert!(fake.sent.is_empty());
}

#[test]
fn scripting_t23_date_substitution() {
    let period = "{{ago.30.year}}.{{ago.30.month}}.{{ago.30.day}} to {{today.year}}.{{today.month}}.{{today.day}}";
    for (date, template, expected) in [
        ("2025-01-15", period, "2024.12.16 to 2025.1.15"),
        ("2024-03-10", period, "2024.2.9 to 2024.3.10"),
        ("2025-03-10", period, "2025.2.8 to 2025.3.10"),
        ("2024-03-10", "{{ago.10.month}}.{{ago.10.day}}", "2.29"),
        ("2025-03-10", "{{ago.10.month}}.{{ago.10.day}}", "2.28"),
        ("2025-04-07", "{{ ago.0.year }}.{{ ago.0.month }}.{{ ago.0.day }}", "2025.4.7"),
        (
            "2025-04-07",
            "{{account}} | {{today.quarter}} | {{ago.100000.month}}",
            "{{account}} | {{today.quarter}} | {{ago.100000.month}}",
        ),
    ] {
        let today = Date::parse(date).unwrap();
        assert_eq!(substitute_text(template, today), expected, "{date}: {template}");
    }
}

#[tokio::test]
async fn scripting_t23_ifa_today_in_a_batch() {
    let today = crate::clock::today_from(Some("2032-01-04"));
    assert_eq!(today, Date::parse("2032-01-04").unwrap());
    let mut fake = Fake::default();
    let steps = json!({"steps": [{"type": "«{{today.day}}{{account}}{{ago.4.year}}»…{{ago.4.month}}·{{ago.4.day}}{{today.weekday}}—{{today.month}}"}]});
    run_on(steps, &mut fake, today).await.unwrap();
    assert_eq!(fake.sent[0].1, json!({"text": "«4{{account}}2031»…12·31{{today.weekday}}—1"}));
}

#[tokio::test]
async fn scripting_t24_when() {
    assert!(when_holds("11 == 11"));
    assert!(!when_holds("10 == 11"));
    assert!(when_holds("10 != 11"));
    assert!(!when_holds(" 11 !=11 "));
    assert!(shape_error(json!({"tap": "a", "when": "soon"})).contains("`when` must be `a == b` or `a != b`"));

    let mut fake = Fake::default();
    let r =
        go(&mut fake, json!([{"key": "return", "when": "a != a"}, {"key": "tab", "when": "b == b"}])).await.unwrap();
    assert_eq!(r["steps"][0], json!({"index": 1, "kind": "key", "ok": true, "skipped": true, "when": "a != a"}));
    assert_eq!(r["steps"][1]["kind"], "key");
    assert_eq!(fake.sent, vec![("key".to_string(), json!({"key": "tab"}))]);
}

#[tokio::test]
async fn scripting_t25_step_failure_shape() {
    let not_found = json!({"ok": false, "outcome": "not_sent",
        "error": {"code": "wait_timeout", "message": "label=\"x\" did not appear within 5000 ms", "hint": "read it"},
        "screen_summary": {"labels": ["a"]}, "candidates": []});
    let mut fake = Fake::default().answer("tap", not_found);
    let steps = json!([{"key": "return"}, {"tap": "{{today.year}}", "hint": "look at the phone"}]);
    let e = go(&mut fake, steps).await.unwrap_err();
    assert_eq!(e.code, "step_failed");
    assert_eq!(e.message, "step 2 (tap) failed: label=\"x\" did not appear within 5000 ms");
    assert_eq!(e.outcome, Outcome::Unknown, "the first step already sent input");
    assert_eq!(e.hint, Some(format!("look at the phone {}", crate::reply::may_have_gone_out())));
    assert_eq!(e.extra["failed_step"]["step"], json!({"tap": "{{today.year}}", "hint": "look at the phone"}));
    assert_eq!(e.extra["failed_step"]["index"], 2);
    assert_eq!(e.extra["reason"]["code"], "wait_timeout");
    assert_eq!(e.extra["screen_summary"]["labels"], json!(["a"]));
    assert_eq!(e.extra["steps"].as_array().unwrap().len(), 1);
    assert_eq!(e.extra["inputs_sent"], 1);
    assert_eq!(e.extra["candidates"], json!([]));

    // A shape error: kind `?`, no inputs_sent.
    let e = go(&mut Fake::default(), json!([{"fly": "away"}])).await.unwrap_err();
    assert!(e.message.starts_with("step 1 (?) failed: unknown step kind `fly`"));
    assert!(!e.extra.contains_key("inputs_sent"));

    let e = go(&mut Fake::default(), json!({"tap": "a"})).await.unwrap_err();
    assert_eq!(e.message, "batch needs a JSON array of steps");
}

#[tokio::test]
async fn missing_tap_after_input_keeps_selector_hint_and_warns_once() {
    let selector = "Scroll until Settings is visible.";
    let combined = format!("{selector} {}", crate::reply::may_have_gone_out());
    for hint in [selector, &combined] {
        let missing = Fail::not_sent("not_found", "no element matches Settings").hint(hint);
        let mut fake = Fake::default().answer("tap", missing.to_json(0));
        let e = go(&mut fake, json!([{"key": "return"}, {"tap": "Settings"}])).await.unwrap_err();
        assert_eq!(e.outcome, Outcome::Unknown);
        assert_eq!(e.extra["inputs_sent"], 1);
        assert_eq!(e.hint.as_deref(), Some(combined.as_str()));
    }
}

#[tokio::test]
async fn batch_kinds_send_the_right_calls() {
    let mut fake = Fake::default()
        .answer("launch", json!({"ok": true, "outcome": "done", "foreground": true, "pid": 3, "bundle_id": "a.b"}))
        .answer("read_field", json!({"ok": true, "outcome": "done", "value": "27.0.1"}))
        .answer("read_list", json!({"ok": true, "outcome": "done", "rows": [{"label": "x"}], "count": 1, "scrolls": 0, "ended": "end_of_list"}))
        .answer("type", json!({"ok": true, "outcome": "done", "sent": true, "warning": null}));
    fake.front = Some((vec![3], vec!["설정".into()]));
    let steps = json!([
        {"launch": "a.b"},
        {"wait_for": {"selector": "일반", "timeout_ms": 100, "extra": 1}},
        {"tap": "100,200"},
        {"tap": {"selector": "일반", "settle": false, "ignored": 1}},
        {"tap": ["일반", "1,2", {"x": 1, "y": 2}]},
        {"assert": "일반"},
        {"scroll_until": {"selector": "개발자", "max": 3}},
        {"read_field": {"name": "ver", "selector": "iOS 버전"}},
        {"read_list": {"row": "role=text"}},
        {"type": {"text": "a", "submit": true}},
        {"swipe": "up"},
        {"button": "home"},
        {"sleep": 1}
    ]);
    let r = go(&mut fake, steps).await.unwrap();
    let sent: Vec<(String, Value)> = fake.sent.clone();
    assert_eq!(sent[0], ("launch".into(), json!({"app": "a.b"})));
    assert_eq!(sent[1], ("wait_for".into(), json!({"selector": "일반", "timeout_ms": 100})));
    assert_eq!(sent[2], ("tap".into(), json!({"target": {"label": "100,200"}})));
    assert_eq!(sent[3], ("tap".into(), json!({"settle": false, "target": "일반"})));
    assert_eq!(sent[4], ("tap".into(), json!({"target": ["일반", "1,2", {"x": 1, "y": 2}]})));
    assert_eq!(sent[5], ("wait_for".into(), json!({"selector": "일반", "timeout_ms": 1500})));
    assert_eq!(sent[6], ("scroll".into(), json!({"direction": "down", "until": "개발자", "max": 3})));
    assert_eq!(sent[7], ("read_field".into(), json!({"selector": "iOS 버전"})));
    assert_eq!(sent[8], ("read_list".into(), json!({"row": "role=text"})));
    assert_eq!(sent[11], ("button".into(), json!({"button": "home"})));
    assert_eq!(r["outputs"], json!({"ver": "27.0.1", "rows": [{"label": "x"}]}));
    assert_eq!(r["steps"][0]["pid"], 3);
    assert_eq!(
        r["steps"][7],
        json!({"index": 8, "kind": "read_field", "ok": true,
        "elapsed_ms": r["steps"][7]["elapsed_ms"], "name": "ver", "value": "27.0.1"})
    );
    assert!(r["steps"][9].as_object().unwrap().contains_key("warning"));
    assert_eq!(r["steps"].as_array().unwrap().len(), 13);
}

// Real case: an agent sends a list of steps and a later one is misspelled or
// does not find its element after an earlier tap went out.
#[tokio::test]
async fn batch_is_not_sent_only_before_any_input() {
    let missing = json!({"ok": false, "outcome": "not_sent", "error": {"code": "not_found", "message": "no element"}});
    let searched = json!({"ok": false, "outcome": "done", "error": {"code": "not_found", "message": "no element"}});
    for (steps, outcome, sent) in [
        (json!([{"wait_for": "a"}, {"fly": "away"}]), Outcome::NotSent, None),
        (json!([{"key": "return"}, {"fly": "away"}]), Outcome::Unknown, Some(1)),
        (json!([{"scroll_until": {"selector": "a", "max": 1}}]), Outcome::Unknown, Some(1)),
        (json!([{"key": "return"}, {"swipe": "up"}, {"read_field": {"selector": "a"}}]), Outcome::Unknown, Some(2)),
    ] {
        let mut fake = Fake::default().answer("read_field", missing.clone()).answer("scroll", searched.clone());
        let e = go(&mut fake, steps.clone()).await.unwrap_err();
        assert_eq!((e.outcome, e.extra.get("inputs_sent").and_then(Value::as_u64)), (outcome, sent), "{steps}");
        assert_eq!(e.hint.is_some(), outcome == Outcome::Unknown, "{steps}");
    }
}

#[tokio::test]
async fn batch_assert_and_launch_failures() {
    let timeout = json!({"ok": false, "outcome": "not_sent",
        "error": {"code": "wait_timeout", "message": "label=\"설정\" did not appear within 1500 ms"}});
    let mut fake = Fake::default().answer("wait_for", timeout);
    let e = go(&mut fake, json!([{"assert": "설정"}])).await.unwrap_err();
    assert_eq!(e.extra["reason"], json!({"code": "assert_failed", "message": "expected label=\"설정\" on screen"}));
    assert_eq!(e.outcome, Outcome::NotSent);

    let mut fake = Fake::default().answer("launch", json!({"ok": true, "outcome": "done", "foreground": false}));
    let e = go(&mut fake, json!([{"launch": {"app": "a.b"}}])).await.unwrap_err();
    assert_eq!(e.extra["reason"]["code"], "launch_not_verified");
    assert_eq!(e.extra["reason"]["message"], "a.b was launched but is not in front");
    assert_eq!(e.outcome, Outcome::Unknown);
    assert_eq!(e.extra["inputs_sent"], 1);

    let e = go(&mut Fake::default(), json!([{"launch": {"app": "a", "wait": 1}}])).await.unwrap_err();
    assert_eq!(e.extra["reason"]["code"], "invalid_argument");
    for (step, msg) in [
        (json!({"key": 1}), "key needs a name"),
        (json!({"button": {}}), "button needs a name"),
        (json!({"sleep": -1}), "sleep needs milliseconds"),
        (json!({"read_field": "x"}), "read_field needs `selector`"),
        (json!({"read_list": "x"}), "read_list needs `row`"),
    ] {
        let e = go(&mut Fake::default(), json!([step])).await.unwrap_err();
        assert_eq!(e.extra["reason"]["message"], msg);
    }
}

#[tokio::test]
async fn batch_front_app_check() {
    let mut fake =
        Fake::default().answer("launch", json!({"ok": true, "outcome": "done", "foreground": true, "pid": 3}));
    fake.front = Some((vec![4], vec!["메시지".into()]));
    // wait_for is not checked; the end check catches it.
    let e = go(&mut fake, json!([{"launch": "a.b"}, {"wait_for": "x"}])).await.unwrap_err();
    assert_eq!(e.message, "step 2 (end) failed: another app came to the front: 메시지");
    assert_eq!(e.extra["failed_step"]["step"], Value::Null);
    assert_eq!(e.extra["reason"]["code"], "unexpected_app");

    let mut fake =
        Fake::default().answer("launch", json!({"ok": true, "outcome": "done", "foreground": true, "pid": 3}));
    fake.front = Some((vec![4], vec!["메시지".into()]));
    let e = go(&mut fake, json!([{"launch": "a.b"}, {"tap": "x"}])).await.unwrap_err();
    assert!(e.message.starts_with("step 2 (tap) failed: another app"));
    assert_eq!(fake.names(), ["launch"]);
}
