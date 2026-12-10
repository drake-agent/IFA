//! The resident process for one phone: holds the session between calls,
//! runs one command at a time in arrival order, enforces budgets, and exits
//! after its idle time.

mod calls;
mod view;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, MutexGuard, Notify, watch};

use crate::client::{Conn, Endpoint};
use crate::config::Config;
use crate::ctx::Ctx;
use crate::i18n::t;
use crate::log;
use crate::registry::Run;
use crate::reply::{Fail, Fields, Res, envelope};

/// Housekeeping period.
const TICK: Duration = Duration::from_secs(5);
/// Reason a capture or recording ends with when the daemon is stopped.
pub const STOPPED_REASON: &str = "the daemon was stopped (ifa stop, or replaced by a newer build)";
/// Reason when it exits for idleness.
pub const IDLE_REASON: &str = "the daemon exited after its idle time";

/// Run the daemon for `udid` until it is stopped or idle. Exit code.
pub fn main(udid: &str) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ifa daemon: {e}");
            return 1;
        }
    };
    match rt.block_on(run(udid)) {
        Ok(()) => {
            rt.shutdown_timeout(Duration::from_millis(200));
            0
        }
        Err(e) => {
            eprintln!("ifa daemon: {e}");
            1
        }
    }
}

/// Whether the daemon may exit for idleness now.
pub fn idle_exit_due(since_last: Duration, idle_exit_secs: u64, held: bool) -> bool {
    !held && since_last > Duration::from_secs(idle_exit_secs.max(30))
}

/// Whether a command name is served by this daemon.
pub fn known_command(name: &str, debug: bool) -> bool {
    crate::registry::daemon_command(name, debug).is_some()
}

struct State {
    ctx: Option<Ctx>,
}

/// The request that holds the session: its budget and when it started.
#[derive(Clone, Copy)]
struct Running {
    budget: Duration,
    started: Instant,
}

struct Daemon {
    udid: String,
    stamp: String,
    config: Arc<Config>,
    debug: bool,
    ep: Endpoint,
    state: Mutex<State>,
    /// Set while a request holds the session; queued requests watch it.
    running: watch::Sender<Option<Running>>,
    last: std::sync::Mutex<Instant>,
    exit: Notify,
    /// Shortened budgets by command name.
    #[cfg(test)]
    budgets: std::collections::HashMap<&'static str, Duration>,
}

impl Daemon {
    fn new(udid: &str, stamp: String, config: Arc<Config>, ep: Endpoint, state: State) -> Daemon {
        Daemon {
            udid: udid.to_string(),
            stamp,
            config,
            debug: crate::env::debug(),
            ep,
            state: Mutex::new(state),
            running: watch::Sender::new(None),
            last: std::sync::Mutex::new(Instant::now()),
            exit: Notify::new(),
            #[cfg(test)]
            budgets: Default::default(),
        }
    }

    fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn since_last(&self) -> Duration {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).elapsed()
    }

    fn budget(&self, command: &crate::registry::Command) -> Duration {
        #[cfg(test)]
        if let Some(b) = self.budgets.get(command.name) {
            return *b;
        }
        Duration::from_secs(command.budget_secs)
    }

    /// Note who holds the session from now on, for at most `budget`
    /// (`None`: nobody), and tell the queued requests.
    fn hold(&self, budget: Option<Duration>) {
        self.running.send_replace(budget.map(|budget| Running { budget, started: Instant::now() }));
    }

    fn cleanup_files(&self) {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.ep.sock);
        let _ = std::fs::remove_file(&self.ep.pid);
    }
}

#[derive(Deserialize)]
struct Request {
    build: String,
    cmd: String,
    #[serde(default)]
    args: Value,
}

async fn run(udid: &str) -> Result<(), String> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(crate::env::log_filter()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init();

    let dir = crate::paths::ensure_state_dir().map_err(|e| format!("{}: {e}", crate::paths::state_dir().display()))?;
    let ep = Endpoint::in_dir(&dir, udid);
    if crate::client::connect(&ep).await.is_ok() {
        return Err(format!("a daemon for {udid} is already running"));
    }
    let config = Arc::new(Config::load()?);
    let listener = bind(&ep)?;
    let _ = std::fs::write(&ep.pid, std::process::id().to_string());
    let stamp = crate::build::stamp();
    log::line(&format!("daemon for {udid} listening, build {stamp}"));

    let daemon = Arc::new(Daemon::new(udid, stamp, config, ep, State { ctx: None }));

    let housekeeping = tokio::spawn(housekeeping(daemon.clone()));
    let accept = accept_loop(listener, daemon.clone());
    tokio::select! {
        _ = accept => {}
        _ = daemon.exit.notified() => {}
    }
    housekeeping.abort();
    daemon.cleanup_files();
    Ok(())
}

#[cfg(unix)]
type Listener = tokio::net::UnixListener;

#[cfg(unix)]
fn bind(ep: &Endpoint) -> Result<Listener, String> {
    let _ = std::fs::remove_file(&ep.sock);
    let l = tokio::net::UnixListener::bind(&ep.sock).map_err(|e| format!("{}: {e}", ep.sock.display()))?;
    crate::paths::set_mode(&ep.sock, 0o600).map_err(|e| format!("{}: {e}", ep.sock.display()))?;
    Ok(l)
}

#[cfg(unix)]
async fn accept_loop(listener: Listener, daemon: Arc<Daemon>) {
    loop {
        match listener.accept().await {
            Ok((s, _)) => {
                let d = daemon.clone();
                tokio::spawn(async move { serve(d, Box::new(s)).await });
            }
            Err(e) => {
                log::line(&format!("connection error: {e}"));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[cfg(windows)]
type Listener = tokio::net::windows::named_pipe::NamedPipeServer;

#[cfg(windows)]
fn pipe_server(ep: &Endpoint, first: bool) -> std::io::Result<Listener> {
    tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .create(&ep.sock)
}

#[cfg(windows)]
fn bind(ep: &Endpoint) -> Result<Listener, String> {
    pipe_server(ep, true).map_err(|e| format!("{}: {e}", ep.sock.display()))
}

#[cfg(windows)]
async fn accept_loop(mut server: Listener, daemon: Arc<Daemon>) {
    loop {
        if let Err(e) = server.connect().await {
            log::line(&format!("connection error: {e}"));
            continue;
        }
        let next = match pipe_server(&daemon.ep, false) {
            Ok(n) => n,
            Err(e) => {
                log::line(&format!("connection error: {e}"));
                return;
            }
        };
        let conn = std::mem::replace(&mut server, next);
        let d = daemon.clone();
        tokio::spawn(async move { serve(d, Box::new(conn)).await });
    }
}

/// Write one line; `false` (logged) when the client is gone.
async fn reply(conn: &mut Conn, v: &Value) -> bool {
    let mut line = v.to_string();
    line.push('\n');
    let r = async {
        conn.write_all(line.as_bytes()).await?;
        conn.flush().await
    }
    .await;
    if let Err(e) = &r {
        log::line(&format!("connection error: {e}"));
    }
    r.is_ok()
}

/// Wait for this request's turn at the session. While it waits, each time the
/// running request changes, tell the client which one runs and for how long it
/// has run (a `queued` line), so the client counts a hang from that request's
/// start, never from its own send. When the turn comes, say so (a `started`
/// line) before any work. `None` when a line cannot be written: the client is
/// gone and the request never runs.
async fn take_turn<'a>(daemon: &'a Daemon, conn: &mut Conn, budget: Duration) -> Option<MutexGuard<'a, State>> {
    let pid = std::process::id();
    let lock = daemon.state.lock();
    tokio::pin!(lock);
    // One poll takes the request's place in the fair queue before any write.
    let first = std::future::poll_fn(|cx| std::task::Poll::Ready(lock.as_mut().poll(cx))).await;
    let state = match first {
        std::task::Poll::Ready(state) => state,
        std::task::Poll::Pending => {
            let mut running = daemon.running.subscribe();
            loop {
                let now = *running.borrow_and_update();
                let ahead = now.map(|r| json!({"budget_ms": r.budget.as_millis() as u64, "running_ms": ms(r.started)}));
                if !reply(conn, &json!({"queued": true, "running": ahead, "pid": pid})).await {
                    return None;
                }
                tokio::select! {
                    biased;
                    state = &mut lock => break state,
                    _ = running.changed() => {}
                }
            }
        }
    };
    daemon.hold(Some(budget));
    let line = json!({"started": true, "budget_ms": budget.as_millis() as u64, "pid": pid});
    if !reply(conn, &line).await {
        daemon.hold(None);
        return None;
    }
    Some(state)
}

/// One connection: one request line, status lines, one reply line.
async fn serve(daemon: Arc<Daemon>, conn: Conn) {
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
            shutdown(&daemon, &mut conn).await;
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
    if matches!(command.run, Run::View) {
        view::serve(daemon, conn, req.args, received).await;
        return;
    }

    daemon.touch();
    let budget = daemon.budget(command);
    let Some(mut state) = take_turn(&daemon, &mut conn, budget).await else { return };
    daemon.touch();
    let deadline = tokio::time::Instant::now() + budget;
    let result =
        tokio::time::timeout_at(deadline, dispatch(&daemon, &mut state, command.run, req.args, deadline)).await;
    let result = match result {
        Ok(r) => r,
        Err(_) => {
            let n = budget.as_secs();
            let msg = format!("`{cmd}` did not finish within {n} s");
            if let Some(ctx) = state.ctx.as_mut() {
                ctx.session.reset(&msg).await;
                ctx.after_reset().await;
            }
            Err(Fail::unknown(crate::codes::TIMEOUT, msg).hint(t(
                "입력 일부가 이미 폰에 닿았을 수 있습니다. `ifa read`로 화면을 확인하세요.",
                "Some input may have gone out. Check the screen with `ifa read`.",
            )))
        }
    };
    if let Some(ctx) = state.ctx.as_mut() {
        ctx.session.after_command().await;
        ctx.after_reset().await;
    }
    daemon.hold(None);
    drop(state);
    daemon.touch();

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
    reply(&mut conn, &v).await;
}

fn ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

/// Make the phone context on first use (the phone is not contacted here).
fn ctx_of<'a>(daemon: &Daemon, state: &'a mut State) -> &'a mut Ctx {
    state.ctx.get_or_insert_with(|| {
        let link = real_link(&daemon.udid, daemon.config.clone());
        let session = crate::device::session::Session::new(link, daemon.config.clone());
        Ctx::new(daemon.udid.clone(), daemon.config.clone(), session)
    })
}

/// The real phone link.
fn real_link(udid: &str, config: Arc<Config>) -> Box<dyn crate::model::link::Link> {
    Box::new(crate::device::phone::Phone::new(udid, config))
}

/// Run a command the registry says this daemon serves.
async fn dispatch(
    daemon: &Daemon,
    state: &mut State,
    run: Run,
    args: Value,
    deadline: tokio::time::Instant,
) -> Res<Fields> {
    match run {
        Run::Phone(handler) => handler(ctx_of(daemon, state), args).await,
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
            scenario(run, args, &daemon.config.script, deadline, &mut c).await
        }
        // Answered before a command is queued.
        Run::Ping | Run::Shutdown | Run::View => Ok(Fields::new()),
    }
}

/// A batch or script: the readiness gate first when the request or the
/// config asks for it (before any call, a launch included), then the run,
/// whose own timer starts after the gate.
async fn scenario(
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

async fn shutdown(daemon: &Daemon, conn: &mut Conn) {
    log::line("shutdown requested");
    // Wait for the command in flight; nothing runs after this.
    let mut state = daemon.state.lock().await;
    daemon.hold(Some(crate::registry::budget("shutdown")));
    if let Some(ctx) = state.ctx.as_mut() {
        ctx.shutdown(STOPPED_REASON).await;
    }
    reply(conn, &json!({"ok": true})).await;
    daemon.cleanup_files();
    daemon.exit.notify_one();
    // Keep the lock: no other command may start on a closing daemon.
    std::mem::forget(state);
}

async fn housekeeping(daemon: Arc<Daemon>) {
    let mut every = tokio::time::interval(TICK);
    every.tick().await;
    loop {
        every.tick().await;
        let Ok(mut state) = daemon.state.try_lock() else { continue };
        // Queued requests count from here, as behind a request of the default budget.
        daemon.hold(Some(Duration::from_secs(crate::registry::DEFAULT_BUDGET_SECS)));
        if let Some(ctx) = state.ctx.as_mut() {
            ctx.tick().await;
        }
        let held = state.ctx.as_ref().is_some_and(Ctx::holds_daemon);
        if idle_exit_due(daemon.since_last(), daemon.config.daemon.idle_exit_secs, held) {
            if let Some(ctx) = state.ctx.as_mut() {
                ctx.shutdown(IDLE_REASON).await;
            }
            log::line("idle, exiting");
            daemon.cleanup_files();
            daemon.exit.notify_one();
            std::mem::forget(state);
            return;
        }
        daemon.hold(None);
    }
}

#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod queue_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_floor_and_hold() {
        assert!(!idle_exit_due(Duration::from_secs(20), 10, false));
        assert!(idle_exit_due(Duration::from_secs(31), 10, false));
        assert!(!idle_exit_due(Duration::from_secs(31), 10, true));
        assert!(!idle_exit_due(Duration::from_secs(1799), 1800, false));
        assert!(idle_exit_due(Duration::from_secs(1801), 1800, false));
    }

    #[test]
    fn debug_commands_need_the_flag() {
        assert!(!known_command("debug_drop_tunnel", false));
        assert!(known_command("debug_drop_tunnel", true));
        assert!(known_command("read", false));
        assert!(known_command("status", false));
        assert!(!known_command("no_such_command", true));
    }
}
