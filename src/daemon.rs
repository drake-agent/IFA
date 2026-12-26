//! The resident process for one phone: holds the session between calls,
//! runs one command at a time in arrival order, enforces budgets, and exits
//! after its idle time. It owns the phone's lock for its whole life, and its
//! watchdog ends it when whatever holds the session passes that hold's budget
//! plus the extra time.

mod calls;
mod hold;
mod response;
mod view;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Notify;

use crate::client::{Conn, Endpoint};
use crate::config::Config;
use crate::ctx::Ctx;
use crate::device::pause::PauseWatch;
use crate::i18n::t;
use crate::log;
use crate::registry::Run;
use crate::reply::{Fail, Fields, Res, envelope};
use hold::{Held, Running, Watched};
use response::{Back, final_reply, reply};

/// Housekeeping period.
const TICK: Duration = Duration::from_secs(5);
/// How soon housekeeping tries again when something holds the session. Not a
/// multiple of the script-recording poll, so the two do not keep colliding.
const BUSY_RETRY: Duration = Duration::from_millis(100);
/// Reason a capture or recording ends with when the daemon is stopped.
pub const STOPPED_REASON: &str = "the daemon was stopped (ifa stop, or replaced by a newer build)";
/// Reason when it exits for idleness.
pub const IDLE_REASON: &str = "the daemon exited after its idle time";
/// Extra time beyond a hold's budget before the watchdog ends the daemon (it
/// covers the reset, cleanup and reply write after the budget).
const EXTRA: Duration = Duration::from_secs(100);
/// How often the watchdog looks at the hold.
const WATCH_EVERY: Duration = Duration::from_millis(200);
/// How long the daemon waits for its last log lines before it ends the
/// process anyway (a full log pipe must not hold the stop up).
const LOG_WAIT: Duration = Duration::from_millis(100);
/// How long a starting daemon retries a lock that is taken (a client may hold
/// it for an instant to see whether the phone is owned).
const LOCK_RETRY_FOR: Duration = Duration::from_millis(500);

/// Run the daemon for `udid` until it is stopped or idle. Exit code.
pub fn main(udid: &str) -> i32 {
    // A full stderr pipe must never hold the daemon up.
    log::never_wait();
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            log::plain(&format!("ifa daemon: {e}"));
            log::settle(LOG_WAIT);
            return 1;
        }
    };
    let code = match rt.block_on(run(udid)) {
        Ok(()) => {
            rt.shutdown_timeout(Duration::from_millis(200));
            0
        }
        Err(e) => {
            log::plain(&format!("ifa daemon: {e}"));
            1
        }
    };
    log::settle(LOG_WAIT);
    code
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
    /// Script recordings recovered at start, told by the first
    /// `record_script` call.
    recovered: Vec<crate::record::script::Recovered>,
    /// Extra pause file passed by the active client request, if any.
    request_pause: Option<PathBuf>,
    /// True when the active request originated from an unnamed default-scoped call.
    request_default_scope: bool,
    /// In-memory hold after an `unknown` input outcome until a watched pause file changes.
    unknown_hold: Option<crate::device::pause::UnknownHold>,
    /// Daemon-private hold file refreshed immediately before every input in this request.
    in_flight_hold: Option<PathBuf>,
}

/// Makes the phone link of a daemon's context.
pub(crate) type LinkMaker = Box<dyn Fn(&str, Arc<Config>) -> Box<dyn crate::model::link::Link> + Send + Sync>;

/// What one daemon runs with (tests pass a fake phone and their own folders).
pub(crate) struct Setup {
    pub udid: String,
    /// Holds the lock, socket and pid files.
    pub state: PathBuf,
    /// Script-recording drafts.
    pub drafts: PathBuf,
    /// Where `record_script` publishes.
    pub scripts: PathBuf,
    /// Fleet pause state file checked before every input, if configured.
    pub pause_file: Option<PathBuf>,
    pub config: Arc<Config>,
    pub link: LinkMaker,
}

struct Daemon {
    udid: String,
    stamp: String,
    config: Arc<Config>,
    debug: bool,
    ep: Endpoint,
    drafts: PathBuf,
    scripts: PathBuf,
    pause_file: Option<PathBuf>,
    link: LinkMaker,
    /// The session state; taking it is what the watchdog watches.
    session: Watched,
    last: std::sync::Mutex<Instant>,
    exit: Notify,
    /// The watchdog's time beyond a hold's budget.
    extra: Duration,
    /// Where the watchdog's last log line goes.
    log_sink: fn(&str),
    /// The watchdog's hint, chosen before it can be needed (choosing the
    /// language may run a system lookup, which must not hold a stop up).
    timeout_hint: String,
    /// Shortened budgets by name.
    #[cfg(test)]
    budgets: std::collections::HashMap<&'static str, Duration>,
    /// Watchdog stops (their cutoff in seconds), recorded instead of ending
    /// the test process.
    #[cfg(test)]
    stops: std::sync::Mutex<Vec<u64>>,
    /// A pause before a request of this command takes its turn: the daemon
    /// writes nothing to that client meanwhile.
    #[cfg(test)]
    stall: Option<(&'static str, Duration)>,
    /// A pause in writing each `queued` line, as to a client that stopped
    /// reading.
    #[cfg(test)]
    queued_stall: Duration,
}

impl Daemon {
    fn new(udid: &str, stamp: String, config: Arc<Config>, ep: Endpoint, mut state: State) -> Daemon {
        if state.unknown_hold.is_none() {
            state.unknown_hold = crate::device::pause::UnknownHold::load(&unknown_hold_path(&ep));
        }
        Daemon {
            udid: udid.to_string(),
            stamp,
            config,
            debug: crate::env::debug(),
            ep,
            drafts: crate::paths::record_script_dir(),
            scripts: crate::paths::scripts_dir(),
            pause_file: None,
            link: Box::new(real_link),
            session: Watched::new(state),
            last: std::sync::Mutex::new(Instant::now()),
            exit: Notify::new(),
            extra: EXTRA,
            log_sink: log::line,
            timeout_hint: t(
                "입력이 이미 폰에 닿았을 수 있습니다. 다시 보내지 말고 `ifa read`로 화면을 확인하세요.",
                "The input may have gone out. Do not send it again; check the screen with `ifa read`.",
            ),
            #[cfg(test)]
            budgets: Default::default(),
            #[cfg(test)]
            stops: Default::default(),
            #[cfg(test)]
            stall: None,
            #[cfg(test)]
            queued_stall: Duration::ZERO,
        }
    }

    fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn since_last(&self) -> Duration {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).elapsed()
    }

    /// The budget of `name`, `normal` unless a test shortened it.
    fn budget(&self, name: &str, normal: Duration) -> Duration {
        #[cfg(test)]
        if let Some(b) = self.budgets.get(name) {
            return *b;
        }
        let _ = name;
        normal
    }

    /// Remove this daemon's socket and pid files (it holds the phone's lock).
    fn cleanup_files(&self) {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.ep.sock);
        let ours = std::fs::read_to_string(&self.ep.pid).is_ok_and(|s| s.trim() == std::process::id().to_string());
        if ours {
            let _ = std::fs::remove_file(&self.ep.pid);
        }
    }

    /// The hold that has passed its budget plus the extra time, if any.
    fn overdue(&self) -> Option<Running> {
        let r = self.session.running().borrow().clone()?;
        (r.started.elapsed() >= r.budget + self.extra).then_some(r)
    }

    /// Log a line from a thread of its own, waiting for it at most
    /// [`LOG_WAIT`]: a log sink that blocks never holds the caller up.
    fn log_unwaited(&self, text: String) {
        let sink = self.log_sink;
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            sink(&text);
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(LOG_WAIT);
        log::settle(LOG_WAIT);
    }

    /// End the process now, from the watchdog, with no exit-time flushing
    /// that could wait on a full pipe.
    fn end_process(&self, secs: u64) {
        #[cfg(test)]
        self.stops.lock().unwrap_or_else(|e| e.into_inner()).push(secs);
        #[cfg(not(test))]
        {
            let _ = secs;
            #[cfg(unix)]
            // SAFETY: `_exit` ends the process at once and touches no memory of ours.
            unsafe {
                libc::_exit(1)
            };
            #[cfg(windows)]
            std::process::exit(1);
        }
    }
}

/// The watchdog, on its own thread so a stuck runtime cannot stop it: when
/// the hold passes its budget plus the extra time, remove this daemon's
/// files, tell the holding request's client (`daemon_timeout`) in one write
/// that never waits, and end the process. Nothing on this path blocks.
fn watchdog(daemon: std::sync::Weak<Daemon>) {
    loop {
        std::thread::sleep(WATCH_EVERY);
        let Some(d) = daemon.upgrade() else { return };
        let Some(r) = d.overdue() else { continue };
        let secs = (r.budget + d.extra).as_secs();
        let mut daemon_paused = false;
        if r.may_send_input && !r.pause_files.is_empty() {
            let reason = format!("daemon_timeout after {secs} s: inspect the screen before resuming");
            let _ = crate::device::pause::UnknownHold::snapshot(&d.udid, &r.pause_files, reason, r.default_scope)
                .save(&unknown_hold_path(&d.ep));
            daemon_paused = true;
        }
        d.cleanup_files();
        if let Some(back) = r.back.as_ref().filter(|b| b.claim()) {
            let mut f = Fail::unknown(
                crate::codes::DAEMON_TIMEOUT,
                format!("the daemon did not answer within {secs} s and was stopped"),
            )
            .hint(d.timeout_hint.clone());
            if daemon_paused {
                f = f.with("daemon_paused", json!(true));
            }
            back.say(&f.to_json(ms(r.started)));
        }
        d.log_unwaited(format!("hung for {secs} s, stopping"));
        d.end_process(secs);
        return;
    }
}

fn start_watchdog(daemon: &Arc<Daemon>) {
    let weak = Arc::downgrade(daemon);
    std::thread::spawn(move || watchdog(weak));
}

/// Take the phone's lock, retrying for an instant; `None`: a daemon owns it.
async fn take_lock(ep: &Endpoint) -> Result<Option<std::fs::File>, String> {
    let until = Instant::now() + LOCK_RETRY_FOR;
    loop {
        match crate::client::own(ep) {
            Ok(Some(f)) => return Ok(Some(f)),
            Ok(None) if Instant::now() < until => tokio::time::sleep(Duration::from_millis(20)).await,
            Ok(None) => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", ep.lock.display())),
        }
    }
}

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

async fn run(udid: &str) -> Result<(), String> {
    let filter = crate::env::log_filter();
    // The lossy parser writes its warnings to stderr itself, which may block.
    let filter = tracing_subscriber::EnvFilter::try_new(&filter).unwrap_or_else(|e| {
        log::line(&format!("log filter `{filter}` ignored ({e}), using `warn`"));
        tracing_subscriber::EnvFilter::new("warn")
    });
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(log::writer).try_init();

    let state =
        crate::paths::ensure_state_dir().map_err(|e| format!("{}: {e}", crate::paths::state_dir().display()))?;
    let config = Arc::new(Config::load()?);
    serve_phone(Setup {
        udid: udid.to_string(),
        state,
        drafts: crate::paths::record_script_dir(),
        scripts: crate::paths::scripts_dir(),
        pause_file: Some(crate::paths::fleet_state_file()),
        config,
        link: Box::new(real_link),
    })
    .await
}

/// Serve one phone until the daemon is stopped or idle.
pub(crate) async fn serve_phone(setup: Setup) -> Result<(), String> {
    let Setup { udid, state: dir, drafts, scripts, pause_file, config, link } = setup;
    let udid = udid.as_str();
    // A rule whose selector does not parse stops the daemon as a bad file does.
    crate::rules::Rules::compile(&config.rules).map_err(|e| format!("{}: {e}", Config::path().display()))?;
    let ep = Endpoint::in_dir(&dir, udid);
    let running = || format!("a daemon for {udid} is already running");
    // Held until this daemon is done (its files removed): the lock is the
    // phone's ownership, of its socket and of its script-recording draft.
    let Some(_lock) = take_lock(&ep).await? else { return Err(running()) };
    // An older build takes no lock: one that answers, or that the pid file
    // names (or may name: fail closed), still owns the phone.
    if crate::client::connect(&ep).await.is_ok() || crate::client::older_daemon_alive(&ep) {
        return Err(running());
    }
    let listener = bind(&ep)?;
    let _ = std::fs::write(&ep.pid, std::process::id().to_string());
    let stamp = crate::build::stamp();
    log::line(&format!("daemon for {udid} listening, build {stamp}"));
    // A script recording an earlier daemon left behind is published before
    // any command is taken (scripting.md §1.7).
    let recovered = crate::record::script::recover(udid, &drafts, &scripts);

    let mut daemon = Daemon::new(
        udid,
        stamp,
        config,
        ep,
        State {
            ctx: None,
            recovered,
            request_pause: None,
            request_default_scope: false,
            unknown_hold: None,
            in_flight_hold: None,
        },
    );
    (daemon.drafts, daemon.scripts, daemon.pause_file, daemon.link) = (drafts, scripts, pause_file, link);
    let daemon = Arc::new(daemon);
    start_watchdog(&daemon);

    let housekeeping = tokio::spawn(housekeeping(daemon.clone()));
    let watching = tokio::spawn(watch_script_recording(daemon.clone()));
    let accept = accept_loop(listener, daemon.clone());
    tokio::select! {
        _ = accept => {}
        _ = daemon.exit.notified() => {}
    }
    housekeeping.abort();
    watching.abort();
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
                let back = Back::of(&s);
                tokio::spawn(async move { serve(d, Box::new(s), back).await });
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
        tokio::spawn(async move { serve(d, Box::new(conn), None).await });
    }
}

/// Wait for this request's turn at the session. While it waits, each time the
/// running request changes, tell the client which one runs and for how long it
/// has run (a `queued` line). The turn is taken while a line is still being
/// written, so a client that stops reading never holds the session unwatched;
/// the line is finished after. When the turn comes, the session is held for
/// `budget` (the watchdog counts from here); say so (a `started` line)
/// before any work. `None` when a line cannot be written: the client is gone
/// and the request never runs.
async fn take_turn<'a>(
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
async fn serve(daemon: Arc<Daemon>, conn: Conn, back: Option<Arc<Back>>) {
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

fn ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

fn unknown_hold_path(ep: &Endpoint) -> PathBuf {
    ep.pid.with_extension("unknown-hold.json")
}

fn pause_watch(
    daemon: &Daemon,
    request_pause: Option<&PathBuf>,
    unknown_hold: Option<&crate::device::pause::UnknownHold>,
    in_flight_hold: Option<&PathBuf>,
    in_flight_default_scope: bool,
) -> Option<PauseWatch> {
    let mut files = Vec::new();
    if let Some(p) = &daemon.pause_file {
        files.push(p.clone());
    }
    if let Some(p) = request_pause {
        files.push(p.clone());
    }
    (!files.is_empty() || unknown_hold.is_some()).then(|| {
        PauseWatch::new(&daemon.udid, files)
            .with_hold(unknown_hold.cloned())
            .with_in_flight_hold(in_flight_hold.cloned(), in_flight_default_scope)
    })
}

/// Make the phone context on first use (the phone is not contacted here).
fn ctx_of<'a>(daemon: &Daemon, state: &'a mut State) -> &'a mut Ctx {
    let recovered = &mut state.recovered;
    let request_pause = state.request_pause.as_ref();
    let request_default_scope = state.request_default_scope;
    let unknown_hold = state.unknown_hold.as_ref();
    let in_flight_hold = state.in_flight_hold.as_ref();
    state.ctx.get_or_insert_with(|| {
        let link = (daemon.link)(&daemon.udid, daemon.config.clone());
        let mut session = crate::device::session::Session::new(link, daemon.config.clone());
        session.set_pause(pause_watch(daemon, request_pause, unknown_hold, in_flight_hold, request_default_scope));
        let mut ctx = Ctx::new(daemon.udid.clone(), daemon.config.clone(), session);
        ctx.script_recorder = crate::record::script::Slot::new(&daemon.udid, daemon.drafts.clone());
        ctx.scripts = daemon.scripts.clone();
        ctx.script_recorder.add_recovered(std::mem::take(recovered));
        ctx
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

async fn housekeeping(daemon: Arc<Daemon>) {
    let mut every = tokio::time::interval(TICK);
    every.tick().await;
    loop {
        every.tick().await;
        // Queued requests count from here, as behind a request of the default budget.
        let Some(mut state) = daemon.session.try_take(Duration::from_secs(crate::registry::DEFAULT_BUDGET_SECS)) else {
            every.reset_after(BUSY_RETRY);
            continue;
        };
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
    }
}

/// While a script recording runs, read the phone every poll period between
/// commands (a command in flight is never waited for).
async fn watch_script_recording(daemon: Arc<Daemon>) {
    let mut every = tokio::time::interval(crate::record::script::POLL);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let budget = Duration::from_secs(crate::registry::DEFAULT_BUDGET_SECS);
        let Some(mut state) = daemon.session.try_take(budget) else { continue };
        if let Some(ctx) = state.ctx.as_mut()
            && ctx.script_recording()
            && tokio::time::timeout(budget, ctx.poll_script_recording()).await.is_err()
        {
            ctx.session.reset("a script recording read did not finish in time").await;
            ctx.after_reset().await;
        }
    }
}

#[cfg(test)]
mod gate_tests;
#[cfg(all(test, unix))]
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
