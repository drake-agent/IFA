//! The screen checks (device-protocol.md §16.2): lock, Settings in front,
//! the accessibility tree, and the touch test that scrolls Settings.

use serde_json::{Value, json};

use super::{Check, Status, limited, pick};
use crate::ctx::Ctx;
use crate::model::link::Fresh;
use crate::model::tree::{Mark, Screen};

const SETTINGS: &str = "com.apple.Preferences";

/// What launching Settings showed.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Launched {
    pub foreground: bool,
    pub pid: Option<i64>,
}

/// What the forced reading after the launch showed.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Seen {
    pub pids: Vec<i64>,
    pub elements: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct LockFacts {
    /// lockdown `PasswordProtected`; `None` = not known.
    pub locked: Option<bool>,
    /// The developer disk image check passed.
    pub ddi_ok: bool,
    pub launch: Option<Result<Launched, String>>,
    pub reading: Option<Result<Seen, String>>,
}

fn unreadable_action(ko: bool) -> String {
    pick(
        ko,
        "폰의 화면 읽기 서비스(axauditd)가 응답하지 않습니다. ifa가 이 서비스의 재시작을 이미 시도했거나 2분 안에 시도합니다. 잠시 후 `ifa doctor`를 다시 실행하고, 문제가 계속되면 폰을 재시동하세요.",
        "The phone's screen-reading service (axauditd) is not responding. ifa has already attempted to restart it, or will attempt that within 2 minutes. Run `ifa doctor` again shortly; if the problem persists, restart the phone.",
    )
}

/// `screen_unlocked`, `settings_in_front`, `accessibility_tree`; and
/// whether the tree check passed (the touch test needs it).
pub(super) fn lock_checks(f: &LockFacts, ko: bool) -> (Vec<Check>, bool) {
    if f.locked == Some(true) {
        let c = Check::new("screen_unlocked", true, Status::Fail)
            .detail("the phone reports that it is locked")
            .action(pick(ko, "폰 잠금을 풀어 주세요.", "Unlock the phone."));
        return (vec![c], false);
    }
    let not_front = || Check::new("accessibility_tree", true, Status::Skipped).detail("Settings is not in front");
    if !f.ddi_ok {
        let c = Check::new("screen_unlocked", true, Status::Skipped).detail("developer services unavailable");
        return (vec![c, not_front()], false);
    }
    let launched = f.launch.as_ref();
    let pid = launched.and_then(|l| l.as_ref().ok()).and_then(|l| l.pid);
    let at_launch = launched.is_some_and(|l| l.as_ref().is_ok_and(|l| l.foreground));
    let reading = f.reading.as_ref();
    let on_reading = pid.is_some_and(|p| reading.is_some_and(|r| r.as_ref().is_ok_and(|s| s.pids.contains(&p))));
    let in_front = at_launch || on_reading;

    let unlocked = if f.locked == Some(false) {
        Check::new("screen_unlocked", true, Status::Ok).detail("lockdown: not locked")
    } else if in_front {
        Check::new("screen_unlocked", true, Status::Ok).detail("lockdown did not say; Settings came to the front")
    } else if reading.is_some_and(|r| r.is_ok()) {
        Check::new("screen_unlocked", true, Status::Ok).detail("lockdown did not say; the screen can be read")
    } else {
        Check::new("screen_unlocked", true, Status::Skipped)
            .detail("lockdown did not say, and the screen cannot be read")
    };

    let settings = match (launched, reading) {
        (Some(Err(e)), _) => Check::new("settings_in_front", true, Status::Fail).detail(e.clone()).action(pick(
            ko,
            "설정 앱을 열 수 없어요. 폰 화면을 확인한 뒤 다시 시도하세요.",
            "Couldn't open Settings. Check the phone screen, then retry.",
        )),
        _ if in_front => Check::new("settings_in_front", true, Status::Ok),
        (_, Some(Ok(_))) => Check::new("settings_in_front", true, Status::Fail)
            .detail("Settings was launched but another screen is in front")
            .action(pick(
                ko,
                "설정 앱이 화면 맨 앞에 표시되지 않았어요. 폰에서 창이나 알림이 가리고 있는지 확인하세요.",
                "Settings didn't come to the foreground. Check the phone screen for a window or alert blocking it.",
            )),
        _ => Check::new("settings_in_front", true, Status::Skipped).detail("the screen cannot be read"),
    };

    let tree = match reading {
        Some(Err(e)) => {
            Check::new("accessibility_tree", true, Status::Fail).detail(e.clone()).action(unreadable_action(ko))
        }
        _ if !in_front => not_front(),
        Some(Ok(s)) if s.elements > 1 => {
            Check::new("accessibility_tree", true, Status::Ok).detail(format!("{} elements", s.elements))
        }
        _ => Check::new("accessibility_tree", true, Status::Fail).action(pick(
            ko,
            "폰 화면이 켜져 있는지 확인한 뒤 다시 시도하세요.",
            "Check that the phone's screen is on, then try again.",
        )),
    };
    let tree_ok = tree.status == Status::Ok;
    (vec![unlocked, settings, tree], tree_ok)
}

/// What launching Settings and the forced reading after it showed.
pub(super) struct SettingsFacts {
    pub launch: Option<Result<Launched, String>>,
    pub reading: Option<Result<Seen, String>>,
    pub screen: Option<Screen>,
}

/// Settings launched and a forced reading after it.
pub(super) async fn settings_facts(ctx: &mut Ctx) -> SettingsFacts {
    let args = json!({"app": SETTINGS, "restart": false, "arguments": [], "environment": {}});
    let launch = match limited(crate::actions::launch(ctx, args)).await {
        Some(Ok(f)) => Ok(Launched {
            foreground: f.get("foreground") == Some(&Value::Bool(true)),
            pid: f.get("pid").and_then(Value::as_i64),
        }),
        Some(Err(e)) => Err(e.message),
        None => Err("no answer within 15 s".into()),
    };
    let (reading, screen) = match limited(ctx.session.reading(Fresh::Force, false, Default::default())).await {
        Some(Ok(r)) => (
            Ok(Seen { pids: r.screen.apps.iter().map(|a| a.pid).collect(), elements: r.screen.elements.len() }),
            Some(r.screen),
        ),
        Some(Err(e)) => (Err(e.message), None),
        None => (Err("no answer within 15 s".into()), None),
    };
    SettingsFacts { launch: Some(launch), reading: Some(reading), screen }
}

async fn fresh_signature(ctx: &mut Ctx) -> Result<Vec<Mark>, String> {
    match limited(ctx.session.reading(Fresh::Force, false, Default::default())).await {
        Some(Ok(r)) => Ok(r.screen.signature()),
        Some(Err(e)) => Err(e.message),
        None => Err("no answer within 15 s".into()),
    }
}

async fn scroll(ctx: &mut Ctx, direction: &str) -> Result<(), String> {
    let args = json!({"direction": direction, "until": null, "max": null});
    match limited(crate::actions::scroll(ctx, args)).await {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(e.message),
        None => Err("no answer within 15 s".into()),
    }
}

/// Scroll Settings down and back; one more try the other way first.
pub(super) async fn touch_test(ctx: &mut Ctx, before: &Screen, ko: bool) -> Check {
    let fail_action = pick(
        ko,
        "설정 → 개발자 → 'UI 자동화 활성화'를 켠 뒤 다시 시도하세요. 계속 실패하면 폰을 재시동하세요.",
        "Switch on Settings → Developer → Enable UI Automation, then give it another try. If that still fails, restart the phone.",
    );
    let fail = |d: String| Check::new("touch_input", true, Status::Fail).detail(d).action(fail_action.clone());
    let start = before.signature();
    let run = async {
        scroll(ctx, "down").await?;
        if fresh_signature(ctx).await? != start {
            scroll(ctx, "up").await?;
            return Ok(None);
        }
        scroll(ctx, "up").await?;
        let up = fresh_signature(ctx).await?;
        scroll(ctx, "down").await?;
        if up != start || fresh_signature(ctx).await? != up {
            return Ok(Some("the first drag did not move the screen; the second did"));
        }
        Err("the drags were sent but the screen did not move".to_string())
    };
    match run.await {
        Ok(None) => Check::new("touch_input", true, Status::Ok),
        Ok(Some(d)) => Check::new("touch_input", true, Status::Ok).detail(d),
        Err(e) => fail(e),
    }
}
