//! A `view` request (view.md §4): open the video under the session lock,
//! reply with the decoder setup, then pump frames on the same connection
//! with the lock released, so every other command keeps running.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Daemon, ctx_of, ms, reply};
use crate::client::Conn;
use crate::i18n::t;
use crate::reply::{Fail, envelope};

pub(super) async fn serve(daemon: Arc<Daemon>, mut conn: Conn, args: Value, received: Instant) {
    daemon.touch();
    let mut state = daemon.state.lock().await;
    daemon.touch();
    let budget = Duration::from_secs(crate::registry::budget_secs("view"));
    let opened = tokio::time::timeout(budget, async {
        let ctx = ctx_of(&daemon, &mut state);
        let limits = crate::record::Limits::default();
        crate::view::stream::open(&mut ctx.viewers, &mut ctx.session, args, limits).await
    })
    .await;
    let opened = match opened {
        Ok(r) => r,
        Err(_) => {
            let msg = format!("`view` did not finish within {} s", budget.as_secs());
            if let Some(ctx) = state.ctx.as_mut() {
                ctx.session.reset(&msg).await;
            }
            Err(Fail::not_sent(crate::codes::TIMEOUT, msg)
                .hint(t("잠시 뒤 다시 시도하세요.", "Try again in a moment.")))
        }
    };
    if let Some(ctx) = state.ctx.as_mut() {
        ctx.session.after_command().await;
        ctx.after_reset().await;
    }
    drop(state);
    daemon.touch();
    let open = match opened {
        Ok(o) => o,
        Err(f) => {
            log_line(&daemon, &f, received);
            reply(&mut conn, &f.to_json(ms(received))).await;
            return;
        }
    };
    crate::events::record("daemon.command", "ok", ms(received), json!({"udid": daemon.udid, "command": "view"}));
    reply(&mut conn, &envelope(Ok(open.fields.clone()), ms(received))).await;
    let ended = crate::view::stream::pump(conn, open).await;
    daemon.touch();
    if ended.stop_phone {
        let mut state = daemon.state.lock().await;
        if let Some(ctx) = state.ctx.as_mut() {
            crate::record::start::stop_on_phone(&mut ctx.session, &ended.session_id).await;
        }
    }
    daemon.touch();
}

fn log_line(daemon: &Daemon, f: &Fail, received: Instant) {
    crate::log::line(&format!("view -> {} {}", f.outcome.as_str(), f.code));
    crate::events::record(
        "daemon.command",
        "error",
        ms(received),
        json!({"udid": daemon.udid, "command": "view", "error": f.code}),
    );
}
