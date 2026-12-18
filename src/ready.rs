//! `ifa ready`: a look-only snapshot of whether the phone can run a scenario,
//! and the opt-in gate a script or batch passes before its first call.
//!
//! Every probe only reads: nothing here launches, taps, presses, unlocks,
//! dismisses, wakes the display, restarts a phone service or changes a
//! setting. Reasons and hints are fixed text: no screen text, no phone id.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use crate::codes;
use crate::ctx::Ctx;
use crate::model::link::{AxProbe, Battery};
use crate::model::tree::Screen;
use crate::reply::{Fail, Fields, Res};

/// The longest a check runs.
pub const LIMIT: Duration = Duration::from_secs(30);
/// At or below this percent a phone known not to charge fails `battery`.
const LOW_BATTERY: u8 = 10;

const NO_TIME: &str = "no answer in time";

#[derive(Debug, Clone, Copy, PartialEq)]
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

/// One row of the answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: &'static str,
    pub status: Status,
    pub reason: String,
    pub hint: Option<String>,
}

impl Row {
    fn ok(id: &'static str, reason: impl Into<String>) -> Row {
        Row { id, status: Status::Ok, reason: reason.into(), hint: None }
    }
    fn unknown(id: &'static str, reason: impl Into<String>) -> Row {
        Row { id, status: Status::Unknown, reason: reason.into(), hint: None }
    }
    fn fail(id: &'static str, reason: impl Into<String>, hint: String) -> Row {
        Row { id, status: Status::Fail, reason: reason.into(), hint: Some(hint) }
    }

    fn to_json(&self) -> Value {
        let mut v = json!({"id": self.id, "status": self.status.as_str(), "reason": self.reason});
        if let Some(h) = &self.hint {
            v["hint"] = json!(h);
        }
        v
    }
}

/// What the probes found; `None`: not asked, or not answered in time.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Facts {
    pub route: Option<Result<(), String>>,
    pub locked: Option<Option<bool>>,
    pub battery: Option<Battery>,
    pub ax: Option<AxProbe>,
    /// Control Center (or its Focus list) is in front.
    pub control_center: bool,
}

fn pick(ko: bool, k: &str, e: &str) -> String {
    if ko { k.to_string() } else { e.to_string() }
}

/// A system surface over an app (an alert, a banner, either Center), or
/// Control Center.
fn covered(screen: &Screen, control_center: bool) -> bool {
    control_center || (screen.system_front() && screen.apps.iter().any(|a| a.name.is_some()))
}

/// A system surface with no app under it: the Home Screen, or a panel pulled
/// over it (Control Center without its Focus control, Notification Center),
/// which the tree cannot tell apart.
fn home_or_panel(screen: &Screen) -> bool {
    screen.system_front() && screen.apps.iter().all(|a| a.name.is_none())
}

/// The five rows, in order, from what the probes found.
pub fn rows(f: &Facts, ko: bool) -> Vec<Row> {
    let connected = match &f.route {
        None => Row::unknown("connected", NO_TIME),
        Some(Ok(())) => Row::ok("connected", "the phone answers"),
        Some(Err(_)) => Row::fail(
            "connected",
            "the phone does not answer",
            pick(
                ko,
                "폰을 USB로 다시 연결하거나 같은 Wi-Fi에 두고, `ifa doctor`로 연결을 확인하세요.",
                "Reconnect the phone over USB or put it on the same Wi-Fi, then check the connection with `ifa doctor`.",
            ),
        ),
    };
    if connected.status == Status::Fail {
        let mut rows = vec![connected];
        for id in ["unlocked", "uncovered", "battery", "accessibility"] {
            rows.push(Row::unknown(id, "phone not connected"));
        }
        return rows;
    }
    let locked = matches!(f.locked, Some(Some(true)));

    let unlocked = match f.locked {
        None => Row::unknown("unlocked", NO_TIME),
        Some(None) => Row::unknown("unlocked", "the lock state could not be read"),
        Some(Some(false)) => Row::ok("unlocked", "the phone is not locked"),
        Some(Some(true)) => Row::fail(
            "unlocked",
            "the phone is locked",
            pick(ko, "폰 잠금을 해제하고 다시 시도하세요.", "Unlock the phone, then try again."),
        ),
    };

    let uncovered = match &f.ax {
        _ if locked => Row::unknown("uncovered", "the phone is locked"),
        None => Row::unknown("uncovered", NO_TIME),
        Some(AxProbe::Answered(Some(screen))) if covered(screen, f.control_center) => Row::fail(
            "uncovered",
            "a system alert, banner or panel is in front",
            pick(
                ko,
                "폰 화면의 알림, 배너, 제어 센터나 알림 센터를 닫고 다시 시도하세요.",
                "Close the alert, banner, Control Center or Notification Center on the phone, then try again.",
            ),
        ),
        Some(AxProbe::Answered(Some(screen))) if home_or_panel(screen) => {
            Row::unknown("uncovered", "the Home Screen or a system panel is in front")
        }
        Some(AxProbe::Answered(Some(_))) => Row::ok("uncovered", "nothing covers the app"),
        Some(_) => Row::unknown("uncovered", "the screen could not be read"),
    };

    let battery = match f.battery {
        None => Row::unknown("battery", NO_TIME),
        Some(Battery { charging: Some(true), .. }) => Row::ok("battery", "charging"),
        Some(Battery { level: Some(l), .. }) if l > LOW_BATTERY => Row::ok("battery", format!("{l}%")),
        Some(Battery { level: Some(l), charging: Some(false) }) => Row::fail(
            "battery",
            format!("{l}%, not charging"),
            pick(ko, "폰을 충전기에 연결하고 다시 시도하세요.", "Plug the phone into a charger, then try again."),
        ),
        Some(_) => Row::unknown("battery", "the battery could not be read"),
    };

    let accessibility = match &f.ax {
        _ if locked => Row::unknown("accessibility", "not checked while the phone is locked"),
        None => Row::unknown("accessibility", NO_TIME),
        Some(AxProbe::Answered(_)) => Row::ok("accessibility", "accessibility answers"),
        Some(AxProbe::Silent) => Row::fail(
            "accessibility",
            "accessibility gave no answer",
            pick(
                ko,
                "폰에서 아무 앱이나 한 번 열었다 닫은 뒤 다시 시도하세요. 계속 답이 없으면 폰을 재시동하세요.",
                "Open and close any app on the phone, then try again. If it stays silent, restart the phone.",
            ),
        ),
        Some(AxProbe::Closed) => Row::unknown("accessibility", "the accessibility connection closed"),
        Some(AxProbe::NotStarted) => Row::unknown("accessibility", "the accessibility connection could not be opened"),
    };

    vec![connected, unlocked, uncovered, battery, accessibility]
}

/// `{ready, failing, rows}`: `unknown` never makes `ready` false.
pub fn result(rows: &[Row]) -> Fields {
    let failing: Vec<&str> = rows.iter().filter(|r| r.status == Status::Fail).map(|r| r.id).collect();
    let mut f = Fields::new();
    f.insert("ready".into(), json!(failing.is_empty()));
    f.insert("failing".into(), json!(failing));
    f.insert("rows".into(), Value::Array(rows.iter().map(Row::to_json).collect()));
    f
}

/// Probe the phone once, until `deadline`. A probe not done by then leaves
/// its rows `unknown`; rows already found are kept. The slow accessibility
/// read goes last.
pub async fn facts(ctx: &mut Ctx, deadline: Instant) -> Facts {
    let mut f = Facts { route: timeout_at(deadline, ctx.session.route_answers()).await.ok(), ..Facts::default() };
    if !matches!(f.route, Some(Ok(()))) {
        return f;
    }
    f.locked = timeout_at(deadline, ctx.session.password_protected()).await.ok();
    f.battery = timeout_at(deadline, ctx.session.battery()).await.ok();
    if f.locked != Some(Some(true)) {
        f.ax = timeout_at(deadline, ctx.session.ax_probe()).await.ok();
        if let Some(AxProbe::Answered(Some(screen))) = &f.ax {
            f.control_center = crate::dnd::control_center_open(ctx, screen);
        }
    }
    f
}

/// The check: rows found by `deadline`, hints in the user's language.
pub async fn check(ctx: &mut Ctx, deadline: Instant) -> Fields {
    let f = facts(ctx, deadline).await;
    result(&rows(&f, crate::i18n::is_korean()))
}

/// `ifa ready` / `ifa_ready`: no arguments, the 30 s limit.
pub async fn run(ctx: &mut Ctx, _args: Value) -> Res<Fields> {
    Ok(check(ctx, Instant::now() + LIMIT).await)
}

/// Take `check_ready` out of a script or batch request: whether the gate
/// runs. Absent or null follows the config; `true` or `false` decides.
pub fn wanted(mut args: Value, config_on: bool) -> Res<(Value, bool)> {
    let asked = args.as_object_mut().and_then(|m| m.remove("check_ready"));
    let on = match asked {
        None | Some(Value::Null) => config_on,
        Some(Value::Bool(b)) => b,
        Some(_) => return Err(Fail::invalid("`check_ready` must be true or false")),
    };
    Ok((args, on))
}

/// The gate's end: 30 s from now, or the request's own deadline if sooner.
pub fn gate_deadline(request_deadline: Instant) -> Instant {
    (Instant::now() + LIMIT).min(request_deadline)
}

/// The gate's verdict on a check result: go on, or `phone_not_ready`
/// naming every failing row (in the message and in a top-level `failing`).
/// A check that learned nothing (no `ready`, or not one row answered)
/// fails closed.
pub fn verdict(result: &Fields) -> Res<()> {
    let answered =
        result.get("rows").and_then(Value::as_array).is_some_and(|rows| rows.iter().any(|r| r["status"] != "unknown"));
    let failing: Vec<String> = result
        .get("failing")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let hint = crate::i18n::t(
        "`ifa ready`로 항목별 상태와 고치는 방법을 확인하세요. 아무것도 보내지 않았습니다.",
        "See each row and how to fix it with `ifa ready`. Nothing was sent.",
    );
    match result.get("ready").and_then(Value::as_bool).filter(|_| answered) {
        Some(true) => Ok(()),
        Some(false) => {
            Err(Fail::not_sent(codes::PHONE_NOT_READY, format!("the phone is not ready: {}", failing.join(", ")))
                .hint(hint)
                .with("failing", json!(failing)))
        }
        None => Err(Fail::not_sent(
            codes::PHONE_NOT_READY,
            "the readiness check got no answer from the phone in time, so nothing was sent",
        )
        .hint(hint)
        .with("failing", json!([]))),
    }
}

#[cfg(test)]
mod tests;
