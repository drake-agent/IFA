//! Starting a recording: which displays to try, opening each one's video,
//! waiting for its first keyframe, the shape check, and the 45 s limit
//! (media.md §2.3).

use std::path::Path;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::codes;
use crate::device::session::Session;
use crate::geometry::picture_scale;
use crate::i18n::t;
use crate::model::display::{ActiveDisplay, Rotation};
use crate::model::link::{Fresh, VideoFeed};
use crate::reply::{Fail, Res};
use crate::video::mp4::{Writer, matrix};
use crate::video::recorder::{Params, Recorder, params};
use crate::video::rtp::{Assembler, Frame};
use crate::video::{marker, stop};

/// The time limits of a start (tests shorten them).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Opening one display's video.
    pub open: Duration,
    /// Waiting for its first keyframe.
    pub keyframe: Duration,
    /// The whole start.
    pub start: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { open: Duration::from_secs(20), keyframe: Duration::from_secs(5), start: Duration::from_secs(45) }
    }
}

/// What the video's pixel size must match.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// One display: the screen in points as a reading reports it.
    Screen(f64, f64),
    /// Two displays: the display in use.
    Panel(ActiveDisplay),
}

/// The shape check: the scale, and the turn the file is marked with.
pub fn check_shape(shape: &Shape, w: u32, h: u32) -> Res<(f64, Option<Rotation>)> {
    match shape {
        Shape::Screen(pw, ph) => picture_scale((*pw, *ph), (w, h)).map(|s| (s, None)),
        Shape::Panel(d) => match picture_scale(d.panel, (w, h)) {
            Ok(s) => Ok((s, Some(d.rotation))),
            Err(_) => picture_scale(d.screen_size(), (w, h)).map(|s| (s, None)),
        },
    }
}

/// The displays to try, in order.
pub fn candidates(named: Option<i64>, active: Option<&ActiveDisplay>) -> Res<Vec<i64>> {
    if let Some(n) = named {
        return Ok(vec![n]);
    }
    match active {
        None => Ok(vec![1, 0, 2]),
        Some(d) => d.display_id.map(|id| vec![id]).ok_or_else(|| {
            Fail::not_sent(
                codes::DISPLAY_UNKNOWN,
                "the display in use is not known: the phone gave no number for the display in use",
            )
            .hint(t("잠시 기다렸다 다시 시도하세요.", "Wait a moment and try again."))
        }),
    }
}

/// A started recording, ready for its task.
pub struct Started {
    pub feed: VideoFeed,
    pub asm: Assembler,
    pub rec: Recorder,
    /// When the first keyframe arrived: 0 s of the file.
    pub file_start: Instant,
    pub display: i64,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    /// A frame right behind the keyframe already ended it.
    pub early_end: Option<crate::video::recorder::End>,
}

/// The display service through the phone session.
pub struct MediaCtl<'a>(pub &'a mut Session);

#[async_trait]
impl stop::MediaControl for MediaCtl<'_> {
    async fn status(&mut self) -> Result<plist::Value, String> {
        self.0.media_status().await.map_err(|f| f.message)
    }
    async fn stop(&mut self, ids: Option<&[u64]>) -> Result<(), String> {
        self.0.media_stop(ids).await.map_err(|f| f.message)
    }
}

/// Stop a session's streams on the phone; a confirmed stop strikes its id
/// from the marker.
pub async fn stop_on_phone(phone: &mut Session, session_id: &str) {
    let marker_file = phone.status().get("udid").and_then(Value::as_str).map(marker::path_of);
    let mut ctl = MediaCtl(phone);
    if stop::stop_session(&mut ctl, session_id).await.is_ok()
        && let Some(path) = marker_file
    {
        let _ = marker::unmark_in(&path, session_id);
    }
}

fn no_video_hint() -> String {
    t("다른 디스플레이를 --display로 골라 보세요.", "Pick another display with --display.")
}

/// Open the recording on the first display that sends video of the right shape.
pub async fn start(phone: &mut Session, target: &Path, named: Option<i64>, limits: Limits) -> Res<Started> {
    let (o, rec) = open_first(phone, Some(target), named, limits, "start").await?;
    let (rec, early_end) = rec.expect("a recorder for the target");
    let (display, width, height, scale) = (o.display, o.width, o.height, o.scale);
    Ok(Started { feed: o.feed, asm: o.asm, rec, file_start: o.key.arrival, display, width, height, scale, early_end })
}

/// A started file and an end a frame right behind its keyframe caused.
type Begun = (Recorder, Option<crate::video::recorder::End>);

/// A display's video up to its first usable keyframe, shape-checked.
pub struct Opened {
    pub feed: VideoFeed,
    pub asm: Assembler,
    pub key: Frame,
    /// Frames completed right behind the keyframe.
    pub rest: Vec<Frame>,
    pub params: Params,
    pub last_datagram: Instant,
    pub display: i64,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    /// The turn the picture plays with (two-display phones only).
    pub turn: Option<Rotation>,
    /// The display in use it was checked against (two-display phones only).
    pub active: Option<ActiveDisplay>,
}

/// Open the first display that sends video of the right shape, without a
/// file (the live view). `what` names the command in the time-limit message.
pub async fn open(phone: &mut Session, named: Option<i64>, limits: Limits, what: &str) -> Res<Opened> {
    open_first(phone, None, named, limits, what).await.map(|(o, _)| o)
}

/// The candidates in order under the start limit; with a target, each
/// candidate creates its working file once its video opened.
async fn open_first(
    phone: &mut Session,
    target: Option<&Path>,
    named: Option<i64>,
    limits: Limits,
    what: &str,
) -> Res<(Opened, Option<Begun>)> {
    let shape = if phone.several_displays() {
        Shape::Panel(phone.active_display().await?)
    } else {
        let r = phone.reading(Fresh::MaxAge(crate::env::reuse()), false, Default::default()).await?;
        Shape::Screen(r.screen.width, r.screen.height)
    };
    let active = match &shape {
        Shape::Panel(d) => Some(d.clone()),
        Shape::Screen(..) => None,
    };
    let order = candidates(named, active.as_ref())?;
    let mut tries = Tries::default();
    let run = try_all(phone, target, &order, named.is_some(), &shape, limits, &mut tries);
    let result = tokio::time::timeout(limits.start, run).await;
    match result {
        Ok(r) => r,
        Err(_) => {
            if let Some(id) = tries.current.take() {
                stop_on_phone(phone, &id).await;
            }
            Err(Fail::not_sent(
                codes::START_TIMEOUT,
                format!("`{what}` gave up after 45 s before any display sent video"),
            )
            .hint(t("폰 잠금을 풀고 화면을 켠 뒤 다시 시도하세요.", "Unlock the phone, wake its screen and try again."))
            .with("tried", Value::Array(tries.tried)))
        }
    }
}

/// What `try_all` leaves behind if the start limit cuts it off.
#[derive(Default)]
struct Tries {
    /// One `{display, error, message}` per display that failed.
    tried: Vec<Value>,
    /// The stream id being opened now, to stop on the phone.
    current: Option<String>,
}

async fn try_all(
    phone: &mut Session,
    target: Option<&Path>,
    order: &[i64],
    named: bool,
    shape: &Shape,
    limits: Limits,
    tries: &mut Tries,
) -> Res<(Opened, Option<Begun>)> {
    let Tries { tried, current } = tries;
    let mut last: Option<Fail> = None;
    for &display in order {
        let id = uuid::Uuid::new_v4().to_string();
        *current = Some(id.clone());
        match attempt(phone, target, display, &id, shape, limits).await {
            Ok(s) => {
                *current = None;
                return Ok(s);
            }
            Err(f) => {
                stop_on_phone(phone, &id).await;
                *current = None;
                let passable =
                    matches!(f.code.as_str(), codes::NO_VIDEO | codes::DISPLAY_MISMATCH | codes::RECORD_FAILED);
                if named || !passable {
                    return Err(f);
                }
                tried.push(json!({"display": display, "error": f.code, "message": f.message}));
                last = Some(f);
            }
        }
    }
    let tried_v = Value::Array(tried.clone());
    let all_failed_opening = tried.iter().all(|t| t["error"] == codes::RECORD_FAILED);
    match last {
        Some(f) if all_failed_opening => Err(f.with("tried", tried_v)),
        _ => Err(Fail::not_sent(codes::NO_VIDEO, "no display sent video of the screen being read")
            .hint(t(
                "폰 잠금을 풀고 화면을 켠 뒤 다시 시도하세요.",
                "Unlock the phone and wake its screen, then try again.",
            ))
            .with("tried", tried_v)),
    }
}

/// One display: its video, first keyframe and shape. Everything it opened is
/// dropped on failure (the caller stops the stream on the phone).
async fn attempt(
    phone: &mut Session,
    target: Option<&Path>,
    display: i64,
    id: &str,
    shape: &Shape,
    limits: Limits,
) -> Res<(Opened, Option<Begun>)> {
    let mut feed = match tokio::time::timeout(limits.open, phone.video_start(display, id)).await {
        Ok(r) => r?,
        Err(_) => {
            return Err(
                Fail::not_sent(codes::RECORD_FAILED, "video stream: no answer in time").with("display", display)
            );
        }
    };
    let writer = match target {
        Some(target) => Some(Writer::create(target).map_err(|e| {
            Fail::not_sent(codes::WRITE_FAILED, format!("{}: {e}", target.display())).with("display", display)
        })?),
        None => None,
    };
    let no_video = || {
        Fail::not_sent(codes::NO_VIDEO, format!("display {display} sent no video"))
            .hint(no_video_hint())
            .with("display", display)
    };
    let mut asm = Assembler::new();
    let deadline = tokio::time::Instant::now() + limits.keyframe;
    let (key, rest, last_dg, p) = loop {
        let (at, dg) = match tokio::time::timeout_at(deadline, feed.rx.recv()).await {
            Ok(Some(x)) => x,
            Ok(None) | Err(_) => return Err(no_video()),
        };
        let frames = asm.push(at, &dg);
        if let Some(i) = frames.iter().position(|f| f.is_keyframe() && params(f).is_some()) {
            let mut frames = frames;
            let rest = frames.split_off(i + 1);
            let key = frames.pop().expect("keyframe");
            let p = params(&key).expect("params");
            break (key, rest, at, p);
        }
    };
    let (scale, turn) = check_shape(shape, p.width, p.height).map_err(|f| f.with("display", display))?;
    let active = match shape {
        Shape::Panel(d) => Some(d.clone()),
        Shape::Screen(..) => None,
    };
    let (width, height) = (p.width, p.height);
    // The file starts here, so a failed first write counts against this
    // display like any other failure of it.
    let begun = match writer {
        Some(writer) => {
            let m = matrix(turn.unwrap_or(Rotation::R0), width, height);
            let mut rec = Recorder::start(writer, &key, p.clone(), m, last_dg).map_err(|e| {
                Fail::not_sent(codes::RECORD_FAILED, format!("writing the file failed: {e}")).with("display", display)
            })?;
            let early_end = rest.iter().find_map(|f| rec.frame(f));
            Some((rec, early_end))
        }
        None => None,
    };
    let opened =
        Opened { feed, asm, key, rest, params: p, last_datagram: last_dg, display, width, height, scale, turn, active };
    Ok((opened, begun))
}

/// Whether no datagram came for more than 2.5 s.
pub fn silent(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) > Duration::from_millis(2500)
}
