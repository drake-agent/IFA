//! One stream from the daemon, fanned out to every tab (view.md §3).
//!
//! The phone sends a single keyframe at the start of a stream, so a tab can
//! only start at a stream's start. A tab that joins while a stream runs gets
//! a fresh stream; when the fresh one is ready it replaces the old one for
//! every tab (make before break). A damaged picture (a lost packet) asks
//! for a fresh stream the same way. With no tab open there is no stream,
//! and the daemon may exit for idleness.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::view::{CONFIG, DAMAGED, FRAME, MAX_RECORD, STATUS, TURN, json_record, status_record};

/// Records queued for one tab before it counts as stuck and is dropped.
const TAB_QUEUE: usize = 512;
/// Fresh streams for damage at most this often.
const FRESH_EVERY: Duration = Duration::from_secs(5);
/// The longest wait before trying a lost stream again.
const MAX_BACKOFF: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(250);

pub type Bytes = Arc<Vec<u8>>;

/// What a stream's reader reports.
#[derive(Debug)]
pub enum Up {
    /// The reply came: the decoder setup.
    Ready(Value),
    /// One record, as it came.
    Record { kind: u8, bytes: Bytes, payload_first: u8 },
    /// The stream is over, with the reason.
    Ended(String),
}

enum Msg {
    Join(mpsc::Sender<Bytes>),
    Up(u64, Up),
}

pub struct Hub {
    tx: mpsc::UnboundedSender<Msg>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Hub {
    pub fn start(udid: String, display: Option<i64>) -> Arc<Hub> {
        let (tx, rx) = mpsc::unbounded_channel();
        let opener = Opener::Daemon { udid, display, up: tx.clone() };
        let task = tokio::spawn(run(State::new(opener), rx));
        Arc::new(Hub { tx, task: Mutex::new(Some(task)) })
    }

    /// A new tab: the records it is sent.
    pub fn join(&self) -> mpsc::Receiver<Bytes> {
        let (tx, rx) = mpsc::channel(TAB_QUEUE);
        let _ = self.tx.send(Msg::Join(tx));
        rx
    }

    /// End every stream.
    pub fn stop(&self) {
        if let Some(t) = self.task.lock().expect("hub").take() {
            t.abort();
        }
    }
}

/// How streams are opened: from the daemon, or (in tests) by hand.
enum Opener {
    Daemon {
        udid: String,
        display: Option<i64>,
        up: mpsc::UnboundedSender<Msg>,
    },
    #[cfg(test)]
    Test(Vec<u64>),
}

impl Opener {
    fn open(&mut self, generation: u64) -> Option<JoinHandle<()>> {
        match self {
            Opener::Daemon { udid, display, up } => {
                let (udid, display, up) = (udid.clone(), *display, up.clone());
                Some(tokio::spawn(async move {
                    read_stream(&udid, display, |m| up.send(Msg::Up(generation, m)).is_ok()).await;
                }))
            }
            #[cfg(test)]
            Opener::Test(opened) => {
                opened.push(generation);
                None
            }
        }
    }
}

struct Tab {
    tx: mpsc::Sender<Bytes>,
    /// The stream whose setup it got (frames of that stream only).
    on: Option<u64>,
}

struct Stream {
    generation: u64,
    task: Option<JoinHandle<()>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

struct State {
    opener: Opener,
    tabs: Vec<Tab>,
    current: Option<Stream>,
    /// The setup of the current stream, for its tabs' status.
    setup: Option<Value>,
    pending: Option<Stream>,
    next: u64,
    retry_at: Option<Instant>,
    backoff: Duration,
    last_fresh: Option<Instant>,
    /// The current stream's picture needs a fresh stream (damage, a new
    /// setup mid-stream): kept until one is ready, so a failed try is retried.
    want_fresh: bool,
}

impl State {
    fn new(opener: Opener) -> State {
        State {
            opener,
            tabs: Vec::new(),
            current: None,
            setup: None,
            pending: None,
            next: 1,
            retry_at: None,
            backoff: Duration::from_secs(1),
            last_fresh: None,
            want_fresh: false,
        }
    }

    fn open(&mut self) {
        let generation = self.next;
        self.next += 1;
        let task = self.opener.open(generation);
        self.pending = Some(Stream { generation, task });
        self.retry_at = None;
        self.send_where(|t| t.on.is_none(), &status_record("connecting", None));
    }

    /// Send to the tabs `which` picks; a tab that is gone or stuck is dropped.
    fn send_where(&mut self, which: impl Fn(&Tab) -> bool, bytes: &[u8]) {
        let bytes: Bytes = Arc::new(bytes.to_vec());
        self.tabs.retain(|t| !which(t) || t.tx.try_send(bytes.clone()).is_ok());
    }

    fn join(&mut self, tx: mpsc::Sender<Bytes>) {
        let tab = Tab { tx, on: None };
        let _ = tab.tx.try_send(Arc::new(status_record("connecting", None)));
        self.tabs.push(tab);
        if self.pending.is_none() {
            self.open();
        }
    }

    fn up(&mut self, generation: u64, m: Up, now: Instant) {
        let is_pending = self.pending.as_ref().is_some_and(|s| s.generation == generation);
        let is_current = self.current.as_ref().is_some_and(|s| s.generation == generation);
        match m {
            Up::Ready(setup) if is_pending => {
                self.current = self.pending.take();
                self.backoff = Duration::from_secs(1);
                self.want_fresh = false;
                let mut first = json_record(CONFIG, &setup);
                first.extend(status_record("live", None));
                self.setup = Some(setup);
                for t in &mut self.tabs {
                    t.on = Some(generation);
                }
                self.send_where(|_| true, &first);
            }
            Up::Record { kind, bytes, payload_first } if is_current => {
                if kind == STATUS {
                    return;
                }
                if kind == CONFIG
                    && let Ok(v) = serde_json::from_slice::<Value>(&bytes[5..])
                {
                    self.setup = Some(v);
                }
                if kind == TURN
                    && let (Some(s), Ok(v)) = (self.setup.as_mut(), serde_json::from_slice::<Value>(&bytes[5..]))
                {
                    s["turn"] = v["turn"].clone();
                }
                self.send_where(|t| t.on == Some(generation), &bytes);
                // A damaged picture, or a new setup the page's decoder must
                // restart on (it waits for a keyframe the phone does not send
                // again): ask for a fresh stream.
                let damaged = kind == FRAME && payload_first & DAMAGED != 0;
                if (damaged || kind == CONFIG) && !self.want_fresh {
                    self.want_fresh = true;
                    self.fresh(now);
                }
            }
            Up::Ended(why) if is_current => {
                self.current = None;
                self.setup = None;
                self.want_fresh = false;
                self.send_where(|t| t.on == Some(generation), &status_record("lost", Some(&why)));
                for t in &mut self.tabs {
                    t.on = None;
                }
                self.schedule(now);
            }
            Up::Ended(why) if is_pending => {
                self.pending = None;
                self.send_where(|t| t.on.is_none(), &status_record("lost", Some(&why)));
                self.schedule(now);
            }
            // A stream that was replaced or dropped.
            _ => {}
        }
    }

    /// Open a fresh stream now, or (within 5 s of the last) at the next
    /// retry time.
    fn fresh(&mut self, now: Instant) {
        if self.pending.is_some() {
            return;
        }
        match self.last_fresh {
            Some(at) if now - at < FRESH_EVERY => {
                let at = at + FRESH_EVERY;
                self.retry_at = Some(self.retry_at.map_or(at, |r| r.min(at)));
            }
            _ => {
                self.last_fresh = Some(now);
                self.open();
            }
        }
    }

    fn schedule(&mut self, now: Instant) {
        if self.pending.is_none() && !self.tabs.is_empty() {
            self.retry_at = Some(now + self.backoff);
            self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        }
    }

    fn tick(&mut self, now: Instant) {
        self.tabs.retain(|t| !t.tx.is_closed());
        if self.tabs.is_empty() {
            // Nobody watches: let the phone and the daemon rest.
            self.current = None;
            self.pending = None;
            self.setup = None;
            self.retry_at = None;
            return;
        }
        let waiting = self.tabs.iter().any(|t| t.on.is_none());
        if self.pending.is_none() && self.retry_at.is_some_and(|at| now >= at) {
            self.retry_at = None;
            if waiting || self.current.is_none() || self.want_fresh {
                self.last_fresh = Some(now);
                self.open();
            }
        }
    }
}

async fn run(mut state: State, mut rx: mpsc::UnboundedReceiver<Msg>) {
    let mut tick = tokio::time::interval(TICK);
    loop {
        tokio::select! {
            m = rx.recv() => match m {
                Some(Msg::Join(tx)) => state.join(tx),
                Some(Msg::Up(g, m)) => state.up(g, m, Instant::now()),
                None => return,
            },
            _ = tick.tick() => state.tick(Instant::now()),
        }
    }
}

/// Open one `view` stream on the daemon and report what comes until it ends
/// or `report` returns false (nobody listens any more).
async fn read_stream(udid: &str, display: Option<i64>, report: impl Fn(Up) -> bool) {
    let args = json!({"display": display});
    let (reply, mut reader) = match crate::client::open_stream(udid, "view", args).await {
        Ok(x) => x,
        Err(f) => {
            report(Up::Ended(f.message));
            return;
        }
    };
    if reply.get("ok") != Some(&Value::Bool(true)) {
        let msg = reply.pointer("/error/message").and_then(Value::as_str).unwrap_or("the view failed");
        report(Up::Ended(msg.to_string()));
        return;
    }
    let mut setup = reply;
    if let Value::Object(m) = &mut setup {
        for k in ["ok", "outcome", "elapsed_ms"] {
            m.remove(k);
        }
    }
    if !report(Up::Ready(setup)) {
        return;
    }
    loop {
        let mut head = [0u8; 5];
        if reader.read_exact(&mut head).await.is_err() {
            report(Up::Ended("the daemon closed the view".into()));
            return;
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if len > MAX_RECORD {
            report(Up::Ended("the daemon sent a record too large".into()));
            return;
        }
        let mut bytes = Vec::with_capacity(5 + len);
        bytes.extend_from_slice(&head);
        bytes.resize(5 + len, 0);
        if reader.read_exact(&mut bytes[5..]).await.is_err() {
            report(Up::Ended("the daemon closed the view".into()));
            return;
        }
        let kind = head[0];
        if kind == STATUS {
            let v: Value = serde_json::from_slice(&bytes[5..]).unwrap_or(Value::Null);
            if v["state"] == "lost" {
                let why = v["message"].as_str().unwrap_or("the phone was lost").to_string();
                report(Up::Ended(why));
                return;
            }
            continue;
        }
        let payload_first = bytes.get(5).copied().unwrap_or(0);
        if !report(Up::Record { kind, bytes: Arc::new(bytes), payload_first }) {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
