//! The resident process for one phone: holds the session between calls,
//! runs one command at a time in arrival order, enforces budgets, and exits
//! after its idle time. It owns the phone's lock for its whole life, and its
//! watchdog ends it when whatever holds the session passes that hold's budget
//! plus the extra time.

mod calls;
mod dispatch;
mod hold;
mod listener;
mod request;
mod response;
mod view;
mod watchdog;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::client::Endpoint;
use crate::config::Config;
use crate::ctx::Ctx;
use crate::device::pause::PauseWatch;
use crate::i18n::t;
use crate::log;
use hold::Watched;
use listener::{accept_loop, bind};
use watchdog::{EXTRA, start_watchdog};

/// Housekeeping period.
const TICK: Duration = Duration::from_secs(5);
/// How soon housekeeping tries again when something holds the session. Not a
/// multiple of the script-recording poll, so the two do not keep colliding.
const BUSY_RETRY: Duration = Duration::from_millis(100);
/// Reason a capture or recording ends with when the daemon is stopped.
pub const STOPPED_REASON: &str = "the daemon was stopped (ifa stop, or replaced by a newer build)";
/// Reason when it exits for idleness.
pub const IDLE_REASON: &str = "the daemon exited after its idle time";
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
