//! The one fake phone, compiled only for unit tests. It hands out readings
//! from a queue, records every gesture, key, clipboard write, launch,
//! screenshot and video stream, and fails on demand. Nothing here talks to a
//! real phone. The helpers at the end make RTP datagrams and HEVC
//! parameter sets for its video feeds.
//!
//! Tests keep a clone of [`Fake`] and give another clone to the session as
//! its link; both see the same [`FakeState`].

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::codes;
use crate::model::display::ActiveDisplay;
use crate::model::gesture::{Gesture, KeyCombo};
use crate::model::link::{
    AppEntry, AxProbe, Battery, Clip, Fresh, LaunchRequest, Link, Reading, Reset, SyslogFeed, VideoFeed,
};
use crate::model::tree::{AppInfo, BuildOptions, Element, Rect, Screen};
use crate::reply::{Fail, Res};

/// Queued answers to one attribute question.
pub type Answers = VecDeque<Res<Option<Value>>>;

/// The sending end of an opened video feed.
pub type Tx = mpsc::Sender<(Instant, Vec<u8>)>;

/// Everything the fake answers with and everything it was sent.
pub struct FakeState {
    /// Readings handed out in order, one per phone read; when empty, `current` again.
    pub reads: VecDeque<Res<Screen>>,
    /// What the phone shows when the queue is empty; `None` = it cannot be read.
    pub current: Option<Screen>,
    /// After each gesture, key press or launch, the next of these becomes
    /// `current` (`None`: the screen can no longer be read).
    pub on_input: VecDeque<Option<Screen>>,
    /// When each phone read and each gesture began (tokio time).
    pub read_log: Vec<tokio::time::Instant>,
    pub gesture_log: Vec<tokio::time::Instant>,
    /// How long a phone read takes (tokio time).
    pub read_cost: Duration,
    /// How long a phone read blocks its task's thread first (no timer can end
    /// it; multi-thread runtime only).
    pub read_blocks: Duration,
    /// How long starting a video blocks its task's thread (as `read_blocks`).
    pub video_blocks: Duration,
    /// How long asking the media status blocks its task's thread (as
    /// `read_blocks`).
    pub media_status_blocks: Duration,
    /// How long ending the link blocks its task's thread (as `read_blocks`).
    pub shutdown_blocks: Duration,
    /// How old a new reading says it is.
    pub reading_age: Duration,
    /// How long before `video_start` returns its first datagrams arrived.
    pub feed_age: Duration,
    /// Reads that asked the phone.
    pub phone_reads: usize,
    pub seq: u64,
    pub latest: Option<Reading>,
    pub changed: bool,
    pub unasked: bool,
    /// Attribute answers by (element key, attribute); the last one stays.
    pub attributes: HashMap<((i64, u64), u32), Answers>,
    pub attribute_asks: Vec<((i64, u64), u32)>,
    pub locked: Option<bool>,
    /// What `route_answers` says.
    pub route: Result<(), String>,
    /// How long the connection check takes (tokio time).
    pub route_delay: Duration,
    pub battery: Battery,
    /// What `ax_probe` says; `None`: `Answered(current)`, or `Silent` when it cannot be read.
    pub ax: Option<AxProbe>,
    /// How long `ax_probe` takes (tokio time).
    pub ax_cost: Duration,
    /// Every readiness probe asked, in order: `route`, `lock`, `battery`, `ax`.
    pub probes: Vec<&'static str>,
    pub input_open: bool,
    /// How long opening the input session takes (reported, and slept in tokio time).
    pub input_cost: Duration,
    pub input_opens: usize,
    pub input_closes: usize,
    pub fail_input: Option<Fail>,
    pub gestures: Vec<Gesture>,
    pub fail_gesture: Option<Fail>,
    pub keyboard: bool,
    pub attaches: usize,
    pub detaches: usize,
    pub fail_attach: Option<Fail>,
    pub key_presses: Vec<Vec<KeyCombo>>,
    pub fail_keys: Option<Fail>,
    pub touchscreens: usize,
    /// The display in use; `None`: it cannot be told.
    pub display: Option<Res<ActiveDisplay>>,
    /// The bytes every screenshot returns.
    pub png: Vec<u8>,
    /// The display each screenshot named.
    pub shots: Vec<Option<String>>,
    /// Datagrams each display sends right away; a display not listed stays silent.
    pub feeds: HashMap<i64, Vec<Vec<u8>>>,
    /// The display of every opened video feed.
    pub opened: Vec<i64>,
    /// The client session id of every opened video feed.
    pub video_sessions: Vec<String>,
    /// Senders of every opened feed, kept so feeds stay open.
    pub senders: Vec<Tx>,
    /// Answers to `media_status`, in order; when empty, a status listing nothing.
    pub media_statuses: VecDeque<Res<plist::Value>>,
    pub media_stops: Vec<Option<Vec<u64>>>,
    pub clipboard: Clip,
    pub clip_sets: Vec<Clip>,
    pub clip_peeks: usize,
    pub clip_set_delay: Duration,
    pub fail_clip_set: Option<Fail>,
    pub apps: Vec<AppEntry>,
    pub app_lists: usize,
    /// Fail the next `list_apps` call with this error (counted, then cleared).
    pub fail_app_list: Option<Fail>,
    /// How long each `list_apps` call takes.
    pub app_list_delay: Duration,
    pub launches: Vec<LaunchRequest>,
    pub launch_result: Res<i64>,
    pub launch_delay: Duration,
    /// Log feeds handed out by `syslog_start`, in order; when empty it fails.
    pub syslog_feeds: VecDeque<SyslogFeed>,
    /// The tunnel is dead: the next `syslog_start` or `video_start` resets it with this
    /// reason (the check before use) and opens its feed on a new tunnel.
    pub dead_tunnel: Option<String>,
    /// The reason `take_reset` hands out, for the current tunnel unless a
    /// dead one was dropped.
    pub reset: Option<String>,
    /// The current tunnel's number.
    pub tunnel: u64,
    /// Every `reset` asked for, by reason.
    pub resets: Vec<String>,
    /// The dead tunnel dropped since the last `take_reset`.
    pub dropped: Option<u64>,
}

impl Default for FakeState {
    fn default() -> Self {
        FakeState {
            reads: VecDeque::new(),
            current: None,
            on_input: VecDeque::new(),
            read_log: Vec::new(),
            gesture_log: Vec::new(),
            read_cost: Duration::from_millis(100),
            read_blocks: Duration::ZERO,
            video_blocks: Duration::ZERO,
            media_status_blocks: Duration::ZERO,
            shutdown_blocks: Duration::ZERO,
            reading_age: Duration::ZERO,
            feed_age: Duration::ZERO,
            phone_reads: 0,
            seq: 0,
            latest: None,
            changed: false,
            unasked: false,
            attributes: HashMap::new(),
            attribute_asks: Vec::new(),
            locked: Some(false),
            route: Ok(()),
            route_delay: Duration::ZERO,
            battery: Battery { level: Some(80), charging: Some(false) },
            ax: None,
            ax_cost: Duration::from_millis(100),
            probes: Vec::new(),
            input_open: false,
            input_cost: Duration::from_millis(10),
            input_opens: 0,
            input_closes: 0,
            fail_input: None,
            gestures: Vec::new(),
            fail_gesture: None,
            keyboard: false,
            attaches: 0,
            detaches: 0,
            fail_attach: None,
            key_presses: Vec::new(),
            fail_keys: None,
            touchscreens: 1,
            display: None,
            png: Vec::new(),
            shots: Vec::new(),
            feeds: HashMap::new(),
            opened: Vec::new(),
            video_sessions: Vec::new(),
            senders: Vec::new(),
            media_statuses: VecDeque::new(),
            media_stops: Vec::new(),
            clipboard: Clip::Empty,
            clip_sets: Vec::new(),
            clip_peeks: 0,
            clip_set_delay: Duration::ZERO,
            fail_clip_set: None,
            apps: Vec::new(),
            app_lists: 0,
            fail_app_list: None,
            app_list_delay: Duration::ZERO,
            launches: Vec::new(),
            launch_result: Ok(100),
            launch_delay: Duration::from_millis(50),
            syslog_feeds: VecDeque::new(),
            dead_tunnel: None,
            reset: None,
            tunnel: 1,
            resets: Vec::new(),
            dropped: None,
        }
    }
}

impl FakeState {
    /// The check before a use: a dead tunnel is reset and a new one opened.
    fn use_tunnel(&mut self) {
        if let Some(reason) = self.dead_tunnel.take() {
            self.reset.get_or_insert(reason);
            self.dropped = Some(self.tunnel);
            self.tunnel += 1;
        }
    }

    fn input_went_out(&mut self) {
        self.changed = true;
        if let Some(next) = self.on_input.pop_front() {
            self.current = next;
        }
    }

    /// Queue an answer for an attribute question.
    pub fn answer(&mut self, key: (i64, u64), attribute: u32, value: Res<Option<Value>>) {
        self.attributes.entry((key, attribute)).or_default().push_back(value);
    }
}

/// The fake phone; clones share one state.
#[derive(Clone, Default)]
pub struct Fake(pub Arc<Mutex<FakeState>>);

impl Fake {
    pub fn new() -> Fake {
        Fake::default()
    }

    /// A fake whose phone shows `screen`.
    pub fn showing(screen: Screen) -> Fake {
        let f = Fake::new();
        f.with(|s| s.current = Some(screen));
        f
    }

    /// Look at or change the state.
    pub fn with<R>(&self, f: impl FnOnce(&mut FakeState) -> R) -> R {
        let mut s = self.0.lock().unwrap();
        f(&mut s)
    }

    /// A link for a session.
    pub fn link(&self) -> Box<dyn Link> {
        Box::new(self.clone())
    }

    pub fn gestures(&self) -> Vec<Gesture> {
        self.with(|s| s.gestures.clone())
    }

    /// The sender of the latest opened video feed.
    pub fn tx(&self) -> Tx {
        self.with(|s| s.senders.last().expect("an opened feed").clone())
    }
}

fn no_tree() -> Fail {
    Fail::not_sent(codes::AX_TIMEOUT, "no accessibility tree within 14000 ms (0 empty, 0 not understood)")
        .with("phone_locked", false)
}

/// Block this task's thread for `d` (no timer can end it); the worker hands
/// its other tasks on first (multi-thread runtime only).
fn block_thread(d: Duration) {
    if !d.is_zero() {
        tokio::task::block_in_place(|| std::thread::sleep(d));
    }
}

#[async_trait]
impl Link for Fake {
    async fn read(&mut self, fresh: Fresh, full: bool, _opts: BuildOptions) -> Res<Reading> {
        let (cached, cost) = self.with(|s| {
            let cached = match (fresh, &s.latest) {
                (Fresh::MaxAge(age), Some(r)) if !s.changed && r.at.elapsed() <= age && (!full || r.full) => {
                    Some(r.clone())
                }
                _ => None,
            };
            (cached, s.read_cost)
        });
        if let Some(r) = cached {
            return Ok(r);
        }
        let blocks = self.with(|s| {
            s.read_log.push(tokio::time::Instant::now());
            s.read_blocks
        });
        block_thread(blocks);
        tokio::time::sleep(cost).await;
        self.with(|s| {
            s.phone_reads += 1;
            let next = match s.reads.pop_front() {
                Some(r) => r,
                None => s.current.clone().ok_or_else(no_tree),
            };
            let screen = next?;
            s.current = Some(screen.clone());
            s.seq += 1;
            let at = Instant::now().checked_sub(s.reading_age).unwrap_or_else(Instant::now);
            let r = Reading { screen, seq: s.seq, full, at };
            s.latest = Some(r.clone());
            s.changed = false;
            Ok(r)
        })
    }

    fn latest(&self) -> Option<Reading> {
        self.with(|s| s.latest.clone())
    }

    fn mark_changed(&mut self) {
        self.with(|s| s.changed = true);
    }

    fn unasked_within(&self, _within: Duration) -> bool {
        self.with(|s| s.unasked)
    }

    async fn attribute(&mut self, key: (i64, u64), attribute: u32, _limit: Duration) -> Res<Option<Value>> {
        self.with(|s| {
            s.attribute_asks.push((key, attribute));
            match s.attributes.get_mut(&(key, attribute)) {
                Some(q) if q.len() > 1 => q.pop_front().unwrap(),
                Some(q) if q.len() == 1 => q[0].clone(),
                _ => Err(Fail::not_sent(codes::AX_TIMEOUT, "no answer")),
            }
        })
    }

    async fn password_protected(&mut self) -> Option<bool> {
        self.with(|s| {
            s.probes.push("lock");
            s.locked
        })
    }

    async fn route_answers(&mut self) -> Result<(), String> {
        let (delay, answer) = self.with(|s| {
            s.probes.push("route");
            (s.route_delay, s.route.clone())
        });
        tokio::time::sleep(delay).await;
        answer
    }

    async fn battery(&mut self) -> Battery {
        self.with(|s| {
            s.probes.push("battery");
            s.battery
        })
    }

    async fn ax_probe(&mut self) -> AxProbe {
        let cost = self.with(|s| {
            s.probes.push("ax");
            s.ax_cost
        });
        tokio::time::sleep(cost).await;
        self.with(|s| match &s.ax {
            Some(p) => p.clone(),
            None => s.current.clone().map_or(AxProbe::Silent, |c| AxProbe::Answered(Some(c))),
        })
    }

    async fn ensure_input(&mut self) -> Res<Duration> {
        let (open, cost, fail) = self.with(|s| (s.input_open, s.input_cost, s.fail_input.clone()));
        if let Some(f) = fail {
            return Err(f);
        }
        if open {
            return Ok(Duration::ZERO);
        }
        tokio::time::sleep(cost).await;
        self.with(|s| {
            s.input_open = true;
            s.input_opens += 1;
        });
        Ok(cost)
    }

    fn input_open(&self) -> bool {
        self.with(|s| s.input_open)
    }

    async fn close_input(&mut self) {
        self.with(|s| {
            s.input_open = false;
            s.input_closes += 1;
        });
    }

    async fn send_gesture(&mut self, gesture: &Gesture) -> Res<()> {
        let fail = self.with(|s| {
            s.gesture_log.push(tokio::time::Instant::now());
            s.fail_gesture.clone()
        });
        if let Some(f) = fail {
            return Err(f);
        }
        let hold = match gesture {
            Gesture::Tap { hold_ms, .. } => *hold_ms,
            Gesture::DoubleTap { .. } => 180,
            Gesture::Drag { duration_ms, .. } => *duration_ms,
            Gesture::Pinch { plan, .. } => plan.lift_ms as u64,
            Gesture::Button { hold_ms, .. } => *hold_ms,
        };
        tokio::time::sleep(Duration::from_millis(hold)).await;
        self.with(|s| {
            s.input_open = true;
            s.gestures.push(gesture.clone());
            s.input_went_out();
        });
        Ok(())
    }

    async fn keyboard_attach(&mut self) -> Res<()> {
        self.with(|s| match s.fail_attach.clone() {
            Some(f) => Err(f),
            None => {
                s.keyboard = true;
                s.attaches += 1;
                Ok(())
            }
        })
    }

    async fn keyboard_press(&mut self, combos: &[KeyCombo]) -> Res<()> {
        self.with(|s| {
            if !s.keyboard {
                return Err(Fail::not_sent(codes::INPUT_FAILED, "no keyboard attached"));
            }
            if let Some(f) = s.fail_keys.clone() {
                return Err(f);
            }
            s.key_presses.push(combos.to_vec());
            s.input_went_out();
            Ok(())
        })
    }

    async fn keyboard_detach(&mut self) -> Res<()> {
        self.with(|s| {
            s.keyboard = false;
            s.detaches += 1;
            s.changed = true;
        });
        Ok(())
    }

    fn touchscreens(&self) -> usize {
        self.with(|s| s.touchscreens)
    }

    async fn active_display(&mut self) -> Res<ActiveDisplay> {
        self.with(|s| {
            s.display.clone().unwrap_or_else(|| {
                Err(Fail::not_sent(codes::DISPLAY_UNKNOWN, "the display in use is not known: not set"))
            })
        })
    }

    async fn clipboard_peek(&mut self) -> Clip {
        self.with(|s| {
            s.clip_peeks += 1;
            s.clipboard.clone()
        })
    }

    async fn clipboard_set(&mut self, clip: &Clip) -> Res<()> {
        let delay = self.with(|s| {
            if s.fail_clip_set.is_none() {
                s.clip_sets.push(clip.clone());
                s.clipboard = clip.clone();
            }
            s.clip_set_delay
        });
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.with(|s| match s.fail_clip_set.clone() {
            Some(f) => Err(f),
            None => Ok(()),
        })
    }

    async fn list_apps(&mut self, _refresh: bool) -> Res<Vec<AppEntry>> {
        let delay = self.with(|s| s.app_list_delay);
        tokio::time::sleep(delay).await;
        self.with(|s| {
            s.app_lists += 1;
            match s.fail_app_list.take() {
                Some(f) => Err(f),
                None => Ok(s.apps.clone()),
            }
        })
    }

    async fn launch(&mut self, req: &LaunchRequest) -> Res<i64> {
        let delay = self.with(|s| {
            s.launches.push(req.clone());
            s.launch_delay
        });
        tokio::time::sleep(delay).await;
        self.with(|s| {
            s.input_went_out();
            s.launch_result.clone()
        })
    }

    async fn screenshot(&mut self, display_unique_id: Option<&str>) -> Res<Vec<u8>> {
        self.with(|s| {
            s.shots.push(display_unique_id.map(str::to_string));
            Ok(s.png.clone())
        })
    }

    async fn video_start(&mut self, display: i64, session_id: &str) -> Res<VideoFeed> {
        block_thread(self.with(|s| s.video_blocks));
        self.with(|s| {
            s.use_tunnel();
            s.opened.push(display);
            s.video_sessions.push(session_id.to_string());
            let (tx, rx) = mpsc::channel(1024);
            let at = Instant::now().checked_sub(s.feed_age).unwrap_or_else(Instant::now);
            for dg in s.feeds.get(&display).cloned().unwrap_or_default() {
                tx.try_send((at, dg)).expect("room in the feed");
            }
            s.senders.push(tx);
            Ok(VideoFeed { rx, session_id: session_id.to_string() })
        })
    }

    async fn media_status(&mut self) -> Res<plist::Value> {
        block_thread(self.with(|s| s.media_status_blocks));
        self.with(|s| s.media_statuses.pop_front().unwrap_or_else(|| Ok(status_of(&[]))))
    }

    async fn media_stop(&mut self, ids: Option<&[u64]>) -> Res<()> {
        self.with(|s| s.media_stops.push(ids.map(<[u64]>::to_vec)));
        Ok(())
    }

    async fn syslog_start(&mut self, _pid: Option<u32>) -> Res<SyslogFeed> {
        self.with(|s| {
            s.use_tunnel();
            s.syslog_feeds.pop_front().ok_or_else(|| Fail::not_sent(codes::SYSLOG_FAILED, "the fake phone has no log"))
        })
    }

    fn status(&self) -> Value {
        json!({"udid": "FAKE", "connection": "usb"})
    }

    fn connection(&self) -> Option<String> {
        Some("usb".into())
    }

    async fn reset(&mut self, reason: &str) {
        self.with(|s| s.resets.push(reason.to_string()));
    }

    fn take_reset(&mut self) -> Option<Reset> {
        self.with(|s| {
            let dropped = s.dropped.take();
            s.reset.take().map(|reason| Reset { reason, tunnel: dropped.unwrap_or(s.tunnel) })
        })
    }

    fn tunnel(&self) -> u64 {
        self.with(|s| s.tunnel)
    }

    async fn tick(&mut self) {}

    async fn after_command(&mut self) {}

    async fn debug_drop_tunnel(&mut self) -> bool {
        false
    }

    async fn debug_media_status(&mut self) -> Res<String> {
        Ok(String::new())
    }

    async fn shutdown(&mut self) {
        block_thread(self.with(|s| s.shutdown_blocks));
    }
}

/// An element for a test screen: id, role, label and frame `(x, y, w, h)`.
pub fn el(id: &str, role: &str, label: Option<&str>, frame: (f64, f64, f64, f64)) -> Element {
    Element {
        id: id.into(),
        role: role.into(),
        label: label.map(String::from),
        frame: Some(Rect { x: frame.0, y: frame.1, w: frame.2, h: frame.3 }),
        pid: 1,
        depth: 1,
        ..Element::default()
    }
}

/// A screen with one app named `name` (pid 1) of `w`×`h` points, its
/// application element first.
pub fn screen(name: &str, w: f64, h: f64, elements: Vec<Element>) -> Screen {
    let mut app = el("app", "application", Some(name), (0.0, 0.0, w, h));
    app.depth = 0;
    let mut all = vec![app];
    all.extend(elements.into_iter().map(|mut e| {
        e.parent.get_or_insert_with(|| "app".into());
        e
    }));
    Screen {
        width: w,
        height: h,
        apps: vec![AppInfo { pid: 1, name: Some(name.into()), bundle_id: None }],
        elements: all,
        display: None,
        display_unknown: None,
    }
}

// ---- media: status answers, datagrams and parameter sets ----

/// A `media_status` answer listing streams as `(client session id, RemoteSSRC)`.
pub fn status_of(streams: &[(&str, Option<u64>)]) -> plist::Value {
    let mut sessions = Vec::new();
    for (id, ssrc) in streams {
        let mut uuid = plist::Dictionary::new();
        uuid.insert("uuid".into(), plist::Value::String(id.to_string()));
        let mut options = plist::Dictionary::new();
        options.insert("avcMediaStreamOptionClientSessionID".into(), plist::Value::Dictionary(uuid));
        let mut conn = plist::Dictionary::new();
        conn.insert("options".into(), plist::Value::Dictionary(options));
        if let Some(s) = ssrc {
            let mut cfg = plist::Dictionary::new();
            cfg.insert("RemoteSSRC".into(), plist::Value::Integer((*s).into()));
            conn.insert("streamConfig".into(), plist::Value::Dictionary(cfg));
        }
        let mut entry = plist::Dictionary::new();
        entry.insert("connection".into(), plist::Value::Dictionary(conn));
        sessions.push(plist::Value::Dictionary(entry));
    }
    let mut d = plist::Dictionary::new();
    d.insert("sessions".into(), plist::Value::Array(sessions));
    plist::Value::Dictionary(d)
}

/// An RTP datagram, payload type 100.
pub fn rtp(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![0x80, (u8::from(marker) << 7) | 100];
    d.extend_from_slice(&seq.to_be_bytes());
    d.extend_from_slice(&ts.to_be_bytes());
    d.extend_from_slice(&0x1234_5678u32.to_be_bytes());
    d.extend_from_slice(payload);
    d
}

/// An aggregation packet of NALs.
pub fn ap(nals: &[&[u8]]) -> Vec<u8> {
    let mut p = vec![48 << 1, 1];
    for n in nals {
        p.extend_from_slice(&(n.len() as u16).to_be_bytes());
        p.extend_from_slice(n);
    }
    p
}

struct Bits {
    out: Vec<u8>,
    acc: u8,
    n: u8,
}

impl Bits {
    fn put(&mut self, v: u64, bits: u32) {
        for i in (0..bits).rev() {
            self.acc = (self.acc << 1) | ((v >> i) & 1) as u8;
            self.n += 1;
            if self.n == 8 {
                self.out.push(self.acc);
                self.acc = 0;
                self.n = 0;
            }
        }
    }
    fn ue(&mut self, v: u64) {
        let x = v + 1;
        let len = 64 - x.leading_zeros();
        self.put(0, len - 1);
        self.put(x, len);
    }
    fn finish(mut self) -> Vec<u8> {
        self.put(1, 1);
        while self.n != 0 {
            self.put(0, 1);
        }
        self.out
    }
}

/// An SPS for a `w x h` 4:2:0 8-bit picture.
pub fn sps(w: u64, h: u64) -> Vec<u8> {
    let mut b = Bits { out: Vec::new(), acc: 0, n: 0 };
    b.put(0, 4); // vps id
    b.put(0, 3); // max sub layers - 1
    b.put(1, 1); // temporal id nesting
    b.put(0, 2);
    b.put(0, 1);
    b.put(1, 5); // Main profile
    b.put(0x6000_0000, 32);
    b.put(0x9000_0000_0000, 48);
    b.put(93, 8);
    b.ue(0); // sps id
    b.ue(1); // 4:2:0
    b.ue(w);
    b.ue(h);
    b.put(0, 1); // no conformance window
    b.ue(0);
    b.ue(0);
    let rbsp = b.finish();
    let mut nal = vec![33 << 1, 1];
    let mut zeros = 0;
    for byte in rbsp {
        if zeros >= 2 && byte <= 3 {
            nal.push(3);
            zeros = 0;
        }
        nal.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    nal
}

pub const VPS_NAL: [u8; 4] = [32 << 1, 1, 0x0c, 0x01];
pub const PPS_NAL: [u8; 3] = [34 << 1, 1, 0xc1];
pub const IDR: [u8; 4] = [19 << 1, 1, 0xaf, 0x01];
pub const P_SLICE: [u8; 4] = [1 << 1, 1, 0xd0, 0x02];

/// A keyframe in one datagram: VPS, SPS, PPS and an IDR slice.
pub fn keyframe(seq: u16, ts: u32, w: u64, h: u64) -> Vec<u8> {
    rtp(seq, ts, true, &ap(&[&VPS_NAL, &sps(w, h), &PPS_NAL, &IDR]))
}

/// A P frame in one datagram.
pub fn p_frame(seq: u16, ts: u32) -> Vec<u8> {
    rtp(seq, ts, true, &P_SLICE)
}
