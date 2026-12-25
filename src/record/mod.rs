//! `record` (start/stop/status) with its one recording slot, and
//! `screenshot` (media.md §1, §2; guard.md §3.1).

mod report;
pub mod script;
pub mod start;
mod task;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::codes;
use crate::config::Config;
use crate::device::session::Session;
use crate::i18n::t;
use crate::model::link::RESET_PREFIX;
use crate::reply::{Fail, Fields, Res};
use crate::video::recorder::Stats;
use crate::video::stop;
use report::Report;
pub use start::Limits;
use task::{Finish, TaskEnd};

const STOPPED_SENDING: &str = "the phone stopped sending the video";
/// How long one silence check may take (reconnect and status).
const CHECK_LIMIT: Duration = Duration::from_secs(7);

struct Live {
    path: String,
    display: i64,
    started_at: String,
    started: Instant,
    session_id: String,
    width: u32,
    height: u32,
    scale: f64,
    stats: Arc<Mutex<Stats>>,
    cmds: mpsc::Sender<Finish>,
    task: Option<JoinHandle<TaskEnd>>,
    misses: u32,
    /// The latest datagram when the last miss was counted.
    missed_at: Option<Instant>,
    /// The tunnel the recording started on.
    tunnel: u64,
}

/// The daemon's one recording.
pub struct Slot {
    live: Option<Live>,
    last: Option<Report>,
    uncollected: bool,
    ended_at: Option<Instant>,
    hold: Duration,
    limits: Limits,
}

impl Default for Slot {
    fn default() -> Self {
        Slot {
            live: None,
            last: None,
            uncollected: false,
            ended_at: None,
            hold: crate::config::DaemonConfig::default().idle_exit(),
            limits: Limits::default(),
        }
    }
}

enum Req {
    Start { path: Option<String>, display: Option<i64> },
    Stop,
    Status,
}

fn parse(args: &Value) -> Res<Req> {
    let empty = serde_json::Map::new();
    let map = match args {
        Value::Null => &empty,
        Value::Object(m) => m,
        _ => return Err(Fail::invalid("record takes an object of arguments")),
    };
    let given = |k: &str| map.get(k).filter(|v| !v.is_null());
    let action = match given("action") {
        None => return Err(Fail::invalid("record needs an action: start, stop or status")),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    let takes: &[&str] = match action.as_str() {
        "start" => &["path", "display"],
        "stop" | "status" => &[],
        _ => return Err(Fail::invalid(format!("unknown record action `{action}` (start, stop, status)"))),
    };
    for (k, v) in map {
        if k != "action" && !v.is_null() && !takes.contains(&k.as_str()) {
            return Err(Fail::invalid(format!("`record {action}` takes no `{k}`")));
        }
    }
    match action.as_str() {
        "stop" => return Ok(Req::Stop),
        "status" => return Ok(Req::Status),
        _ => {}
    }
    let path = match given("path") {
        None => None,
        Some(Value::String(p)) if Path::new(p).is_absolute() => Some(p.clone()),
        Some(Value::String(_)) => return Err(Fail::invalid("`path` must be an absolute path")),
        Some(_) => return Err(Fail::invalid("`path` takes a path")),
    };
    let display = match given("display") {
        None => None,
        Some(v) => match v.as_i64().filter(|n| (0..=15).contains(n)) {
            Some(n) => Some(n),
            None => return Err(Fail::invalid("`display` takes a display number from 0 to 15")),
        },
    };
    Ok(Req::Start { path, display })
}

impl Slot {
    /// End a running recording with `reason` (a reset, the daemon stopping,
    /// a script ending); its report waits for collection.
    pub async fn end(&mut self, phone: &mut Session, reason: &str) {
        self.settle(phone).await;
        if self.live.is_some() {
            let stop_phone = !reason.starts_with(RESET_PREFIX);
            self.finish_live(phone, Instant::now(), Some(reason.to_string()), stop_phone).await;
        }
    }

    /// The tunnel a running recording started on.
    pub fn tunnel(&self) -> Option<u64> {
        self.live.as_ref().map(|l| l.tunnel)
    }

    /// Housekeeping every 5 s: notice an end, check a silent recording.
    pub async fn tick(&mut self, session: &mut Session, config: &Config) {
        self.tick_with(session, config.daemon.idle_exit(), Instant::now()).await;
    }

    /// While recording, and for one idle period after a recording ended on
    /// its own with its report not yet collected.
    pub fn holds_daemon(&self) -> bool {
        self.live.is_some() || (self.uncollected && self.ended_at.is_some_and(|t| t.elapsed() < self.hold))
    }

    /// Tests shorten the start limits.
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub(crate) async fn tick_with(&mut self, phone: &mut Session, hold: Duration, now: Instant) {
        self.hold = hold;
        self.settle(phone).await;
        let Some(live) = self.live.as_mut() else { return };
        let last = live.stats.lock().expect("stats").last_datagram;
        if live.missed_at.is_some_and(|m| m != last) {
            live.misses = 0;
            live.missed_at = None;
        }
        if !start::silent(last, now) {
            live.misses = 0;
            return;
        }
        let id = live.session_id.clone();
        let answer = tokio::time::timeout(CHECK_LIMIT, phone.media_status()).await;
        let miss = match answer {
            Ok(Ok(v)) => match stop::streams(&v, &id) {
                Some(s) if !s.ours.is_empty() => None,
                Some(_) => {
                    self.finish_live(phone, last, Some(STOPPED_SENDING.into()), true).await;
                    return;
                }
                None => Some("the status answer lists no sessions".to_string()),
            },
            Ok(Err(f)) => Some(f.message),
            Err(_) => Some("no answer in time".to_string()),
        };
        let Some(live) = self.live.as_mut() else { return };
        let Some(miss) = miss else {
            live.misses = 0;
            return;
        };
        live.misses += 1;
        live.missed_at = Some(last);
        if live.misses >= 3 {
            let reason = format!("{STOPPED_SENDING} and did not answer 3 checks in a row ({miss})");
            self.finish_live(phone, last, Some(reason), true).await;
        }
    }

    /// Notice a recording that ended on its own.
    async fn settle(&mut self, phone: &mut Session) {
        if self.live.as_ref().is_some_and(|l| l.task.as_ref().is_none_or(JoinHandle::is_finished)) {
            self.finish_live(phone, Instant::now(), None, true).await;
        }
    }

    /// Finish the live recording at `at` and stop its stream on the phone.
    /// With a reason (or when it already ended on its own) the report is kept
    /// uncollected; a plain `stop` returns it.
    async fn finish_live(
        &mut self,
        phone: &mut Session,
        at: Instant,
        reason: Option<String>,
        stop_phone: bool,
    ) -> Report {
        let mut live = self.live.take().expect("live recording");
        let _ = live.cmds.send(Finish { at, reason: reason.clone() }).await;
        let joined = match live.task.take() {
            Some(task) => task.await.map_err(|e| e.to_string()),
            None => Err("no task".to_string()),
        };
        let end = match joined {
            Ok(end) => end,
            Err(e) => TaskEnd {
                reason: reason.clone(),
                result: Err(std::io::Error::other(format!("the recording stopped unexpectedly: {e}"))),
                stats: live.stats.lock().expect("stats").clone(),
            },
        };
        let own = end.reason.clone();
        let rep = report::final_report(&live, end);
        if stop_phone && !own.as_deref().is_some_and(|r| r.starts_with(RESET_PREFIX)) {
            start::stop_on_phone(phone, &live.session_id).await;
        }
        self.last = Some(rep.clone());
        if own.is_some() {
            self.uncollected = true;
            self.ended_at = Some(Instant::now());
        }
        rep
    }

    pub(crate) async fn command(
        &mut self,
        phone: &mut Session,
        args: Value,
        max_secs: u64,
        default_dir: &(dyn Fn() -> PathBuf + Sync),
    ) -> Res<Fields> {
        self.settle(phone).await;
        match parse(&args)? {
            Req::Status => Ok(self.status()),
            Req::Stop => self.stop(phone).await,
            Req::Start { path, display } => self.start(phone, path, display, max_secs, default_dir).await,
        }
    }

    fn status(&self) -> Fields {
        if let Some(live) = &self.live {
            return report::live_report(live);
        }
        match &self.last {
            Some(r) => r.as_status(),
            None => report::obj(json!({"state": "idle"})),
        }
    }

    async fn stop(&mut self, phone: &mut Session) -> Res<Fields> {
        if self.live.is_some() {
            let rep = self.finish_live(phone, Instant::now(), None, true).await;
            self.uncollected = false;
            return rep.into_result();
        }
        if self.uncollected {
            self.uncollected = false;
            if let Some(r) = self.last.clone() {
                return r.into_result();
            }
        }
        Err(Fail::not_sent(codes::NO_RECORDING, "no recording to stop"))
    }

    async fn start(
        &mut self,
        phone: &mut Session,
        path: Option<String>,
        display: Option<i64>,
        max_secs: u64,
        default_dir: &(dyn Fn() -> PathBuf + Sync),
    ) -> Res<Fields> {
        if let Some(l) = &self.live {
            return Err(Fail::not_sent(codes::RECORDING_RUNNING, "a recording is already running")
                .hint(t("먼저 `ifa record stop`으로 멈추세요.", "Stop it first with `ifa record stop`."))
                .with("path", l.path.clone()));
        }
        let previous = if self.uncollected {
            self.uncollected = false;
            self.last.as_ref().map(Report::as_previous)
        } else {
            None
        };
        let with_prev = |f: Fail| match &previous {
            Some(p) => f.with("previous", p.clone()),
            None => f,
        };
        let target = match path {
            Some(p) => PathBuf::from(p),
            None => {
                default_dir().join(format!("ifa-record-{}.mp4", crate::clock::stamp_utc_ms(crate::clock::unix_now())))
            }
        };
        if std::fs::symlink_metadata(&target).is_ok() {
            let msg = format!("{}: {}", target.display(), crate::video::mp4::exists_message(&target));
            return Err(with_prev(Fail::not_sent(codes::WRITE_FAILED, msg)));
        }
        let s = start::start(phone, &target, display, self.limits).await.map_err(with_prev)?;
        let (tx, rx) = mpsc::channel(4);
        let started = Instant::now();
        let deadline = s.file_start + task::max_duration(max_secs);
        let stats = s.rec.stats();
        let session_id = s.feed.session_id.clone();
        let handle = tokio::spawn(task::run(s.rec, s.asm, s.feed.rx, rx, deadline, max_secs, s.early_end));
        let live = Live {
            path: target.to_string_lossy().to_string(),
            display: s.display,
            started_at: crate::clock::iso_utc(crate::clock::unix_now()),
            started,
            session_id,
            width: s.width,
            height: s.height,
            scale: s.scale,
            stats,
            cmds: tx,
            task: Some(handle),
            misses: 0,
            missed_at: None,
            tunnel: phone.tunnel(),
        };
        let mut fields = report::live_report(&live);
        self.live = Some(live);
        if let Some(p) = previous {
            fields.insert("previous".into(), p);
        }
        Ok(fields)
    }
}

fn state_dir() -> PathBuf {
    crate::paths::ensure_state_dir().unwrap_or_else(|_| crate::paths::state_dir())
}

/// The `record` command on the daemon's one slot; a recording runs at most
/// `max_secs`.
pub async fn run(slot: &mut Slot, phone: &mut Session, max_secs: u64, args: Value) -> Res<Fields> {
    slot.command(phone, args, max_secs, &state_dir).await
}

/// The screenshot time limit.
const SHOT_LIMIT: Duration = Duration::from_secs(20);

/// The `screenshot` command.
pub async fn screenshot(phone: &mut Session, args: Value) -> Res<Fields> {
    let Value::Object(map) = &args else {
        return Err(Fail::invalid("screenshot takes an object with a `path`"));
    };
    if let Some(k) = map.keys().find(|k| *k != "path") {
        return Err(Fail::invalid(format!("screenshot takes no `{k}`")));
    }
    let path = match map.get("path") {
        None | Some(Value::Null) => return Err(Fail::invalid("screenshot needs a `path`")),
        Some(Value::String(p)) => p.clone(),
        Some(_) => return Err(Fail::invalid("`path` takes a path")),
    };
    if !Path::new(&path).is_absolute() {
        return Err(Fail::invalid(format!("screenshot path `{path}` is not absolute"))
            .hint(t("절대 경로를 주세요.", "Give an absolute path.")));
    }
    let display = if phone.several_displays() { Some(phone.active_display().await?.unique_id) } else { None };
    let png = match tokio::time::timeout(SHOT_LIMIT, phone.screenshot(display.as_deref())).await {
        Ok(r) => r?,
        Err(_) => return Err(Fail::not_sent(codes::SCREENSHOT_FAILED, "screenshot: no answer within 20 s")),
    };
    crate::paths::write_atomic_private(Path::new(&path), &png)
        .map_err(|e| Fail::not_sent(codes::WRITE_FAILED, format!("{path}: {e}")))?;
    Ok(report::obj(json!({"path": path, "bytes": png.len()})))
}

#[cfg(test)]
mod tests;
