//! Waiting for an element, letting a target settle, reading one field
//! (scripting.md §6.1, §6.2).

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::{fresh, get, loose, recent, whole};
use crate::ax::build::frame_of;
use crate::ctx::Ctx;
use crate::model::tree::{Element, Rect};
use crate::reply::{Fail, Fields, Res};
use crate::selector::{Selector, take_regex, take_text};

/// The first target of `sel`, reading until it shows or `timeout_ms` passed.
pub(super) async fn wait(ctx: &mut Ctx, sel: &Selector, timeout_ms: u64) -> Res<Element> {
    let full = sel.needs_ids();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut r = recent(ctx, full).await?;
    loop {
        if let Some(el) = sel.targets(&r.screen).first() {
            return Ok((*el).clone());
        }
        if Instant::now() >= deadline {
            let d = sel.describe();
            return Err(Fail::not_sent(
                crate::codes::WAIT_TIMEOUT,
                format!("{d} did not appear within {timeout_ms} ms"),
            )
            .with("selector", d)
            .with("screen_summary", r.screen.summary(12)));
        }
        r = fresh(ctx, full).await?;
    }
}

/// `timeout_ms` as a non-negative integer; anything else means the default.
fn timeout(m: &serde_json::Map<String, Value>, default: u64) -> u64 {
    get(m, "timeout_ms").and_then(whole).unwrap_or(default)
}

fn selector(m: &serde_json::Map<String, Value>, needs: &str) -> Res<Selector> {
    match get(m, "selector") {
        Some(v) => Selector::from_value(v),
        None => Err(Fail::invalid(needs.to_string())),
    }
}

pub async fn wait_for(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = loose("wait_for", &args)?;
    let sel = selector(&m, "wait_for needs `selector`")?;
    let el = wait(ctx, &sel, timeout(&m, 8000)).await?;
    let mut f = Fields::new();
    f.insert("element".into(), el.brief());
    Ok(f)
}

fn rounded(f: &Rect) -> [i64; 4] {
    [f.x.round() as i64, f.y.round() as i64, f.w.round() as i64, f.h.round() as i64]
}

/// Let a selector's one target hold still before a tap (§6.2). Never fails:
/// after the tries the tap goes ahead anyway.
pub(super) async fn settle(ctx: &mut Ctx, sel: &Selector) {
    let full = sel.needs_ids();
    let Ok(r) = recent(ctx, full).await else { return };
    let targets = sel.targets(&r.screen);
    if let [only] = targets.as_slice()
        && let Some(initial) = only.frame.as_ref()
        && let Some(key) = only.key
    {
        let mut last: Option<[i64; 4]> = None;
        for i in 0..8 {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            let answer = ctx.session.attribute(key, 21, Duration::from_secs(1)).await;
            let frame = match answer {
                Ok(Some(v)) => frame_of(Some(&v)).filter(|f| f.w > 0.0 && f.h > 0.0),
                _ => None,
            };
            let Some(frame) = frame else { break };
            let now = rounded(&frame);
            if last == Some(now) {
                // Attribute answers leave the cached hierarchy at its original position.
                if now != rounded(initial) {
                    ctx.session.invalidate_readings();
                }
                return;
            }
            last = Some(now);
        }
    }
    let mut last: Option<[i64; 4]> = None;
    for _ in 0..4 {
        let Ok(r) = fresh(ctx, full).await else { return };
        let targets = sel.targets(&r.screen);
        let now = match targets.as_slice() {
            [only] => only.frame.as_ref().map(rounded),
            _ => None,
        };
        if now.is_some() && now == last {
            return;
        }
        last = now;
    }
}

pub async fn read_field(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = loose("read_field", &args)?;
    let sel = selector(&m, "read_field needs `selector`")?;
    let take = match get(&m, "take") {
        None => "value".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(Fail::invalid("`take` takes text")),
    };
    let regex = match get(&m, "regex") {
        None => None,
        Some(Value::String(s)) => Some(take_regex(s)?),
        Some(_) => return Err(Fail::invalid("`regex` takes text")),
    };
    wait(ctx, &sel, timeout(&m, 5000)).await?;
    let full = sel.needs_ids();
    let r = recent(ctx, full).await?;
    let el = sel.one(&r.screen)?.clone();
    let mut text = take_text(&el, &take, regex.as_ref());
    for _ in 0..2 {
        let again = fresh(ctx, full).await?;
        let now = sel.one(&again.screen).ok().and_then(|e| take_text(e, &take, regex.as_ref()));
        let same = now == text;
        text = now;
        if same {
            break;
        }
    }
    let Some(value) = text else {
        return Err(Fail::not_sent(crate::codes::NO_VALUE, format!("{} has no {take} to read", sel.describe()))
            .with("element", el.brief()));
    };
    let mut f = Fields::new();
    f.insert("value".into(), json!(value));
    f.insert("element".into(), el.brief());
    Ok(f)
}
