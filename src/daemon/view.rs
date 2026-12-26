//! A `view` request (view.md §4): open the video holding the session, reply
//! with the decoder setup, then pump frames on the same connection with the
//! session let go, so every other command keeps running. Opening, and the
//! phone cleanup at the end, each hold the session for the `view` budget and
//! are watched; the frame stream is not a hold.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::request::take_turn;
use super::response::{Back, final_reply};
use super::{Daemon, ctx_of, ms};
use crate::client::Conn;
use crate::i18n::t;
use crate::reply::{Fail, envelope};

pub(super) async fn serve(
    daemon: Arc<Daemon>,
    mut conn: Conn,
    back: Option<Arc<Back>>,
    args: Value,
    budget: Duration,
    received: Instant,
) {
    daemon.touch();
    let Some(mut state) = take_turn(&daemon, &mut conn, budget, back.clone()).await else { return };
    daemon.touch();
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
    // The hold lasts until the first reply is written; the frame stream is
    // not a hold.
    let open = match opened {
        Ok(o) => o,
        Err(f) => {
            log_line(&daemon, &f, received);
            final_reply(&mut conn, back.as_deref(), &f.to_json(ms(received))).await;
            drop(state);
            daemon.touch();
            return;
        }
    };
    crate::events::record("daemon.command", "ok", ms(received), json!({"udid": daemon.udid, "command": "view"}));
    final_reply(&mut conn, back.as_deref(), &envelope(Ok(open.fields.clone()), ms(received))).await;
    drop(state);
    daemon.touch();
    let ended = crate::view::stream::pump(conn, open).await;
    daemon.touch();
    if ended.stop_phone {
        let mut state = daemon.session.take(budget, None).await;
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
