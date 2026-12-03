//! `ifa syslog`: a background capture of what the phone logs, kept in a
//! ring inside the daemon and optionally in a JSON Lines file (syslog.md).
//!
//! One capture per daemon. A reading task consumes the relay feed and a
//! flusher task writes the file out every 250 ms; both share the capture's
//! state behind a mutex. The capture ends once (first reason wins) and then
//! stays readable until `stop`.

pub mod args;
pub mod entry;
pub mod file;
pub mod filter;
pub mod ring;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use args::{Request, StartArgs};
use entry::{Entry, Level};
use file::JsonlFile;
use filter::{Filter, ResolvedApp};
use ring::Ring;

use crate::device::session::Session;
use crate::i18n::t;
use crate::model::link::{LogItem, RawLog, SyslogFeed};
use crate::reply::{Fail, Fields, Res};

/// How often the file's buffer is written out.
pub const FLUSH_PERIOD: Duration = Duration::from_millis(250);
/// How long `stop` and shutdown wait for the connection reset.
pub const RESET_WAIT: Duration = Duration::from_secs(1);
/// After this long with nothing received, replies carry the silent hint.
pub const SILENT_AFTER: Duration = Duration::from_secs(5);

const MIB: u64 = 1024 * 1024;

/// What the reading task and the commands share.
struct State {
    ring: Ring,
    seen: u64,
    unparsed: u64,
    reason: Option<String>,
    filter: Filter,
    file: Option<JsonlFile>,
    reset: Option<oneshot::Sender<()>>,
}

impl State {
    fn take(&mut self, raw: &RawLog) {
        self.seen += 1;
        if !self.filter.matches(raw) {
            return;
        }
        let entry = Entry::from_raw(raw, self.ring.next_seq());
        let line = self.file.is_some().then(|| entry.to_json(false).to_string());
        self.ring.push(entry);
        if let (Some(f), Some(line)) = (self.file.as_mut(), line)
            && let Err(e) = f.write_line(&line)
        {
            self.end(&format!("cannot write the file: {e}"));
        }
    }

    /// End once: fix the reason, write the `end` line, reset the connection.
    fn end(&mut self, reason: &str) {
        if self.reason.is_some() {
            return;
        }
        self.reason = Some(reason.to_string());
        if let Some(f) = self.file.as_mut() {
            let line = json!({
                "event": "end",
                "time": crate::clock::now_iso(),
                "reason": reason,
                "seen": self.seen,
                "kept": self.ring.newest(),
                "unparsed": self.unparsed,
                "rotations": f.rotations(),
            });
            let _ = f.write_end(&line.to_string());
        }
        if let Some(tx) = self.reset.take() {
            let _ = tx.send(());
        }
    }
}

fn lock(shared: &Mutex<State>) -> MutexGuard<'_, State> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// What was asked at start, for the reports.
struct Info {
    process: Vec<String>,
    app_ids: Vec<String>,
    pid: Option<u32>,
    level: Option<Level>,
}

struct Live {
    shared: Arc<Mutex<State>>,
    reader: JoinHandle<()>,
    flusher: Option<JoinHandle<()>>,
    reset_done: Option<oneshot::Receiver<()>>,
    since: Instant,
    started_at: String,
    info: Info,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.reader.abort();
        if let Some(f) = &self.flusher {
            f.abort();
        }
    }
}

/// The daemon's one syslog capture (or none).
#[derive(Default)]
pub struct Capture {
    live: Option<Live>,
    /// The tunnel the capture began on.
    tunnel: u64,
}

async fn read_feed(shared: Arc<Mutex<State>>, mut rx: mpsc::Receiver<LogItem>) {
    while let Some(item) = rx.recv().await {
        let mut st = lock(&shared);
        if st.reason.is_some() {
            return;
        }
        match item {
            LogItem::Entry(raw) => st.take(&raw),
            LogItem::Unparsed => st.unparsed += 1,
            LogItem::End(err) => {
                st.end(&format!("the log stream ended: {err}"));
                return;
            }
        }
    }
    lock(&shared).end("the log stream ended: the connection closed");
}

async fn flush_file(shared: Arc<Mutex<State>>) {
    let mut tick = tokio::time::interval_at(Instant::now() + FLUSH_PERIOD, FLUSH_PERIOD);
    loop {
        tick.tick().await;
        let mut st = lock(&shared);
        if st.reason.is_some() {
            return;
        }
        if let Some(Err(e)) = st.file.as_mut().map(JsonlFile::flush) {
            st.end(&format!("cannot write the file: {e}"));
            return;
        }
    }
}

fn silent_hint() -> String {
    t(
        "아직 받은 로그가 없습니다. 연결이 끊긴 직후라면 폰은 약 30초 뒤부터 로그를 보냅니다.",
        "no entries yet; right after a dropped connection the phone starts sending about 30 s later",
    )
}

impl Capture {
    /// End a capture with this reason (first reason wins); no-op without one.
    pub async fn end(&mut self, reason: &str) {
        if let Some(live) = &self.live {
            lock(&live.shared).end(reason);
        }
    }

    /// Wait up to 1 s for the relay connection's reset to go out.
    pub async fn wait_reset(&mut self) {
        if let Some(rx) = self.live.as_mut().and_then(|l| l.reset_done.take()) {
            let _ = tokio::time::timeout(RESET_WAIT, rx).await;
        }
    }

    /// The tunnel a capture began on, if there is one.
    pub fn tunnel(&self) -> Option<u64> {
        self.live.as_ref().map(|_| self.tunnel)
    }

    /// Whether a capture exists (running or ended).
    pub fn exists(&self) -> bool {
        self.live.is_some()
    }

    /// A reading task that died without a reason ends the capture.
    fn check_reader(&mut self) {
        if let Some(live) = &self.live
            && live.reader.is_finished()
        {
            lock(&live.shared).end("the log reader stopped unexpectedly");
        }
    }

    /// Refuse a second capture.
    pub fn check_free(&mut self) -> Res<()> {
        self.check_reader();
        let Some(live) = &self.live else { return Ok(()) };
        let hint = t("먼저 `ifa syslog stop`으로 멈추세요", "stop it first with `ifa syslog stop`");
        let fail = if lock(&live.shared).reason.is_none() {
            Fail::not_sent(crate::codes::CAPTURE_RUNNING, "a capture is already running")
        } else {
            Fail::not_sent(crate::codes::CAPTURE_ENDED, "an ended capture has not been stopped")
        };
        Err(fail.hint(hint).with("started_at", live.started_at.clone()))
    }

    /// Start capturing from an opened feed. `apps` are already resolved.
    /// The file is created only here, after the relay opened.
    pub fn begin(&mut self, a: &StartArgs, apps: Vec<ResolvedApp>, feed: SyslogFeed, udid: &str) -> Res<Fields> {
        self.check_free()?;
        let SyslogFeed { rx, reset, reset_done } = feed;
        let app_ids: Vec<String> = apps.iter().map(|a| a.bundle_id.clone()).collect();
        let mut file = None;
        if let Some(out) = &a.output {
            let opened = JsonlFile::create(Path::new(out), a.max_mb * MIB).and_then(|mut f| {
                let start = json!({
                    "event": "start",
                    "time": crate::clock::now_iso(),
                    "udid": udid,
                    "process": a.process,
                    "app": app_ids,
                    "pid": a.pid,
                    "level": a.level.map(Level::name),
                    "max_mb": a.max_mb,
                });
                f.write_line(&start.to_string())?;
                f.flush()?;
                Ok(f)
            });
            match opened {
                Ok(f) => file = Some(f),
                Err(e) => {
                    let _ = reset.send(());
                    return Err(Fail::invalid(format!("{out}: {e}")));
                }
            }
        }
        let has_file = file.is_some();
        let state = State {
            ring: Ring::new(a.buffer_entries, a.buffer_mb * MIB),
            seen: 0,
            unparsed: 0,
            reason: None,
            filter: Filter { processes: a.process.clone(), apps, level: a.level },
            file,
            reset: Some(reset),
        };
        let shared = Arc::new(Mutex::new(state));
        let reader = tokio::spawn(read_feed(shared.clone(), rx));
        let flusher = has_file.then(|| tokio::spawn(flush_file(shared.clone())));
        self.live = Some(Live {
            shared,
            reader,
            flusher,
            reset_done: Some(reset_done),
            since: Instant::now(),
            started_at: crate::clock::now_iso(),
            info: Info { process: a.process.clone(), app_ids, pid: a.pid, level: a.level },
        });
        Ok(self.report())
    }

    fn report(&self) -> Fields {
        let Some(live) = &self.live else { return Fields::from_iter([("state".to_string(), json!("none"))]) };
        let st = lock(&live.shared);
        let mut m = Map::new();
        m.insert("state".into(), json!(if st.reason.is_none() { "running" } else { "ended" }));
        m.insert("seen".into(), json!(st.seen));
        m.insert("kept".into(), json!(st.ring.newest()));
        m.insert("unparsed".into(), json!(st.unparsed));
        m.insert("buffer".into(), st.ring.report());
        m.insert("started_at".into(), json!(live.started_at));
        if let Some(r) = &st.reason {
            m.insert("ended_reason".into(), json!(r));
        }
        if !live.info.process.is_empty() {
            m.insert("process".into(), json!(live.info.process));
        }
        if !live.info.app_ids.is_empty() {
            m.insert("app".into(), json!(live.info.app_ids));
        }
        if let Some(pid) = live.info.pid {
            m.insert("pid".into(), json!(pid));
        }
        if let Some(level) = live.info.level {
            m.insert("level".into(), json!(level.name()));
        }
        if let Some(f) = &st.file {
            m.insert("path".into(), json!(f.path().to_string_lossy()));
            m.insert("rotations".into(), json!(f.rotations()));
            if f.rotations() > 0 {
                m.insert("previous_part".into(), json!(file::previous_part(f.path()).to_string_lossy()));
            }
        }
        if self.silent(&st, live) {
            m.insert("hint".into(), json!(silent_hint()));
        }
        m
    }

    fn silent(&self, st: &State, live: &Live) -> bool {
        st.reason.is_none()
            && live.info.pid.is_none()
            && st.seen == 0
            && st.unparsed == 0
            && live.since.elapsed() > SILENT_AFTER
    }

    /// `status`: `{"state": "none"}` or the status report.
    pub fn status(&mut self) -> Fields {
        self.check_reader();
        self.report()
    }

    /// `read`: a page of kept entries after a cursor.
    pub fn read(&mut self, a: &args::ReadArgs) -> Res<Fields> {
        self.check_reader();
        let Some(live) = &self.live else {
            return Err(Fail::not_sent(crate::codes::NO_CAPTURE, "no capture to read")
                .hint(t("`ifa syslog start`로 시작하세요", "start one with `ifa syslog start`")));
        };
        let st = lock(&live.shared);
        let page = st.ring.read(a.after, a.grep.as_ref(), a.max);
        let mut m = Map::new();
        m.insert("state".into(), json!(if st.reason.is_none() { "running" } else { "ended" }));
        m.insert("count".into(), json!(page.entries.len()));
        m.insert("entries".into(), Value::Array(page.entries.iter().map(|e| e.to_json(true)).collect()));
        m.insert("cursor".into(), json!(page.cursor));
        m.insert("more".into(), json!(page.more));
        m.insert("dropped".into(), json!(page.dropped));
        if let Some(r) = &st.reason {
            m.insert("ended_reason".into(), json!(r));
        }
        if self.silent(&st, live) {
            m.insert("hint".into(), json!(silent_hint()));
        }
        Ok(m)
    }

    /// `stop`: end with `stopped`, wait for the reset, report, remove.
    pub async fn stop(&mut self, a: &args::StopArgs) -> Res<Fields> {
        self.check_reader();
        if self.live.is_none() {
            return Err(Fail::not_sent(crate::codes::NO_CAPTURE, "no capture to stop"));
        }
        self.end("stopped").await;
        self.wait_reset().await;
        let mut m = self.report();
        if let (Some((grep, max)), Some(live)) = (&a.query, &self.live) {
            let (matched, entries) = lock(&live.shared).ring.query(grep.as_ref(), *max);
            m.insert("matched".into(), json!(matched));
            m.insert("entries".into(), Value::Array(entries.iter().map(|e| e.to_json(true)).collect()));
        }
        self.live = None;
        Ok(m)
    }
}

/// The `syslog` daemon command on the daemon's capture. A start notes the
/// tunnel its feed opened on: a reset of an older one leaves it running.
pub async fn run(capture: &mut Capture, session: &mut Session, udid: &str, args: Value) -> Res<Fields> {
    Ok(match args::parse(&args)? {
        Request::Start(a) => {
            capture.check_free()?;
            let apps = if a.app.is_empty() {
                Vec::new()
            } else {
                let list = session.list_apps(true).await?;
                filter::resolve(&a.app, &list)?
            };
            let feed = session.syslog_start(a.pid).await?;
            let fields = capture.begin(&a, apps, feed, udid)?;
            capture.tunnel = session.tunnel();
            fields
        }
        Request::Read(a) => capture.read(&a)?,
        Request::Stop(a) => capture.stop(&a).await?,
        Request::Status => capture.status(),
    })
}
