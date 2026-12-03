//! `ifa ready` (cli.md §3.8): a look-only check that the phone
//! can run a scenario now, in five rows, and the opt-in gate that runs it
//! before a script, a saved script or a batch (scripting.md §9).
//!
//! Look only: the probes open the route, ask lockdown and take one reading
//! that never restarts the accessibility service. Nothing reaches the
//! screen. Facts are gathered first; turning them into rows is pure.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::codes;
use crate::ctx::Ctx;
use crate::model::link::{Battery, Look};
use crate::model::tree::Screen;
use crate::reply::{Fail, Fields, Res};

#[cfg(test)]
mod tests;

/// The row ids, in order.
pub const ROWS: [&str; 5] = ["connected", "unlocked", "uncovered", "battery", "accessibility"];
/// The whole check's limit (also the gate's share of a scenario's budget).
pub const LIMIT: Duration = Duration::from_secs(30);
/// At or below this percent and not charging, `battery` fails.
pub const LOW_BATTERY: u8 = 10;
/// Each probe's own limit.
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
const LOCK_LIMIT: Duration = Duration::from_secs(8);
const BATTERY_LIMIT: Duration = Duration::from_secs(8);
const LOOK_LIMIT: Duration = Duration::from_secs(20);

const LATE: &str = "no answer in time";
const NOT_CONNECTED: &str = "phone not connected";
const LOCKED: &str = "the phone is locked";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Fail,
    Unknown,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Fail => "fail",
            Status::Unknown => "unknown",
        }
    }
}

/// One row of the result.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub check: &'static str,
    pub status: Status,
    pub reason: String,
    /// What to do about a `fail`.
    pub hint: Option<String>,
}

impl Row {
    fn ok(check: &'static str, reason: impl Into<String>) -> Row {
        Row { check, status: Status::Ok, reason: reason.into(), hint: None }
    }
    fn unknown(check: &'static str, reason: impl Into<String>) -> Row {
        Row { check, status: Status::Unknown, reason: reason.into(), hint: None }
    }
    fn fail(check: &'static str, reason: impl Into<String>, hint: String) -> Row {
        Row { check, status: Status::Fail, reason: reason.into(), hint: Some(hint) }
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("check".into(), json!(self.check));
        m.insert("status".into(), json!(self.status.as_str()));
        m.insert("reason".into(), json!(self.reason));
        if let Some(h) = &self.hint {
            m.insert("hint".into(), json!(h));
        }
        Value::Object(m)
    }
}

/// What the probes found. The outer `None` of each: no answer in time (or
/// not started before the time ran out).
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub connected: Option<Result<(), String>>,
    /// lockdown `PasswordProtected`; inner `None` = could not be read.
    pub locked: Option<Option<bool>>,
    pub battery: Option<Option<Battery>>,
    /// Not taken on a locked phone.
    pub look: Option<Look>,
}

/// What is in front of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cover {
    /// A named app is in front.
    Clear,
    /// A system surface (an alert, a banner, Control Center or Notification
    /// Center) is in front of a named app.
    Covered,
    /// Only system surfaces are listed: the home screen, the lock screen and
    /// a system panel look alike in the tree.
    Unsure,
}

/// Whether something system covers the app in front. The reading lists the
/// app in front first; a system surface has no name (`Screen::system_front`).
pub fn cover(screen: &Screen) -> Cover {
    match screen.apps.first() {
        None => Cover::Unsure,
        Some(a) if a.name.is_some() => Cover::Clear,
        Some(_) if screen.apps.iter().any(|a| a.name.is_some()) => Cover::Covered,
        Some(_) => Cover::Unsure,
    }
}

fn pick(ko: bool, k: &str, e: &str) -> String {
    if ko { k.to_string() } else { e.to_string() }
}

/// The five rows from the facts. A locked phone fails only `unlocked`; a
/// phone that is not reachable fails only `connected`.
pub fn rows(f: &Facts, ko: bool) -> Vec<Row> {
    let connected = match &f.connected {
        Some(Ok(())) => Row::ok("connected", "the phone answers"),
        Some(Err(_)) => Row::fail(
            "connected",
            "the phone's connection did not open or did not answer",
            pick(
                ko,
                "폰을 USB로 연결하거나 컴퓨터와 같은 LAN에 연결한 뒤 `ifa doctor`로 점검하세요.",
                "Connect the phone by USB or to the same LAN as this computer, then check with `ifa doctor`.",
            ),
        ),
        None => Row::unknown("connected", LATE),
    };
    if connected.status == Status::Fail {
        let mut out = vec![connected];
        out.extend(ROWS[1..].iter().map(|id| Row::unknown(id, NOT_CONNECTED)));
        return out;
    }

    let locked = matches!(f.locked, Some(Some(true)));
    let unlocked = match f.locked {
        Some(Some(true)) => Row::fail(
            "unlocked",
            "the phone reports that it is locked",
            pick(ko, "폰 잠금을 풀어 주세요.", "Unlock the phone."),
        ),
        Some(Some(false)) => Row::ok("unlocked", "the phone reports that it is not locked"),
        Some(None) => Row::unknown("unlocked", "the lock state could not be read"),
        None => Row::unknown("unlocked", LATE),
    };

    let unreadable = "the screen could not be read";
    let uncovered = if locked {
        Row::unknown("uncovered", LOCKED)
    } else {
        match &f.look {
            Some(Look::Seen(s)) => match cover(s) {
                Cover::Clear => Row::ok("uncovered", "an app is in front"),
                Cover::Covered => Row::fail(
                    "uncovered",
                    "a system alert, banner or panel is in front of the app",
                    pick(
                        ko,
                        "폰 화면에서 알림, 배너, 제어 센터나 알림 센터를 닫은 뒤 다시 시도하세요.",
                        "Close the alert, banner, Control Center or Notification Center on the phone, then try again.",
                    ),
                ),
                Cover::Unsure => Row::unknown("uncovered", "only system screens are in front"),
            },
            Some(_) => Row::unknown("uncovered", unreadable),
            None => Row::unknown("uncovered", LATE),
        }
    };

    let battery = match f.battery {
        Some(Some(Battery { level, charging: Some(false) })) if level <= LOW_BATTERY => Row::fail(
            "battery",
            format!("the battery is at {level}% and not charging"),
            pick(ko, "폰을 충전기에 연결하세요.", "Plug the phone into a charger."),
        ),
        Some(Some(Battery { level, charging })) => {
            let how = match charging {
                Some(true) => ", charging",
                Some(false) => "",
                None => ", charging not known",
            };
            Row::ok("battery", format!("the battery is at {level}%{how}"))
        }
        Some(None) => Row::unknown("battery", "the battery level could not be read"),
        None => Row::unknown("battery", LATE),
    };

    let accessibility = if locked {
        Row::unknown("accessibility", LOCKED)
    } else {
        match &f.look {
            Some(Look::Seen(_)) => Row::ok("accessibility", "the screen was read"),
            Some(Look::Silent) => Row::fail(
                "accessibility",
                "the phone's screen-reading service gave no answer",
                pick(
                    ko,
                    "폰의 화면 읽기 서비스가 응답하지 않습니다. `ifa read`를 한 번 실행하면 ifa가 서비스 재시작을 시도합니다. 계속되면 폰을 재시동하세요.",
                    "The phone's screen-reading service is not answering. Run `ifa read` once and ifa tries restarting it; if that does not help, restart the phone.",
                ),
            ),
            Some(Look::Failed(_)) => Row::unknown("accessibility", unreadable),
            None => Row::unknown("accessibility", LATE),
        }
    };

    vec![connected, unlocked, uncovered, battery, accessibility]
}

/// `probe` within its own limit and what is left until `deadline`; `None`
/// when it did not answer in time or the time was already up.
async fn probe<T>(deadline: Instant, own: Duration, fut: impl std::future::Future<Output = T>) -> Option<T> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return None;
    }
    tokio::time::timeout(left.min(own), fut).await.ok()
}

/// Gather the facts within `limit`. Look only.
pub async fn facts(ctx: &mut Ctx, limit: Duration) -> Facts {
    let deadline = Instant::now() + limit;
    let mut f = Facts { connected: probe(deadline, CONNECT_LIMIT, ctx.session.reachable()).await, ..Facts::default() };
    if !matches!(f.connected, Some(Ok(()))) {
        return f;
    }
    f.locked = probe(deadline, LOCK_LIMIT, ctx.session.password_protected()).await;
    f.battery = probe(deadline, BATTERY_LIMIT, ctx.session.battery()).await;
    if !matches!(f.locked, Some(Some(true))) {
        f.look = probe(deadline, LOOK_LIMIT, ctx.session.look()).await;
    }
    f
}

/// The ids of the `fail` rows.
pub fn failing(rows: &[Row]) -> Vec<&'static str> {
    rows.iter().filter(|r| r.status == Status::Fail).map(|r| r.check).collect()
}

/// `{ready, failing, checks}`.
pub fn result(rows: &[Row]) -> Fields {
    let failing = failing(rows);
    let mut f = Fields::new();
    f.insert("ready".into(), json!(failing.is_empty()));
    f.insert("failing".into(), json!(failing));
    f.insert("checks".into(), Value::Array(rows.iter().map(Row::to_json).collect()));
    f
}

/// The `ready` command. `ready: false` is an answer, not an error.
pub async fn run(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    if let Some(k) = args.as_object().and_then(|m| m.keys().next()) {
        return Err(Fail::invalid(format!("ready takes no `{k}`")));
    }
    let f = facts(ctx, LIMIT).await;
    Ok(result(&rows(&f, crate::i18n::is_korean())))
}

// ---- the gate ----

/// Take `check_ready` out of a script or batch request: whether the gate
/// runs. An explicit value wins over the config key (`[script] check_ready`).
pub fn gate_wanted(args: &mut Value, default: bool) -> Res<bool> {
    let Some(m) = args.as_object_mut() else { return Ok(default) };
    match m.remove("check_ready") {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(b),
        Some(_) => Err(Fail::invalid("`check_ready` takes true or false")),
    }
}

/// The `phone_not_ready` failure naming every failing row.
pub fn not_ready(rows: &[Row]) -> Fail {
    let failing = failing(rows);
    let hints: Vec<&str> = rows.iter().filter(|r| r.status == Status::Fail).filter_map(|r| r.hint.as_deref()).collect();
    Fail::not_sent(codes::PHONE_NOT_READY, format!("the phone is not ready: {}", failing.join(", ")))
        .hint(hints.join(" "))
        .with("failing", json!(failing))
        .with("checks", Value::Array(rows.iter().map(Row::to_json).collect()))
}

/// The gate: the ready check before a scenario's first side effect. Any
/// `fail` row stops it with nothing sent. A check that gives no result
/// within its time also stops it (fail closed).
pub async fn gate(ctx: &mut Ctx) -> Res<()> {
    gate_within(ctx, LIMIT).await
}

pub(crate) async fn gate_within(ctx: &mut Ctx, limit: Duration) -> Res<()> {
    let ko = crate::i18n::is_korean();
    // The probes keep to `limit`; the outer bound only catches a probe that
    // does not stop when its time is up.
    let Ok(f) = tokio::time::timeout(limit + Duration::from_secs(2), facts(ctx, limit)).await else {
        let secs = limit.as_secs();
        return Err(Fail::not_sent(codes::PHONE_NOT_READY, format!("the ready check gave no result within {secs} s"))
            .hint(pick(ko, "`ifa ready`로 폰 상태를 확인하세요.", "Check the phone with `ifa ready`.")));
    };
    let rows = rows(&f, ko);
    if failing(&rows).is_empty() { Ok(()) } else { Err(not_ready(&rows)) }
}
