//! The live view (view.md): the daemon hands out the phone's own HEVC
//! frames on a long-lived connection (`stream`) in the records below; `ifa
//! view` (the `viewer` surface) passes them to browser tabs on 127.0.0.1.

pub mod stream;

use serde_json::{Value, json};
use shiguredo_mp4::Encode;
use shiguredo_mp4::boxes::SampleEntry;

use crate::model::display::Rotation;
use crate::video::recorder::Params;

/// A record's kind byte.
pub const CONFIG: u8 = 1;
pub const FRAME: u8 = 2;
pub const STATUS: u8 = 3;
pub const TURN: u8 = 4;

/// Frame flags.
pub const KEY: u8 = 1;
pub const DAMAGED: u8 = 2;

/// Most bytes one record may carry (a frame is far smaller).
pub const MAX_RECORD: usize = 16 << 20;

/// One record: `[kind: u8][length: u32 big-endian][payload]`.
pub fn record(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A JSON record.
pub fn json_record(kind: u8, v: &Value) -> Vec<u8> {
    record(kind, v.to_string().as_bytes())
}

/// A frame record: `[flags: u8][RTP timestamp: u32 big-endian][sample]`, the
/// sample being the MP4 sample form (4-byte lengths, no parameter sets).
pub fn frame_record(key: bool, damaged: bool, ts: u32, sample: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(5 + sample.len());
    p.push(if key { KEY } else { 0 } | if damaged { DAMAGED } else { 0 });
    p.extend_from_slice(&ts.to_be_bytes());
    p.extend_from_slice(sample);
    record(FRAME, &p)
}

/// A status record: `{"state": …, "message": …}`.
pub fn status_record(state: &str, message: Option<&str>) -> Vec<u8> {
    let mut v = json!({"state": state});
    if let Some(m) = message {
        v["message"] = json!(m);
    }
    json_record(STATUS, &v)
}

/// The decoder setup of a stream: the codec string, the `hvcC` payload as
/// hex, the picture size and the turn it plays with.
pub fn config(p: &Params, display: i64, scale: f64, turn: Option<Rotation>) -> Option<Value> {
    let codec = shiguredo_mp4::codec_string::from_sample_entry(&p.entry).ok()?;
    let SampleEntry::Hvc1(hvc1) = &p.entry else { return None };
    let boxed = hvc1.hvcc_box.encode_to_vec().ok()?;
    // Drop the 8-byte box header: the decoder takes the record itself.
    let description = boxed.get(8..)?;
    Some(json!({
        "codec": codec,
        "description": hex(description),
        "width": p.width,
        "height": p.height,
        "display": display,
        "scale": (scale * 1000.0).round() / 1000.0,
        "turn": turn.unwrap_or(Rotation::R0).name(),
    }))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests;
