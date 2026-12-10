//! `dnd` (mcp.md `ifa_dnd`): Do Not Disturb the way a person sets it,
//! through Control Center. No phone service switches Focus. Every touch
//! here goes through the gate like any other.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use crate::actions::strict;
use crate::ctx::Ctx;
use crate::geometry::check_screen;
use crate::i18n::t;
use crate::keys::parse_button;
use crate::model::display::Space;
use crate::model::gesture::Gesture;
use crate::model::link::{Fresh, Reading};
use crate::model::tree::{BuildOptions, Element, Screen};
use crate::reply::Fields;
use crate::reply::{Fail, Res};
use crate::selector::clean;

/// The keys `dnd` takes.
pub const ARGS: &[&str] = &["action"];

const FOCUS_CONTROLS: [&str; 2] = ["집중 모드", "Focus"];
const DND_NAMES: [&str; 2] = ["방해금지 모드", "Do Not Disturb"];
/// How long a panel may take to show.
const PANEL_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    On,
    Off,
    Status,
}

/// The names to look for, from config.
struct Names {
    controls: Vec<String>,
    dnd: Vec<String>,
}

impl Names {
    fn from(ctx: &Ctx) -> Names {
        let mut controls: Vec<String> = FOCUS_CONTROLS.iter().map(|s| clean(s)).collect();
        if let Some(c) = ctx.config.dnd.control.as_deref().filter(|c| !c.trim().is_empty()) {
            controls.push(clean(c));
        }
        let dnd = match ctx.config.dnd.focus.as_deref().filter(|f| !f.trim().is_empty()) {
            Some(f) => vec![clean(f)],
            None => DND_NAMES.iter().map(|s| clean(s)).collect(),
        };
        Names { controls, dnd }
    }
}

/// A label matches a name when it equals it or starts with `<name>, `.
fn matches(label: Option<&str>, names: &[String]) -> bool {
    let Some(l) = label.map(clean) else { return false };
    names.iter().any(|n| l == *n || l.starts_with(&format!("{n}, ")))
}

/// The part of a label before the first `", "`.
fn name_of(el: &Element) -> Option<String> {
    let l = clean(el.label.as_deref()?);
    Some(l.split_once(", ").map(|(a, _)| a.to_string()).unwrap_or(l))
}

fn buttons(screen: &Screen) -> impl Iterator<Item = &Element> {
    screen.elements.iter().filter(|e| e.on_screen && e.role == "button")
}

/// What is in front.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Panel {
    None,
    ControlCenter,
    List,
    /// Another system screen that came up.
    System,
}

fn focus_control<'a>(screen: &'a Screen, names: &Names) -> Option<&'a Element> {
    buttons(screen).find(|e| matches(e.label.as_deref(), &names.controls))
}

fn dnd_row<'a>(screen: &'a Screen, names: &Names) -> Option<&'a Element> {
    buttons(screen).find(|e| matches(e.label.as_deref(), &names.dnd))
}

/// The modes: buttons in one column with the DND row (same x and width within 2 pt).
fn modes<'a>(screen: &'a Screen, names: &Names) -> Vec<&'a Element> {
    let Some(row) = dnd_row(screen, names).and_then(|r| r.frame) else { return Vec::new() };
    buttons(screen)
        .filter(|e| e.frame.is_some_and(|f| (f.x - row.x).abs() <= 2.0 && (f.w - row.w).abs() <= 2.0))
        .collect()
}

fn selected(el: &Element) -> bool {
    el.selected || el.traits.iter().any(|t| t == "selected") || el.value.as_deref().is_some_and(|v| v == "1")
}

/// The active Focus in the modes list.
fn active_in_list(screen: &Screen, names: &Names) -> Option<String> {
    modes(screen, names).into_iter().find(|e| selected(e)).and_then(name_of)
}

/// The active Focus as the Control Center control shows it (`집중 모드, 방해금지 모드`).
fn active_in_control(el: &Element) -> Option<String> {
    let l = clean(el.label.as_deref()?);
    if let Some((_, rest)) = l.split_once(", ") {
        return Some(rest.to_string()).filter(|r| !r.is_empty());
    }
    el.value.as_deref().map(clean).filter(|v| !v.is_empty() && v != "0" && v != "1")
}

fn panel(screen: &Screen, names: &Names, base_system: bool) -> Panel {
    if !screen.system_front() {
        return Panel::None;
    }
    if dnd_row(screen, names).is_some() {
        Panel::List
    } else if focus_control(screen, names).is_some() {
        Panel::ControlCenter
    } else if base_system {
        Panel::None
    } else {
        Panel::System
    }
}

/// Whether Control Center, or its Focus list, is in front.
pub(crate) fn control_center_open(ctx: &Ctx, screen: &Screen) -> bool {
    matches!(panel(screen, &Names::from(ctx), true), Panel::ControlCenter | Panel::List)
}

async fn read(ctx: &mut Ctx) -> Res<Reading> {
    ctx.session.reading(Fresh::Force, false, BuildOptions::default()).await
}

async fn home(ctx: &mut Ctx) -> Res<()> {
    let (page, usage, hold_ms) = parse_button("home").map_err(Fail::invalid)?;
    ctx.session.press(Gesture::Button { page, usage, hold_ms }).await
}

/// Press Home once per panel seen, at most 4 presses (step 6).
async fn close(ctx: &mut Ctx, names: &Names, base_system: bool, mut screen: Screen) -> Res<Screen> {
    let mut presses = 0;
    loop {
        let p = panel(&screen, names, base_system);
        if p == Panel::None {
            return Ok(screen);
        }
        let times = if p == Panel::List { 2 } else { 1 };
        for i in 0..times {
            if presses >= 4 {
                return Err(Fail::unknown(crate::codes::CONTROL_CENTER_OPEN, "Control Center did not close"));
            }
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            home(ctx).await?;
            presses += 1;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        screen = read(ctx).await?.screen;
        if panel(&screen, names, base_system) != Panel::None {
            tokio::time::sleep(Duration::from_millis(300)).await;
            screen = read(ctx).await?.screen;
        }
    }
}

/// Read every 200 ms (first after 300 ms) until `done` holds, up to 5 s.
async fn read_until(ctx: &mut Ctx, done: impl Fn(&Screen) -> bool) -> Res<Option<Screen>> {
    let start = Instant::now();
    tokio::time::sleep(Duration::from_millis(300)).await;
    loop {
        let r = read(ctx).await?;
        if done(&r.screen) {
            return Ok(Some(r.screen));
        }
        if start.elapsed() >= PANEL_WAIT {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Pull Control Center down from the top right corner (step 2).
async fn pull(ctx: &mut Ctx, screen: &Screen) -> Res<()> {
    let (w, h) = (screen.width, screen.height);
    let x = (w - 30.0).max(0.9 * w);
    let on = screen.canvas(Space::Screen);
    ctx.session.press(Gesture::Drag { on, from: (x, 2.0), to: (x, 0.32 * h), duration_ms: 350, flick: false }).await
}

/// The saved record: the Focus to put back.
#[derive(Debug, Clone, PartialEq)]
struct Record {
    previous: Option<String>,
}

fn record_path(udid: &str) -> std::path::PathBuf {
    crate::paths::state_file(udid, ".dnd.json")
}

fn load(udid: &str) -> Option<Record> {
    let text = std::fs::read_to_string(record_path(udid)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(Record { previous: v.get("previous").and_then(Value::as_str).map(str::to_string) })
}

fn save(udid: &str, rec: &Record) -> std::io::Result<()> {
    use std::io::Write;
    crate::paths::ensure_state_dir()?;
    let path = record_path(udid);
    let body = json!({"previous": rec.previous, "saved_at": crate::clock::now_iso()});
    let mut f = crate::paths::private_options().write(true).create(true).truncate(true).open(&path)?;
    f.write_all(body.to_string().as_bytes())?;
    f.sync_all()?;
    crate::paths::set_mode(&path, 0o600)
}

fn forget(udid: &str) {
    let _ = std::fs::remove_file(record_path(udid));
}

fn parse(args: &Value) -> Res<Action> {
    let m = strict("dnd", args, ARGS)?;
    let shown = match m.get("action") {
        Some(Value::String(s)) => s.clone(),
        Some(v) if !v.is_null() => v.to_string(),
        _ => String::new(),
    };
    match shown.trim().to_lowercase().as_str() {
        "on" => Ok(Action::On),
        "off" => Ok(Action::Off),
        "status" => Ok(Action::Status),
        _ => Err(Fail::invalid(format!("unknown action `{shown}` (on, off, status)"))),
    }
}

pub async fn run(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let action = parse(&args)?;
    ctx.session.ensure_input().await?;
    let names = Names::from(ctx);
    let first = read(ctx).await?;
    check_screen(&first.screen)?;
    // Start from the screen underneath a panel already showing.
    let mut base = first.screen;
    if panel(&base, &names, false) != Panel::None {
        base = close(ctx, &names, false, base).await?;
    }
    let base_system = base.system_front();
    let outcome = steps(ctx, action, &names, &base).await;
    let closing = read(ctx).await.map(|r| r.screen);
    let closed = match closing {
        Ok(s) => close(ctx, &names, base_system, s).await.map(|_| ()),
        Err(e) => Err(e),
    };
    ctx.session.invalidate_readings();
    match (outcome, closed) {
        (Ok(f), Ok(())) => Ok(f),
        (Ok(f), Err(_)) => {
            let mut f = f;
            f.insert("control_center".into(), json!("may still be open"));
            Ok(f)
        }
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(_)) => Err(e.with("control_center", "may still be open")),
    }
}

fn unavailable() -> Fail {
    Fail::unknown(crate::codes::CONTROL_CENTER_UNAVAILABLE, "the Focus control was not found in Control Center").hint(t(
        "집중 모드 버튼이 제어 센터 첫 페이지에 있어야 합니다. 이름이 다르면 config.toml의 [dnd] control에 적으세요.",
        "The Focus control must be on the first page of Control Center. If it has another name, set it as [dnd] control in config.toml.",
    ))
}

/// Pull Control Center and find the Focus control (step 2).
async fn open_controls(ctx: &mut Ctx, names: &Names, base: &Screen) -> Res<Screen> {
    let before: Vec<(Option<String>, Option<[i64; 2]>)> = buttons(base)
        .filter(|e| matches(e.label.as_deref(), &names.controls))
        .map(|e| (e.label.clone(), e.frame.map(|f| [f.x.round() as i64, f.y.round() as i64])))
        .collect();
    let new_control = |s: &Screen| {
        buttons(s).any(|e| {
            matches(e.label.as_deref(), &names.controls)
                && !before.contains(&(e.label.clone(), e.frame.map(|f| [f.x.round() as i64, f.y.round() as i64])))
        })
    };
    for attempt in 0..2 {
        if attempt > 0 {
            ctx.session.close_input().await;
        }
        pull(ctx, base).await?;
        let shown = read_until(ctx, |s| new_control(s) || dnd_row(s, names).is_some()).await?;
        let Some(mut s) = shown else { continue };
        if dnd_row(&s, names).is_some() && !new_control(&s) {
            home(ctx).await?;
            match read_until(ctx, &new_control).await? {
                Some(again) => s = again,
                None => continue,
            }
        }
        return Ok(s);
    }
    Err(unavailable())
}

async fn steps(ctx: &mut Ctx, action: Action, names: &Names, base: &Screen) -> Res<Fields> {
    let controls = open_controls(ctx, names, base).await?;
    let control = focus_control(&controls, names).cloned().ok_or_else(unavailable)?;
    let active = active_in_control(&control);
    let is_dnd = |f: &Option<String>| f.as_deref().is_some_and(|n| names.dnd.iter().any(|d| d == n));
    let on_now = is_dnd(&active);
    let record = load(&ctx.udid);
    let mut f = Fields::new();
    match action {
        Action::Status => {
            f.insert("on".into(), json!(on_now));
            f.insert("focus".into(), json!(active));
            f.insert("set_by_ifa".into(), json!(record.is_some()));
            f.insert("previous".into(), json!(record.and_then(|r| r.previous)));
            return Ok(f);
        }
        Action::On if on_now => {
            f.insert("on".into(), json!(true));
            f.insert("changed".into(), json!(false));
            f.insert("focus".into(), json!(active));
            f.insert("previous".into(), json!(record.as_ref().and_then(|r| r.previous.clone())));
            f.insert("set_by_ifa".into(), json!(record.is_some()));
            return Ok(f);
        }
        Action::Off if !on_now => {
            forget(&ctx.udid);
            f.insert("on".into(), json!(false));
            f.insert("changed".into(), json!(false));
            f.insert("focus".into(), json!(active));
            return Ok(f);
        }
        _ => {}
    }
    // Step 4: hold the control to open the modes list.
    let at = control.frame.map(|r| r.center()).ok_or_else(unavailable)?;
    let on = controls.canvas(controls.space_of(&control));
    ctx.session.press(Gesture::Tap { on, at, hold_ms: 800 }).await?;
    let Some(list) = read_until(ctx, |s| dnd_row(s, names).is_some()).await? else {
        return Err(Fail::unknown(crate::codes::FOCUS_LIST_UNAVAILABLE, "the list of Focus modes did not open"));
    };
    let active = active_in_list(&list, names).or(active);
    match action {
        Action::On => turn_on(ctx, names, &list, active).await,
        _ => turn_off(ctx, names, &list, record).await,
    }
}

async fn tap_row(ctx: &mut Ctx, screen: &Screen, row: &Element) -> Res<()> {
    let at = row
        .frame
        .map(|r| r.center())
        .ok_or_else(|| Fail::unknown(crate::codes::FOCUS_NOT_CHANGED, "the mode has no position"))?;
    let on = screen.canvas(screen.space_of(row));
    ctx.session.press(Gesture::Tap { on, at, hold_ms: 50 }).await
}

fn not_changed() -> Fail {
    Fail::unknown(crate::codes::FOCUS_NOT_CHANGED, "the Focus did not change after the tap")
}

async fn turn_on(ctx: &mut Ctx, names: &Names, list: &Screen, active: Option<String>) -> Res<Fields> {
    let rec = Record { previous: active.clone() };
    if let Err(e) = save(&ctx.udid, &rec) {
        return Err(Fail::unknown(
            crate::codes::STATE_WRITE_FAILED,
            format!("{}: {e}", record_path(&ctx.udid).display()),
        ));
    }
    let row = dnd_row(list, names).cloned().ok_or_else(not_changed)?;
    tap_row(ctx, list, &row).await?;
    let done = read_until(ctx, |s| dnd_row(s, names).is_some_and(selected)).await?;
    let Some(s) = done else { return Err(not_changed()) };
    let mut f = Fields::new();
    f.insert("on".into(), json!(true));
    f.insert("changed".into(), json!(true));
    f.insert("focus".into(), json!(dnd_row(&s, names).and_then(name_of)));
    f.insert("previous".into(), json!(rec.previous));
    f.insert("set_by_ifa".into(), json!(true));
    Ok(f)
}

async fn turn_off(ctx: &mut Ctx, names: &Names, list: &Screen, record: Option<Record>) -> Res<Fields> {
    let dnd = dnd_row(list, names).cloned().ok_or_else(not_changed)?;
    let mut f = Fields::new();
    if !selected(&dnd) {
        // Another Focus was chosen meanwhile: leave it.
        forget(&ctx.udid);
        f.insert("on".into(), json!(false));
        f.insert("changed".into(), json!(false));
        f.insert("focus".into(), json!(active_in_list(list, names)));
        return Ok(f);
    }
    let previous = record.and_then(|r| r.previous).filter(|p| !names.dnd.contains(p));
    let rows = modes(list, names);
    let back = previous.as_ref().and_then(|p| {
        rows.iter()
            .find(|e| e.label.as_deref().map(clean).as_deref() == Some(p.as_str()))
            .or_else(|| rows.iter().find(|e| matches(e.label.as_deref(), std::slice::from_ref(p))))
            .map(|e| (*e).clone())
    });
    let row = back.unwrap_or(dnd);
    tap_row(ctx, list, &row).await?;
    let done = read_until(ctx, |s| !dnd_row(s, names).is_some_and(selected)).await?;
    let Some(s) = done else { return Err(not_changed()) };
    forget(&ctx.udid);
    f.insert("on".into(), json!(false));
    f.insert("changed".into(), json!(true));
    f.insert("focus".into(), json!(active_in_list(&s, names)));
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::fake::{el, screen};

    fn names() -> Names {
        Names {
            controls: FOCUS_CONTROLS.iter().map(|s| s.to_string()).collect(),
            dnd: DND_NAMES.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn system(elements: Vec<Element>) -> Screen {
        let mut s = screen("x", 402.0, 874.0, elements);
        s.apps[0].name = None;
        s
    }

    #[test]
    fn mcp_dnd_labels_match_by_name_or_name_prefix() {
        let n = names();
        assert!(matches(Some("집중 모드"), &n.controls));
        assert!(matches(Some("집중 모드, 방해금지 모드"), &n.controls));
        assert!(!matches(Some("집중 모드들"), &n.controls));
        assert!(matches(Some("Do Not Disturb, Until tomorrow"), &n.dnd));
    }

    #[test]
    fn mcp_dnd_panels_are_told_apart() {
        let n = names();
        let cc = system(vec![el("f", "button", Some("집중 모드"), (20.0, 300.0, 150.0, 60.0))]);
        assert_eq!(panel(&cc, &n, false), Panel::ControlCenter);
        let list = system(vec![
            el("d", "button", Some("방해금지 모드"), (40.0, 200.0, 320.0, 60.0)),
            el("w", "button", Some("업무"), (40.0, 270.0, 320.0, 60.0)),
            el("o", "button", Some("다른 것"), (10.0, 270.0, 100.0, 60.0)),
        ]);
        assert_eq!(panel(&list, &n, false), Panel::List);
        assert_eq!(modes(&list, &n).len(), 2);
        let app = screen("설정", 402.0, 874.0, vec![el("f", "button", Some("집중 모드"), (0.0, 0.0, 10.0, 10.0))]);
        assert_eq!(panel(&app, &n, false), Panel::None);
        assert_eq!(panel(&system(vec![]), &n, true), Panel::None);
        assert_eq!(panel(&system(vec![]), &n, false), Panel::System);
    }

    #[test]
    fn mcp_dnd_unknown_action_is_refused_exactly() {
        let e = parse(&json!({"action": "maybe"})).unwrap_err();
        assert_eq!(e.message, "unknown action `maybe` (on, off, status)");
        assert_eq!(e.code, "invalid_argument");
        assert!(parse(&json!({"action": "on", "x": 1})).is_err());
        assert_eq!(parse(&json!({"action": "STATUS"})).unwrap(), Action::Status);
    }
}
