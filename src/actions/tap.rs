//! Tap, a list of taps, and the script tap that waits and settles first
//! (scripting.md §4.2–§4.4, §1.2).

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::{
    NO_READING_NOTE, TAP_ARGS, TAP_SCRIPT_ARGS, after, after_tap, app_change, blind_canvas, blind_fields,
    check_display, flag, fresh, get, recent, screen_fields, sent_fields, sized, strict, wait, whole,
};
use crate::ax::build::frame_of;
use crate::ax::dump::element_key_json;
use crate::ctx::Ctx;
use crate::env::reuse;
use crate::geometry::{check_point, check_screen, round1, touch_point};
use crate::i18n::t;
use crate::model::display::{Canvas, Space};
use crate::model::gesture::Gesture;
use crate::model::link::Reading;
use crate::model::tree::{Element, Screen};
use crate::reply::Fields;
use crate::reply::{Fail, Outcome, Res};
use crate::selector::Target;

/// How a tap presses.
#[derive(Debug, Clone, Copy, Default)]
struct Press {
    long_ms: Option<u64>,
    double: bool,
    no_wait: bool,
}

fn press_opts(m: &Map<String, Value>) -> Res<Press> {
    let double = flag(m, "double")?;
    let long_ms = match get(m, "long_ms") {
        None => None,
        Some(v) => match whole(v) {
            Some(ms) if (1..=60_000).contains(&ms) => Some(ms),
            _ => return Err(Fail::invalid("--long must be 1..60000 ms")),
        },
    };
    if double && long_ms.is_some() {
        return Err(Fail::invalid("--double and --long cannot be combined"));
    }
    Ok(Press { long_ms, double, no_wait: flag(m, "no_wait")? })
}

/// One target or a list of them.
enum Goal {
    One(Target),
    List(Vec<Target>),
}

fn goal(m: &Map<String, Value>) -> Res<Goal> {
    match get(m, "target") {
        None => Err(Fail::invalid("tap needs `target`")),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err(Fail::invalid("the tap list is empty"));
            }
            Ok(Goal::List(items.iter().map(Target::from_value).collect::<Res<_>>()?))
        }
        Some(v) => Ok(Goal::One(Target::from_value(v)?)),
    }
}

fn needs_ids(t: &Target) -> bool {
    matches!(t, Target::Select(s) if s.needs_ids())
}

/// Where a target is touched on `screen`: the canvas, the point, and the
/// element (brief) it names or lies over.
struct Spot {
    on: Canvas,
    at: (f64, f64),
    element: Option<Value>,
}

fn spot(ctx: &Ctx, screen: &Screen, target: &Target) -> Res<Spot> {
    check_screen(screen)?;
    check_display(ctx, screen)?;
    match target {
        Target::Point(x, y) => {
            let at = check_point(screen, (*x, *y))?;
            Ok(Spot { on: screen.canvas(Space::Screen), at, element: screen.element_at(at).map(Element::brief) })
        }
        Target::Select(sel) => {
            let el = sel.one(screen)?;
            let at = touch_point(screen, el)?;
            Ok(Spot { on: screen.canvas(screen.space_of(el)), at, element: Some(el.brief()) })
        }
    }
}

/// Quick questions that a slightly old reading still shows the screen
/// (§4.3 step 2): each app's visible children and each target's frame.
async fn confirm(ctx: &mut Ctx, screen: &Screen, targets: &[&Element]) -> bool {
    let limit = Duration::from_secs(1);
    for app in screen.elements.iter().filter(|e| e.role == "application") {
        let Some(key) = app.key else { return false };
        let Ok(Some(Value::Array(children))) = ctx.session.attribute(key, 9, limit).await else { return false };
        let asked: Vec<(i64, u64)> = children.iter().filter_map(element_key_json).collect();
        let known: Vec<(i64, u64)> = screen
            .elements
            .iter()
            .filter(|e| e.parent.as_deref() == Some(app.id.as_str()))
            .filter_map(|e| e.key)
            .collect();
        if asked != known {
            return false;
        }
    }
    for el in targets {
        let (Some(key), Some(frame)) = (el.key, el.frame) else { return false };
        let Ok(Some(v)) = ctx.session.attribute(key, 21, limit).await else { return false };
        let Some(now) = frame_of(Some(&v)) else { return false };
        let round = |f: crate::model::tree::Rect| [f.x.round(), f.y.round(), f.w.round(), f.h.round()];
        if round(now) != round(frame) {
            return false;
        }
    }
    true
}

/// A reading between 1.5 s and 10 s old, confirmed by quick questions.
async fn confirmed(ctx: &mut Ctx, target: &Target) -> Option<(Reading, Spot)> {
    let Target::Select(sel) = target else { return None };
    let latest = ctx.session.recent()?;
    let age = latest.at.elapsed();
    if age <= reuse() || age > Duration::from_secs(10) || (sel.needs_ids() && !latest.full) {
        return None;
    }
    let el = sel.one(&latest.screen).ok()?.clone();
    let spot = spot(ctx, &latest.screen, target).ok()?;
    confirm(ctx, &latest.screen, &[&el]).await.then_some((latest, spot))
}

/// The point tap of §4.10: on the last known size, nothing read after.
async fn tap_blind(ctx: &mut Ctx, on: Canvas, x: f64, y: f64, p: &Press) -> Res<Fields> {
    let at = check_point(&sized(&on), (x, y))?;
    let gesture = match p.double {
        true => Gesture::DoubleTap { on, at },
        false => Gesture::Tap { on, at, hold_ms: p.long_ms.unwrap_or(50) },
    };
    ctx.session.press(gesture).await?;
    let mut f = blind_fields();
    f.insert("x".into(), json!(round1(at.0)));
    f.insert("y".into(), json!(round1(at.1)));
    Ok(f)
}

async fn tap_one(ctx: &mut Ctx, target: &Target, p: &Press) -> Res<Fields> {
    let full = needs_ids(target);
    // A phone whose display layout is not known yet tells it when the input session opens.
    if ctx.session.touchscreens() == 0 {
        ctx.session.ensure_input().await?;
    }
    let (mut reading, mut spot) = match confirmed(ctx, target).await {
        Some(found) => found,
        None => match recent(ctx, full).await {
            Ok(r) => {
                let s = spot(ctx, &r.screen, target)?;
                (r, s)
            }
            Err(e) => {
                return match (target, blind_canvas(ctx, &e)) {
                    (Target::Point(x, y), Some(on)) => tap_blind(ctx, on, *x, *y, p).await,
                    _ => Err(e),
                };
            }
        },
    };
    // A tap must never go where something used to be.
    if ctx.session.ensure_input().await? >= Duration::from_millis(400) {
        reading = fresh(ctx, full).await?;
        spot = self::spot(ctx, &reading.screen, target)?;
    }
    let before = reading.screen;
    let unasked = ctx.session.unasked_within(Duration::from_secs(5));
    let began = Instant::now();
    let gesture = match p.double {
        true => Gesture::DoubleTap { on: spot.on, at: spot.at },
        false => Gesture::Tap { on: spot.on, at: spot.at, hold_ms: p.long_ms.unwrap_or(50) },
    };
    ctx.session.press(gesture).await?;
    let after = after_tap(ctx, began, &before, p.no_wait, unasked).await;
    let mut f = sent_fields(&before, after.as_ref());
    f.insert("x".into(), json!(round1(spot.at.0)));
    f.insert("y".into(), json!(round1(spot.at.1)));
    if let Some(e) = spot.element {
        f.insert("element".into(), e);
    }
    match &after {
        None => {
            f.insert("note".into(), json!(NO_READING_NOTE));
        }
        Some(a) => {
            app_change(&before, &a.screen, &mut f);
            if !p.no_wait {
                f.extend(screen_fields(a));
            }
        }
    }
    Ok(f)
}

/// Every target located on one reading, then tapped one by one (§4.4).
async fn tap_list(ctx: &mut Ctx, targets: &[Target]) -> Res<Fields> {
    let full = targets.iter().any(needs_ids);
    let took = ctx.session.ensure_input().await?;
    let reading = if took >= Duration::from_millis(400) { fresh(ctx, full).await? } else { recent(ctx, full).await? };
    let spots: Vec<Spot> = targets.iter().map(|t| spot(ctx, &reading.screen, t)).collect::<Res<_>>()?;
    let before = reading.screen;
    for (i, s) in spots.iter().enumerate() {
        let gesture = Gesture::Tap { on: s.on.clone(), at: s.at, hold_ms: 50 };
        if let Err(f) = ctx.session.press(gesture).await {
            if i == 0 {
                return Err(f);
            }
            let f = f.outcome(Outcome::Unknown).with("taps_sent", i);
            return Err(f.hint(t(
                "앞의 탭은 이미 폰에 닿았습니다. 다시 보내지 말고 `ifa read`로 화면을 확인하세요.",
                "The taps before this one already went out. Do not resend; check the screen with `ifa read`.",
            )));
        }
    }
    let after = after(ctx, 480, 2, 150).await;
    let mut f = sent_fields(&before, after.as_ref());
    f.insert("taps".into(), json!(spots.len()));
    let elements: Vec<Value> = targets
        .iter()
        .zip(&spots)
        .map(|(t, s)| match t {
            Target::Point(..) => Value::Null,
            Target::Select(_) => s.element.clone().unwrap_or(Value::Null),
        })
        .collect();
    f.insert("elements".into(), Value::Array(elements));
    if let Some(a) = &after {
        app_change(&before, &a.screen, &mut f);
    }
    Ok(f)
}

/// `tap` (§4.3): no waiting for the target to appear.
pub async fn tap(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("tap", &args, TAP_ARGS)?;
    let p = press_opts(&m)?;
    match goal(&m)? {
        Goal::One(t) => tap_one(ctx, &t, &p).await,
        Goal::List(ts) => tap_list(ctx, &ts).await,
    }
}

/// `tap` from a script or a batch: wait for a selector target (§6.1),
/// let it settle (§6.2), then tap; a list runs the tap list.
pub async fn tap_scripted(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("tap", &args, &[TAP_ARGS, TAP_SCRIPT_ARGS].concat())?;
    let target = match goal(&m)? {
        Goal::List(ts) => return tap_list(ctx, &ts).await,
        Goal::One(t) => t,
    };
    let p = press_opts(&m)?;
    let timeout_ms = get(&m, "timeout_ms").and_then(whole).unwrap_or(5000);
    let settle = match get(&m, "settle") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(Fail::invalid("`settle` takes true or false")),
    };
    if let Target::Select(sel) = &target {
        if timeout_ms > 0 {
            wait::wait(ctx, sel, timeout_ms).await?;
        }
        if settle {
            wait::settle(ctx, sel).await;
        }
    }
    tap_one(ctx, &target, &p).await
}
