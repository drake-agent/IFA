//! `read` and `find` (accessibility.md §7, mcp.md `ifa_find`).

use std::time::Duration;

use serde_json::{Value, json};

use super::{FIND_ARGS, READ_ARGS, flag, get, screen_fields, strict, uint};
use crate::ctx::Ctx;
use crate::i18n::t;
use crate::model::link::Fresh;
use crate::model::tree::BuildOptions;
use crate::reply::Fields;
use crate::reply::{Fail, Res};
use crate::selector::Selector;

pub async fn read(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("read", &args, READ_ARGS)?;
    let app = flag(&m, "app")?;
    let opts = BuildOptions { all: flag(&m, "all")?, raw: flag(&m, "raw")? };
    let full = flag(&m, "full")? || opts.raw;
    let fresh = match uint(&m, "max_age_ms")? {
        Some(ms) => Fresh::MaxAge(Duration::from_millis(ms)),
        None => Fresh::Force,
    };
    let mut r = ctx.session.reading(fresh, full, opts).await?;
    if app && let Some(front) = r.screen.apps.first().cloned() {
        r.screen.elements.retain(|e| e.pid == front.pid);
        r.screen.apps = vec![front];
    }
    let mut f = screen_fields(&r);
    let pass = if full || r.screen.elements.iter().any(|e| e.identifier.is_some()) { "full" } else { "initial" };
    f.insert("pass".into(), json!(pass));
    if let Some(why) = &r.screen.display_unknown {
        f.insert(
            "warning".into(),
            json!({
                "code": crate::codes::DISPLAY_UNKNOWN,
                "message": format!("the display in use could not be told ({why}); the screen size may be that of the other display"),
                "hint": t(
                    "각 제스처는 전송 전에 화면을 다시 확인합니다. 이번 읽기에서 얻은 좌표는 화면을 새로 읽기 전까지 전송되지 않습니다. 폰을 접거나 펴는 중이라면 잠시 기다린 후 `ifa read`로 다시 읽어 주세요.",
                    "If the phone is folding or unfolding, wait briefly, then read again with `ifa read`. Each gesture rechecks the display before it is sent. Points from this reading will not be sent until there is a fresh screen reading.",
                ),
            }),
        );
    }
    Ok(f)
}

pub async fn find(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let m = strict("find", &args, FIND_ARGS)?;
    let sel = match get(&m, "selector") {
        Some(v) => Selector::from_value(v)?,
        None => return Err(Fail::invalid("find needs `selector`")),
    };
    let opts = BuildOptions { all: flag(&m, "all")?, raw: false };
    let full = sel.needs_ids();
    let r = ctx.session.reading(Fresh::Force, full, opts).await?;
    let found = sel.find(&r.screen);
    let mut f = Fields::new();
    f.insert("selector".into(), json!(sel.describe()));
    f.insert("count".into(), json!(found.len()));
    f.insert("elements".into(), json!(found));
    if full && !r.screen.elements.iter().any(|e| e.identifier.is_some()) {
        f.insert("note".into(), json!("this reading came without identifiers, so id= could not match; try again"));
    }
    Ok(f)
}
