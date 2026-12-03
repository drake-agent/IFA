use super::*;
use crate::model::tree::{AppInfo, Element, Rect, Screen};
use serde_json::json;

fn el(id: &str, role: &str, frame: Option<(f64, f64, f64, f64)>) -> Element {
    Element {
        id: id.into(),
        role: role.into(),
        frame: frame.map(|(x, y, w, h)| Rect { x, y, w, h }),
        pid: 1,
        ..Default::default()
    }
}

fn screen(elements: Vec<Element>) -> Screen {
    Screen {
        width: 402.0,
        height: 874.0,
        apps: vec![AppInfo { pid: 1, name: Some("App".into()), bundle_id: None }],
        elements,
        ..Default::default()
    }
}

#[test]
fn scripting_s4_2_touch_point() {
    let app = el("app", "application", Some((0.0, 0.0, 402.0, 874.0)));
    let row = el("r", "cell", Some((0.0, 100.0, 402.0, 60.0)));
    let child = el("c", "text", Some((10.0, 110.0, 380.0, 40.0)));
    let s = screen(vec![app, row.clone(), child]);
    // A child label inside the row is fine.
    assert_eq!(touch_point(&s, &s.elements[1]).unwrap(), (201.0, 130.0));
    // Visible part only.
    let low = el("l", "cell", Some((0.0, 850.0, 402.0, 60.0)));
    let s2 = screen(vec![low]);
    assert_eq!(touch_point(&s2, &s2.elements[0]).unwrap(), (201.0, 862.0));
    let none = el("n", "cell", None);
    assert_eq!(touch_point(&s2, &none).unwrap_err().code, "no_frame");
    let off = el("o", "cell", Some((0.0, 900.0, 402.0, 60.0)));
    let e = touch_point(&s2, &off).unwrap_err();
    assert_eq!((e.code.as_str(), e.message.as_str()), ("off_screen", "the element is outside the screen"));
}

#[test]
fn scripting_s4_2_covered() {
    // A toolbar over the middle of a list row: the next candidate wins.
    let row = el("r", "cell", Some((0.0, 800.0, 402.0, 60.0)));
    let bar = el("bar", "toolbar", Some((0.0, 820.0, 402.0, 54.0)));
    let s = screen(vec![row, bar]);
    let p = touch_point(&s, &s.elements[0]).unwrap();
    assert_eq!(p, (201.0, 815.0));
    // Fully covered.
    let row2 = el("r2", "cell", Some((0.0, 820.0, 402.0, 50.0)));
    let s2 = screen(vec![row2, el("bar", "toolbar", Some((50.0, 830.0, 302.0, 44.0)))]);
    let e = touch_point(&s2, &s2.elements[0]).unwrap_err();
    assert_eq!(e.code, "covered");
    assert_eq!(e.message, "another element covers the target");
    assert_eq!(e.extra["covered_by"]["id"], "bar");
}

#[test]
fn scripting_s4_1_points() {
    let s = screen(vec![]);
    assert!(check_point(&s, (402.0, 0.0)).is_ok());
    assert_eq!(check_point(&s, (500.0, 10.0)).unwrap_err().message, "point 500,10 is outside the 402x874 screen");
    assert_eq!(check_point(&s, (1.5, 900.0)).unwrap_err().message, "point 1.5,900 is outside the 402x874 screen");
    let mut z = s.clone();
    z.width = 0.0;
    assert_eq!(check_screen(&z).unwrap_err().code, "no_screen_size");
}

#[test]
fn scripting_s4_5_paths_and_samples() {
    assert_eq!(swipe_path("up", 400.0, 1000.0).unwrap(), ((200.0, 700.0), (200.0, 300.0)));
    assert_eq!(swipe_path("right", 400.0, 1000.0).unwrap(), ((80.0, 500.0), (320.0, 500.0)));
    assert_eq!(swipe_path("north", 1.0, 1.0).unwrap_err().message, "unknown direction `north` (up, down, left, right)");
    assert_eq!(swipe_duration(None), 250);
    assert_eq!(swipe_duration(Some(1)), 50);
    assert_eq!(swipe_duration(Some(99_999)), 10_000);
    let (a, b) = scroll_step(true, 400.0, 1000.0);
    assert!((a.1 - 680.0).abs() < 1e-9 && (b.1 - 320.0).abs() < 1e-9);
    // Flick: S = 250/16 = 15 samples + 1, constant speed, no rest frames.
    let f = drag_samples((0.0, 0.0), (0.0, 150.0), 250, true);
    assert_eq!(f.len(), 16);
    assert!((f[1].1.1 - 10.0).abs() < 1e-9);
    assert_eq!(f.last().unwrap().0, 250.0);
    // Ease to a stop: eased, then 4 more at the end 30 ms apart.
    let p = drag_samples((0.0, 0.0), (0.0, 100.0), 500, false);
    assert_eq!(p.len(), 31 + 1 + 4);
    let s: f64 = 31.0;
    assert!((p[1].1.1 - 100.0 * (1.0 - (1.0 - 1.0 / s).powi(3))).abs() < 1e-9);
    assert_eq!(p[32..].iter().map(|x| x.0).collect::<Vec<_>>(), [530.0, 560.0, 590.0, 620.0]);
    assert!(p[32..].iter().all(|x| x.1 == (0.0, 100.0)));
    // Clamps: at least 4 steps, at most 240.
    assert_eq!(drag_samples((0.0, 0.0), (1.0, 1.0), 10, true).len(), 5);
    assert_eq!(drag_samples((0.0, 0.0), (1.0, 1.0), 100_000, true).len(), 241);
}

fn pargs(v: serde_json::Value) -> Res<PinchArgs> {
    parse_pinch(&v, crate::registry::args_of("pinch"))
}

#[test]
fn scripting_t35_pinch_arguments() {
    let sr = |v| {
        let a = pargs(v).unwrap();
        (a.scale, a.rotate)
    };
    assert_eq!(sr(json!({"direction": "in"})), (0.5, 0.0));
    assert_eq!(sr(json!({"direction": "out", "rotate": -30})), (2.0, -30.0));
    assert_eq!(sr(json!({"scale": 1.5, "rotate": 90})), (1.5, 90.0));
    assert_eq!(sr(json!({"rotate": 45})), (1.0, 45.0));
    assert_eq!(sr(json!("out")), (2.0, 0.0));
    let cases = [
        (json!({}), "give a direction, a scale other than 1, or a rotation"),
        (json!({"scale": 1}), "give a direction, a scale other than 1, or a rotation"),
        (json!({"direction": "out", "scale": 2}), "a direction and a scale cannot be combined"),
        (json!({"direction": "sideways"}), "unknown direction `sideways` (in, out)"),
        (json!({"scale": 0.2}), "scale must be 0.25..4"),
        (json!({"scale": 5}), "scale must be 0.25..4"),
        (json!({"rotate": 181}), "rotate must be -180..180 degrees"),
        (json!({"direction": "in", "rotate": -181}), "rotate must be -180..180 degrees"),
    ];
    for (v, msg) in cases {
        let e = pargs(v.clone()).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.outcome, e.message.as_str()),
            ("invalid_argument", crate::reply::Outcome::NotSent, msg),
            "{v}"
        );
    }
    let at = pargs(json!({"direction": "in", "at": 7})).unwrap_err();
    assert_eq!(at.outcome, crate::reply::Outcome::NotSent);
    assert_eq!(pargs(json!({"zoom": 2})).unwrap_err().code, "invalid_argument");
    let full = pargs(json!({"scale": 1.5, "rotate": 30, "at": "Map", "duration_ms": 300})).unwrap();
    assert_eq!(full.duration_ms, 300);
    assert!(matches!(full.at, Some(Target::Select(_))));
    assert_eq!(pargs(json!({"direction": "in", "duration_ms": 5})).unwrap().duration_ms, 100);
    assert_eq!(pargs(json!({"direction": "in"})).unwrap().duration_ms, 500);
    assert_eq!(pargs(json!({"direction": "in", "at": "120,300"})).unwrap().at, Some(Target::Point(120.0, 300.0)));
}

fn pts(on: &Canvas, c: &TouchscreenContact) -> (f64, f64) {
    report_to_points(on, (c.x, c.y))
}

fn span(on: &Canvas, f: &PinchFrame) -> f64 {
    let (a, b) = (pts(on, &f.contacts[0]), pts(on, &f.contacts[1]));
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn angle(on: &Canvas, f: &PinchFrame) -> f64 {
    let (a, b) = (pts(on, &f.contacts[0]), pts(on, &f.contacts[1]));
    (a.1 - b.1).atan2(a.0 - b.0).to_degrees()
}

#[test]
fn device_protocol_t21_pinch_plans() {
    let on = Canvas::plain(402.0, 874.0);
    let mid = (201.0, 437.0);
    for scale in [0.25, 0.5, 0.8, 1.5, 2.0, 4.0] {
        let p = pinch_plan(&on, mid, scale, 0.0, 500).unwrap();
        let (s0, s1) = (span(&on, &p.frames[0]), span(&on, p.frames.last().unwrap()));
        assert!((s1 - scale * s0).abs() <= 1.0, "scale {scale}: {s0} → {s1}");
    }
    let c = (120.0, 300.0);
    let p = pinch_plan(&on, c, 2.0, 60.0, 500).unwrap();
    for f in &p.frames {
        let (a, b) = (pts(&on, &f.contacts[0]), pts(&on, &f.contacts[1]));
        let m = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        assert!((m.0 - c.0).abs() <= 0.05 && (m.1 - c.1).abs() <= 0.05, "{m:?}");
        assert_eq!((f.contacts[0].identity, f.contacts[1].identity), (0, 1));
        assert!(f.contacts.iter().all(|c| c.touching));
    }
    for rot in [90.0, -45.0, 150.0, 180.0, -180.0, 10.0] {
        let p = pinch_plan(&on, mid, 1.5, rot, 500).unwrap();
        let turned = angle(&on, p.frames.last().unwrap()) - angle(&on, &p.frames[0]);
        let diff = (turned - rot).rem_euclid(360.0);
        let diff = diff.min(360.0 - diff);
        assert!(diff <= 0.1, "rotate {rot}: turned {turned}");
    }
    assert_eq!(pinch_plan(&on, mid, 5.0, 0.0, 500).unwrap_err(), "scale must be 0.25..4");
    assert_eq!(pinch_plan(&on, mid, 2.0, 200.0, 500).unwrap_err(), "rotate must be -180..180 degrees");
    assert_eq!(
        pinch_plan(&on, mid, 1.0, 0.0, 500).unwrap_err(),
        "give a direction, a scale other than 1, or a rotation"
    );
    assert_eq!(pinch_plan(&Canvas::plain(0.0, 0.0), mid, 2.0, 0.0, 500).unwrap_err(), "the screen has no size");
    assert_eq!(
        pinch_plan(&on, (10.0, 437.0), 2.0, 0.0, 500).unwrap_err(),
        "10,437 is too close to the edge of the 402x874 screen; both fingers need 24 pt of room"
    );
    assert_eq!(
        pinch_plan(&on, (40.0, 437.0), 2.0, 0.0, 500).unwrap_err(),
        "no room for a 2x pinch at 40,437: the fingers would be 16 pt apart, under 40"
    );
}

#[test]
fn device_protocol_s10_5_timeline_and_shrink() {
    let on = Canvas::plain(402.0, 874.0);
    let p = pinch_plan(&on, (201.0, 437.0), 0.5, 0.0, 160).unwrap();
    // Down at 0, again at 40, 10 moving frames, 4 rest frames; lift at the last rest frame.
    let times: Vec<f64> = p.frames.iter().map(|f| f.at_ms).collect();
    assert_eq!(times.len(), 2 + 10 + 4);
    assert_eq!(&times[..3], &[0.0, 40.0, 56.0]);
    assert_eq!(&times[11..], &[200.0, 230.0, 260.0, 290.0, 320.0]);
    assert_eq!(p.lift_ms, 320.0);
    assert_eq!(p.frames[0].contacts, p.frames[1].contacts);
    assert_eq!(p.frames[11].contacts, p.frames[15].contacts);
    // Near an edge the whole motion shrinks by one factor; the ratio stays.
    let p = pinch_plan(&on, (100.0, 437.0), 2.0, 0.0, 500).unwrap();
    let (s0, s1) = (span(&on, &p.frames[0]), span(&on, p.frames.last().unwrap()));
    assert!((s1 - 2.0 * s0).abs() <= 1.0);
    assert!(s1 <= 2.0 * 76.0 + 0.1);
    assert_eq!(plan_span(&on, &p), (round1(s0), round1(s1)));
}

#[test]
fn scripting_t41_media_t38_shape_check() {
    let s = picture_scale((402.0, 874.0), (1206, 2622)).unwrap();
    assert!((s - 3.0).abs() < 1e-9);
    assert_eq!(to_pixels(10.5, s), 32);
    let e = picture_scale((402.0, 874.0), (2622, 1206)).unwrap_err();
    assert_eq!((e.code.as_str(), e.outcome), ("display_mismatch", crate::reply::Outcome::NotSent));
    assert_eq!(e.message, "the image is 2622x1206 pixels but the screen reads 402x874 points");
    assert!(picture_scale((400.0, 800.0), (1200, 2422)).is_ok());
    assert!(picture_scale((400.0, 800.0), (1200, 2436)).is_err());
    assert!(picture_scale((0.0, 800.0), (1200, 2400)).is_err());
    assert!(picture_scale((400.0, 800.0), (0, 2400)).is_err());
}
