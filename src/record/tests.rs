use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::start::{Limits, Shape, candidates, check_shape, silent};
use super::*;
use crate::config::Config;
use crate::device::fake::{Fake, FakeState, Tx, keyframe, p_frame, rtp, screen, status_of};
use crate::device::session::Session;
use crate::model::display::{ActiveDisplay, Canvas, Rotation, Space};

const POINTS: (f64, f64) = (402.0, 874.0);

/// A session over the fake phone, and the fake to look at.
struct TestPhone {
    fake: Fake,
    session: Session,
}

impl TestPhone {
    /// One display whose screen reads `POINTS`; no display sends video.
    fn silent() -> TestPhone {
        let fake = Fake::showing(screen("App", POINTS.0, POINTS.1, vec![]));
        fake.with(|s| s.read_cost = Duration::ZERO);
        let session = Session::new(fake.link(), Arc::new(Config::default()));
        TestPhone { fake, session }
    }

    fn set<R>(&self, f: impl FnOnce(&mut FakeState) -> R) -> R {
        self.fake.with(f)
    }

    fn tx(&self) -> Tx {
        self.fake.tx()
    }
}

/// Display 1 sends a keyframe of the screen's shape.
fn phone() -> TestPhone {
    let p = TestPhone::silent();
    p.set(|s| s.feeds.insert(1, vec![keyframe(1, 1000, 1206, 2622)]));
    p
}

async fn shot(p: &mut TestPhone, args: Value) -> Res<Fields> {
    screenshot(&mut p.session, args).await
}

fn slot() -> Slot {
    let mut s = Slot::default();
    s.set_limits(Limits {
        open: Duration::from_secs(2),
        keyframe: Duration::from_millis(300),
        start: Duration::from_secs(3),
    });
    s
}

async fn cmd_max(slot: &mut Slot, phone: &mut TestPhone, args: Value, dir: &Path, max: u64) -> Res<Fields> {
    let d = dir.to_path_buf();
    slot.command(&mut phone.session, args, max, &move || d.clone()).await
}

async fn cmd(slot: &mut Slot, phone: &mut TestPhone, args: Value, dir: &Path) -> Res<Fields> {
    cmd_max(slot, phone, args, dir, 1800).await
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

fn start_at(p: &Path) -> Value {
    json!({"action": "start", "path": p.to_string_lossy()})
}

// ---- screenshots ----

#[tokio::test]
async fn media_t02_guard_t26_screenshot_path_must_be_absolute() {
    let mut p = phone();
    let f = shot(&mut p, json!({"path": "shot.png"})).await.unwrap_err();
    assert_eq!(
        (f.code.as_str(), f.message.as_str()),
        ("invalid_argument", "screenshot path `shot.png` is not absolute")
    );
    assert!(f.hint.is_some());
    let f = shot(&mut p, json!({"path": "/tmp/x.png", "display": 1})).await.unwrap_err();
    assert_eq!(f.code, "invalid_argument");
    let dir = tempfile::tempdir().unwrap();
    p.set(|s| s.png = b"PNG".to_vec());
    let target = dir.path().join("a").join("s.png");
    let out = shot(&mut p, json!({"path": target.to_string_lossy()})).await.unwrap();
    assert_eq!(out["path"], json!(target.to_string_lossy()));
    assert_eq!(out["bytes"], 3);
}

#[tokio::test]
async fn media_t03_guard_t25_screenshot_replaces_privately() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    std::fs::write(&old, b"keep").unwrap();
    crate::paths::set_mode(&old, 0o644).unwrap();
    let mut p = phone();
    p.set(|s| s.png = b"\x89PNG-new".to_vec());
    shot(&mut p, json!({"path": old.to_string_lossy()})).await.unwrap();
    assert_eq!(std::fs::read(&old).unwrap(), b"\x89PNG-new");
    crate::paths::assert_private(&old);
    assert_eq!(names(dir.path()), vec!["old"]);
}

// Read-only folders come from unix mode bits; Windows ignores them.
#[cfg(unix)]
#[tokio::test]
async fn media_t04_guard_t25_screenshot_into_read_only_folder() {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("keep");
    std::fs::write(&keep, b"keep").unwrap();
    crate::paths::set_mode(dir.path(), 0o500).unwrap();
    let mut p = phone();
    p.set(|s| s.png = b"PNG".to_vec());
    let f = shot(&mut p, json!({"path": keep.to_string_lossy()})).await.unwrap_err();
    crate::paths::set_mode(dir.path(), 0o700).unwrap();
    assert_eq!(f.code, "write_failed");
    assert!(f.message.starts_with(&format!("{}: ", keep.display())));
    assert_eq!(std::fs::read(&keep).unwrap(), b"keep");
    assert_eq!(names(dir.path()), vec!["keep"]);
}

#[tokio::test]
async fn media_t05_screenshot_names_the_display_on_two_display_phones() {
    let dir = tempfile::tempdir().unwrap();
    let path = json!({"path": dir.path().join("s.png").to_string_lossy()});
    let mut p = phone();
    p.set(|s| {
        s.touchscreens = 2;
        s.display = Some(Ok(ActiveDisplay {
            unique_id: "inner".into(),
            display_id: Some(2),
            panel: (669.0, 951.0),
            rotation: Rotation::R0,
        }));
    });
    shot(&mut p, path.clone()).await.unwrap();
    for n in [1, 0] {
        p.set(|s| s.touchscreens = n);
        shot(&mut p, path.clone()).await.unwrap();
    }
    assert_eq!(p.set(|s| s.shots.clone()), vec![Some("inner".to_string()), None, None]);
    p.set(|s| {
        s.touchscreens = 2;
        s.display = None;
    });
    assert_eq!(shot(&mut p, path).await.unwrap_err().code, "display_unknown");
}

// ---- arguments, candidates, shape ----

#[tokio::test]
async fn media_t06_guard_t26_record_arguments() {
    let msg = |v: Value| match parse(&v) {
        Err(f) => {
            assert_eq!((f.code.as_str(), f.outcome), ("invalid_argument", crate::reply::Outcome::NotSent));
            f.message
        }
        Ok(_) => "ok".into(),
    };
    assert_eq!(msg(json!({"action": "start", "path": "a.mp4"})), "`path` must be an absolute path");
    assert!(msg(json!({"action": "start", "display": 16})).contains("display"));
    assert_eq!(msg(json!({"action": "start", "display": "1"})), "`display` takes a display number from 0 to 15");
    assert_eq!(msg(json!({"action": "stop", "path": "/tmp/a.mp4"})), "`record stop` takes no `path`");
    assert_eq!(msg(json!({"action": "status", "display": 1})), "`record status` takes no `display`");
    assert_eq!(msg(json!({"action": "pause"})), "unknown record action `pause` (start, stop, status)");
    assert_eq!(msg(json!({})), "record needs an action: start, stop or status");
    assert_eq!(msg(json!(null)), "record needs an action: start, stop or status");
    assert_eq!(msg(json!("start")), "record takes an object of arguments");
    assert_eq!(msg(json!({"action": "start", "path": 5})), "`path` takes a path");
    assert_eq!(msg(json!({"action": "start", "display": 15, "path": null})), "ok");
    // `display: null` is absent; with no path the daemon default is used.
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), phone());
    let out = cmd(&mut s, &mut p, json!({"action": "start", "display": null}), dir.path()).await.unwrap();
    let path = out["path"].as_str().unwrap().to_string();
    let name = Path::new(&path).file_name().unwrap().to_string_lossy().to_string();
    assert!(path.starts_with(&dir.path().to_string_lossy().to_string()));
    let stamp = name.strip_prefix("ifa-record-").unwrap().strip_suffix(".mp4").unwrap();
    assert_eq!(stamp.len(), 19);
    assert_eq!(stamp.chars().filter(char::is_ascii_digit).count(), 17);
    assert!(stamp.ends_with('Z') && &stamp[8..9] == "T");
    assert_eq!(p.set(|s| s.opened.clone()), vec![1]);
    cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
}

#[test]
fn media_t07_script_path_is_refused_by_the_script_rules() {
    // The script layer refuses `path` before the daemon sees it (scripting_t15
    // runs the JS side); the daemon-side check for relative paths is here.
    assert_eq!(
        parse(&json!({"action": "start", "path": "x.mp4"})).err().unwrap().message,
        "`path` must be an absolute path"
    );
}

fn inner(rot: Rotation, id: Option<i64>) -> ActiveDisplay {
    ActiveDisplay { unique_id: "inner".into(), display_id: id, panel: (669.0, 951.0), rotation: rot }
}

fn cover() -> ActiveDisplay {
    ActiveDisplay { unique_id: "cover".into(), display_id: Some(1), panel: (466.0, 678.0), rotation: Rotation::R0 }
}

#[test]
fn media_t08_candidates() {
    let inside = inner(Rotation::R0, Some(2));
    let outside = cover();
    let selections = [
        ("nothing known: try the fallbacks in order", None, None, vec![1, 0, 2]),
        ("explicit choice without an active display", Some(0), None, vec![0]),
        ("inner display is active", None, Some(&inside), vec![2]),
        ("cover display is active", None, Some(&outside), vec![1]),
        ("explicit choice overrides the active display", Some(0), Some(&inside), vec![0]),
    ];
    for (story, requested, active, expected) in selections {
        assert_eq!(candidates(requested, active).unwrap(), expected, "{story}");
    }

    let unnumbered = inner(Rotation::R0, None);
    let error = candidates(None, Some(&unnumbered)).unwrap_err();
    assert_eq!(error.code, "display_unknown");
    assert!(error.message.starts_with("the display in use is not known: "));
    assert!(error.message.contains("the phone gave no number for the display in use"));
}

#[test]
fn media_t09_shape_on_one_display() {
    let (scale, turn) = check_shape(&Shape::Screen(402.0, 874.0), 1206, 2622).unwrap();
    assert_eq!((scale, turn), (3.0, None));
    assert_eq!(check_shape(&Shape::Screen(951.0, 669.0), 1408, 2016).unwrap_err().code, "display_mismatch");
}

#[test]
fn media_t10_shape_on_two_displays() {
    for rot in [Rotation::R90, Rotation::R270] {
        let (_, turn) = check_shape(&Shape::Panel(inner(rot, Some(2))), 1408, 2016).unwrap();
        assert_eq!(turn, Some(rot));
    }
    assert_eq!(check_shape(&Shape::Panel(inner(Rotation::R90, Some(2))), 2016, 1408).unwrap().1, None);
    assert_eq!(check_shape(&Shape::Panel(cover()), 1408, 2048).unwrap().1, Some(Rotation::R0));
    assert_eq!(check_shape(&Shape::Panel(cover()), 1408, 2016).unwrap_err().code, "display_mismatch");
    assert_eq!(
        check_shape(&Shape::Panel(inner(Rotation::R0, Some(2))), 1408, 2048).unwrap_err().code,
        "display_mismatch"
    );
}

#[tokio::test]
async fn media_t10_turned_file_reports_frame_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = TestPhone::silent();
    p.set(|s| {
        s.touchscreens = 2;
        s.display = Some(Ok(inner(Rotation::R270, Some(2))));
        s.feeds.insert(2, vec![keyframe(1, 1000, 1408, 2016)]);
    });
    let mut s = slot();
    let out = cmd(&mut s, &mut p, start_at(&dir.path().join("t.mp4")), dir.path()).await.unwrap();
    assert_eq!(
        (out["width"].clone(), out["height"].clone(), out["display"].clone()),
        (json!(1408), json!(2016), json!(2))
    );
    cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    assert_eq!(p.set(|s| s.opened.clone()), vec![2]);
}

#[tokio::test]
async fn media_t11_start_timeout_is_not_a_display_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = TestPhone::silent();
    let mut s = Slot::default();
    s.set_limits(Limits {
        open: Duration::from_secs(5),
        keyframe: Duration::from_secs(5),
        start: Duration::from_millis(200),
    });
    let f = cmd(&mut s, &mut p, start_at(&dir.path().join("x.mp4")), dir.path()).await.unwrap_err();
    assert_eq!(f.code, "start_timeout");
    assert_eq!(f.message, "`start` gave up after 45 s before any display sent video");
    assert!(f.message.contains("45 s"));
    assert_eq!(f.extra["tried"], json!([]));
    assert!(names(dir.path()).is_empty());
    // Every display silent within the limits: no_video with what was tried.
    let mut s = slot();
    s.set_limits(Limits {
        open: Duration::from_secs(1),
        keyframe: Duration::from_millis(30),
        start: Duration::from_secs(5),
    });
    let f = cmd(&mut s, &mut p, start_at(&dir.path().join("x.mp4")), dir.path()).await.unwrap_err();
    assert_eq!((f.code.as_str(), f.message.as_str()), ("no_video", "no display sent video of the screen being read"));
    assert!(f.hint.is_some());
    let tried = f.extra["tried"].as_array().unwrap();
    assert_eq!(tried.iter().map(|t| t["display"].as_i64().unwrap()).collect::<Vec<_>>(), vec![1, 0, 2]);
    assert_eq!(tried[0]["error"], "no_video");
    assert_eq!(tried[0]["message"], "display 1 sent no video");
    assert!(names(dir.path()).is_empty());
    // A named display: only it, its own error.
    let f = cmd(
        &mut s,
        &mut p,
        json!({"action": "start", "display": 0, "path": dir.path().join("y.mp4").to_string_lossy()}),
        dir.path(),
    )
    .await
    .unwrap_err();
    assert_eq!((f.code.as_str(), f.message.as_str()), ("no_video", "display 0 sent no video"));
    assert!(f.hint.unwrap().contains("--display"));
}

#[test]
fn media_t22_silence_threshold() {
    let t = Instant::now();
    assert!(!silent(t, t + Duration::from_millis(2500)));
    assert!(silent(t, t + Duration::from_millis(2500) + Duration::from_micros(1)));
}

#[test]
fn media_t36_t37_t38_displays_and_shape_examples() {
    // Coordinates and reading validity live in device/display.rs; spot checks.
    assert_eq!(Rotation::R270.screen_to_panel((0.2, 0.6)), (0.4, 0.2));
    let c = Canvas { display: Some(cover()), size: (466.0, 678.0), space: Space::Screen };
    assert_eq!(c.to_report((-5.0, 700.0)), (0, 65535));
    let r90 = Canvas { display: Some(inner(Rotation::R90, Some(2))), size: (951.0, 669.0), space: Space::Screen };
    assert!(r90.is_on(&inner(Rotation::R90, Some(2))) && !r90.is_on(&inner(Rotation::R270, Some(2))));
    assert!(!Canvas::plain(402.0, 874.0).is_on(&cover()));
    // §3.4 examples.
    use crate::geometry::picture_scale;
    assert_eq!(picture_scale((402.0, 874.0), (1206, 2622)).unwrap(), 3.0);
    let f = picture_scale((402.0, 874.0), (2622, 1206)).unwrap_err();
    assert_eq!(f.message, "the image is 2622x1206 pixels but the screen reads 402x874 points");
    assert!(picture_scale((400.0, 800.0), (1200, 2422)).is_ok());
    assert!(picture_scale((400.0, 800.0), (1200, 2436)).is_err());
}

// ---- the slot ----

#[tokio::test]
async fn media_t24_slot_states() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), phone());
    let f = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap_err();
    assert_eq!((f.code.as_str(), f.message.as_str()), ("no_recording", "no recording to stop"));
    assert_eq!(
        cmd(&mut s, &mut p, json!({"action": "status"}), dir.path()).await.unwrap(),
        report::obj(json!({"state": "idle"}))
    );
    let a = dir.path().join("a.mp4");
    let live = cmd(&mut s, &mut p, start_at(&a), dir.path()).await.unwrap();
    assert_eq!(live["state"], "recording");
    assert_eq!(live["ended_reason"], Value::Null);
    assert_eq!((live["width"].clone(), live["scale"].clone()), (json!(1206), json!(3.0)));
    assert!(s.holds_daemon());
    let f = cmd(&mut s, &mut p, start_at(&dir.path().join("b.mp4")), dir.path()).await.unwrap_err();
    assert_eq!(f.code, "recording_running");
    assert_eq!(f.extra["path"], json!(a.to_string_lossy()));
    p.tx().send((Instant::now(), p_frame(2, 1400))).await.unwrap();
    settle().await;
    let fin = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    assert_eq!(fin["state"], "stopped");
    assert_eq!(fin["frames"], 2);
    assert!(fin.get("warning").is_none() && fin.get("ended_reason").is_none());
    assert_eq!(fin["bytes"], json!(std::fs::metadata(&a).unwrap().len()));
    assert!(!s.holds_daemon());
    assert_eq!(cmd(&mut s, &mut p, json!({"action": "status"}), dir.path()).await.unwrap(), fin);
    let again = cmd(&mut s, &mut p, start_at(&dir.path().join("b.mp4")), dir.path()).await.unwrap();
    assert!(again.get("previous").is_none());
    cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
}

#[tokio::test]
async fn media_t23_record_max_secs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), phone());
    let a = dir.path().join("m.mp4");
    cmd_max(&mut s, &mut p, start_at(&a), dir.path(), 0).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1150)).await;
    let st = cmd(&mut s, &mut p, json!({"action": "status"}), dir.path()).await.unwrap();
    assert_eq!(st["state"], "stopped");
    assert_eq!(st["ended_reason"], "the recording reached its longest length, 1 s (record_max_secs)");
    assert!(a.exists());
    assert!((st["duration_s"].as_f64().unwrap() - 1.0).abs() < 0.1);
}

#[tokio::test]
async fn media_t23_a_slow_start_does_not_lengthen_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), phone());
    p.set(|s| s.feed_age = Duration::from_millis(400));
    cmd_max(&mut s, &mut p, start_at(&dir.path().join("m.mp4")), dir.path(), 0).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1150)).await;
    let st = cmd(&mut s, &mut p, json!({"action": "status"}), dir.path()).await.unwrap();
    assert_eq!(st["duration_s"], json!(1.0));
}

#[tokio::test]
async fn media_t25_ended_on_its_own_is_collected_once() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), phone());
    let a = dir.path().join("own.mp4");
    cmd_max(&mut s, &mut p, start_at(&a), dir.path(), 0).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    s.tick_with(&mut p.session, Duration::from_millis(200), Instant::now()).await;
    assert!(a.exists());
    assert!(s.holds_daemon());
    let st = cmd(&mut s, &mut p, json!({"action": "status"}), dir.path()).await.unwrap();
    assert_eq!(st["state"], "stopped");
    assert!(s.holds_daemon(), "status does not collect");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!s.holds_daemon(), "held for one idle period only");
    let got = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    assert_eq!(got["ended_reason"], "the recording reached its longest length, 1 s (record_max_secs)");
    let f = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap_err();
    assert_eq!(f.code, "no_recording");
    // A start collects it under `previous`.
    cmd_max(&mut s, &mut p, start_at(&dir.path().join("own2.mp4")), dir.path(), 0).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let next = cmd(&mut s, &mut p, start_at(&dir.path().join("own3.mp4")), dir.path()).await.unwrap();
    assert_eq!(next["previous"]["state"], "stopped");
    assert_eq!(next["previous"]["path"], json!(dir.path().join("own2.mp4").to_string_lossy()));
    cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    assert_eq!(cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap_err().code, "no_recording");
}

#[tokio::test]
async fn media_t21_silence_checks() {
    let dir = tempfile::tempdir().unwrap();
    let hold = Duration::from_secs(60);
    let (mut s, mut p) = (slot(), phone());
    cmd(&mut s, &mut p, start_at(&dir.path().join("q.mp4")), dir.path()).await.unwrap();
    let id = p.set(|s| s.video_sessions[0].clone());
    let later = || Instant::now() + Duration::from_secs(3);
    let err = |m: &str| Err(Fail::not_sent("media_failed", m));
    p.set(|s| s.media_statuses.extend([err("e1"), err("e2"), Ok(status_of(&[(&id, Some(1))])), err("e3"), err("e4")]));
    for _ in 0..5 {
        s.tick_with(&mut p.session, hold, later()).await;
        assert!(s.live.is_some());
    }
    p.set(|s| s.media_statuses.push_back(err("e5")));
    s.tick_with(&mut p.session, hold, later()).await;
    assert!(s.live.is_none());
    let got = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    let reason = got["ended_reason"].as_str().unwrap();
    assert!(reason.contains("did not answer 3 checks in a row") && reason.ends_with("(e5)"), "{reason}");
    // Not listed any more: ended.
    cmd(&mut s, &mut p, start_at(&dir.path().join("r.mp4")), dir.path()).await.unwrap();
    p.set(|s| s.media_statuses.push_back(Ok(status_of(&[("someone-else", Some(3))]))));
    s.tick_with(&mut p.session, hold, later()).await;
    let got = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    assert_eq!(got["ended_reason"], "the phone stopped sending the video");
}

#[tokio::test]
async fn media_t22_datagrams_count_and_silent_end_lasts_to_the_last_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), phone());
    let hold = Duration::from_secs(60);
    cmd(&mut s, &mut p, start_at(&dir.path().join("z.mp4")), dir.path()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let at = Instant::now();
    // Payload type 99: forms no frame, still counts as video arriving.
    let mut odd = rtp(2, 5000, true, &[2, 1, 0]);
    odd[1] = 0x80 | 99;
    p.tx().send((at, odd)).await.unwrap();
    settle().await;
    p.set(|s| s.media_statuses.push_back(Ok(status_of(&[]))));
    s.tick_with(&mut p.session, hold, at + Duration::from_millis(2400)).await;
    assert!(s.live.is_some());
    assert_eq!(p.set(|s| s.media_statuses.len()), 1, "not silent: no check");
    s.tick_with(&mut p.session, hold, at + Duration::from_millis(2600)).await;
    assert!(s.live.is_none());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let got = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    assert_eq!(got["ended_reason"], "the phone stopped sending the video");
    let d = got["duration_s"].as_f64().unwrap();
    assert!((0.25..0.45).contains(&d), "{d}");
}

#[tokio::test]
async fn media_t26_loss_warning_live_and_final() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), phone());
    cmd(&mut s, &mut p, start_at(&dir.path().join("l.mp4")), dir.path()).await.unwrap();
    p.tx().send((Instant::now(), p_frame(4, 1000 + 24_000))).await.unwrap();
    settle().await;
    let live = cmd(&mut s, &mut p, json!({"action": "status"}), dir.path()).await.unwrap();
    let fin = cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    for r in [&live, &fin] {
        assert_eq!(r["lost_packets"], 2);
        assert_eq!(r["first_loss_s"], json!(1.0));
        assert_eq!(r["warning"]["code"], "packets_lost");
        let m = r["warning"]["message"].as_str().unwrap();
        assert!(m.starts_with("2 video packets were lost") && m.contains("1 s"), "{m}");
        assert!(r["warning"]["hint"].is_string());
    }
}

// ---- never overwrite (guard.md §3.1) ----

#[tokio::test]
async fn guard_t29_start_onto_an_existing_path() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp4");
    std::fs::write(&a, b"mine").unwrap();
    let (mut s, mut p) = (slot(), phone());
    let f = cmd(&mut s, &mut p, start_at(&a), dir.path()).await.unwrap_err();
    assert_eq!(f.code, "write_failed");
    let d = a.display();
    assert_eq!(f.message, format!("{d}: {d} already exists: a recording never replaces a file; choose another path"));
    assert!(p.set(|s| s.opened.is_empty()));
    assert_eq!(names(dir.path()), vec!["a.mp4"]);
    assert_eq!(std::fs::read(&a).unwrap(), b"mine");
}

#[tokio::test]
async fn guard_t30_two_recordings_to_one_path() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("same.mp4");
    let (mut s1, mut p1) = (slot(), phone());
    let (mut s2, mut p2) = (slot(), phone());
    cmd(&mut s1, &mut p1, start_at(&a), dir.path()).await.unwrap();
    let parts: Vec<String> = names(dir.path());
    assert_eq!(parts.len(), 1);
    assert!(parts[0].starts_with(".same.mp4.") && parts[0].ends_with(".ifa-part"));
    crate::paths::assert_private(&dir.path().join(&parts[0]));
    cmd(&mut s2, &mut p2, start_at(&a), dir.path()).await.unwrap();
    assert_eq!(names(dir.path()).len(), 2);
    cmd(&mut s1, &mut p1, json!({"action": "stop"}), dir.path()).await.unwrap();
    let landed = std::fs::read(&a).unwrap();
    let f = cmd(&mut s2, &mut p2, json!({"action": "stop"}), dir.path()).await.unwrap_err();
    assert_eq!(f.code, "record_failed");
    assert!(f.message.starts_with(&format!(
        "writing {}: {} already exists; the recording is kept as ",
        a.display(),
        a.display()
    )));
    assert_eq!(std::fs::read(&a).unwrap(), landed);
    let left = names(dir.path());
    assert_eq!(left.len(), 2);
    assert!(left.iter().any(|n| n.ends_with(".ifa-part")));
    // The failure stays in `status`.
    let st = cmd(&mut s2, &mut p2, json!({"action": "status"}), dir.path()).await.unwrap();
    assert_eq!(st["state"], "failed");
    assert_eq!(st["error"]["code"], "record_failed");
}

#[tokio::test]
async fn guard_t31_recording_to_a_part_lookalike() {
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path().join("run.mp4");
    std::fs::write(&run, b"old").unwrap();
    let (mut s, mut p) = (slot(), phone());
    cmd(&mut s, &mut p, start_at(&dir.path().join("run.mp4.part")), dir.path()).await.unwrap();
    cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap();
    assert!(dir.path().join("run.mp4.part").exists());
    assert_eq!(std::fs::read(&run).unwrap(), b"old");
}

#[tokio::test]
async fn guard_t32_no_video_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut p) = (slot(), TestPhone::silent());
    s.set_limits(Limits {
        open: Duration::from_secs(1),
        keyframe: Duration::from_millis(20),
        start: Duration::from_secs(5),
    });
    let f = cmd(&mut s, &mut p, start_at(&dir.path().join("none.mp4")), dir.path()).await.unwrap_err();
    assert_eq!(f.code, "no_video");
    assert_eq!(cmd(&mut s, &mut p, json!({"action": "stop"}), dir.path()).await.unwrap_err().code, "no_recording");
    assert!(names(dir.path()).is_empty());
}
