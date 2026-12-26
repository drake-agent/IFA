//! One client request from its line to its reply: waits for its turn, runs it
//! within its budget, and keeps the unknown-outcome hold until the reply is out.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use super::dispatch::dispatch;
use super::hold::Held;
use super::response::{Back, final_reply, reply};
use super::{Daemon, STOPPED_REASON, ms, pause_watch, unknown_hold_path, view};
use crate::client::Conn;
use crate::i18n::t;
use crate::log;
use crate::registry::Run;
use crate::reply::{Fail, envelope};

#[derive(Deserialize)]
struct Request {
    build: String,
    cmd: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    pause_file: Option<PathBuf>,
    #[serde(default)]
    default_scope: bool,
}

/// Wait for this request's turn at the session. While it waits, each time the
/// running request changes, tell the client which one runs and for how long it
/// has run (a `queued` line). The turn is taken while a line is still being
/// written, so a client that stops reading never holds the session unwatched;
/// the line is finished after. When the turn comes, the session is held for
/// `budget` (the watchdog counts from here); say so (a `started` line)
/// before any work. `None` when a line cannot be written: the client is gone
/// and the request never runs.
pub(super) async fn take_turn<'a>(
    daemon: &'a Daemon,
    conn: &mut Conn,
    budget: Duration,
    back: Option<Arc<Back>>,
) -> Option<Held<'a>> {
    let pid = std::process::id();
    let lock = daemon.session.take(budget, back);
    tokio::pin!(lock);
    // One poll takes the request's place in the fair queue before any write.
    let first = std::future::poll_fn(|cx| std::task::Poll::Ready(lock.as_mut().poll(cx))).await;
    let state = match first {
        std::task::Poll::Ready(state) => state,
        std::task::Poll::Pending => {
            let mut running = daemon.session.running().subscribe();
            loop {
                let ahead = running
                    .borrow_and_update()
                    .as_ref()
                    .map(|r| json!({"budget_ms": r.budget.as_millis() as u64, "running_ms": ms(r.started)}));
                let line = json!({"queued": true, "running": ahead, "pid": pid});
                let write = async {
                    #[cfg(test)]
                    tokio::time::sleep(daemon.queued_stall).await;
                    reply(conn, &line).await
                };
                tokio::pin!(write);
                let turn = tokio::select! {
                    biased;
                    state = &mut lock => Some(state),
                    wrote = &mut write => {
                        if !wrote {
                            return None;
                        }
                        None
                    }
                };
                if let Some(state) = turn {
                    if !write.await {
                        return None;
                    }
                    break state;
                }
                tokio::select! {
                    biased;
                    state = &mut lock => break state,
                    _ = running.changed() => {}
                }
            }
        }
    };
    let line = json!({"started": true, "budget_ms": budget.as_millis() as u64, "pid": pid});
    if !reply(conn, &line).await {
        return None;
    }
    Some(state)
}

/// One connection: one request line, status lines, one reply line. `back`:
/// a second handle on the connection, for the watchdog.
pub(super) async fn serve(daemon: Arc<Daemon>, conn: Conn, back: Option<Arc<Back>>) {
    let mut reader = BufReader::new(conn);
    let mut buf = Vec::new();
    match reader.read_until(b'\n', &mut buf).await {
        Ok(0) => return,
        Ok(_) => {}
        Err(e) => {
            log::line(&format!("connection error: {e}"));
            return;
        }
    }
    let mut conn = reader.into_inner();
    let text = String::from_utf8_lossy(&buf);
    if text.trim().is_empty() {
        return;
    }
    let received = Instant::now();
    let req: Request = match serde_json::from_str(text.trim()) {
        Ok(r) => r,
        Err(e) => {
            let v = Fail::invalid(format!("bad request: {e}")).to_json(0);
            reply(&mut conn, &v).await;
            return;
        }
    };
    let cmd = req.cmd.as_str();
    let command = crate::registry::daemon_command(cmd, daemon.debug);
    match command.map(|c| c.run) {
        Some(Run::Ping) => {
            let v = json!({"ok": true, "build": daemon.stamp, "pid": std::process::id(), "udid": daemon.udid});
            reply(&mut conn, &v).await;
            return;
        }
        Some(Run::Shutdown) => {
            shutdown(&daemon, &mut conn, back).await;
            return;
        }
        _ => {}
    }
    if req.build != daemon.stamp {
        let v = Fail::not_sent(crate::codes::DAEMON_OUTDATED, "the daemon runs an older build").to_json(ms(received));
        reply(&mut conn, &v).await;
        return;
    }
    let Some(command) = command else {
        let v = Fail::invalid(format!("unknown command `{cmd}`")).to_json(ms(received));
        reply(&mut conn, &v).await;
        return;
    };
    let budget = daemon.budget(command.name, Duration::from_secs(command.budget_secs));
    if matches!(command.run, Run::View) {
        view::serve(daemon, conn, back, req.args, budget, received).await;
        return;
    }

    daemon.touch();
    #[cfg(test)]
    if let Some((name, stall)) = daemon.stall
        && name == cmd
    {
        tokio::time::sleep(stall).await;
    }
    let Some(mut state) = take_turn(&daemon, &mut conn, budget, back.clone()).await else { return };
    daemon.touch();
    let hold_path = unknown_hold_path(&daemon.ep);
    if state.unknown_hold.as_ref().is_some_and(|h| !h.is_active()) {
        state.unknown_hold = None;
        let _ = std::fs::remove_file(&hold_path);
    }
    let sends_input = crate::registry::command_sends_input(command.name, &req.args);
    let may_send = sends_input
        || matches!(command.run, Run::Batch | Run::Script)
        || command.name == "dnd"
        || command.name == "doctor";
    let allow_default_resume =
        req.default_scope && state.unknown_hold.as_ref().is_none_or(|h| h.allows_default_resume());
    state.request_pause = req.pause_file;
    state.request_default_scope = allow_default_resume;
    state.in_flight_hold = may_send.then(|| hold_path.clone());
    let active_pause = pause_watch(
        &daemon,
        state.request_pause.as_ref(),
        state.unknown_hold.as_ref(),
        state.in_flight_hold.as_ref(),
        state.request_default_scope,
    );
    if let Some(ctx) = state.ctx.as_mut() {
        ctx.session.set_pause(active_pause.clone());
    }
    let deadline = tokio::time::Instant::now() + budget;
    let mut wrote_in_flight_hold = false;
    if let Some(watch) = &active_pause
        && !watch.files().is_empty()
    {
        state.note_pause(watch.files().to_vec(), may_send, allow_default_resume);
        if may_send && state.unknown_hold.is_none() {
            let reason =
                format!("previous `{cmd}` ended abruptly before finishing: inspect the screen before resuming");
            let mut hold =
                crate::device::pause::UnknownHold::snapshot(&daemon.udid, watch.files(), reason, allow_default_resume);
            if let Err(err) = hold.save(&hold_path) {
                state.request_pause = None;
                state.request_default_scope = false;
                state.in_flight_hold = None;
                let default_pause = pause_watch(&daemon, None, state.unknown_hold.as_ref(), None, false);
                if let Some(ctx) = state.ctx.as_mut() {
                    ctx.session.set_pause(default_pause);
                }
                let fail = Fail::not_sent(
                    crate::codes::PAUSED_FOR_HUMAN,
                    format!(
                        "Device automation is paused for human control: cannot persist daemon unknown-outcome hold ({err}). Resume when ready."
                    ),
                );
                let v = envelope(Err(fail), ms(received));
                final_reply(&mut conn, back.as_deref(), &v).await;
                drop(state);
                daemon.touch();
                return;
            }
            wrote_in_flight_hold = true;
        }
    }
    let result = tokio::time::timeout_at(deadline, dispatch(&daemon, &mut state, command, req.args, deadline)).await;
    let timed_out_state = if result.is_err() {
        let inputs_delta = state.ctx.as_ref().map_or(0, |ctx| ctx.session.request_inputs_sent());
        let clip_unrestored = state.ctx.as_ref().is_some_and(|ctx| ctx.session.clipboard_unrestored());
        let check_pause = inputs_delta > 0
            || matches!(command.run, Run::Batch | Run::Script)
            || sends_input
            || command.name == "dnd"
            || command.name == "doctor";
        let paused = if check_pause {
            match &state.ctx {
                Some(ctx) => ctx.session.check_pause().err(),
                None => active_pause.as_ref().and_then(|w| w.check().err()),
            }
        } else {
            None
        };
        Some((paused, inputs_delta, clip_unrestored))
    } else {
        None
    };
    let result = match result {
        Ok(r) => r,
        Err(_) => {
            let n = budget.as_secs();
            let msg = format!("`{cmd}` did not finish within {n} s");
            if let Some(ctx) = state.ctx.as_mut() {
                ctx.session.reset(&msg).await;
                ctx.after_reset().await;
            }
            let (paused, inputs_delta, clip_unrestored) = timed_out_state.unwrap();
            match paused {
                Some(mut pf) => {
                    if inputs_delta > 0 {
                        pf = pf.after_input();
                    }
                    let reason = json!({"code": pf.code, "message": pf.message});
                    pf = pf.with("reason", reason).with("inputs_sent", inputs_delta);
                    if clip_unrestored {
                        pf = pf.with("clipboard_restored", false);
                    }
                    Err(pf)
                }
                None => {
                    let mut f = Fail::unknown(crate::codes::TIMEOUT, msg).hint(t(
                        "입력 일부가 이미 폰에 닿았을 수 있습니다. `ifa read`로 화면을 확인하세요.",
                        "Some input may have gone out. Check the screen with `ifa read`.",
                    ));
                    if clip_unrestored {
                        f = f.with("clipboard_restored", false);
                    }
                    Err(f)
                }
            }
        }
    };
    if state.unknown_hold.as_ref().is_some_and(|h| !h.is_active()) {
        state.unknown_hold = None;
    }
    let mut keep_hold = state.unknown_hold.is_some();
    let sent_any = state.ctx.as_ref().is_some_and(|ctx| ctx.session.request_inputs_sent() > 0)
        || sends_input
        || command.name == "dnd"
        || command.name == "doctor";
    let mut result = result;
    if let Err(f) = &mut result
        && f.outcome == crate::reply::Outcome::Unknown
        && let Some(watch) = &active_pause
        && !watch.files().is_empty()
    {
        let sent = f.extra.get("inputs_sent").and_then(Value::as_u64).unwrap_or(0) > 0 || sent_any;
        if sent {
            let reason =
                format!("previous `{cmd}` ended with unknown outcome ({}): inspect the screen before resuming", f.code);
            let mut hold =
                crate::device::pause::UnknownHold::snapshot(&daemon.udid, watch.files(), reason, allow_default_resume);
            let _ = hold.save(&hold_path);
            state.unknown_hold = Some(hold);
            keep_hold = true;
            f.extra.insert("daemon_paused".into(), json!(true));
        }
    }
    state.request_pause = None;
    state.request_default_scope = false;
    state.in_flight_hold = None;
    let default_pause = pause_watch(&daemon, None, state.unknown_hold.as_ref(), None, false);
    if let Some(ctx) = state.ctx.as_mut() {
        ctx.session.set_pause(default_pause);
    }
    if let Some(ctx) = state.ctx.as_mut() {
        ctx.session.after_command().await;
        ctx.after_reset().await;
    }

    match &result {
        Ok(_) => {
            crate::events::record("daemon.command", "ok", ms(received), json!({"udid": daemon.udid, "command": cmd}))
        }
        Err(f) => {
            log::line(&format!("{cmd} -> {} {}", f.outcome.as_str(), f.code));
            crate::events::record(
                "daemon.command",
                "error",
                ms(received),
                json!({"udid": daemon.udid, "command": cmd, "error": f.code}),
            );
        }
    }
    let v = envelope(result, ms(received));
    // Keep the on-disk hold until the final reply is completely flushed to the client.
    let replied = final_reply(&mut conn, back.as_deref(), &v).await;
    if wrote_in_flight_hold || may_send {
        if replied && !keep_hold {
            let _ = std::fs::remove_file(&hold_path);
        } else if !replied && state.unknown_hold.is_none() && (sent_any || wrote_in_flight_hold) {
            if let Some(watch) = &active_pause
                && !watch.files().is_empty()
            {
                let reason = format!(
                    "previous `{cmd}` lost its client reply before finishing: inspect the screen before resuming"
                );
                let mut hold = crate::device::pause::UnknownHold::snapshot(
                    &daemon.udid,
                    watch.files(),
                    reason,
                    allow_default_resume,
                );
                let _ = hold.save(&hold_path);
                state.unknown_hold = Some(hold);
            } else {
                state.unknown_hold = crate::device::pause::UnknownHold::load(&hold_path);
            }
            let updated_pause = pause_watch(&daemon, None, state.unknown_hold.as_ref(), None, false);
            if let Some(ctx) = state.ctx.as_mut() {
                ctx.session.set_pause(updated_pause);
            }
        }
    }
    drop(state);
    daemon.touch();
}

async fn shutdown(daemon: &Daemon, conn: &mut Conn, back: Option<Arc<Back>>) {
    log::line("shutdown requested");
    // Wait for the command in flight; nothing runs after this.
    let budget = daemon.budget("shutdown", crate::registry::budget("shutdown"));
    let mut state = daemon.session.take(budget, back.clone()).await;
    if let Some(ctx) = state.ctx.as_mut() {
        ctx.shutdown(STOPPED_REASON).await;
    }
    final_reply(conn, back.as_deref(), &json!({"ok": true})).await;
    daemon.cleanup_files();
    daemon.exit.notify_one();
    // Keep the lock: no other command may start on a closing daemon.
    std::mem::forget(state);
}
