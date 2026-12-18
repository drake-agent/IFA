//! `type` (scripting.md §5, device-protocol.md §11): text goes onto the
//! phone's clipboard and is pasted with Cmd+V through a temporary
//! keyboard, then the field is read back. The user's clipboard is put back
//! where that can be done safely.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use crate::actions::{flag, strict, text};
use crate::ax::build::value_text;
use crate::ctx::Ctx;
use crate::i18n::t;
use crate::model::gesture::KeyCombo;
use crate::model::link::Fresh;
use crate::model::tree::{BuildOptions, Element, Screen};
use crate::reply::{Fail, Fields, Outcome, Res};

/// The keys `type` takes.
pub const ARGS: &[&str] = &["text", "clear", "submit"];

const CMD: u8 = 0xE3;
const MAX_BYTES: usize = 1024 * 1024;

fn with_cmd(usage: u8) -> KeyCombo {
    KeyCombo { usage, modifiers: [Some(CMD), None, None, None] }
}

/// The hint every failure after input carries.
fn already_sent() -> String {
    t(
        "입력은 이미 전송되었습니다. 자동으로 다시 보내거나 다시 입력하거나 제출하지 마세요. 먼저 `ifa read` 또는 스크린샷으로 화면을 확인하세요.",
        "The input has already been sent. Do not automatically resend, retype, or submit it. First check the screen with `ifa read` or a screenshot.",
    )
}

/// The clipboard note when something copied in an app could not be put back.
fn clipboard_note() -> String {
    t(
        "앱 안에서 복사하신 클립보드 내용은 복원하지 못했습니다. 그 내용을 읽으면 폰 클립보드가 약 1분 동안 멈추기 때문에 읽지 않았습니다. 입력한 텍스트는 클립보드에서 제거했습니다.",
        "Content you copied inside an app could not be restored. ifa avoided reading it because that would stall the phone's clipboard for about a minute. The typed text has been removed from the clipboard.",
    )
}

/// What was asked.
struct Ask {
    text: String,
    clear: bool,
    submit: bool,
}

fn parse(args: &Value) -> Res<Ask> {
    let m = strict("type", args, ARGS)?;
    let text = text(&m, "text")?.unwrap_or("").to_string();
    let clear = flag(&m, "clear")?;
    let submit = flag(&m, "submit")?;
    if text.is_empty() && !clear {
        return Err(Fail::invalid("nothing to type"));
    }
    if text.len() > MAX_BYTES {
        return Err(Fail::invalid("text is larger than 1 MiB"));
    }
    Ok(Ask { text, clear, submit })
}

/// The one field with the keyboard.
fn focused(screen: &Screen) -> Res<Element> {
    let fields: Vec<&Element> = screen.elements.iter().filter(|e| e.focused).collect();
    match fields.as_slice() {
        [one] => Ok((*one).clone()),
        _ => Err(Fail::not_sent(crate::codes::NO_FOCUSED_FIELD, "no text field has the keyboard right now")
            .hint(t(
                "키보드가 나타나도록 먼저 `ifa tap`으로 입력란을 누르세요.",
                "First tap the input field using `ifa tap` to bring up the keyboard.",
            ))
            .with("screen_summary", screen.summary(12))),
    }
}

/// What the field holds after the keys: the attribute asked every 100 ms
/// from 200 ms on, until it differs from before or 1.5 s passed; when the
/// phone never answers, the same element in a full reading. `None` = unknown.
async fn observe_value(ctx: &mut Ctx, field: &Element, before: Option<&str>) -> Option<String> {
    tokio::time::sleep(Duration::from_millis(200)).await;
    let start = Instant::now();
    let mut answered: Option<Option<String>> = None;
    if let Some(key) = field.key {
        loop {
            if let Ok(Some(v)) = ctx.session.attribute(key, 53, Duration::from_secs(1)).await {
                let now = value_text(Some(&v));
                let differs = now.as_deref() != before || before.is_none();
                answered = Some(now);
                if differs {
                    break;
                }
            }
            if start.elapsed() >= Duration::from_millis(1500) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    if let Some(v) = answered {
        return v;
    }
    let r = ctx.session.reading(Fresh::Force, true, BuildOptions::default()).await.ok()?;
    r.screen.elements.iter().find(|e| e.id == field.id).and_then(|e| e.value.clone())
}

/// The warning for what the field shows (§5 step 8), first row that holds.
fn warning_of(clear_only: bool, before: Option<&str>, value: Option<&str>) -> Option<&'static str> {
    let Some(value) = value else { return Some("value_unreadable") };
    if clear_only {
        return (!value.is_empty()).then_some("clear_not_observed");
    }
    if Some(value) == before {
        Some("value_unchanged")
    } else if value.is_empty() {
        Some("value_empty")
    } else if before.is_none() {
        Some("value_change_unknown")
    } else {
        None
    }
}

fn warning_json(code: &str) -> Value {
    let message = match code {
        "value_unreadable" => "the field's text could not be read back",
        "clear_not_observed" => "the field still shows text after clearing",
        "value_unchanged" => "the field shows the same text as before",
        "value_empty" => "the field is empty after typing",
        _ => "the field's text before typing was not known, so a change cannot be told",
    };
    let hint = if code == "value_unchanged" {
        t(
            "자동으로 다시 입력하지 마세요. `ifa read`나 스크린샷으로 확인하세요. 붙여넣기가 막혔다면 설정 → 앱 → 해당 앱 → 다른 앱에서 붙여넣기 → 허용을 확인하세요.",
            "Do not retype automatically; check with `ifa read` or a screenshot. If pasting was blocked, look at Settings → Apps → the app → Paste from Other Apps → Allow.",
        )
    } else {
        t(
            "자동으로 다시 입력하지 마세요. `ifa read`나 스크린샷으로 확인하세요.",
            "Do not retype automatically; check with `ifa read` or a screenshot.",
        )
    };
    json!({"code": code, "message": message, "hint": hint})
}

/// Fields as extras on a failure.
fn fail_with(mut f: Fail, fields: &Fields) -> Fail {
    for (k, v) in fields {
        f = f.with(k, v.clone());
    }
    f
}

pub async fn run(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let ask = parse(&args)?;
    let clear_only = ask.text.is_empty();
    let before = ctx.session.reading(Fresh::Force, false, BuildOptions::default()).await?;
    let mut combos = Vec::new();
    if ask.clear {
        combos.extend([with_cmd(0x04), KeyCombo::plain(0x2A)]);
    }
    if !clear_only {
        combos.push(with_cmd(0x19));
    }
    let field = focused(&before.screen);
    let (field, pasted) =
        ctx.session.paste(&before.screen, ask.submit, field, &ask.text, &combos, already_sent).await?;

    let value_before = field.value.clone();
    let value = observe_value(ctx, &field, value_before.as_deref()).await;
    let (restored, app_content_lost) = ctx.session.restore_clipboard(pasted).await;
    let note = app_content_lost.then(clipboard_note);
    let warn = warning_of(clear_only, value_before.as_deref(), value.as_deref());

    let mut f = Fields::new();
    f.insert("sent".into(), json!(true));
    f.insert("verified".into(), json!(value.is_some()));
    f.insert("value_before".into(), json!(value_before));
    f.insert("value".into(), json!(value));
    let value_changed = match (&value_before, &value) {
        (Some(a), Some(b)) => json!(a != b),
        _ => Value::Null,
    };
    f.insert("value_changed".into(), value_changed);
    f.insert("field".into(), field.brief());
    f.insert("submit_sent".into(), json!(false));
    f.insert("clipboard_restored".into(), json!(restored));
    if let Some(code) = warn {
        f.insert("warning".into(), warning_json(code));
    }
    if let Some(n) = note {
        f.insert("clipboard_note".into(), json!(n));
    }

    let mut failure: Option<Fail> = None;
    if ask.submit && warn.is_none() {
        failure = submit(ctx, &mut f).await.err();
    } else if ask.submit {
        failure = Some(
            Fail::unknown(
                crate::codes::TYPE_NOT_VERIFIED,
                "the input was sent, but its effect is uncertain; Return was not sent",
            )
            .hint(already_sent()),
        );
    }

    ctx.session.close_keyboard().await;
    ctx.session.invalidate_readings();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = ctx.session.reading(Fresh::Force, true, BuildOptions::default()).await.ok();
    let screen_changed = match &after {
        Some(a) => json!(before.screen.signature() != a.screen.signature()),
        None => Value::Null,
    };
    f.insert("screen_changed".into(), screen_changed);
    match failure {
        // A refusal of the guard or an app rule keeps its own shape (guard.md §1.8).
        Some(fail) if [crate::codes::GUARDED_ACTION, crate::codes::APP_RULE_REFUSED].contains(&fail.code.as_str()) => {
            Err(fail)
        }
        Some(fail) => Err(fail_with(fail, &f)),
        None => Ok(f),
    }
}

/// Return after the text, judged again on a fresh reading (the text may
/// have brought up a pay button).
async fn submit(ctx: &mut Ctx, f: &mut Fields) -> Res<()> {
    let now = match ctx.session.reading(Fresh::Force, false, BuildOptions::default()).await {
        Ok(r) => r,
        Err(e) => {
            return Err(e
                .outcome(Outcome::Unknown)
                .hint(already_sent())
                .with("text_typed", true)
                .with("return_sent", false));
        }
    };
    let pressed = match ctx.session.press_return(&now.screen, already_sent).await {
        Ok(pressed) => pressed,
        Err(refused) => return Err(refused.with("text_typed", true).with("return_sent", false)),
    };
    match pressed {
        Ok(()) => {
            f.insert("submit_sent".into(), json!(true));
            Ok(())
        }
        Err(e) => {
            f.insert("submit_sent".into(), Value::Null);
            Err(e)
        }
    }
}
