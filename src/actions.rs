//! The single-action commands (scripting.md §4, §6; mcp.md): what each one
//! reads, where its input lands, how it watches the screen afterwards and
//! the success fields it answers with. Every gesture goes through
//! `Session::press`, every key and launch through the session's gated
//! `send_keys` and `launch_app`.
//!
//! Each returns its success fields only; the daemon adds `ok`, `outcome`
//! and `elapsed_ms`.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::codes;
use crate::ctx::Ctx;
use crate::env::reuse;
use crate::i18n::t;
use crate::model::display::Canvas;
use crate::model::link::{Fresh, Reading};
use crate::model::tree::{BuildOptions, Screen};
use crate::reply::Fields;
use crate::reply::{Fail, Outcome, Res};

mod apps;
mod motion;
pub(crate) use motion::scroll_drag;
mod press;
mod read;
mod tap;
mod wait;

#[cfg(test)]
mod tests;

pub use apps::{apps, launch};
pub use motion::{pinch, scroll, swipe};
pub use press::{button, key};
pub use read::{find, read};
pub use tap::{tap, tap_scripted};
pub use wait::{read_field, wait_for};

/// The note on input sent while the screen could not be read (exact).
pub const UNREAD_NOTE: &str = "the screen could not be read; sent on the last known screen size, not verified";

/// The note on a tap after which no reading came back (exact).
pub const NO_READING_NOTE: &str = "the tap was sent but no reading came back to compare";

// ---- arguments ----

// The keys each command takes; the registry's table lists them from here.
pub const READ_ARGS: &[&str] = &["app", "all", "full", "raw", "max_age_ms"];
pub const FIND_ARGS: &[&str] = &["selector", "all"];
pub const TAP_ARGS: &[&str] = &["target", "long_ms", "double", "no_wait"];
/// Keys a script's or a batch's `tap` takes besides `TAP_ARGS`.
pub const TAP_SCRIPT_ARGS: &[&str] = &["timeout_ms", "settle"];
pub const SWIPE_ARGS: &[&str] = &["direction", "from", "to", "duration_ms", "drag"];
pub const PINCH_ARGS: &[&str] = &["direction", "scale", "rotate", "at", "duration_ms"];
pub const SCROLL_ARGS: &[&str] = &["direction", "until", "max"];
pub const KEY_ARGS: &[&str] = &["key"];
pub const BUTTON_ARGS: &[&str] = &["button"];
pub const LAUNCH_ARGS: &[&str] = &["app", "restart", "arguments", "environment"];

/// The arguments as a map; keys not in `allowed` and a non-object are
/// refused. `null` counts as no arguments.
pub(crate) fn strict(cmd: &str, args: &Value, allowed: &[&str]) -> Res<Map<String, Value>> {
    let m = match args {
        Value::Null => Map::new(),
        Value::Object(m) => m.clone(),
        _ => return Err(Fail::invalid(format!("{cmd} takes a map of arguments"))),
    };
    if let Some(k) = m.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(Fail::invalid(format!("{cmd} does not take `{k}`")));
    }
    Ok(m)
}

/// The arguments as a map, unknown keys kept (wait_for, read_field).
pub(crate) fn loose(cmd: &str, args: &Value) -> Res<Map<String, Value>> {
    match args {
        Value::Null => Ok(Map::new()),
        Value::Object(m) => Ok(m.clone()),
        _ => Err(Fail::invalid(format!("{cmd} takes a map of arguments"))),
    }
}

/// A key's value; `null` counts as absent.
pub(crate) fn get<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    m.get(key).filter(|v| !v.is_null())
}

pub(crate) fn flag(m: &Map<String, Value>, key: &str) -> Res<bool> {
    match get(m, key) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(Fail::invalid(format!("`{key}` takes true or false"))),
    }
}

pub(crate) fn text<'a>(m: &'a Map<String, Value>, key: &str) -> Res<Option<&'a str>> {
    match get(m, key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(Fail::invalid(format!("`{key}` takes text"))),
    }
}

/// A whole number of zero or more (a float with no fraction counts).
pub(crate) fn whole(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0 && f.fract() == 0.0).map(|f| f as u64))
}

pub(crate) fn uint(m: &Map<String, Value>, key: &str) -> Res<Option<u64>> {
    match get(m, key) {
        None => Ok(None),
        Some(v) => whole(v).map(Some).ok_or_else(|| Fail::invalid(format!("`{key}` takes a whole number"))),
    }
}

// ---- readings ----

/// A reading no older than the reuse window.
pub(crate) async fn recent(ctx: &mut Ctx, full: bool) -> Res<Reading> {
    ctx.session.reading(Fresh::MaxAge(reuse()), full, BuildOptions::default()).await
}

/// A reading asked of the phone now.
pub(crate) async fn fresh(ctx: &mut Ctx, full: bool) -> Res<Reading> {
    ctx.session.reading(Fresh::Force, full, BuildOptions::default()).await
}

/// On a phone with several displays, points from a reading that could not
/// tell its display are not sent (media.md §3.5).
pub(crate) fn check_display(ctx: &Ctx, screen: &Screen) -> Res<()> {
    if ctx.session.several_displays() && screen.display.is_none() {
        let why = screen.display_unknown.clone().unwrap_or_else(|| "the reading did not say".into());
        return Err(Fail::not_sent(codes::DISPLAY_UNKNOWN, format!("the display in use is not known: {why}")).hint(t(
            "이 폰은 화면이 둘인데 지금 쓰는 화면을 알 수 없습니다. 폰을 접거나 펴는 중일 수 있으니 잠시 뒤 다시 시도하세요.",
            "This phone has two displays and ifa could not tell which one is in use. The phone may be folding or unfolding; wait a moment and try again.",
        )));
    }
    Ok(())
}

/// Where input may still go when a reading failed (§4.10): the reading
/// timed out on a phone not known to be locked, and a size is known.
pub(crate) fn blind_canvas(ctx: &Ctx, err: &Fail) -> Option<Canvas> {
    if err.code != codes::AX_TIMEOUT || err.extra.get("phone_locked") == Some(&Value::Bool(true)) {
        return None;
    }
    ctx.session.last_canvas()
}

/// A screen of only a size, to check points against when nothing could be read.
pub(crate) fn sized(canvas: &Canvas) -> Screen {
    Screen { width: canvas.size.0, height: canvas.size.1, display: canvas.display.clone(), ..Screen::default() }
}

/// Whether two screens differ (§ terms: signature).
pub(crate) fn changed(before: &Screen, after: &Screen) -> bool {
    before.signature() != after.signature()
}

// ---- watching the screen after input ----

/// One reading asked now; with `unasked` (the phone sends readings of its
/// own), repeated until two agree, up to 2 extra.
async fn trusted(ctx: &mut Ctx, unasked: bool) -> Option<Reading> {
    let mut cur = fresh(ctx, false).await.ok()?;
    if unasked {
        for _ in 0..2 {
            let Ok(next) = fresh(ctx, false).await else { break };
            let agree = !changed(&cur.screen, &next.screen);
            cur = next;
            if agree {
                break;
            }
        }
    }
    Some(cur)
}

/// After a tap (§4.3): 480 ms, then read until the screen differs (up to
/// 2.5 s from `began`), then until two readings agree (up to 5 s).
pub(crate) async fn after_tap(
    ctx: &mut Ctx,
    began: Instant,
    before: &Screen,
    no_wait: bool,
    unasked: bool,
) -> Option<Reading> {
    tokio::time::sleep(Duration::from_millis(480)).await;
    let mut cur = trusted(ctx, unasked).await?;
    if no_wait {
        return Some(cur);
    }
    while !changed(before, &cur.screen) && began.elapsed() < Duration::from_millis(2500) {
        match trusted(ctx, unasked).await {
            Some(next) => cur = next,
            None => return Some(cur),
        }
    }
    if changed(before, &cur.screen) {
        while began.elapsed() < Duration::from_secs(5) {
            let Some(next) = trusted(ctx, unasked).await else { break };
            let agree = !changed(&cur.screen, &next.screen);
            cur = next;
            if agree {
                break;
            }
        }
    }
    Some(cur)
}

/// One reading `delay` after now; then up to `extra` more, `gap` apart,
/// until two agree.
pub(crate) async fn after(ctx: &mut Ctx, delay: u64, extra: usize, gap: u64) -> Option<Reading> {
    tokio::time::sleep(Duration::from_millis(delay)).await;
    let mut cur = fresh(ctx, false).await.ok()?;
    for _ in 0..extra {
        tokio::time::sleep(Duration::from_millis(gap)).await;
        let Ok(next) = fresh(ctx, false).await else { break };
        let agree = !changed(&cur.screen, &next.screen);
        cur = next;
        if agree {
            break;
        }
    }
    Some(cur)
}

/// `sent`, `verified`, `screen_changed` of an input.
pub(crate) fn sent_fields(before: &Screen, after: Option<&Reading>) -> Fields {
    let mut f = Fields::new();
    f.insert("sent".into(), json!(true));
    f.insert("verified".into(), json!(after.is_some()));
    f.insert("screen_changed".into(), json!(after.is_some_and(|a| changed(before, &a.screen))));
    f
}

/// The fields of input sent blind (§4.10).
pub(crate) fn blind_fields() -> Fields {
    let mut f = Fields::new();
    f.insert("sent".into(), json!(true));
    f.insert("verified".into(), json!(false));
    f.insert("screen_changed".into(), json!(false));
    f.insert("note".into(), json!(UNREAD_NOTE));
    f
}

/// `app_changed` and `app` when the front app after is not among the apps before.
pub(crate) fn app_change(before: &Screen, after: &Screen, f: &mut Fields) {
    if let Some(front) = after.apps.first()
        && !before.apps.iter().any(|a| a.pid == front.pid)
    {
        f.insert("app_changed".into(), json!(true));
        f.insert("app".into(), json!({"name": front.name, "pid": front.pid}));
    }
}

/// `screen`, `apps`, `count`, `seq`, `elements` of a reading (as `read`).
pub(crate) fn screen_fields(r: &Reading) -> Fields {
    let s = &r.screen;
    let mut f = Fields::new();
    f.insert("screen".into(), s.size_json());
    f.insert("apps".into(), json!(s.apps));
    f.insert("count".into(), json!(s.elements.len()));
    f.insert("seq".into(), json!(r.seq));
    f.insert("elements".into(), json!(s.elements));
    f
}

/// The hint for a failure after input may have gone out.
pub(crate) fn may_have_gone_out() -> String {
    t(
        "입력이 나갔을 수 있습니다. 다시 보내지 말고 `ifa read`로 화면을 확인하세요.",
        "The input may have gone out. Do not resend; check the screen with `ifa read`.",
    )
}

/// A failure after some input already went out: outcome `unknown`.
pub(crate) fn partway(f: Fail) -> Fail {
    if f.outcome == Outcome::NotSent && f.code != codes::INVALID_ARGUMENT {
        let hinted = f.hint.is_some();
        let f = f.outcome(Outcome::Unknown);
        if hinted { f } else { f.hint(may_have_gone_out()) }
    } else {
        f
    }
}
