use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use shiguredo_mp4::Decode;
use shiguredo_mp4::boxes::{MoovBox, SampleEntry, TkhdBox};
use shiguredo_mp4::demux::{Input, Mp4FileDemuxer};

use super::mp4::{Writer, matrix};
use super::recorder::{PARAMS_CHANGED, Recorder, params};
use super::rtp::{Assembler, Frame};
use super::stop::{MediaControl, stop_session, streams};
use super::*;
use crate::device::fake::{IDR, P_SLICE, PPS_NAL, VPS_NAL, ap, keyframe, p_frame, rtp, sps, status_of};
use crate::model::display::Rotation;

fn ms(t: Instant, n: u64) -> Instant {
    t + Duration::from_millis(n)
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

struct Demuxed {
    timescale: u32,
    duration: u64,
    /// (timestamp, duration, carries the entry, keyframe, data)
    samples: Vec<(u64, u32, bool, bool, Vec<u8>)>,
}

fn demux(bytes: &[u8]) -> Demuxed {
    let mut d = Mp4FileDemuxer::new();
    while d.required_input().is_some() {
        d.handle_input(Input { position: 0, data: bytes });
    }
    let track = d.tracks().unwrap()[0].clone();
    let mut samples = Vec::new();
    while let Some(s) = d.next_sample().unwrap() {
        let at = s.data_offset as usize;
        samples.push((
            s.timestamp,
            s.duration,
            s.sample_entry.is_some(),
            s.keyframe,
            bytes[at..at + s.data_size].to_vec(),
        ));
    }
    Demuxed { timescale: track.timescale.get(), duration: track.duration, samples }
}

fn moov_of(bytes: &[u8]) -> MoovBox {
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let mut size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        if size == 1 {
            size = u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()) as usize;
        }
        if &bytes[at + 4..at + 8] == b"moov" {
            return MoovBox::decode(&bytes[at..at + size]).unwrap().0;
        }
        at += size;
    }
    panic!("no moov");
}

fn frames(asm: &mut Assembler, list: &[(Instant, Vec<u8>)]) -> Vec<Frame> {
    list.iter().flat_map(|(t, d)| asm.push(*t, d)).collect()
}

#[test]
fn media_t12_rtp_assembly_ap_and_fu() {
    let mut a = Assembler::new();
    let t = Instant::now();
    assert!(a.push(t, &rtp(1, 1000, false, &ap(&[&VPS_NAL, &PPS_NAL]))).is_empty());
    assert!(a.push(t, &rtp(2, 1000, false, &[49 << 1, 1, 0x80 | 19, 1, 2])).is_empty());
    let out = a.push(t, &rtp(3, 1000, true, &[49 << 1, 1, 0x40 | 19, 3]));
    assert_eq!(out.len(), 1);
    let f = &out[0];
    assert_eq!(f.nals.len(), 3);
    assert_eq!(f.nals[2], vec![19 << 1, 1, 1, 2, 3]);
    assert!(f.is_keyframe());
    assert_eq!(f.sample().len(), 4 + 5);
    assert_eq!(f.lost(), 0);
    assert_eq!(a.lost_total, 0);
}

#[test]
fn media_t13_rtp_losses_late_packets_and_closing() {
    let mut a = Assembler::new();
    let t = Instant::now();
    assert!(a.push(t, &rtp(10, 500, false, &[49 << 1, 1, 0x80 | 1, 9])).is_empty());
    let out = a.push(t, &rtp(13, 500, true, &[49 << 1, 1, 0x40 | 1, 8]));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].lost(), 2);
    assert!(out[0].nals.is_empty());
    assert_eq!(a.first_damaged, Some(500));
    // A late packet is ignored and not counted.
    assert!(a.push(t, &rtp(11, 500, true, &P_SLICE)).is_empty());
    assert_eq!(a.lost_total, 2);
    // A new timestamp without a marker closes the previous frame.
    assert!(a.push(t, &rtp(14, 600, false, &P_SLICE)).is_empty());
    let out = a.push(t, &rtp(15, 700, true, &P_SLICE));
    assert_eq!(out.iter().map(|f| f.ts).collect::<Vec<_>>(), vec![600, 700]);
    // A 4-byte datagram is skipped.
    assert!(a.push(t, &[0x80, 100, 0, 16]).is_empty());
    // A later loss does not move the first damaged timestamp.
    a.push(t, &rtp(18, 800, true, &P_SLICE));
    assert_eq!(a.lost_total, 4);
    assert_eq!(a.first_damaged, Some(500));
}

#[test]
fn media_t14_frame_without_marker_then_whole_frame() {
    let mut a = Assembler::new();
    let t = Instant::now();
    assert!(a.push(t, &rtp(1, 100, false, &P_SLICE)).is_empty());
    let out = a.push(t, &rtp(2, 200, true, &P_SLICE));
    assert_eq!(out.iter().map(|f| f.ts).collect::<Vec<_>>(), vec![100, 200]);
    assert!(out.iter().all(|f| f.nals.len() == 1));
}

#[test]
fn media_t15_gap_between_frames_damages_the_later_one() {
    let mut a = Assembler::new();
    let t = Instant::now();
    assert_eq!(a.push(t, &rtp(20, 100, true, &P_SLICE)).len(), 1);
    let out = a.push(t, &rtp(23, 200, true, &P_SLICE));
    assert_eq!(out[0].lost_before, 2);
    assert_eq!(a.lost_total, 2);
    assert_eq!(a.first_damaged, Some(200));
}

#[test]
fn media_t16_picture_size_from_sps() {
    let mut a = Assembler::new();
    let f = a.push(Instant::now(), &keyframe(1, 0, 1408, 2016)).remove(0);
    let p = params(&f).expect("parameter sets");
    assert_eq!((p.width, p.height), (1408, 2016));
    let mut cut = f.clone();
    cut.nals[1] = vec![33 << 1, 1, 0x01];
    assert!(params(&cut).is_none());
}

/// Start a recorder on the first usable keyframe of `list`; the frames after it.
fn recorder_on(target: &Path, list: &[(Instant, Vec<u8>)]) -> (Recorder, Vec<Frame>) {
    let mut asm = Assembler::new();
    let all = frames(&mut asm, list);
    let i = all.iter().position(|f| f.is_keyframe() && params(f).is_some()).expect("keyframe");
    let p = params(&all[i]).unwrap();
    let rec =
        Recorder::start(Writer::create(target).unwrap(), &all[i], p, matrix(Rotation::R0, 1408, 2016), all[i].arrival)
            .unwrap();
    (rec, all[i + 1..].to_vec())
}

#[test]
fn media_t17_recording_durations() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.mp4");
    let t = Instant::now();
    let list = vec![
        (ms(t, 0), p_frame(1, 600)),
        (ms(t, 10), keyframe(2, 1000, 1408, 2016)),
        (ms(t, 20), p_frame(3, 1400)),
        (ms(t, 30), p_frame(5, 1800)),
    ];
    let (mut rec, rest) = recorder_on(&target, &list);
    for f in &rest {
        assert!(rec.frame(f).is_none());
    }
    let fin = rec.finish(ms(t, 30 + 1000)).unwrap();
    let s = rec.snapshot();
    assert_eq!((s.frames, s.keyframes, s.lost), (3, 1, 1));
    assert_eq!(fin.ticks, 800 + 24_000);
    assert_eq!(fin.bytes, std::fs::metadata(&target).unwrap().len());
    assert!((ticks_secs(fin.ticks) - (800.0 + 24_000.0) / 24_000.0).abs() < 1e-9);
    assert!(rec.finish(ms(t, 2000)).is_err());
    assert_eq!(names(dir.path()), vec!["a.mp4"]);
}

#[test]
fn media_t18_frames_without_picture_are_not_samples() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("b.mp4");
    let t = Instant::now();
    let sps_nal = sps(1408, 2016);
    let list = vec![
        (ms(t, 0), keyframe(1, 1000, 1408, 2016)),
        (ms(t, 10), p_frame(2, 1400)),
        (ms(t, 20), rtp(3, 1500, true, &ap(&[&VPS_NAL, &sps_nal, &PPS_NAL]))),
        (ms(t, 30), rtp(4, 1600, true, &[39 << 1, 1, 5])),
        (ms(t, 40), rtp(5, 1700, false, &[49 << 1, 1, 0x80 | 1, 9])),
        (ms(t, 50), rtp(7, 1700, true, &[49 << 1, 1, 0x40 | 1, 8])),
        (ms(t, 60), p_frame(8, 1800)),
    ];
    let (mut rec, rest) = recorder_on(&target, &list);
    for f in &rest {
        assert!(rec.frame(f).is_none());
    }
    rec.finish(ms(t, 60) + Duration::from_micros(16_667)).unwrap();
    assert_eq!(rec.snapshot().frames, 3);
    let d = demux(&std::fs::read(&target).unwrap());
    let ts: Vec<(u64, u32)> = d.samples.iter().map(|s| (s.0, s.1)).collect();
    assert_eq!(ts, vec![(0, 400), (400, 400), (800, 400)]);
}

#[test]
fn media_t19_loss_accounting_from_the_first_keyframe() {
    let dir = tempfile::tempdir().unwrap();
    let t = Instant::now();
    // Lost before the keyframe: forgiven.
    let list = vec![(ms(t, 0), p_frame(1, 600)), (ms(t, 10), keyframe(4, 1000, 1408, 2016))];
    let (rec, _) = recorder_on(&dir.path().join("1.mp4"), &list);
    let s = rec.snapshot();
    assert_eq!((s.lost, s.first_loss_ticks), (0, None));
    // Lost inside the keyframe: counted at 0 s.
    let first = rtp(1, 1000, false, &ap(&[&VPS_NAL, &sps(1408, 2016), &PPS_NAL, &IDR]));
    let list = vec![
        (ms(t, 0), first),
        (ms(t, 1), rtp(2, 1000, false, &[49 << 1, 1, 0x80 | 19, 1])),
        (ms(t, 2), rtp(4, 1000, true, &[49 << 1, 1, 0x40 | 19, 2])),
    ];
    let (rec, _) = recorder_on(&dir.path().join("2.mp4"), &list);
    let s = rec.snapshot();
    assert_eq!((s.lost, s.first_loss_ticks), (1, Some(0)));
    // Lost right after it: at the next frame's place.
    let list = vec![(ms(t, 0), keyframe(1, 1000, 1408, 2016)), (ms(t, 10), p_frame(4, 1400))];
    let (mut rec, rest) = recorder_on(&dir.path().join("3.mp4"), &list);
    rec.frame(&rest[0]);
    let s = rec.snapshot();
    assert_eq!((s.lost, s.first_loss_ticks), (2, Some(400)));
    assert!((ticks_secs(400) - 400.0 / 24_000.0).abs() < 1e-12);
}

#[test]
fn media_t20_parameter_set_changes() {
    let dir = tempfile::tempdir().unwrap();
    let t = Instant::now();
    let other_pps: &[u8] = &[34 << 1, 1, 0xc2];
    let changed = rtp(3, 1800, true, &ap(&[&VPS_NAL, &sps(1408, 2016), other_pps, &IDR]));
    let list = vec![(ms(t, 0), keyframe(1, 1000, 1408, 2016)), (ms(t, 10), p_frame(2, 1400)), (ms(t, 20), changed)];
    let (mut rec, rest) = recorder_on(&dir.path().join("a.mp4"), &list);
    assert!(rec.frame(&rest[0]).is_none());
    let end = rec.frame(&rest[1]).expect("ended");
    assert_eq!(end.reason, PARAMS_CHANGED);
    assert_eq!(end.reason, "the phone changed the video's parameter sets");
    assert_eq!(end.at, ms(t, 20));
    assert_eq!(rec.snapshot().frames, 2);
    // The same keyframe again changes nothing.
    let list = vec![
        (ms(t, 0), keyframe(1, 1000, 1408, 2016)),
        (ms(t, 10), p_frame(2, 1400)),
        (ms(t, 20), keyframe(3, 1800, 1408, 2016)),
        (ms(t, 30), p_frame(4, 2200)),
    ];
    let (mut rec, rest) = recorder_on(&dir.path().join("b.mp4"), &list);
    assert!(rest.iter().all(|f| rec.frame(f).is_none()));
    let s = rec.snapshot();
    assert_eq!((s.frames, s.keyframes), (4, 2));
}

fn hvc1() -> SampleEntry {
    let mut a = Assembler::new();
    params(&a.push(Instant::now(), &keyframe(1, 0, 1408, 2016)).remove(0)).unwrap().entry
}

fn write_four(target: &Path, rot: Rotation) -> u64 {
    let mut w = Writer::create(target).unwrap();
    w.set_entry(hvc1());
    w.set_matrix(matrix(rot, 1408, 2016));
    let t = Instant::now();
    for (i, ts) in [0u32, 400, 800, 1600].iter().enumerate() {
        w.push(*ts, i == 0, &[i as u8 + 1; 10], ms(t, i as u64)).unwrap();
    }
    w.finish(ms(t, 3) + Duration::from_micros(16_667)).unwrap().ticks
}

#[test]
fn media_t27_mp4_samples_and_timing() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("four.mp4");
    assert_eq!(write_four(&target, Rotation::R0), 2000);
    let d = demux(&std::fs::read(&target).unwrap());
    assert_eq!(d.timescale, 24_000);
    assert_eq!(d.duration, 2000);
    let ts: Vec<u64> = d.samples.iter().map(|s| s.0).collect();
    assert_eq!(ts, vec![0, 400, 800, 1600]);
    let durs: Vec<u32> = d.samples.iter().map(|s| s.1).collect();
    assert_eq!(durs, vec![400, 400, 800, 400]);
    for (i, s) in d.samples.iter().enumerate() {
        assert_eq!(s.4, vec![i as u8 + 1; 10]);
    }
    assert!(d.samples[0].2);
    assert!(d.samples[0].3 && !d.samples[1].3);
    assert_eq!(names(dir.path()), vec!["four.mp4"]);
}

#[test]
fn media_t28_timing_helpers() {
    assert_eq!(rtp_ticks(1000, 1400), 400);
    assert_eq!(rtp_ticks(u32::MAX - 99, 300), 400);
    assert_eq!(rtp_ticks(1400, 1000), 1);
    assert_eq!(rtp_ticks(7, 7), 1);
    assert_eq!(wall_ticks(Duration::from_micros(500_000)), 12_000);
    assert_eq!(wall_ticks(Duration::ZERO), 1);
    assert_eq!(ticks_secs(240_000), 10.0);
}

#[test]
fn media_t29_rotation_matrix() {
    let (w, h) = (1408u32, 2016u32);
    for rot in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        let m = matrix(rot, w, h);
        let (pw, ph) = if rot.quarter() { (h as f64, w as f64) } else { (w as f64, h as f64) };
        for (u, v) in [(0.2, 0.6), (0.0, 0.0), (1.0, 0.25), (0.5, 0.5)] {
            let (su, sv) = rot.screen_to_panel((u, v));
            let (x, y) = (su * w as f64, sv * h as f64);
            let one = 65536.0;
            let px = (m[0] as f64 * x + m[3] as f64 * y + m[6] as f64) / one;
            let py = (m[1] as f64 * x + m[4] as f64 * y + m[7] as f64) / one;
            assert!((px / pw - u).abs() < 1e-9 && (py / ph - v).abs() < 1e-9, "{rot:?} {u} {v}");
        }
        assert_eq!((m[2], m[5], m[8]), (0, 0, 0x4000_0000));
    }
    assert_eq!(matrix(Rotation::R0, w, h), TkhdBox::DEFAULT_MATRIX);
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("r0.mp4"), dir.path().join("r90.mp4"));
    write_four(&a, Rotation::R0);
    write_four(&b, Rotation::R90);
    let (ba, bb) = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    assert_eq!(ba.len(), bb.len());
    let (da, db) = (demux(&ba), demux(&bb));
    assert_eq!(da.samples, db.samples);
    assert_eq!(moov_of(&ba).trak_boxes[0].tkhd_box.matrix, TkhdBox::DEFAULT_MATRIX);
    assert_eq!(moov_of(&bb).trak_boxes[0].tkhd_box.matrix, matrix(Rotation::R90, w, h));
}

fn one_sample(w: &mut Writer, byte: u8) {
    w.set_entry(hvc1());
    w.push(0, true, &[byte; 8], Instant::now()).unwrap();
}

#[test]
fn media_t30_guard_t30_never_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("run.mp4");
    let mut w1 = Writer::create(&target).unwrap();
    let mut w2 = Writer::create(&target).unwrap();
    assert_ne!(w1.work_path(), w2.work_path());
    for w in [&w1, &w2] {
        let name = w.work_path().file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with(".run.mp4.") && name.ends_with(".ifa-part"));
        assert_eq!(name.len(), ".run.mp4.".len() + 32 + ".ifa-part".len());
        crate::paths::assert_private(w.work_path());
    }
    one_sample(&mut w1, 1);
    one_sample(&mut w2, 2);
    w1.finish(Instant::now()).unwrap();
    let landed = std::fs::read(&target).unwrap();
    let e = w2.finish(Instant::now()).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    let msg = e.to_string();
    assert!(msg.contains("already exists; the recording is kept as"), "{msg}");
    assert!(msg.ends_with(&w2.work_path().display().to_string()));
    assert_eq!(std::fs::read(&target).unwrap(), landed);
    assert!(w2.work_path().exists());
    drop(w2);
    assert_eq!(names(dir.path()).len(), 2);
    let e = Writer::create(&target).err().unwrap();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    // A name that merely looks like a working file is an ordinary target.
    let part = dir.path().join("run.mp4.part");
    let mut w3 = Writer::create(&part).unwrap();
    one_sample(&mut w3, 3);
    w3.finish(Instant::now()).unwrap();
    assert!(part.exists());
    assert_eq!(std::fs::read(&target).unwrap(), landed);
}

#[test]
fn media_t31_guard_t31_discard_and_late_drop() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("x.mp4");
    let mut w = Writer::create(&target).unwrap();
    one_sample(&mut w, 1);
    w.discard();
    assert!(names(dir.path()).is_empty());
    let w = Writer::create(&target).unwrap();
    drop(w);
    assert!(names(dir.path()).is_empty());
    let old = Writer::create(&target).unwrap();
    let next = Writer::create(&target).unwrap();
    drop(old);
    assert!(next.work_path().exists());
    assert_eq!(names(dir.path()).len(), 1);
    // No video at all: the working file goes and the finish fails.
    let mut next = next;
    let e = next.finish(Instant::now()).unwrap_err();
    assert_eq!(e.to_string(), "the phone sent no video");
    assert!(names(dir.path()).is_empty());
}

#[test]
fn media_t32_media_status_parsing() {
    let st = status_of(&[("ABC-1", Some(2_292_078_377)), ("abc-1", Some(u64::from(u32::MAX) + 1)), ("other", Some(5))]);
    let s = streams(&st, "abc-1").unwrap();
    assert_eq!(s.ours, vec![Some(2_292_078_377), None]);
    assert_eq!(s.others, 1);
    assert!(streams(&plist::Value::String("x".into()), "abc-1").is_none());
    assert!(streams(&plist::Value::Dictionary(Default::default()), "abc-1").is_none());
}

struct Ctl {
    queue: VecDeque<plist::Value>,
    then: plist::Value,
    stops: Vec<Option<Vec<u64>>>,
}

impl Ctl {
    fn new(queue: Vec<plist::Value>, then: plist::Value) -> Self {
        Ctl { queue: queue.into(), then, stops: Vec::new() }
    }
}

#[async_trait]
impl MediaControl for Ctl {
    async fn status(&mut self) -> Result<plist::Value, String> {
        Ok(self.queue.pop_front().unwrap_or_else(|| self.then.clone()))
    }
    async fn stop(&mut self, ids: Option<&[u64]>) -> Result<(), String> {
        self.stops.push(ids.map(<[u64]>::to_vec));
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn media_t33_stop_decisions() {
    let none = status_of(&[]);
    let ours = status_of(&[("me", Some(7))]);
    // Nothing of ours.
    let mut c = Ctl::new(vec![], status_of(&[("other", Some(1))]));
    assert!(stop_session(&mut c, "me").await.is_ok());
    assert!(c.stops.is_empty());
    // Ours named: stopped by name.
    let mut c = Ctl::new(vec![ours.clone()], none.clone());
    assert!(stop_session(&mut c, "me").await.is_ok());
    assert_eq!(c.stops, vec![Some(vec![7])]);
    // Still listed after the named stop, nothing else: stopAll.
    let mut c = Ctl::new(vec![ours.clone(); 20], none.clone());
    assert!(stop_session(&mut c, "me").await.is_ok());
    assert_eq!(c.stops, vec![Some(vec![7]), None]);
    // Still listed with another session's stream: an error, never stopAll.
    let mut c = Ctl::new(vec![], status_of(&[("me", Some(7)), ("xcode", Some(9))]));
    let e = stop_session(&mut c, "me").await.unwrap_err();
    assert_eq!(e, "the phone kept the streams of session me (1 stream(s) of other sessions run)");
    assert_eq!(c.stops, vec![Some(vec![7])]);
    // A nameless stream alone: stopAll.
    let mut c = Ctl::new(vec![status_of(&[("me", None)])], none.clone());
    assert!(stop_session(&mut c, "me").await.is_ok());
    assert_eq!(c.stops, vec![None]);
    // Still listed after stopAll: an error.
    let mut c = Ctl::new(vec![], status_of(&[("me", None)]));
    assert!(stop_session(&mut c, "me").await.unwrap_err().starts_with("the phone kept the streams of session me"));
    assert_eq!(c.stops, vec![None]);
    // A status without sessions: stopAll, then done.
    let mut c = Ctl::new(vec![plist::Value::Dictionary(Default::default())], none);
    assert!(stop_session(&mut c, "me").await.is_ok());
    assert_eq!(c.stops, vec![None]);
}

#[test]
fn media_t34_marker_file() {
    let dir = tempfile::tempdir().unwrap();
    let m = dir.path().join("U.media");
    marker::mark_in(&m, "a").unwrap();
    marker::mark_in(&m, "b").unwrap();
    marker::mark_in(&m, "a").unwrap();
    assert_eq!(marker::ids_in(&m), vec!["a", "b"]);
    marker::unmark_in(&m, "a").unwrap();
    assert_eq!(marker::ids_in(&m), vec!["b"]);
    marker::unmark_in(&m, "b").unwrap();
    assert!(!m.exists());
    std::fs::write(&m, "c").unwrap();
    assert_eq!(marker::ids_in(&m), vec!["c"]);
    std::fs::write(&m, "stuck\nold\nlive\n").unwrap();
    let live = vec!["live".to_string()];
    assert_eq!(marker::next_leftover_in(&m, &live).as_deref(), Some("stuck"));
    assert_eq!(marker::next_leftover_in(&m, &live).as_deref(), Some("old"));
    assert_eq!(marker::next_leftover_in(&m, &live).as_deref(), Some("stuck"));
    assert_eq!(marker::ids_in(&m).len(), 3);
}
