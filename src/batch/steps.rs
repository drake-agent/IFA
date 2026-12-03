//! One batch step: its shape (§2.1), substitution and `when` (§2.2), and
//! what each kind sends (§2.3).
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::actions::strict;
use crate::registry::{STEPS, StepKind, args_of, step_kind};
use crate::reply::Fields;
use crate::reply::{Fail, Res};
use crate::script::Calls;

/// A step whose shape is right.
#[derive(Debug)]
pub(super) struct Step {
    pub kind: &'static str,
    pub rules: &'static StepKind,
    pub body: Value,
    pub when: Option<String>,
}

/// A shape error, with the kind when it was already known.
pub(super) struct Bad {
    pub kind: Option<&'static str>,
    pub fail: Fail,
}

/// The step's `hint`, when it is text (used even when the rest is wrong).
pub(super) fn hint_of(step: &Value) -> Option<String> {
    step.get("hint").and_then(Value::as_str).map(str::to_string)
}

pub(super) fn parse(step: &Value) -> Result<Step, Bad> {
    let bad = |kind, msg: &str| Bad { kind, fail: Fail::invalid(msg) };
    let Some(map) = step.as_object() else {
        return Err(bad(None, "a step is a map like `tap: {...}`"));
    };
    if map.get("when").is_some_and(|w| !w.is_string()) {
        return Err(bad(None, "`when` must be text"));
    }
    if map.get("hint").is_some_and(|h| !h.is_string()) {
        return Err(bad(None, "`hint` must be text"));
    }
    let kinds: Vec<&String> = map.keys().filter(|k| !matches!(k.as_str(), "when" | "hint")).collect();
    let name = match kinds.as_slice() {
        [] => return Err(bad(None, "a step needs a kind")),
        [one] => one.as_str(),
        _ => return Err(bad(None, "a step has exactly one kind (plus optional `when`, `hint`)")),
    };
    let Some(rules) = step_kind(name) else {
        let kinds: Vec<&str> = STEPS.iter().map(|s| s.kind).collect();
        let msg = format!("unknown step kind `{name}` ({})", kinds.join(", "));
        return Err(bad(None, &msg));
    };
    let kind = rules.kind;
    let when = map.get("when").and_then(Value::as_str).map(str::to_string);
    if let Some(w) = &when
        && !w.contains("==")
        && !w.contains("!=")
    {
        return Err(bad(Some(kind), "`when` must be `a == b` or `a != b`"));
    }
    Ok(Step { kind, rules, body: map[name].clone(), when })
}

/// `a == b` / `a != b`, both sides trimmed, compared as text.
pub(super) fn when_holds(expr: &str) -> bool {
    let (left, right, equal) = match expr.find("!=") {
        Some(i) => (&expr[..i], &expr[i + 2..], false),
        None => match expr.find("==") {
            Some(i) => (&expr[..i], &expr[i + 2..], true),
            None => return false,
        },
    };
    (left.trim() == right.trim()) == equal
}

fn date_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\{\{\s*(?:today|ago\.([0-9]{1,4}))\.(year|month|day)\s*\}\}").expect("valid pattern")
    })
}

/// Rewrite `{{today.*}}` and `{{ago.N.*}}` in one string.
pub(super) fn substitute_text(text: &str, today: crate::clock::Date) -> String {
    date_pattern()
        .replace_all(text, |c: &regex::Captures| {
            let back: i64 = c.get(1).map_or(0, |m| m.as_str().parse().unwrap_or(0));
            let d = today.minus_days(back);
            match &c[2] {
                "year" => d.year.to_string(),
                "month" => d.month.to_string(),
                _ => d.day.to_string(),
            }
        })
        .into_owned()
}

/// Every string inside a step, rewritten.
pub(super) fn substitute(v: &Value, today: crate::clock::Date) -> Value {
    let mut out = v.clone();
    let mut stack = vec![&mut out];
    while let Some(node) = stack.pop() {
        match node {
            Value::String(s) => *s = substitute_text(s, today),
            Value::Array(a) => stack.extend(a.iter_mut()),
            Value::Object(m) => stack.extend(m.values_mut()),
            _ => {}
        }
    }
    out
}

/// What a step leaves: its record fields, and an output to set.
#[derive(Default)]
pub(super) struct Done {
    pub fields: Fields,
    pub output: Option<(String, Value)>,
    pub launched_pid: Option<i64>,
}

/// A string as `{key: string}`, an object checked against the argument keys
/// of the command of the same name.
fn shaped(kind: &str, body: &Value, key: &str) -> Res<Value> {
    match body {
        Value::String(s) => Ok(json!({ key: s })),
        Value::Object(_) => strict(kind, body, args_of(kind)).map(Value::Object),
        _ => Err(Fail::invalid(format!("{kind} takes text or a map"))),
    }
}

/// `(selector, the rest)` for kinds whose body is a selector or `{selector, …}`.
fn selector_body(body: &Value) -> (Value, Map<String, Value>) {
    match body {
        Value::Object(m) if m.contains_key("selector") => {
            let mut rest = m.clone();
            let sel = rest.remove("selector").unwrap_or(Value::Null);
            (sel, rest)
        }
        other => (other.clone(), Map::new()),
    }
}

/// One call; the success fields without the envelope keys.
async fn call(calls: &mut dyn Calls, cmd: &str, args: Value) -> Res<Fields> {
    let v = calls.call(cmd, args).await;
    if let Some(f) = Fail::from_json(&v) {
        return Err(f);
    }
    let mut fields = match v {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for k in ["ok", "outcome", "elapsed_ms"] {
        fields.remove(k);
    }
    Ok(fields)
}

fn pick(from: &Fields, keys: &[&str]) -> Fields {
    keys.iter().filter_map(|k| from.get(*k).map(|v| (k.to_string(), v.clone()))).collect()
}

/// `"x,y"` in a batch tap is a label, never a point.
fn point_like(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*-?[0-9.]+\s*,\s*-?[0-9.]+\s*$").expect("valid pattern")).is_match(s)
}

pub(super) async fn run(step: &Step, calls: &mut dyn Calls) -> Res<Done> {
    let body = &step.body;
    let mut done = Done::default();
    done.fields = match step.kind {
        "launch" => {
            let args = shaped("launch", body, "app")?;
            let app = args.get("app").and_then(Value::as_str).filter(|a| !a.is_empty()).map(str::to_string);
            let Some(app) = app else { return Err(Fail::invalid("launch needs `app`")) };
            let r = call(calls, "launch", args).await?;
            if r.get("foreground") != Some(&Value::Bool(true)) {
                let mut f =
                    Fail::unknown(crate::codes::LAUNCH_NOT_VERIFIED, format!("{app} was launched but is not in front"));
                f.extra = r;
                return Err(f);
            }
            done.launched_pid = r.get("pid").and_then(Value::as_i64);
            pick(&r, &["bundle_id", "pid"])
        }
        "wait_for" => {
            let (selector, rest) = selector_body(body);
            let mut args = json!({ "selector": selector });
            if let Some(t) = rest.get("timeout_ms") {
                args["timeout_ms"] = t.clone();
            }
            pick(&call(calls, "wait_for", args).await?, &["element"])
        }
        "assert" => {
            let (selector, _) = selector_body(body);
            let args = json!({ "selector": selector.clone(), "timeout_ms": 1500 });
            match call(calls, "wait_for", args).await {
                Ok(r) => pick(&r, &["element"]),
                Err(f) if f.code == crate::codes::WAIT_TIMEOUT => {
                    let what = describe(&f, &selector);
                    let mut out = Fail::not_sent(crate::codes::ASSERT_FAILED, format!("expected {what} on screen"));
                    out.hint = f.hint;
                    out.extra = f.extra;
                    return Err(out);
                }
                Err(f) => return Err(f),
            }
        }
        "tap" => tap(body, calls).await?,
        "type" => {
            let args = shaped("type", body, "text")?;
            call(calls, "type", args).await?
        }
        "swipe" => {
            let args = shaped("swipe", body, "direction")?;
            pick(&call(calls, "swipe", args).await?, &["screen_changed"])
        }
        "pinch" => {
            let args = shaped("pinch", body, "direction")?;
            pick(&call(calls, "pinch", args).await?, &["screen_changed"])
        }
        "scroll_until" => {
            let (selector, rest) = selector_body(body);
            let direction = rest.get("direction").cloned().unwrap_or_else(|| json!("down"));
            let mut args = json!({ "direction": direction, "until": selector });
            if let Some(m) = rest.get("max") {
                args["max"] = m.clone();
            }
            pick(&call(calls, "scroll", args).await?, &["scrolls", "element"])
        }
        "read_field" => {
            let (name, args) = named(body, "value", "read_field needs `selector`")?;
            let r = call(calls, "read_field", args).await?;
            let value = r.get("value").cloned().unwrap_or(Value::Null);
            done.output = Some((name.clone(), value.clone()));
            Fields::from_iter([("name".to_string(), json!(name)), ("value".to_string(), value)])
        }
        "read_list" => {
            let (name, args) = named(body, "rows", "read_list needs `row`")?;
            let r = call(calls, "read_list", args).await?;
            done.output = Some((name.clone(), r.get("rows").cloned().unwrap_or_else(|| json!([]))));
            let mut f = Fields::from_iter([("name".to_string(), json!(name))]);
            f.extend(pick(&r, &["count", "scrolls", "ended"]));
            f
        }
        "button" => press(step.kind, body, calls).await?,
        "key" => press(step.kind, body, calls).await?,
        "sleep" => {
            let Some(ms) = body.as_u64() else { return Err(Fail::invalid("sleep needs milliseconds")) };
            tokio::time::sleep(std::time::Duration::from_millis(ms.min(60_000))).await;
            Fields::new()
        }
        other => return Err(Fail::invalid(format!("unknown step kind `{other}`"))),
    };
    Ok(done)
}

/// `button` and `key`: a name string, sent as `{<kind>: name}`.
async fn press(kind: &str, body: &Value, calls: &mut dyn Calls) -> Res<Fields> {
    let Some(name) = body.as_str() else {
        return Err(Fail::invalid(format!("{kind} needs a name")));
    };
    let r = call(calls, kind, json!({ kind: name })).await?;
    Ok(pick(&r, &["screen_changed"]))
}

async fn tap(body: &Value, calls: &mut dyn Calls) -> Res<Fields> {
    let args = match body {
        Value::Array(_) => {
            let r = call(calls, "tap", json!({ "target": body })).await?;
            return Ok(pick(&r, &["screen_changed", "taps"]));
        }
        Value::String(s) if point_like(s) => json!({ "target": { "label": s.trim() } }),
        Value::Object(m) if m.contains_key("selector") => {
            let mut args = pick(m, &["timeout_ms", "settle", "long_ms", "double", "no_wait"]);
            let target = match &m["selector"] {
                Value::String(s) if point_like(s) => json!({ "label": s.trim() }),
                other => other.clone(),
            };
            args.insert("target".into(), target);
            Value::Object(args)
        }
        other => json!({ "target": other }),
    };
    let r = call(calls, "tap", args).await?;
    Ok(pick(&r, &["screen_changed", "element"]))
}

/// A `{name, …}` body: the output name and the call's arguments.
fn named(body: &Value, default: &str, needs: &str) -> Res<(String, Value)> {
    let Some(m) = body.as_object() else { return Err(Fail::invalid(needs)) };
    let mut args = m.clone();
    let name = match args.remove("name") {
        Some(Value::String(s)) => s,
        _ => default.to_string(),
    };
    Ok((name, Value::Object(args)))
}

/// The selector as the failure described it.
fn describe(f: &Fail, selector: &Value) -> String {
    if let Some(s) = f.extra.get("selector").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(i) = f.message.find(" did not appear within") {
        return f.message[..i].to_string();
    }
    match selector {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
