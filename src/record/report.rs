//! Live and final reports of a recording (media.md §2.9).

use serde_json::{Map, Value, json};

use super::Live;
use super::task::TaskEnd;
use crate::i18n::t;
use crate::model::display::num;
use crate::reply::Fields;
use crate::reply::{Fail, Res};
use crate::video::recorder::Stats;
use crate::video::ticks_secs;

/// A finished recording: its final report, or why its file could not be finished.
#[derive(Debug, Clone)]
pub enum Report {
    Stopped(Fields),
    Failed(Fail),
}

impl Report {
    pub fn into_result(self) -> Res<Fields> {
        match self {
            Report::Stopped(f) => Ok(f),
            Report::Failed(f) => Err(f),
        }
    }

    /// As `status` shows it.
    pub fn as_status(&self) -> Fields {
        match self {
            Report::Stopped(f) => f.clone(),
            Report::Failed(f) => obj(json!({"state": "failed", "error": error_obj(f)})),
        }
    }

    /// As `previous` of a start (and a script's `recording`).
    pub fn as_previous(&self) -> Value {
        Value::Object(self.as_status())
    }
}

fn error_obj(f: &Fail) -> Value {
    let mut e = Map::new();
    e.insert("code".into(), json!(f.code));
    e.insert("message".into(), json!(f.message));
    if let Some(h) = &f.hint {
        e.insert("hint".into(), json!(h));
    }
    for (k, v) in &f.extra {
        e.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Value::Object(e)
}

pub fn obj(v: Value) -> Fields {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn round(v: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (v * m).round() / m
}

/// `first_loss_s` and `warning`, when packets were lost.
fn add_loss(out: &mut Fields, s: &Stats) {
    if s.lost == 0 {
        return;
    }
    let first = s.first_loss_ticks.map(|t| round(ticks_secs(t), 3));
    let from = match first {
        Some(x) => format!("from {} s", num(x)),
        None => "from a lost packet".to_string(),
    };
    out.insert("first_loss_s".into(), json!(first));
    out.insert(
        "warning".into(),
        json!({
            "code": "packets_lost",
            "message": format!("{} video packets were lost; the picture is likely damaged {from} to the end", s.lost),
            "hint": t(
                "와이파이에서 패킷이 빠졌을 수 있습니다. USB로 연결해 다시 녹화하세요.",
                "Packets go missing over Wi-Fi; record over USB for a clean file.",
            ),
        }),
    );
}

pub fn live_report(live: &Live) -> Fields {
    let s = live.stats.lock().expect("stats").clone();
    let mut out = obj(json!({
        "state": "recording",
        "path": live.path,
        "display": live.display,
        "started_at": live.started_at,
        "seconds": round(live.started.elapsed().as_secs_f64(), 1),
        "frames": s.frames,
        "keyframes": s.keyframes,
        "lost_packets": s.lost,
        "width": live.width,
        "height": live.height,
        "scale": live.scale,
        "ended_reason": null,
    }));
    add_loss(&mut out, &s);
    out
}

pub fn final_report(live: &Live, end: TaskEnd) -> Report {
    match end.result {
        Ok(fin) => {
            let s = &end.stats;
            let mut out = obj(json!({
                "state": "stopped",
                "path": live.path,
                "duration_s": round(ticks_secs(fin.ticks), 3),
                "frames": s.frames,
                "keyframes": s.keyframes,
                "lost_packets": s.lost,
                "bytes": fin.bytes,
                "width": live.width,
                "height": live.height,
                "scale": live.scale,
                "display": live.display,
                "started_at": live.started_at,
            }));
            if let Some(r) = &end.reason {
                out.insert("ended_reason".into(), json!(r));
            }
            add_loss(&mut out, s);
            Report::Stopped(out)
        }
        Err(e) => {
            let mut f = Fail::not_sent(crate::codes::RECORD_FAILED, e.to_string()).with("path", live.path.clone());
            if let Some(r) = &end.reason {
                f = f.with("ended_reason", r.clone());
            }
            Report::Failed(f)
        }
    }
}
