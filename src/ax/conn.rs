//! One accessibility connection: requests, waiting for the right dump,
//! answers to attribute questions (accessibility.md §1.1, §3, §4.1–4.2).
//!
//! Two tasks run per connection. The wire task owns the DTX channel: it
//! sends what callers ask for and receives payloads, stamping each with its
//! arrival time. The parse task decodes payloads in arrival order (off the
//! async threads by default) and files them into the shared state. Readers
//! only look at that state and wait for it to change; they never block the
//! wire or the parser.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;

use crate::ax::build::build;
use crate::ax::dump::{Dump, Pass, Payload, parse_payload};
use crate::ax::question::attribute_request;
use crate::model::link::{AxProbe, Fresh, Reading};
use crate::model::tree::BuildOptions;

/// The DTX channel, as far as reading needs it.
///
/// `recv` must be cancel-safe: the wire task drops a pending `recv` when it
/// has something to send, and calls it again afterwards.
#[async_trait]
pub trait AxWire: Send {
    /// `clientNeedsAccessibility:` with `true`.
    async fn send_request(&mut self) -> Result<(), String>;
    /// `processDataFromHost:` with the question archive.
    async fn send_question(&mut self, archive: Vec<u8>) -> Result<(), String>;
    /// The next `processDataFromRemoteDevice:` byte array (others skipped).
    async fn recv(&mut self) -> Result<Vec<u8>, String>;
}

/// What a reading saw when it failed.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadFailure {
    pub closed: bool,
    pub waited_ms: u64,
    pub empty: usize,
    pub unparsed: usize,
    /// Payloads of any kind that came during the read.
    pub received: usize,
}

/// The phone never answers a request sooner than this.
pub const MIN_ANSWER: Duration = Duration::from_millis(700);
/// No answer this long after a request → ask again.
pub const REASK_AFTER: Duration = Duration::from_millis(6500);
/// A whole reading gives up after this long.
pub const GIVE_UP: Duration = Duration::from_secs(14);
/// How long to wait for the second pass after the first.
pub const SECOND_PASS_WAIT: Duration = Duration::from_millis(2500);
/// A newer first pass is taken instead of a missing second pass if this young.
const NEWER_MAX_AGE: Duration = Duration::from_secs(5);
/// Unclaimed attribute answers and arrival times kept.
const KEEP: usize = 32;
/// Raw payloads kept in `IFA_DUMP_DIR`.
const DUMP_RING: u64 = 8;

/// Knobs for tests and diagnostics.
#[derive(Debug, Clone)]
pub struct ConnTuning {
    /// Parse payloads on the blocking pool (true in real use).
    pub blocking_parse: bool,
    /// `IFA_DUMP_DIR`.
    pub dump_dir: Option<PathBuf>,
    /// The phone, put in front of dump file names so phones sharing one
    /// `IFA_DUMP_DIR` keep their files apart. `None`: no phone known.
    pub udid: Option<String>,
    /// `IFA_TRACE=1`.
    pub trace: bool,
}

impl ConnTuning {
    /// The settings from the environment, for the phone `udid`.
    pub fn from_env(udid: &str) -> ConnTuning {
        ConnTuning {
            blocking_parse: true,
            dump_dir: crate::env::dump_dir(),
            udid: Some(udid.to_string()),
            trace: crate::env::trace(),
        }
    }

    /// The folder and file-name prefix for raw payloads, or `None` for no
    /// dumps. A phone id that is not a plain file-name part writes none.
    fn dump_target(&self) -> Option<(PathBuf, String)> {
        let dir = self.dump_dir.clone()?;
        match self.udid.as_deref() {
            None => Some((dir, String::new())),
            Some(u) if crate::paths::valid_udid(u) => Some((dir, format!("{u}-"))),
            Some(_) => {
                crate::log::line("no raw payloads kept: the phone id is not a plain file name");
                None
            }
        }
    }
}

/// The newest usable first pass, and its second pass once merged.
#[derive(Clone)]
struct Stored {
    dump: Dump,
    at: Instant,
    seq: u64,
    merged: Option<Dump>,
}

struct Answer {
    at: Instant,
    key: (i64, u64),
    attribute: u32,
    value: Option<Value>,
}

struct State {
    opened_at: Instant,
    last_request: Instant,
    request_due: bool,
    delivered: bool,
    closed: bool,
    seq: u64,
    latest: Option<Stored>,
    unasked: VecDeque<Instant>,
    changed: Option<Instant>,
    answers: VecDeque<Answer>,
    empty: usize,
    unparsed: usize,
    received: usize,
    built: Option<Reading>,
}

struct Shared {
    state: Mutex<State>,
    notify: Notify,
    trace: bool,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn trace(&self, text: impl FnOnce() -> String) {
        if self.trace {
            crate::log::trace_line(&text());
        }
    }

    fn close(&self, why: &str) {
        let was = std::mem::replace(&mut self.lock().closed, true);
        if !was {
            self.trace(|| format!("accessibility connection closed: {why}"));
        }
        self.notify.notify_waiters();
    }
}

enum Cmd {
    Request(oneshot::Sender<Result<(), String>>),
    Question(Vec<u8>, oneshot::Sender<Result<(), String>>),
}

pub struct AxConn {
    shared: Arc<Shared>,
    cmds: mpsc::UnboundedSender<Cmd>,
}

/// How a wait for something in the shared state ended.
enum Waited<T> {
    Got(T),
    Closed,
    Timeout,
}

impl AxConn {
    /// Take over the wire to the phone `udid`; the first request is sent at once.
    pub fn new(wire: Box<dyn AxWire>, udid: &str) -> AxConn {
        AxConn::with_tuning(wire, ConnTuning::from_env(udid))
    }

    pub fn with_tuning(wire: Box<dyn AxWire>, tuning: ConnTuning) -> AxConn {
        let now = Instant::now();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                opened_at: now,
                last_request: now,
                request_due: true,
                delivered: false,
                closed: false,
                seq: 0,
                latest: None,
                unasked: VecDeque::new(),
                changed: None,
                answers: VecDeque::new(),
                empty: 0,
                unparsed: 0,
                received: 0,
                built: None,
            }),
            notify: Notify::new(),
            trace: tuning.trace,
        });
        let (cmds, cmd_rx) = mpsc::unbounded_channel();
        let (payload_tx, payload_rx) = mpsc::unbounded_channel();
        // Opening the connection is the first request.
        let (done, _) = oneshot::channel();
        let _ = cmds.send(Cmd::Request(done));
        shared.trace(|| "accessibility request (connection opened)".into());
        tokio::spawn(wire_task(wire, cmd_rx, payload_tx, shared.clone()));
        tokio::spawn(parse_task(payload_rx, shared.clone(), tuning));
        AxConn { shared, cmds }
    }

    /// One fresh reading, sorted for the readiness check: an answer of any
    /// kind (an empty dump too), silence until the give-up, or a closed
    /// connection.
    pub async fn probe(&self) -> AxProbe {
        match self.read(Fresh::Force, false, BuildOptions::default()).await {
            Ok(r) => AxProbe::Answered(Some(r.screen)),
            Err(f) if f.closed => AxProbe::Closed,
            Err(f) if f.received == 0 => AxProbe::Silent,
            Err(_) => AxProbe::Answered(None),
        }
    }

    /// A reading (§4.1–4.2).
    pub async fn read(&self, fresh: Fresh, full: bool, opts: BuildOptions) -> Result<Reading, ReadFailure> {
        let start = Instant::now();
        let deadline = start + GIVE_UP;
        let (empty0, unparsed0, received0) = {
            let s = self.shared.lock();
            (s.empty, s.unparsed, s.received)
        };
        let failure = |closed: bool| {
            let s = self.shared.lock();
            ReadFailure {
                closed,
                waited_ms: start.elapsed().as_millis() as u64,
                empty: s.empty - empty0,
                unparsed: s.unparsed - unparsed0,
                received: s.received - received0,
            }
        };

        let cached = match fresh {
            Fresh::MaxAge(age) => self.young(age),
            Fresh::Force => None,
        };
        let mut stored = match cached {
            Some(s) => s,
            None => match self.forced(deadline).await {
                Waited::Got(s) => s,
                Waited::Closed => return Err(failure(true)),
                Waited::Timeout => return Err(failure(false)),
            },
        };
        if !full {
            return Ok(self.finish(&stored.dump, &stored, false, opts));
        }

        let mut forced_again = false;
        loop {
            if let Some(merged) = &stored.merged {
                return Ok(self.finish(merged, &stored, true, opts));
            }
            let until = (Instant::now() + SECOND_PASS_WAIT).min(deadline);
            let seq = stored.seq;
            let outcome = self
                .wait_for(until, |s| {
                    let l = s.latest.as_ref()?;
                    (l.seq != seq || l.merged.is_some()).then(|| l.clone())
                })
                .await;
            match outcome {
                Waited::Got(l) if l.seq == seq => stored = l,
                Waited::Got(_newer) => {
                    if Instant::now() >= deadline {
                        return Ok(self.finish(&stored.dump, &stored, false, opts));
                    }
                    stored = match self.young(NEWER_MAX_AGE) {
                        Some(s) => s,
                        None => match self.forced(deadline).await {
                            Waited::Got(s) => s,
                            _ => return Ok(self.finish(&stored.dump, &stored, false, opts)),
                        },
                    };
                }
                Waited::Closed => return Ok(self.finish(&stored.dump, &stored, false, opts)),
                Waited::Timeout => {
                    if forced_again || Instant::now() >= deadline {
                        return Ok(self.finish(&stored.dump, &stored, false, opts));
                    }
                    forced_again = true;
                    self.shared.trace(|| "second pass missing; asking once more".into());
                    match self.forced(deadline).await {
                        Waited::Got(s) => stored = s,
                        _ => return Ok(self.finish(&stored.dump, &stored, false, opts)),
                    }
                }
            }
        }
    }

    fn finish(&self, dump: &Dump, stored: &Stored, full: bool, opts: BuildOptions) -> Reading {
        let reading = Reading { screen: build(dump, opts), seq: stored.seq, full, at: stored.at.into_std() };
        self.shared.lock().built = Some(reading.clone());
        reading
    }

    /// The latest first pass if at most `age` old and not older than the
    /// last screen change.
    fn young(&self, age: Duration) -> Option<Stored> {
        let s = self.shared.lock();
        let l = s.latest.as_ref()?;
        let fresh_enough = l.at.elapsed() <= age;
        let after_change = s.changed.is_none_or(|c| l.at >= c);
        (fresh_enough && after_change).then(|| l.clone())
    }

    /// Ask (unless the opening request is still on its way) and wait for a
    /// first pass that came at least 700 ms after the request.
    async fn forced(&self, deadline: Instant) -> Waited<Stored> {
        let reuse_opening = {
            let s = self.shared.lock();
            if s.closed {
                return Waited::Closed;
            }
            !s.delivered && s.opened_at.elapsed() < REASK_AFTER
        };
        let mut asked = if reuse_opening {
            self.shared.lock().last_request
        } else {
            match self.request().await {
                Some(at) => at,
                None => return Waited::Closed,
            }
        };
        loop {
            let until = (asked + REASK_AFTER).min(deadline);
            let min_at = asked + MIN_ANSWER;
            match self.wait_for(until, |s| s.latest.as_ref().filter(|l| l.at >= min_at).cloned()).await {
                Waited::Timeout if Instant::now() < deadline => {
                    self.shared.trace(|| "no answer; asking again".into());
                    match self.request().await {
                        Some(at) => asked = at,
                        None => return Waited::Closed,
                    }
                }
                other => return other,
            }
        }
    }

    /// Send `clientNeedsAccessibility:`; the time it was asked.
    async fn request(&self) -> Option<Instant> {
        let at = Instant::now();
        {
            let mut s = self.shared.lock();
            s.last_request = at;
            s.request_due = true;
        }
        self.shared.trace(|| "accessibility request".into());
        let (done, wait) = oneshot::channel();
        if self.cmds.send(Cmd::Request(done)).is_err() {
            self.shared.close("the wire task ended");
            return None;
        }
        match wait.await {
            Ok(Ok(())) => Some(at),
            _ => None,
        }
    }

    /// Wait until `check` finds something, the connection closes or `until` passes.
    async fn wait_for<T>(&self, until: Instant, mut check: impl FnMut(&mut State) -> Option<T>) -> Waited<T> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut s = self.shared.lock();
                if let Some(v) = check(&mut s) {
                    return Waited::Got(v);
                }
                if s.closed {
                    return Waited::Closed;
                }
            }
            if Instant::now() >= until {
                return Waited::Timeout;
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(until) => {}
            }
        }
    }

    /// The newest built reading, without asking the phone.
    pub fn latest(&self) -> Option<Reading> {
        self.shared.lock().built.clone()
    }

    /// Something changed the screen: older readings may not be reused.
    pub fn mark_changed(&self) {
        self.shared.lock().changed = Some(Instant::now());
    }

    /// Whether an unasked first pass arrived within this long before now.
    pub fn unasked_within(&self, within: Duration) -> bool {
        self.shared.lock().unasked.iter().any(|t| t.elapsed() <= within)
    }

    /// One attribute of one element (§3). `Ok(None)` = no such attribute or element gone.
    pub async fn attribute(&self, key: (i64, u64), attribute: u32, limit: Duration) -> Result<Option<Value>, String> {
        let asked = Instant::now();
        let (done, wait) = oneshot::channel();
        self.shared.trace(|| format!("question: attribute {attribute} of {key:?}"));
        if self.cmds.send(Cmd::Question(attribute_request(key, attribute), done)).is_err() {
            return Err("the accessibility connection is closed".into());
        }
        match wait.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("processDataFromHost: failed: {e}")),
            Err(_) => return Err("the accessibility connection is closed".into()),
        }
        let found = self
            .wait_for(asked + limit, |s| {
                let i = s.answers.iter().position(|a| a.at >= asked && a.key == key && a.attribute == attribute)?;
                s.answers.remove(i).map(|a| a.value)
            })
            .await;
        match found {
            Waited::Got(v) => Ok(v),
            Waited::Closed => Err("the accessibility connection is closed".into()),
            Waited::Timeout => Err("no answer".into()),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.shared.lock().closed
    }

    /// First-pass dumps received.
    pub fn seq(&self) -> u64 {
        self.shared.lock().seq
    }
}

async fn wire_task(
    mut wire: Box<dyn AxWire>,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    payloads: mpsc::UnboundedSender<(Vec<u8>, Instant)>,
    shared: Arc<Shared>,
) {
    loop {
        tokio::select! {
            biased;
            cmd = cmds.recv() => {
                let Some(cmd) = cmd else { break };
                let (result, done) = match cmd {
                    Cmd::Request(done) => (wire.send_request().await.map_err(|e| format!("clientNeedsAccessibility: failed: {e}")), done),
                    Cmd::Question(bytes, done) => (wire.send_question(bytes).await, done),
                };
                let failed = result.as_ref().err().cloned();
                let _ = done.send(result);
                if let Some(e) = failed {
                    shared.close(&e);
                    break;
                }
            }
            got = wire.recv() => match got {
                Ok(bytes) => {
                    let at = Instant::now();
                    shared.lock().delivered = true;
                    if payloads.send((bytes, at)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    shared.close(&e);
                    break;
                }
            }
        }
    }
    shared.close("the wire task ended");
}

async fn parse_task(
    mut payloads: mpsc::UnboundedReceiver<(Vec<u8>, Instant)>,
    shared: Arc<Shared>,
    tuning: ConnTuning,
) {
    let mut n: u64 = 0;
    let dump = tuning.dump_target();
    while let Some((bytes, at)) = payloads.recv().await {
        if let Some((dir, prefix)) = &dump {
            let _ = std::fs::write(dir.join(format!("{prefix}payload-{}.raw.bin", n % DUMP_RING)), &bytes);
        }
        let (bytes, parsed) = if tuning.blocking_parse {
            match tokio::task::spawn_blocking(move || {
                let p = parse_payload(&bytes);
                (bytes, p)
            })
            .await
            {
                Ok(r) => r,
                Err(e) => (Vec::new(), Err(format!("parser stopped: {e}"))),
            }
        } else {
            let p = parse_payload(&bytes);
            (bytes, p)
        };
        if parsed.is_err()
            && let Some((dir, prefix)) = &dump
        {
            let _ = std::fs::write(dir.join(format!("{prefix}failed-{n}.raw.bin")), &bytes);
        }
        file(&shared, parsed, bytes.len(), at);
        shared.notify.notify_waiters();
        n += 1;
    }
}

/// File one parsed payload into the shared state.
fn file(shared: &Shared, parsed: Result<Payload, String>, len: usize, at: Instant) {
    let mut s = shared.lock();
    s.received += 1;
    match parsed {
        Err(e) => {
            s.unparsed += 1;
            drop(s);
            crate::log::line(&format!("accessibility payload of {len} bytes not understood: {e}"));
        }
        Ok(Payload::Dump(dump)) if dump.pass == Pass::Initial => {
            s.seq += 1;
            let seq = s.seq;
            if dump.is_empty() {
                s.empty += 1;
                drop(s);
                shared.trace(|| format!("dump #{seq}: empty"));
                return;
            }
            let answered = s.request_due && at >= s.last_request + MIN_ANSWER;
            if answered {
                s.request_due = false;
            } else {
                s.unasked.push_back(at);
                if s.unasked.len() > KEEP {
                    s.unasked.pop_front();
                }
            }
            let count = dump.elements.len();
            s.latest = Some(Stored { dump, at, seq, merged: None });
            drop(s);
            shared.trace(|| {
                format!("dump #{seq}: first pass, {count} elements, {}", if answered { "answered" } else { "unasked" })
            });
        }
        Ok(Payload::Dump(dump)) => {
            let merged = match s.latest.as_mut() {
                Some(l) if l.merged.is_none() => {
                    let mut m = l.dump.clone();
                    let fits = m.merge_second(&dump);
                    if fits {
                        l.merged = Some(m);
                    }
                    fits
                }
                _ => false,
            };
            drop(s);
            shared.trace(|| format!("dump: second pass, {}", if merged { "merged" } else { "dropped" }));
        }
        Ok(Payload::Answer { key, attribute, value }) => {
            s.answers.push_back(Answer { at, key, attribute, value });
            if s.answers.len() > KEEP {
                s.answers.pop_front();
            }
            drop(s);
            shared.trace(|| format!("answer: attribute {attribute} of {key:?}"));
        }
        Ok(Payload::Notification(n)) => {
            drop(s);
            shared.trace(|| format!("notification {n}"));
        }
        Ok(Payload::Ignored) => {}
    }
}

#[cfg(test)]
mod tests;
