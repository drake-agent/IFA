//! Swipe, pinch and scroll (scripting.md §4.5–§4.7).

use serde_json::{Map, Value, json};

use super::{
    PINCH_ARGS, SCROLL_ARGS, SWIPE_ARGS, after, blind_canvas, blind_fields, changed, check_display, flag, fresh, get,
    recent, sent_fields, sized, strict, text, uint,
};
use crate::ctx::Ctx;
use crate::geometry::{
    SCROLL_STEP_MS, check_point, check_screen, parse_pinch, pinch_plan, plan_span, round1, scroll_step, swipe_duration,
    swipe_path, touch_point,
};
use crate::model::display::{Canvas, Space};
use crate::model::gesture::Gesture;
use crate::model::link::Reading;
use crate::model::tree::{Element, Screen};
use crate::reply::Fields;
use crate::reply::{Fail, Outcome, Res};
use crate::selector::{Selector, Target};

fn point_arg(m: &Map<String, Value>, key: &str) -> Res<Option<(f64, f64)>> {
    match get(m, key) {
        None => Ok(None),
        Some(Value::Array(a)) if a.len() == 2 => match (a[0].as_f64(), a[1].as_f64()) {
            (Some(x), Some(y)) => Ok(Some((x, y))),
            _ => Err(Fail::invalid(format!("`{key}` takes [x, y]"))),
        },
        Some(_) => Err(Fail::invalid(format!("`{key}` takes [x, y]"))),
    }
}

/// Where a swipe goes.
enum Path {
    Direction(String),
    Points((f64, f64), (f64, f64)),
}

impl Path {
    fn on(&self, screen: &Screen) -> Res<((f64, f64), (f64, f64))> {
        match self {
            Path::Direction(d) => swipe_path(d, screen.width, screen.height),
            Path::Points(a, b) => Ok((check_point(screen, *a)?, check_point(screen, *b)?)),
        }
    }
}

pub async fn swipe(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("swipe", &args, SWIPE_ARGS)?;
    let path = match (text(&m, "direction")?, point_arg(&m, "from")?, point_arg(&m, "to")?) {
        (Some(d), None, None) => {
            let d = d.trim().to_lowercase();
            swipe_path(&d, 1.0, 1.0)?;
            Path::Direction(d)
        }
        (None, Some(a), Some(b)) => Path::Points(a, b),
        _ => return Err(Fail::invalid("give a direction, or both from and to")),
    };
    let duration_ms = swipe_duration(uint(&m, "duration_ms")?);
    let flick = !flag(&m, "drag")?;
    let reading = match recent(ctx, false).await {
        Ok(r) => r,
        Err(e) => {
            let Some(on) = blind_canvas(ctx, &e) else { return Err(e) };
            let (from, to) = path.on(&sized(&on))?;
            ctx.session.press(Gesture::Drag { on, from, to, duration_ms, flick }).await?;
            let mut f = blind_fields();
            f.insert("from".into(), json!([round1(from.0), round1(from.1)]));
            f.insert("to".into(), json!([round1(to.0), round1(to.1)]));
            return Ok(f);
        }
    };
    let screen = reading.screen;
    check_screen(&screen)?;
    check_display(ctx, &screen)?;
    let (from, to) = path.on(&screen)?;
    let on = screen.canvas(Space::Screen);
    ctx.session.press(Gesture::Drag { on, from, to, duration_ms, flick }).await?;
    let after = after(ctx, 300, if flick { 3 } else { 0 }, 150).await;
    let mut f = sent_fields(&screen, after.as_ref());
    f.insert("from".into(), json!([round1(from.0), round1(from.1)]));
    f.insert("to".into(), json!([round1(to.0), round1(to.1)]));
    Ok(f)
}

/// The centre of a pinch on `screen` and the canvas it is in.
fn centre(screen: &Screen, at: Option<&Target>) -> Res<(Canvas, (f64, f64))> {
    match at {
        None => Ok((screen.canvas(Space::Screen), (screen.width / 2.0, screen.height / 2.0))),
        Some(Target::Point(x, y)) => Ok((screen.canvas(Space::Screen), check_point(screen, (*x, *y))?)),
        Some(Target::Select(sel)) => {
            let el = sel.one(screen)?;
            Ok((screen.canvas(screen.space_of(el)), touch_point(screen, el)?))
        }
    }
}

pub async fn pinch(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let a = parse_pinch(&args, PINCH_ARGS)?;
    let full = matches!(&a.at, Some(Target::Select(s)) if s.needs_ids());
    let (screen, blind) = match recent(ctx, full).await {
        Ok(r) => (r.screen, false),
        Err(e) => match (&a.at, blind_canvas(ctx, &e)) {
            (None | Some(Target::Point(..)), Some(on)) => (sized(&on), true),
            _ => return Err(e),
        },
    };
    check_screen(&screen)?;
    if !blind {
        check_display(ctx, &screen)?;
    }
    let (on, center) = centre(&screen, a.at.as_ref())?;
    let plan = pinch_plan(&on, center, a.scale, a.rotate, a.duration_ms).map_err(Fail::invalid)?;
    let span = plan_span(&on, &plan);
    ctx.session.press(Gesture::Pinch { on, plan }).await?;
    let mut f = if blind {
        blind_fields()
    } else {
        let after = after(ctx, 300, 0, 0).await;
        sent_fields(&screen, after.as_ref())
    };
    f.insert("center".into(), json!([round1(center.0), round1(center.1)]));
    f.insert("span".into(), json!([span.0, span.1]));
    f.insert("scale".into(), json!(a.scale));
    f.insert("rotate".into(), json!(a.rotate));
    Ok(f)
}

/// One scroll step on `screen` (§4.6) and the reading 300 ms after.
async fn step(ctx: &mut Ctx, screen: &Screen, down: bool) -> Res<Option<Reading>> {
    check_screen(screen)?;
    check_display(ctx, screen)?;
    let (from, to) = scroll_step(down, screen.width, screen.height);
    scroll_drag(ctx, screen, from, to, SCROLL_STEP_MS).await?;
    Ok(after(ctx, 300, 0, 0).await)
}

/// A vertical scroll drag. When the guard or an app rule refuses where it
/// starts (nothing was sent), the same drag moved up or down is tried; each
/// try is checked by the gate as usual, and its last refusal is returned.
pub(crate) async fn scroll_drag(ctx: &mut Ctx, screen: &Screen, from: (f64, f64), to: (f64, f64), ms: u64) -> Res<()> {
    let on = screen.canvas(Space::Screen);
    let mut refused = None;
    for (from, to) in crate::geometry::scroll_shifts(from, to, screen.height) {
        match ctx.session.press(Gesture::Drag { on: on.clone(), from, to, duration_ms: ms, flick: false }).await {
            Err(f)
                if [crate::codes::GUARDED_ACTION, crate::codes::APP_RULE_REFUSED].contains(&f.code.as_str())
                    && f.outcome == crate::reply::Outcome::NotSent =>
            {
                refused = Some(f)
            }
            done => return done,
        }
    }
    Err(refused.unwrap_or_else(|| Fail::invalid("no room on the screen for a scroll")))
}

pub async fn scroll(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("scroll", &args, SCROLL_ARGS)?;
    let down = match get(&m, "direction").and_then(Value::as_str).map(|d| d.trim().to_lowercase()).as_deref() {
        Some("down") => true,
        Some("up") => false,
        _ => return Err(Fail::invalid("direction must be up or down")),
    };
    let until = get(&m, "until").map(Selector::from_value).transpose()?;
    let max = uint(&m, "max")?.unwrap_or(10).clamp(1, 100);
    let Some(sel) = until else {
        let r = recent(ctx, false).await?;
        let after = step(ctx, &r.screen, down).await?;
        let mut f = sent_fields(&r.screen, after.as_ref());
        f.insert("scrolls".into(), json!(1));
        return Ok(f);
    };
    let mut scrolls = 0u64;
    scroll_until(ctx, &sel, down, max, &mut scrolls).await.map_err(|f| {
        // The search ended on a screen it read: the caller can narrow the
        // selector and go on.
        let ended = scrolls > 0 && f.code == crate::codes::AMBIGUOUS_SELECTOR;
        let f = f.with("scrolls", scrolls);
        if ended { f.outcome(Outcome::Done) } else { f }
    })
}

fn touchable(screen: &Screen, el: &Element) -> bool {
    touch_point(screen, el).is_ok()
}

async fn scroll_until(ctx: &mut Ctx, sel: &Selector, down: bool, max: u64, scrolls: &mut u64) -> Res<Fields> {
    let full = sel.needs_ids();
    let mut r = recent(ctx, full).await?;
    check_screen(&r.screen)?;
    let d = sel.describe();
    loop {
        let targets = sel.targets(&r.screen);
        if targets.iter().any(|e| touchable(&r.screen, e)) {
            if targets.len() > 1 {
                let all: Vec<Value> = targets.iter().map(|e| e.brief()).collect();
                return Err(sel.ambiguous(targets.len(), &targets).with("candidates", Value::Array(all)));
            }
            let mut f = Fields::new();
            f.insert("found".into(), json!(true));
            f.insert("scrolls".into(), json!(*scrolls));
            f.insert("screen_changed".into(), json!(*scrolls > 0));
            f.insert("element".into(), targets[0].brief());
            return Ok(f);
        }
        if *scrolls >= max {
            return Err(not_found(format!("{d} not found after {} scrolls", *scrolls), &r.screen));
        }
        let mut next = step(ctx, &r.screen, down).await?;
        *scrolls += 1;
        if next.as_ref().is_none_or(|n| !changed(&r.screen, &n.screen)) {
            // A dropped drag: one more step.
            next = step(ctx, &r.screen, down).await?;
            *scrolls += 1;
            if next.as_ref().is_none_or(|n| !changed(&r.screen, &n.screen)) {
                return Err(not_found(
                    format!("{d} not found; the list stopped moving after {} scrolls", *scrolls),
                    &r.screen,
                ));
            }
        }
        r = match next {
            Some(n) if !full || n.full => n,
            _ => fresh(ctx, full).await?,
        };
    }
}

/// `ok: false` with outcome `done`: the scrolls ran, the element was not there.
fn not_found(message: String, screen: &Screen) -> Fail {
    Fail::done(crate::codes::NOT_FOUND, message).with("found", false).with("screen_summary", screen.summary(12))
}
