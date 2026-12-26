//! Runs one command of the registry on the held session: a phone command, a
//! batch or script, or the daemon's own status.

use serde_json::{Map, Value, json};

use super::{Daemon, State, calls, ctx_of};
use crate::registry::Run;
use crate::reply::{Fields, Res};

/// Run a command the registry says this daemon serves.
pub(super) async fn dispatch(
    daemon: &Daemon,
    state: &mut State,
    command: &crate::registry::Command,
    args: Value,
    deadline: tokio::time::Instant,
) -> Res<Fields> {
    match command.run {
        Run::Phone(handler) => {
            let ctx = ctx_of(daemon, state);
            crate::registry::on_phone(ctx, command.name, handler, args).await
        }
        Run::Status => Ok(status(daemon, state).await),
        Run::DropTunnel => {
            let closed = ctx_of(daemon, state).session.debug_drop_tunnel().await;
            Ok(crate::reply::obj([("closed", json!(closed))]))
        }
        Run::MediaStatus => {
            let s = ctx_of(daemon, state).session.debug_media_status().await?;
            Ok(crate::reply::obj([("status", json!(s))]))
        }
        Run::Batch | Run::Script => {
            let mut c = calls::DaemonCalls::new(daemon, state);
            scenario(command.run, args, &daemon.config.script, deadline, &mut c).await
        }
        // Answered before a command is queued.
        Run::Ping | Run::Shutdown | Run::View => Ok(Fields::new()),
    }
}

/// A batch or script: the readiness gate first when the request or the
/// config asks for it (before any call, a launch included), then the run,
/// whose own timer starts after the gate.
pub(super) async fn scenario(
    run: Run,
    args: Value,
    config: &crate::config::ScriptConfig,
    deadline: tokio::time::Instant,
    calls: &mut dyn crate::script::Calls,
) -> Res<Fields> {
    let (args, gate) = crate::ready::wanted(args, config.check_ready)?;
    if gate {
        let found = calls.ready(crate::ready::gate_deadline(deadline)).await;
        crate::ready::verdict(&found)?;
    }
    match run {
        Run::Batch => crate::batch::run(args, calls).await,
        _ => crate::script::run(args, crate::script::Limits::from_config(config), calls).await,
    }
}

async fn status(daemon: &Daemon, state: &mut State) -> Fields {
    let mut out = Map::new();
    match state.ctx.as_mut() {
        Some(ctx) => {
            if let Value::Object(m) = ctx.session.status() {
                out.extend(m);
            }
            let capture = ctx.syslog(json!({"action": "status"})).await.map(Value::Object).unwrap_or(Value::Null);
            let recording = match ctx.record(json!({"action": "status"})).await {
                Ok(m) if m.get("state").and_then(Value::as_str).is_some_and(|s| s != "none" && s != "idle") => {
                    Value::Object(m)
                }
                _ => Value::Null,
            };
            out.insert("capture".into(), capture);
            out.insert("recording".into(), recording);
            out.insert("views".into(), json!(ctx.viewers.count()));
        }
        None => {
            out.insert("udid".into(), json!(daemon.udid));
            out.insert("connection".into(), Value::Null);
            out.insert("tunnel".into(), json!(false));
            out.insert("accessibility".into(), json!(false));
            out.insert("input_session".into(), json!(false));
            out.insert("connects".into(), json!(0));
            out.insert("ax_restarts".into(), json!(0));
            out.insert("capture".into(), json!({"state": "none"}));
            out.insert("recording".into(), Value::Null);
            out.insert("views".into(), json!(0));
        }
    }
    out.insert("udid".into(), json!(daemon.udid));
    out.insert("pid".into(), json!(std::process::id()));
    out.insert("build".into(), json!(daemon.stamp));
    out
}
