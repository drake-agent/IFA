//! The daemon side of the live view (view.md §4): open a display's video
//! like a recording does, then hand its frames out on the request's own
//! connection until the client leaves, the phone goes away or the daemon
//! stops. Each open viewer holds the daemon (no idle exit).

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::device::session::Session;
use crate::model::display::{ActiveDisplay, Rotation};
use crate::record::start::{self, Limits, Opened};
use crate::reply::{Fail, Fields, Res};
use crate::video::recorder::params;
use crate::video::rtp::{Frame, PPS, SPS, VPS, nal_type};

use super::{CONFIG, TURN, frame_record, json_record, status_record};

/// The view's end when the phone stops sending (its stream's socket closed).
pub const FEED_ENDED: &str = "the phone stopped sending the video";
/// The view's end when the display in use changed (fold/unfold).
pub const DISPLAY_CHANGED: &str = "the display in use changed";
/// A write to the client that takes longer than this ends the view.
const WRITE_LIMIT: Duration = Duration::from_secs(5);

/// What the daemon tells a running view.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The display's rotation changed: play turned this way.
    Turn(Rotation),
    /// The view ends with this reason.
    End(String),
}

struct Viewer {
    session_id: String,
    tunnel: u64,
    active: Option<ActiveDisplay>,
    /// Whether the picture is turned by the display's rotation (it is when
    /// the video came in the panel's own shape).
    turned: bool,
    events: mpsc::Sender<Event>,
}

/// The daemon's open views.
#[derive(Default)]
pub struct Viewers {
    list: Vec<Viewer>,
}

impl Viewers {
    /// Any view still open holds the daemon.
    pub fn holds(&self) -> bool {
        self.list.iter().any(|v| !v.events.is_closed())
    }

    /// How many views are open.
    pub fn count(&self) -> usize {
        self.list.iter().filter(|v| !v.events.is_closed()).count()
    }

    /// Add a view; the events it is told.
    pub fn register(
        &mut self,
        session_id: &str,
        tunnel: u64,
        active: Option<ActiveDisplay>,
        turned: bool,
    ) -> mpsc::Receiver<Event> {
        self.prune();
        let (tx, rx) = mpsc::channel(8);
        self.list.push(Viewer { session_id: session_id.to_string(), tunnel, active, turned, events: tx });
        rx
    }

    /// Tell every view `ev` (tests).
    #[cfg(test)]
    pub fn tell(&self, ev: Event) {
        for v in &self.list {
            let _ = v.events.try_send(ev.clone());
        }
    }

    fn prune(&mut self) {
        self.list.retain(|v| !v.events.is_closed());
    }

    /// End every view (the daemon stops).
    pub fn end_all(&mut self, reason: &str) {
        for v in self.list.drain(..) {
            let _ = v.events.try_send(Event::End(reason.to_string()));
        }
    }

    /// End the views that ran on a tunnel a reset dropped.
    pub fn end_dropped(&mut self, tunnel: u64, reason: &str) {
        self.list.retain(|v| {
            if v.tunnel <= tunnel {
                let _ = v.events.try_send(Event::End(reason.to_string()));
                false
            } else {
                true
            }
        });
    }

    /// Housekeeping: on a two-display phone, follow the display in use. A
    /// turn is passed on; another display in use ends the view.
    pub async fn tick(&mut self, phone: &mut Session) {
        self.prune();
        if self.list.iter().all(|v| v.active.is_none()) || !phone.several_displays() {
            return;
        }
        // Folding or unfolding can make the answer fail for a moment: wait
        // for the next tick.
        let Ok(now) = phone.active_display().await else { return };
        let mut gone = Vec::new();
        for v in self.list.iter_mut() {
            let Some(was) = v.active.as_mut() else { continue };
            if was.unique_id != now.unique_id {
                let _ = v.events.try_send(Event::End(DISPLAY_CHANGED.into()));
                gone.push(v.session_id.clone());
            } else if was.rotation != now.rotation {
                was.rotation = now.rotation;
                if v.turned {
                    let _ = v.events.try_send(Event::Turn(now.rotation));
                }
            }
        }
        self.list.retain(|v| !gone.contains(&v.session_id));
        for id in gone {
            start::stop_on_phone(phone, &id).await;
        }
    }
}

/// The arguments of a `view` request: `{display: int 0..=15 | null}`.
pub fn parse(args: &Value) -> Res<Option<i64>> {
    let empty = serde_json::Map::new();
    let map = match args {
        Value::Null => &empty,
        Value::Object(m) => m,
        _ => return Err(Fail::invalid("view takes an object of arguments")),
    };
    for (k, v) in map {
        if k != "display" && !v.is_null() {
            return Err(Fail::invalid(format!("`view` takes no `{k}`")));
        }
    }
    match map.get("display").filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => match v.as_i64().filter(|n| (0..=15).contains(n)) {
            Some(n) => Ok(Some(n)),
            None => Err(Fail::invalid("`display` takes a display number from 0 to 15")),
        },
    }
}

/// An opened view, registered with the daemon, ready to pump.
pub struct Open {
    opened: Opened,
    events: mpsc::Receiver<Event>,
    /// The reply's fields: the decoder setup.
    pub fields: Fields,
}

impl Open {
    pub fn session_id(&self) -> &str {
        &self.opened.feed.session_id
    }
}

/// Open the video and register the view. Runs under the session lock.
pub async fn open(viewers: &mut Viewers, phone: &mut Session, args: Value, limits: Limits) -> Res<Open> {
    let display = parse(&args)?;
    let opened = start::open(phone, display, limits, "view").await?;
    let Some(Value::Object(fields)) =
        super::config(&opened.params, opened.display, opened.scale, opened.turn).map(|v| json!(v))
    else {
        let id = opened.feed.session_id.clone();
        start::stop_on_phone(phone, &id).await;
        return Err(Fail::not_sent(crate::codes::RECORD_FAILED, "the video's parameter sets name no known codec"));
    };
    let events =
        viewers.register(&opened.feed.session_id, phone.tunnel(), opened.active.clone(), opened.turn.is_some());
    Ok(Open { opened, events, fields })
}

/// How a view ended.
#[derive(Debug, PartialEq)]
pub struct Ended {
    pub session_id: String,
    /// The stream still runs on the phone: stop it.
    pub stop_phone: bool,
}

/// Write the frames to `conn` until the client leaves (read side closes or a
/// write fails), the feed ends, or the daemon ends the view.
pub async fn pump<C>(conn: C, open: Open) -> Ended
where
    C: AsyncRead + AsyncWrite + Unpin,
{
    let Open { opened, mut events, .. } = open;
    let Opened { mut feed, mut asm, key, rest, params: first, display, scale, turn, .. } = opened;
    let mut setup = Setup { sets: first.sets.clone(), display, scale, turn, damaged: key.lost_inside > 0 };
    let session_id = feed.session_id.clone();
    let ended = |stop_phone| Ended { session_id: session_id.clone(), stop_phone };
    let (mut rd, mut wr) = tokio::io::split(conn);
    let mut out = frame_record(true, setup.damaged, key.ts, &key.sample());
    for f in &rest {
        setup.frame_out(f, &mut out);
    }
    if send(&mut wr, &out).await.is_err() {
        return ended(true);
    }
    let mut buf = [0u8; 256];
    loop {
        tokio::select! {
            biased;
            ev = events.recv() => {
                let (rec, done) = match ev {
                    Some(Event::Turn(r)) => {
                        setup.turn = Some(r);
                        (json_record(TURN, &json!({"turn": r.name()})), false)
                    }
                    Some(Event::End(reason)) => (status_record("lost", Some(&reason)), true),
                    None => (status_record("lost", Some("the daemon stopped")), true),
                };
                let sent = send(&mut wr, &rec).await;
                if done {
                    // Ended by the daemon: a reset or a shutdown takes care
                    // of the stream on the phone; a display change stopped it.
                    return ended(false);
                }
                if sent.is_err() {
                    return ended(true);
                }
            }
            n = rd.read(&mut buf) => match n {
                Ok(n) if n > 0 => {}
                _ => return ended(true),
            },
            dg = feed.rx.recv() => match dg {
                Some((at, dg)) => {
                    let mut out = Vec::new();
                    for f in asm.push(at, &dg) {
                        setup.frame_out(&f, &mut out);
                    }
                    if !out.is_empty() && send(&mut wr, &out).await.is_err() {
                        return ended(true);
                    }
                }
                None => {
                    let _ = send(&mut wr, &status_record("lost", Some(FEED_ENDED))).await;
                    return ended(true);
                }
            },
        }
    }
}

/// What the frames of a view are decoded with, and whether they are damaged.
struct Setup {
    sets: [Vec<u8>; 3],
    display: i64,
    scale: f64,
    turn: Option<Rotation>,
    /// From a loss until the next keyframe.
    damaged: bool,
}

impl Setup {
    /// The records of one completed frame: a new decoder setup first when it
    /// carries other parameter sets, then the frame when it has a picture.
    fn frame_out(&mut self, f: &Frame, out: &mut Vec<u8>) {
        let changed = [VPS, SPS, PPS]
            .iter()
            .zip(self.sets.iter())
            .any(|(kind, first)| f.nals.iter().any(|n| nal_type(n) == *kind && n != first));
        if changed && let Some(p) = params(f) {
            if let Some(cfg) = super::config(&p, self.display, self.scale, self.turn) {
                out.extend(json_record(CONFIG, &cfg));
            }
            self.sets = p.sets.clone();
        }
        // A loss marks the picture damaged even when it took the whole frame.
        let key = f.is_keyframe();
        if key {
            self.damaged = false;
        }
        if f.lost() > 0 {
            self.damaged = true;
        }
        if !f.has_picture() {
            return;
        }
        out.extend(frame_record(key, self.damaged, f.ts, &f.sample()));
    }
}

async fn send<W: AsyncWrite + Unpin>(wr: &mut W, bytes: &[u8]) -> std::io::Result<()> {
    match tokio::time::timeout(WRITE_LIMIT, async {
        wr.write_all(bytes).await?;
        wr.flush().await
    })
    .await
    {
        Ok(r) => r,
        Err(_) => Err(std::io::Error::other("the viewer stopped reading")),
    }
}
