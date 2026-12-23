//! A key on the temporary keyboard and a hardware button (scripting.md
//! §4.8, §4.9, §7).

use serde_json::{Value, json};

use super::{BUTTON_ARGS, KEY_ARGS, UNREAD_NOTE, after, may_have_gone_out, recent, sent_fields, strict, text};
use crate::ctx::Ctx;
use crate::keys::{parse_button, parse_key};
use crate::model::gesture::Gesture;
use crate::reply::{Fail, Fields, Outcome, Res};

/// Return, keypad Enter and Space submit what is on screen.
fn submits(usage: u8) -> bool {
    matches!(usage, 0x28 | 0x58 | 0x2C)
}

pub async fn key(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("key", &args, KEY_ARGS)?;
    let Some(name) = text(&m, "key")? else { return Err(Fail::invalid("key needs a name")) };
    let combo = parse_key(name).map_err(Fail::invalid)?;
    let before = ctx.session.input_reading().await?;
    let submit = submits(combo.usage);
    ctx.session.send_keys(&before, &[combo], submit, may_have_gone_out).await?;
    let after = after(ctx, 480, 0, 0).await;
    let mut f = sent_fields(&before.screen, after.as_ref());
    f.insert("key".into(), json!(name));
    Ok(f)
}

pub async fn button(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("button", &args, BUTTON_ARGS)?;
    let Some(name) = text(&m, "button")? else { return Err(Fail::invalid("button needs a name")) };
    let (page, usage, hold_ms) = parse_button(name).map_err(Fail::invalid)?;
    // The reading is only for comparing; a button goes out without one.
    let before = match recent(ctx, false).await {
        Ok(r) => Some(r.screen),
        Err(e) if e.code == crate::codes::AX_TIMEOUT && e.extra.get("phone_locked") != Some(&Value::Bool(true)) => None,
        Err(e) => return Err(e),
    };
    ctx.session.press(Gesture::Button { page, usage, hold_ms }).await.map_err(|f| match f.outcome {
        Outcome::Unknown if f.hint.is_none() => f.hint(may_have_gone_out()),
        _ => f,
    })?;
    let mut f = match &before {
        Some(screen) => {
            let after = after(ctx, 600, 0, 0).await;
            sent_fields(screen, after.as_ref())
        }
        None => {
            let mut f = Fields::new();
            f.insert("sent".into(), json!(true));
            f.insert("verified".into(), json!(false));
            f.insert("note".into(), json!(UNREAD_NOTE));
            f
        }
    };
    f.insert("button".into(), json!(name));
    Ok(f)
}
