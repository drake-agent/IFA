//! Points, paths and plans (scripting.md §4, §8; device-protocol.md §10.5;
//! media.md §3.4). Pure: nothing here talks to the phone.

use idevice::core_device::TouchscreenContact;
use serde_json::Value;

use crate::i18n::t;
use crate::model::display::{Canvas, num};
use crate::model::gesture::{PinchFrame, PinchPlan};
use crate::model::tree::{Element, Rect, Screen};
use crate::reply::{Fail, Res};
use crate::selector::{Target, rect_in};

/// Candidate points of the visible rectangle, as shares of its size.
const CANDIDATES: [(f64, f64); 5] = [(0.5, 0.5), (0.5, 0.25), (0.5, 0.75), (0.25, 0.5), (0.75, 0.5)];

fn visible(frame: &Rect, w: f64, h: f64) -> Option<Rect> {
    let x0 = frame.x.max(0.0);
    let y0 = frame.y.max(0.0);
    let x1 = (frame.x + frame.w).min(w);
    let y1 = (frame.y + frame.h).min(h);
    (x1 > x0 && y1 > y0).then_some(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// Where to touch an element (§4.2), in the space of its own frame:
/// `no_frame`, `off_screen`, `covered`.
pub fn touch_point(screen: &Screen, el: &Element) -> Res<(f64, f64)> {
    let Some(frame) = el.frame else {
        return Err(
            Fail::not_sent(crate::codes::NO_FRAME, "the element has no position on screen").with("element", el.brief())
        );
    };
    let (w, h) = screen.size(screen.space_of(el));
    let Some(vis) = visible(&frame, w, h) else {
        return Err(Fail::not_sent(crate::codes::OFF_SCREEN, "the element is outside the screen")
            .hint(t(
                "먼저 스크롤해서 화면 안으로 가져오세요(scroll --until).",
                "Scroll it into view first (scroll --until).",
            ))
            .with("element", el.brief()));
    };
    let mut first_blocker: Option<&Element> = None;
    for (fx, fy) in CANDIDATES {
        let p = (vis.x + vis.w * fx, vis.y + vis.h * fy);
        match blocker(screen, el, &frame, p) {
            None => return Ok(p),
            Some(b) => {
                first_blocker.get_or_insert(b);
            }
        }
    }
    Err(Fail::not_sent(crate::codes::COVERED, "another element covers the target")
        .hint(t("가리는 요소에서 벗어나도록 대상을 스크롤하세요.", "Scroll the target clear of what covers it."))
        .with("element", el.brief())
        .with("covered_by", first_blocker.map(|b| b.brief()).unwrap_or(Value::Null)))
}

/// The element covering `p` for `target`, if any.
fn blocker<'a>(screen: &'a Screen, target: &Element, frame: &Rect, p: (f64, f64)) -> Option<&'a Element> {
    let top = screen.element_at(p)?;
    if std::ptr::eq(top, target) || (!top.id.is_empty() && top.id == target.id) {
        return None;
    }
    let tf = top.frame?;
    if rect_in(&tf, frame, 1.0) || rect_in(frame, &tf, 1.0) {
        return None;
    }
    Some(top)
}

/// A caller's point must lie on the app's screen (§4.1).
pub fn check_point(screen: &Screen, (x, y): (f64, f64)) -> Res<(f64, f64)> {
    let (w, h) = (screen.width, screen.height);
    if !(0.0..=w).contains(&x) || !(0.0..=h).contains(&y) {
        return Err(Fail::invalid(format!("point {},{} is outside the {}x{} screen", num(x), num(y), num(w), num(h))));
    }
    Ok((x, y))
}

/// `no_screen_size` when a reading has no application frame.
pub fn check_screen(screen: &Screen) -> Res<()> {
    if screen.width <= 0.0 || screen.height <= 0.0 {
        return Err(Fail::not_sent(crate::codes::NO_SCREEN_SIZE, "the reading has no application frame"));
    }
    Ok(())
}

/// A swipe direction's path on a `w`×`h` screen (§4.5).
pub fn swipe_path(direction: &str, w: f64, h: f64) -> Res<((f64, f64), (f64, f64))> {
    Ok(match direction {
        "up" => ((w / 2.0, 0.70 * h), (w / 2.0, 0.30 * h)),
        "down" => ((w / 2.0, 0.30 * h), (w / 2.0, 0.70 * h)),
        "left" => ((0.80 * w, h / 2.0), (0.20 * w, h / 2.0)),
        "right" => ((0.20 * w, h / 2.0), (0.80 * w, h / 2.0)),
        d => return Err(Fail::invalid(format!("unknown direction `{d}` (up, down, left, right)"))),
    })
}

/// Swipe duration: default 250, clamped 50..10000.
pub fn swipe_duration(ms: Option<u64>) -> u64 {
    ms.unwrap_or(250).clamp(50, 10_000)
}

/// One scroll step (§4.6): `down` shows what is further down. 500 ms, ease to a stop.
pub fn scroll_step(down: bool, w: f64, h: f64) -> ((f64, f64), (f64, f64)) {
    let (a, b) = ((w / 2.0, 0.68 * h), (w / 2.0, 0.32 * h));
    if down { (a, b) } else { (b, a) }
}

/// Where a vertical scroll may start instead, in order: as asked, then the
/// same drag moved 6 % and 12 % of the screen up or down, kept inside it.
/// The guard refuses a drag that starts on a money control (a "Wallet &
/// Apple Pay" row in Settings); a scroll does not care which row it starts on.
pub fn scroll_shifts(from: (f64, f64), to: (f64, f64), h: f64) -> Vec<((f64, f64), (f64, f64))> {
    let inside = |y: f64| (0.05 * h..=0.95 * h).contains(&y);
    [0.0, -0.06, 0.06, -0.12, 0.12]
        .iter()
        .map(|k| k * h)
        .filter(|d| inside(from.1 + d) && inside(to.1 + d))
        .map(|d| ((from.0, from.1 + d), (to.0, to.1 + d)))
        .collect()
}

/// Duration of a scroll step.
pub const SCROLL_STEP_MS: u64 = 500;

/// `steps = clamp(duration_ms / 16, 4, 240)`.
pub fn steps(duration_ms: u64) -> u64 {
    (duration_ms / 16).clamp(4, 240)
}

/// Drag samples `(at_ms, point)` incl. ease-to-stop rest frames (§4.5).
pub fn drag_samples(from: (f64, f64), to: (f64, f64), duration_ms: u64, flick: bool) -> Vec<(f64, (f64, f64))> {
    let s = steps(duration_ms);
    let d = duration_ms as f64;
    let mut out = Vec::with_capacity(s as usize + 5);
    for i in 0..=s {
        let t = i as f64 / s as f64;
        let p = if flick { t } else { 1.0 - (1.0 - t).powi(3) };
        out.push((d * t, (from.0 + (to.0 - from.0) * p, from.1 + (to.1 - from.1) * p)));
    }
    if !flick {
        for k in 1..=4 {
            out.push((d + 30.0 * k as f64, to));
        }
    }
    out
}

/// What a pinch asks for, checked before anything is read or sent.
#[derive(Debug, Clone, PartialEq)]
pub struct PinchArgs {
    pub scale: f64,
    pub rotate: f64,
    pub at: Option<Target>,
    pub duration_ms: u64,
}

fn num_arg(v: &Value, range_msg: &str) -> Res<f64> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| Fail::invalid(range_msg.to_string())),
        Value::String(s) => s.trim().parse::<f64>().map_err(|_| Fail::invalid(range_msg.to_string())),
        _ => Err(Fail::invalid(range_msg.to_string())),
    }
}

/// Pinch arguments (§4.7): a direction string, or `{direction, scale,
/// rotate, at, duration_ms}`. Null counts as absent.
/// `keys`: the argument keys pinch takes (the command table's).
pub fn parse_pinch(args: &Value, keys: &[&str]) -> Res<PinchArgs> {
    let empty = serde_json::Map::new();
    let owned;
    let m = match args {
        Value::String(_) => {
            owned = serde_json::Map::from_iter([("direction".to_string(), args.clone())]);
            &owned
        }
        Value::Object(m) => m,
        Value::Null => &empty,
        _ => return Err(Fail::invalid("pinch takes a direction or {direction, scale, rotate, at, duration_ms}")),
    };
    for k in m.keys() {
        if !keys.contains(&k.as_str()) {
            return Err(Fail::invalid(format!("unknown pinch field `{k}`")));
        }
    }
    let get = |k: &str| m.get(k).filter(|v| !v.is_null());
    let direction = get("direction");
    let scale = get("scale");
    if direction.is_some() && scale.is_some() {
        return Err(Fail::invalid("a direction and a scale cannot be combined"));
    }
    let scale = match (direction, scale) {
        (Some(d), _) => match d.as_str().map(|s| s.trim().to_lowercase()).as_deref() {
            Some("in") => 0.5,
            Some("out") => 2.0,
            _ => {
                let shown = d.as_str().map(str::to_string).unwrap_or_else(|| d.to_string());
                return Err(Fail::invalid(format!("unknown direction `{shown}` (in, out)")));
            }
        },
        (None, Some(s)) => num_arg(s, "scale must be 0.25..4")?,
        (None, None) => 1.0,
    };
    let rotate = match get("rotate") {
        Some(r) => num_arg(r, "rotate must be -180..180 degrees")?,
        None => 0.0,
    };
    check_motion(scale, rotate).map_err(Fail::invalid)?;
    let at = match get("at") {
        None => None,
        Some(v @ (Value::String(_) | Value::Object(_))) => Some(Target::from_value(v)?),
        Some(_) => return Err(Fail::invalid("`at` takes a selector or a point \"x,y\"")),
    };
    let duration_ms = match get("duration_ms") {
        None => 500,
        Some(v) => {
            v.as_f64().filter(|d| d.is_finite()).ok_or_else(|| Fail::invalid("duration_ms must be a number"))?.max(0.0)
                as u64
        }
    }
    .clamp(100, 10_000);
    Ok(PinchArgs { scale, rotate, at, duration_ms })
}

/// The motion checks of device-protocol.md §10.5 (exact messages).
pub fn check_motion(scale: f64, rotate: f64) -> Result<(), String> {
    if !(0.25..=4.0).contains(&scale) {
        return Err("scale must be 0.25..4".into());
    }
    if !(-180.0..=180.0).contains(&rotate) {
        return Err("rotate must be -180..180 degrees".into());
    }
    if scale == 1.0 && rotate == 0.0 {
        return Err("give a direction, a scale other than 1, or a rotation".into());
    }
    Ok(())
}

/// The pose of both fingers at ease `e` (finger 0 first).
fn pose(center: (f64, f64), start: f64, end: f64, rotate: f64, e: f64) -> [(f64, f64); 2] {
    let r = (start + (end - start) * e) / 2.0;
    let a = (rotate * e).to_radians();
    let (dx, dy) = (r * a.cos(), r * a.sin());
    [(center.0 + dx, center.1 + dy), (center.0 - dx, center.1 - dy)]
}

fn smoothstep(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// Two-finger plan on `on` (contacts normalized on `on`).
pub fn pinch_plan(
    on: &Canvas,
    center: (f64, f64),
    scale: f64,
    rotate: f64,
    duration_ms: u64,
) -> Result<PinchPlan, String> {
    check_motion(scale, rotate)?;
    let (w, h) = on.size;
    if w <= 0.0 || h <= 0.0 {
        return Err("the screen has no size".into());
    }
    let (cx, cy) = center;
    let room = ((cx.min(w - cx)) - 24.0, (cy.min(h - cy)) - 24.0);
    if room.0 <= 0.0 || room.1 <= 0.0 {
        return Err(format!(
            "{},{} is too close to the edge of the {}x{} screen; both fingers need 24 pt of room",
            num(cx),
            num(cy),
            num(w),
            num(h)
        ));
    }
    let base = 0.6 * w.min(h);
    let (mut start, mut end) = if scale >= 1.0 { (base / scale, base) } else { (base, base * scale) };
    let s = steps(duration_ms);
    let eases: Vec<f64> = (0..=s).map(|i| smoothstep(i as f64 / s as f64)).collect();
    // One factor for the whole motion so the span ratio stays as asked.
    let mut k: f64 = 1.0;
    for &e in &eases {
        let [a, _] = pose(center, start, end, rotate, e);
        let (dx, dy) = ((a.0 - cx).abs(), (a.1 - cy).abs());
        if dx > 1e-9 {
            k = k.min(room.0 / dx);
        }
        if dy > 1e-9 {
            k = k.min(room.1 / dy);
        }
    }
    start *= k;
    end *= k;
    let smaller = start.min(end);
    if smaller < 40.0 {
        return Err(format!(
            "no room for a {}x pinch at {},{}: the fingers would be {} pt apart, under 40",
            num(scale),
            num(cx),
            num(cy),
            smaller.round() as i64
        ));
    }
    let frame = |at_ms: f64, e: f64| {
        let [a, b] = pose(center, start, end, rotate, e);
        let (ax, ay) = on.to_report(a);
        let (bx, by) = on.to_report(b);
        PinchFrame {
            at_ms,
            contacts: [
                TouchscreenContact { identity: 0, touching: true, x: ax, y: ay },
                TouchscreenContact { identity: 1, touching: true, x: bx, y: by },
            ],
        }
    };
    let d = duration_ms as f64;
    let mut frames = vec![frame(0.0, 0.0), frame(40.0, 0.0)];
    for (i, &e) in eases.iter().enumerate().skip(1) {
        frames.push(frame(40.0 + d * i as f64 / s as f64, e));
    }
    let end_ms = 40.0 + d;
    for r in 1..=4 {
        frames.push(frame(end_ms + 30.0 * r as f64, 1.0));
    }
    let lift_ms = end_ms + 120.0;
    Ok(PinchPlan { frames, lift_ms })
}

/// `span [start, end]` of a plan in points (from its first and last frames).
pub fn plan_span(on: &Canvas, plan: &PinchPlan) -> (f64, f64) {
    let pts = |f: &PinchFrame| -> f64 {
        let p = |c: &TouchscreenContact| report_to_points(on, (c.x, c.y));
        let (a, b) = (p(&f.contacts[0]), p(&f.contacts[1]));
        ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
    };
    match (plan.frames.first(), plan.frames.last()) {
        (Some(a), Some(b)) => (round1(pts(a)), round1(pts(b))),
        _ => (0.0, 0.0),
    }
}

/// Touch report units back to points of the canvas (for a canvas whose
/// display is not known, or a panel-space canvas).
pub fn report_to_points(on: &Canvas, (x, y): (u16, u16)) -> (f64, f64) {
    let (w, h) = match &on.display {
        Some(d) => d.panel,
        None => on.size,
    };
    (x as f64 / 65535.0 * w, y as f64 / 65535.0 * h)
}

/// Rounded to 0.1.
pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Picture vs points shape check (§8, media.md §3.4): the scale, or `display_mismatch`.
pub fn picture_scale(points: (f64, f64), pixels: (u32, u32)) -> Res<f64> {
    let (pw, ph) = points;
    let (w, h) = (pixels.0 as f64, pixels.1 as f64);
    if pw > 0.0 && ph > 0.0 && w > 0.0 && h > 0.0 {
        let (sx, sy) = (w / pw, h / ph);
        if (sx - sy).abs() <= 0.01 * sx.max(sy) {
            return Ok((sx + sy) / 2.0);
        }
    }
    Err(Fail::not_sent(
        crate::codes::DISPLAY_MISMATCH,
        format!("the image is {}x{} pixels but the screen reads {}x{} points", pixels.0, pixels.1, num(pw), num(ph)),
    )
    .hint(t(
        "다른 디스플레이의 화면입니다. 접거나 펼친 뒤 잠시 기다렸다 다시 하거나, 녹화라면 --display로 다른 화면을 고르세요.",
        "The picture is of another display. Retry once folding or unfolding has settled; for a recording pick another with --display.",
    )))
}

/// A length in points as pixels at `scale`.
pub fn to_pixels(points: f64, scale: f64) -> i64 {
    (points * scale).round() as i64
}

#[cfg(test)]
mod tests;
