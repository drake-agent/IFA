//! mcp.md and scripting.md §4, §6: launch, read and find, taps, motions,
//! keys and buttons.

use std::time::Duration;

use serde_json::{Value, json};

use super::{ctx, duo, system, tap_at};
use crate::actions;
use crate::device::fake::{Fake, el, screen};
use crate::model::display::Rotation;
use crate::model::gesture::Gesture;
use crate::model::link::{AppEntry, Fresh};
use crate::model::tree::Screen;
use crate::registry::script_call;
use crate::reply::{Outcome, Res};

// ---- mcp.md ----

#[tokio::test(start_paused = true)]
async fn locked_phone_with_a_readable_app_never_accepts_touch() {
    let fake = Fake::showing(screen("Settings", 400.0, 800.0, vec![]));
    fake.with(|s| s.locked = Some(true));
    let mut c = ctx(&fake);
    for failure in [
        actions::tap(&mut c, json!({"target": "50,120", "no_wait": true})).await.unwrap_err(),
        actions::scroll(&mut c, json!({"direction": "down"})).await.unwrap_err(),
    ] {
        assert_eq!(failure.code, "phone_not_ready");
        assert_eq!(failure.extra["phone_locked"], true);
        assert_eq!(failure.outcome, Outcome::NotSent);
    }
    assert!(fake.gestures().is_empty());
    fake.with(|s| s.locked = Some(false));
    actions::scroll(&mut c, json!({"direction": "down"})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn launch_can_wait_for_the_same_pid_through_authentication() {
    let prompt = screen("System", 400.0, 800.0, vec![]);
    let mut front = screen("Example", 400.0, 800.0, vec![]);
    front.apps[0].pid = 100;
    let fake = Fake::showing(front.clone());
    fake.with(|s| {
        s.reads = vec![Ok(prompt.clone()); 6].into();
        s.reads.push_back(Ok(front));
    });
    let mut c = ctx(&fake);
    let args = json!({"app": "example.app", "foreground_timeout_ms": 5000});
    assert_eq!(actions::launch(&mut c, args.clone()).await.unwrap()["foreground"], true);
    assert_eq!(fake.with(|s| (s.launches.len(), s.read_log.len())), (1, 7));
    fake.with(|s| s.current = Some(prompt));
    assert_eq!(actions::launch(&mut c, args).await.unwrap()["foreground"], false);
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn mcp_t20_launch_environment_names_checked_first() {
    let fake = Fake::new();
    let mut c = ctx(&fake);
    let e = actions::launch(&mut c, json!({"app": "x", "environment": {"A=B": "1"}})).await.unwrap_err();
    assert_eq!(e.code, "invalid_argument");
    assert_eq!(e.outcome, Outcome::NotSent);
    assert_eq!(e.message, "environment names must be non-empty and contain no `=`: \"A=B\"");
    let e = actions::launch(&mut c, json!({"app": "x", "environment": {"": "1"}})).await.unwrap_err();
    assert_eq!(e.code, "invalid_argument");
    assert_eq!(fake.with(|s| (s.app_lists, s.launches.len())), (0, 0));
    // A value may hold `=`: validation passes and the name lookup runs.
    let e = actions::launch(&mut c, json!({"app": "x", "environment": {"A": "1=2"}})).await.unwrap_err();
    assert_eq!(e.code, "app_not_found");
    assert_eq!(e.message, "no installed app is named \"x\"");
    for bad in [
        json!({"app": "a.b", "arguments": "x"}),
        json!({"app": "a.b", "arguments": [1]}),
        json!({"app": "a.b", "environment": {"A": 1}}),
    ] {
        assert_eq!(actions::launch(&mut c, bad).await.unwrap_err().code, "invalid_argument");
    }
}

#[tokio::test(start_paused = true)]
async fn mcp_launch_names_options_and_front_check_timing() {
    let mut front = screen("계산기", 400.0, 800.0, vec![]);
    front.apps[0].pid = 100;
    let other = screen("홈", 400.0, 800.0, vec![]);
    let fake = Fake::new();
    fake.with(|s| {
        s.apps = vec![
            AppEntry {
                bundle_identifier: "com.apple.calculator".into(), name: "계산기".into(), ..Default::default()
            },
            AppEntry { bundle_identifier: "a.one".into(), name: "Twin".into(), ..Default::default() },
            AppEntry { bundle_identifier: "a.two".into(), name: "twin".into(), ..Default::default() },
        ];
        s.reads = [Ok(other.clone()), Ok(other.clone()), Ok(front.clone())].into();
        s.current = Some(front);
    });
    let mut c = ctx(&fake);
    let began = tokio::time::Instant::now();
    let f = actions::launch(&mut c, json!({"app": "계산기", "arguments": ["-x"], "environment": {"TZ": "UTC"}}))
        .await
        .unwrap();
    assert_eq!(f["bundle_id"], "com.apple.calculator");
    assert_eq!(f["foreground"], true);
    assert_eq!(f["verified"], true);
    assert_eq!(f["restart"], true);
    assert_eq!(f["restart_implied"], true);
    assert_eq!(f["environment_keys"], json!(["TZ"]));
    let req = fake.with(|s| s.launches[0].clone());
    assert!(req.restart);
    assert_eq!(req.environment, vec![("TZ".to_string(), "UTC".to_string())]);
    let reads = fake.with(|s| s.read_log.clone());
    assert_eq!(reads.len(), 3);
    assert!(reads[0] - began >= Duration::from_millis(600));
    assert!(reads[1] - reads[0] >= Duration::from_millis(300));
    let e = actions::launch(&mut c, json!({"app": "TWIN"})).await.unwrap_err();
    assert_eq!(e.code, "ambiguous_app");
    assert_eq!(e.message, "2 apps are named \"TWIN\"");
    assert_eq!(e.extra["candidates"], json!(["a.one", "a.two"]));
    // Never in front: four readings, still a success.
    fake.with(|s| s.current = Some(other));
    let f = actions::launch(&mut c, json!({"app": "com.apple.calculator"})).await.unwrap();
    assert_eq!(f["foreground"], false);
    assert!(f.get("restart_implied").is_none());
    assert_eq!(fake.with(|s| s.read_log.len()), 7);
    fake.with(|s| s.launch_result = Err(crate::reply::Fail::unknown("launch_failed", "the device is locked")));
    let e = actions::launch(&mut c, json!({"app": "com.apple.calculator"})).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.outcome), ("launch_failed", Outcome::Unknown));
    let hint = e.hint.unwrap().to_lowercase();
    assert!(hint.contains("unlock") || hint.contains("잠금"), "{hint}");
}

#[tokio::test(start_paused = true)]
async fn launch_trims_display_names_where_syslog_keeps_them() {
    let apps = vec![
        AppEntry { bundle_identifier: "com.example.notes".into(), name: " Notes ".into(), ..Default::default() },
        AppEntry { bundle_identifier: "com.example.cafe".into(), name: "Caf\u{e9}".into(), ..Default::default() },
        AppEntry { bundle_identifier: "z.twin".into(), name: "Twin".into(), ..Default::default() },
        AppEntry { bundle_identifier: "a.twin".into(), name: "TWIN".into(), ..Default::default() },
    ];
    let fake = Fake::new();
    fake.with(|s| {
        s.apps = apps.clone();
        s.current = Some(screen("홈", 400.0, 800.0, vec![]));
    });
    let mut c = ctx(&fake);
    let f = actions::launch(&mut c, json!({"app": "notes"})).await.unwrap();
    assert_eq!(f["bundle_id"], "com.example.notes");
    assert_eq!(crate::syslog::filter::find_app("notes", &apps).unwrap_err().code, "app_not_found");
    let f = actions::launch(&mut c, json!({"app": "CAFE\u{301}"})).await.unwrap();
    assert_eq!(f["bundle_id"], "com.example.cafe");
    let e = actions::launch(&mut c, json!({"app": "twin"})).await.unwrap_err();
    assert_eq!(e.code, "ambiguous_app");
    assert_eq!(e.extra["candidates"], json!(["z.twin", "a.twin"]));
    // Any explicit bundle id is sent as is, without the installed list.
    let lists = fake.with(|s| s.app_lists);
    let f = actions::launch(&mut c, json!({"app": "com.not.installed"})).await.unwrap();
    assert_eq!(f["bundle_id"], "com.not.installed");
    assert_eq!(fake.with(|s| s.app_lists), lists);
    assert_eq!(fake.with(|s| s.launches.last().unwrap().bundle_id.clone()), "com.not.installed");
}

// ---- scripting.md §4: taps, motions, keys ----

#[tokio::test(start_paused = true)]
async fn scripting_s4_3_tap_watches_from_480ms_until_2_5s() {
    let fake =
        Fake::showing(screen("설정", 400.0, 800.0, vec![el("g", "button", Some("일반"), (0.0, 100.0, 400.0, 50.0))]));
    let mut c = ctx(&fake);
    let f = actions::tap(&mut c, json!({"target": "일반"})).await.unwrap();
    assert_eq!(
        (f["sent"].clone(), f["verified"].clone(), f["screen_changed"].clone()),
        (json!(true), json!(true), json!(false))
    );
    assert_eq!((f["x"].clone(), f["y"].clone()), (json!(200.0), json!(125.0)));
    assert_eq!(f["element"]["id"], "g");
    assert!(f.contains_key("elements") && f.contains_key("seq") && f.contains_key("screen"));
    let (g, reads) = fake.with(|s| (s.gesture_log[0], s.read_log.clone()));
    let after: Vec<_> = reads.into_iter().filter(|t| *t > g).collect();
    assert!(after[0] - g >= Duration::from_millis(480));
    let last = *after.last().unwrap() - g;
    assert!(last >= Duration::from_millis(2300) && last < Duration::from_millis(2600), "{last:?}");
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_3_tap_reports_a_new_app_and_settles() {
    let fake =
        Fake::showing(screen("설정", 400.0, 800.0, vec![el("g", "button", Some("일반"), (0.0, 100.0, 400.0, 50.0))]));
    let mut next = screen("일반", 400.0, 800.0, vec![el("i", "button", Some("정보"), (0.0, 100.0, 400.0, 50.0))]);
    next.apps[0].pid = 7;
    fake.with(|s| s.on_input.push_back(Some(next)));
    let mut c = ctx(&fake);
    let f = actions::tap(&mut c, json!({"target": "일반"})).await.unwrap();
    assert_eq!(f["screen_changed"], true);
    assert_eq!(f["app_changed"], true);
    assert_eq!(f["app"], json!({"name": "일반", "pid": 7}));
    let g = fake.with(|s| s.gesture_log[0]);
    assert_eq!(fake.with(|s| s.read_log.iter().filter(|t| **t > g).count()), 2);
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_3_slow_input_session_locates_again() {
    let first = screen("설정", 400.0, 800.0, vec![el("g", "button", Some("일반"), (0.0, 100.0, 400.0, 50.0))]);
    let moved = screen("설정", 400.0, 800.0, vec![el("g", "button", Some("일반"), (0.0, 300.0, 400.0, 50.0))]);
    let fake = Fake::new();
    fake.with(|s| {
        s.input_cost = Duration::from_millis(500);
        s.reads = [Ok(first), Ok(moved)].into();
    });
    let mut c = ctx(&fake);
    let f = actions::tap(&mut c, json!({"target": "일반", "no_wait": true})).await.unwrap();
    assert_eq!(f["y"], 325.0);
    let Gesture::Tap { at, .. } = fake.gestures()[0].clone() else { panic!() };
    assert_eq!(at, (200.0, 325.0));
}

fn save_screen(y: f64) -> Screen {
    let mut save = el("save", "button", Some("Save"), (0.0, y, 400.0, 50.0));
    save.key = Some((1, 42));
    screen("Notes", 400.0, 800.0, vec![save])
}

fn settling_save(frame: &str, next: Res<Screen>) -> Fake {
    let fake = Fake::new();
    fake.with(|s| {
        s.input_open = true;
        s.reads = [Ok(save_screen(100.0)), next].into();
        s.answer((1, 42), 21, Ok(Some(json!(frame))));
    });
    fake
}

#[tokio::test(start_paused = true)]
async fn scripted_tap_follows_a_button_that_moved_while_settling() {
    let fake = settling_save("{{0, 300}, {400, 50}}", Ok(save_screen(300.0)));
    let mut c = ctx(&fake);
    script_call(&mut c, "tap", json!({"target": "Save", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures(), [tap_at(200.0, 325.0)]);
}

#[tokio::test(start_paused = true)]
async fn scripted_tap_stops_if_the_moved_button_cannot_be_located_again() {
    let gone = Ok(screen("Notes", 400.0, 800.0, vec![]));
    let unreadable = Err(crate::reply::Fail::not_sent("ax_timeout", "no answer"));
    for (next, code) in [(gone, "not_found"), (unreadable, "ax_timeout")] {
        let fake = settling_save("{{0, 300}, {400, 50}}", next);
        let mut c = ctx(&fake);
        let e = script_call(&mut c, "tap", json!({"target": "Save", "no_wait": true})).await.unwrap_err();
        assert_eq!((e.code.as_str(), e.outcome), (code, Outcome::NotSent));
        assert!(fake.gestures().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn scripted_tap_reuses_the_reading_when_the_button_stays_put() {
    let fake = settling_save("{{0, 100}, {400, 50}}", Ok(save_screen(100.0)));
    let mut c = ctx(&fake);
    script_call(&mut c, "tap", json!({"target": "Save", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures(), [tap_at(200.0, 125.0)]);
    assert_eq!(fake.with(|s| s.phone_reads), 2); // Before and after the tap.
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_3_exact_argument_errors() {
    let fake = Fake::showing(screen("설정", 402.0, 874.0, vec![]));
    let mut c = ctx(&fake);
    let e = actions::tap(&mut c, json!({"target": "500,10"})).await.unwrap_err();
    assert_eq!(e.message, "point 500,10 is outside the 402x874 screen");
    let e = actions::tap(&mut c, json!({"target": "1,1", "double": true, "long_ms": 300})).await.unwrap_err();
    assert_eq!(e.message, "--double and --long cannot be combined");
    for bad in [0, 60_001] {
        let e = actions::tap(&mut c, json!({"target": "1,1", "long_ms": bad})).await.unwrap_err();
        assert_eq!(e.message, "--long must be 1..60000 ms");
    }
    let e = actions::tap(&mut c, json!({"target": []})).await.unwrap_err();
    assert_eq!(e.message, "the tap list is empty");
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_1_no_screen_size_after_three_readings() {
    let fake = Fake::showing(Screen { width: 0.0, height: 0.0, ..Screen::default() });
    let mut c = ctx(&fake);
    let e = actions::tap(&mut c, json!({"target": "1,1"})).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.message.as_str()), ("no_screen_size", "the reading has no application frame"));
    assert_eq!(fake.with(|s| s.phone_reads), 3);
}

#[tokio::test(start_paused = true)]
async fn accessibility_s4_4_size_retries_keep_the_last_size() {
    let sized = screen("설정", 402.0, 874.0, vec![]);
    let fake = Fake::showing(sized);
    let mut c = ctx(&fake);
    c.session.reading(Fresh::Force, false, Default::default()).await.unwrap();
    let zero = Screen { width: 0.0, height: 0.0, ..Screen::default() };
    fake.with(|s| s.current = Some(zero));
    let r = c.session.reading(Fresh::Force, false, Default::default()).await.unwrap();
    assert_eq!((r.screen.width, r.screen.height), (402.0, 874.0));
    assert_eq!(fake.with(|s| s.phone_reads), 4);
}

#[tokio::test(start_paused = true)]
async fn accessibility_s4_4_display_unknown_is_a_read_warning() {
    let fake = Fake::showing(screen("Notes", 402.0, 874.0, vec![]));
    fake.with(|s| s.touchscreens = 2);
    let mut c = ctx(&fake);
    let f = actions::read(&mut c, json!({})).await.unwrap();
    assert_eq!(f["warning"]["code"], "display_unknown");
    assert_eq!(
        f["warning"]["message"],
        "the display in use could not be told (not set); the screen size may be that of the other display"
    );
    // Points from such a reading are not sent.
    let e = actions::tap(&mut c, json!({"target": "10,10"})).await.unwrap_err();
    assert_eq!(e.code, "display_unknown");
    fake.with(|s| s.display = Some(Ok(duo(Rotation::R90))));
    let f = actions::read(&mut c, json!({"max_age_ms": null})).await.unwrap();
    assert_eq!(f["screen"], json!({"width": 951.0, "height": 669.0}));
    assert!(f.get("warning").is_none());
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_10_point_tap_on_an_unread_screen() {
    let fake = Fake::showing(system(screen("x", 400.0, 800.0, vec![])));
    let mut c = ctx(&fake);
    actions::read(&mut c, json!({})).await.unwrap();
    fake.with(|s| {
        s.current = None;
        s.changed = true;
    });
    let f = actions::tap(&mut c, json!({"target": "200,30"})).await.unwrap();
    assert_eq!(f["note"], actions::UNREAD_NOTE);
    assert_eq!((f["verified"].clone(), f["screen_changed"].clone()), (json!(false), json!(false)));
    assert_eq!(fake.gestures().len(), 1);
    // A selector target fails with the reading's error.
    assert_eq!(actions::tap(&mut c, json!({"target": "일반"})).await.unwrap_err().code, "ax_timeout");
    let f = actions::button(&mut c, json!({"button": "home"})).await.unwrap();
    assert_eq!((f["verified"].clone(), f["note"].clone()), (json!(false), json!(actions::UNREAD_NOTE)));
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_4_tap_list_and_script_tap() {
    let s = screen(
        "계산기",
        400.0,
        800.0,
        vec![
            el("7", "key", Some("7"), (0.0, 400.0, 100.0, 90.0)),
            el("x", "key", Some("곱하기"), (300.0, 400.0, 100.0, 90.0)),
        ],
    );
    let fake = Fake::showing(s);
    let mut c = ctx(&fake);
    let f = script_call(&mut c, "tap", json!({"target": ["7", "곱하기", "50,50"]})).await.unwrap();
    assert_eq!(f["taps"], 3);
    assert_eq!(f["elements"][0]["id"], "7");
    assert_eq!(f["elements"][2], Value::Null);
    assert_eq!(fake.gestures().len(), 3);
    let e = script_call(&mut c, "tap", json!({"target": "없음", "timeout_ms": 300})).await.unwrap_err();
    assert_eq!(e.code, "wait_timeout");
    assert_eq!(e.message, "label=\"없음\" did not appear within 300 ms");
    let e = script_call(&mut c, "tap", json!({"target": "7", "nope": 1})).await.unwrap_err();
    assert_eq!(e.code, "invalid_argument");
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_5_swipe_paths_and_errors() {
    let fake = Fake::showing(screen("설정", 400.0, 800.0, vec![]));
    let mut c = ctx(&fake);
    let f = actions::swipe(&mut c, json!({"direction": "up"})).await.unwrap();
    assert_eq!((f["from"].clone(), f["to"].clone()), (json!([200.0, 560.0]), json!([200.0, 240.0])));
    let Gesture::Drag { duration_ms, flick, .. } = fake.gestures()[0].clone() else { panic!() };
    assert_eq!((duration_ms, flick), (250, true));
    actions::swipe(&mut c, json!({"from": [10, 20], "to": [30, 40], "drag": true, "duration_ms": 5})).await.unwrap();
    let Gesture::Drag { duration_ms, flick, .. } = fake.gestures()[1].clone() else { panic!() };
    assert_eq!((duration_ms, flick), (50, false));
    let e = actions::swipe(&mut c, json!({"from": [10, 20]})).await.unwrap_err();
    assert_eq!(e.message, "give a direction, or both from and to");
    let e = actions::swipe(&mut c, json!({"direction": "sideways"})).await.unwrap_err();
    assert_eq!(e.message, "unknown direction `sideways` (up, down, left, right)");
}

#[tokio::test(start_paused = true)]
async fn scripting_t35_pinch_checks_before_any_phone_contact() {
    let phone = Fake::showing(screen("지도", 402.0, 874.0, vec![]));
    let mut context = ctx(&phone);
    let valid = json!({"direction": "out"});
    let invalid_changes: [(&str, &[&str], Value); 8] = [
        ("no transformation requested", &["direction"], json!({})),
        ("scale that changes nothing", &["direction"], json!({"scale": 1})),
        ("two ways of choosing the scale", &[], json!({"scale": 2})),
        ("unknown direction", &[], json!({"direction": "sideways"})),
        ("scale outside its range", &["direction"], json!({"scale": 0.2})),
        ("rotation outside its range", &["direction"], json!({"rotate": 181})),
        ("malformed location", &[], json!({"at": 7})),
        ("unsupported option only", &["direction"], json!({"zoom": 2})),
    ];

    for (problem, removed, added) in invalid_changes {
        let mut request = valid.clone();
        let fields = request.as_object_mut().unwrap();
        for key in removed {
            fields.remove(*key);
        }
        fields.extend(added.as_object().unwrap().clone());

        let error = actions::pinch(&mut context, request.clone()).await.unwrap_err();
        assert_eq!(error.code.as_str(), "invalid_argument", "{problem}: {request}");
        assert_eq!(error.outcome, Outcome::NotSent, "{problem}: {request}");
        assert_eq!(phone.with(|state| state.phone_reads), 0, "{problem}: {request}");
        assert!(phone.gestures().is_empty(), "{problem}: {request}");
    }

    let mut request = valid;
    request["rotate"] = json!(-30);
    let reply = actions::pinch(&mut context, request).await.unwrap();
    assert_eq!(reply["center"], json!([201.0, 437.0]));
    assert_eq!(reply["scale"], json!(2.0));
    assert_eq!(reply["rotate"], json!(-30.0));
    assert!(matches!(&phone.gestures()[..], [Gesture::Pinch { .. }]));
}

fn list_screen(labels: &[&str]) -> Screen {
    let els = labels
        .iter()
        .enumerate()
        .map(|(i, l)| el(&format!("r{i}"), "button", Some(l), (0.0, 100.0 + 80.0 * i as f64, 400.0, 60.0)))
        .collect();
    screen("설정", 400.0, 800.0, els)
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_6_scroll_until_found_after_two_scrolls() {
    let fake = Fake::showing(list_screen(&["a", "b"]));
    fake.with(|s| {
        s.on_input.push_back(Some(list_screen(&["c", "d"])));
        s.on_input.push_back(Some(list_screen(&["e", "개발자"])));
    });
    let mut c = ctx(&fake);
    let f = actions::scroll(&mut c, json!({"direction": "down", "until": "개발자", "max": null})).await.unwrap();
    assert_eq!(f["found"], true);
    assert_eq!(f["scrolls"], 2);
    assert_eq!(f["screen_changed"], true);
    assert_eq!(f["element"]["label"], "개발자");
    let Gesture::Drag { from, to, duration_ms, flick, .. } = fake.gestures()[0].clone() else { panic!() };
    assert_eq!((from, to, duration_ms, flick), ((200.0, 544.0), (200.0, 256.0), 500, false));
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_6_scroll_until_ends_done_not_found() {
    let fake = Fake::showing(list_screen(&["a", "b"]));
    let mut c = ctx(&fake);
    let e = actions::scroll(&mut c, json!({"direction": "down", "until": "개발자"})).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.outcome), ("not_found", Outcome::Done));
    assert_eq!(e.message, "label=\"개발자\" not found; the list stopped moving after 2 scrolls");
    assert_eq!((e.extra["found"].clone(), e.extra["scrolls"].clone()), (json!(false), json!(2)));
    let fake = Fake::showing(list_screen(&["a"]));
    fake.with(|s| s.on_input.push_back(Some(list_screen(&["b"]))));
    let mut c = ctx(&fake);
    let e = actions::scroll(&mut c, json!({"direction": "down", "until": "개발자", "max": 1})).await.unwrap_err();
    assert_eq!(e.message, "label=\"개발자\" not found after 1 scrolls");
    assert_eq!(e.outcome, Outcome::Done);
    let e = actions::scroll(&mut c, json!({"direction": "left"})).await.unwrap_err();
    assert_eq!(e.message, "direction must be up or down");
    let f = actions::scroll(&mut c, json!({"direction": "up"})).await.unwrap();
    assert_eq!(f["scrolls"], 1);
}

// Real case: an agent scrolls to a label that turns out to be there twice.
#[tokio::test(start_paused = true)]
async fn scripting_s4_6_scroll_until_two_matches() {
    let twice = list_screen(&["개발자", "개발자"]);
    let args = json!({"direction": "down", "until": "개발자"});

    let fake = Fake::showing(twice.clone());
    let e = script_call(&mut ctx(&fake), "scroll", args.clone()).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.outcome), ("ambiguous_selector", Outcome::NotSent));

    let fake = Fake::showing(list_screen(&["일반"]));
    fake.with(|s| s.on_input.push_back(Some(twice)));
    let e = script_call(&mut ctx(&fake), "scroll", args).await.unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.outcome),
        ("ambiguous_selector", Outcome::Done),
        "it scrolled, then read the screen"
    );
    assert_eq!(e.extra["scrolls"], 1);
}

// Real case: the phone stops answering readings between two inputs of one
// command (`dnd`, `type --submit`), and the reading's own failure says nothing
// was sent.
#[tokio::test(start_paused = true)]
async fn a_failure_after_input_is_never_not_sent() {
    let fake = Fake::showing(list_screen(&["일반"]));
    let mut c = ctx(&fake);
    let fail = || Err::<(), _>(crate::reply::Fail::not_sent("ax_timeout", "no answer"));
    let before = c.session.inputs();
    assert_eq!(c.session.settle(before, fail()).unwrap_err().outcome, Outcome::NotSent);
    script_call(&mut c, "tap", json!({"target": "일반"})).await.unwrap();
    let e = c.session.settle(before, fail()).unwrap_err();
    assert_eq!((e.outcome, e.hint.is_some()), (Outcome::Unknown, true));
}

#[tokio::test(start_paused = true)]
async fn scripting_s4_8_s4_9_key_and_button() {
    let fake = Fake::showing(screen("메모", 400.0, 800.0, vec![]));
    let mut c = ctx(&fake);
    let f = actions::key(&mut c, json!({"key": "cmd+shift+z"})).await.unwrap();
    assert_eq!(f["key"], "cmd+shift+z");
    let combo = fake.with(|s| s.key_presses[0][0]);
    assert_eq!((combo.usage, combo.mods()), (0x1D, vec![0xE3, 0xE1]));
    assert_eq!(fake.with(|s| (s.attaches, s.detaches, s.keyboard)), (1, 1, false));
    assert_eq!(actions::key(&mut c, json!({"key": "hyper+a"})).await.unwrap_err().code, "invalid_argument");
    fake.with(|s| s.fail_keys = Some(crate::reply::Fail::not_sent("input_failed", "reset")));
    let e = actions::key(&mut c, json!({"key": "a"})).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.outcome), ("input_failed", Outcome::Unknown));
    let f = actions::button(&mut c, json!({"button": "volume-up"})).await.unwrap();
    assert_eq!(f["button"], "volume-up");
    let e = actions::button(&mut c, json!({"button": "siri"})).await.unwrap_err();
    assert_eq!(e.message, "unknown button `siri` (home, lock, volume_up, volume_down)");
}

#[tokio::test(start_paused = true)]
async fn mcp_strict_arguments_refused_before_the_phone() {
    let fake = Fake::showing(screen("설정", 400.0, 800.0, vec![]));
    let mut c = ctx(&fake);
    let bad = json!({"nope": true});
    let mut codes = vec![
        actions::read(&mut c, bad.clone()).await.unwrap_err(),
        actions::find(&mut c, json!({"selector": "x", "nope": 1})).await.unwrap_err(),
        actions::tap(&mut c, json!({"target": "x", "nope": 1})).await.unwrap_err(),
        actions::swipe(&mut c, json!({"direction": "up", "nope": 1})).await.unwrap_err(),
        actions::pinch(&mut c, json!({"direction": "in", "nope": 1})).await.unwrap_err(),
        actions::scroll(&mut c, json!({"direction": "up", "nope": 1})).await.unwrap_err(),
        crate::typing::run(&mut c, json!({"text": "x", "nope": 1})).await.unwrap_err(),
        actions::key(&mut c, json!({"key": "a", "nope": 1})).await.unwrap_err(),
        actions::button(&mut c, json!({"button": "home", "nope": 1})).await.unwrap_err(),
        actions::launch(&mut c, json!({"app": "a.b", "nope": 1})).await.unwrap_err(),
        crate::dnd::run(&mut c, json!({"action": "on", "nope": 1})).await.unwrap_err(),
        actions::read(&mut c, json!({"all": "yes"})).await.unwrap_err(),
        actions::tap(&mut c, json!({"target": "x", "double": 1})).await.unwrap_err(),
    ];
    codes.extend([crate::typing::run(&mut c, json!({"text": ""})).await.unwrap_err()]);
    for e in codes {
        assert_eq!((e.code.as_str(), e.outcome), ("invalid_argument", Outcome::NotSent), "{e:?}");
    }
    assert_eq!(fake.with(|s| (s.phone_reads, s.gestures.len(), s.input_opens)), (0, 0, 0));
}

#[tokio::test(start_paused = true)]
async fn mcp_read_and_find_fields() {
    let mut b = el("b", "button", Some("Wi-Fi, HomeNet"), (0.0, 100.0, 400.0, 50.0));
    b.pid = 1;
    let mut other = el("o", "text", Some("딴 앱"), (0.0, 0.0, 10.0, 10.0));
    other.pid = 9;
    let mut s = screen("설정", 400.0, 800.0, vec![b, other]);
    s.apps.push(crate::model::tree::AppInfo { pid: 9, name: Some("딴".into()), bundle_id: None });
    let fake = Fake::showing(s);
    let mut c = ctx(&fake);
    let f = actions::read(&mut c, json!({"app": true, "all": false, "full": false, "raw": false, "max_age_ms": null}))
        .await
        .unwrap();
    assert_eq!(f["count"], 2);
    assert_eq!(f["pass"], "initial");
    assert_eq!(f["apps"], json!([{"pid": 1, "name": "설정"}]));
    let f = actions::find(&mut c, json!({"selector": "Wi-Fi"})).await.unwrap();
    assert_eq!((f["count"].clone(), f["selector"].clone()), (json!(1), json!("label=\"Wi-Fi\"")));
    assert!(f.get("note").is_none());
    let f = actions::find(&mut c, json!({"selector": "id=com.apple.x"})).await.unwrap();
    assert_eq!(f["note"], "this reading came without identifiers, so id= could not match; try again");
    let f = actions::find(&mut c, json!({"selector": {"label_contains": "wi-fi"}, "all": true})).await.unwrap();
    assert_eq!(f["elements"][0]["id"], "b");
}

#[tokio::test(start_paused = true)]
async fn scripting_s6_2_read_field_takes_the_value_after_the_comma() {
    let fake = Fake::showing(screen(
        "설정",
        400.0,
        800.0,
        vec![el("v", "button", Some("iOS 버전, 27.0.1"), (0.0, 100.0, 400.0, 50.0))],
    ));
    let mut c = ctx(&fake);
    let f = script_call(&mut c, "read_field", json!({"selector": "iOS 버전", "take": "value", "name": "ignored"}))
        .await
        .unwrap();
    assert_eq!(f["value"], "27.0.1");
    let e = script_call(&mut c, "read_field", json!({"selector": "iOS 버전", "take": "identifier"})).await.unwrap_err();
    assert_eq!(e.code, "no_value");
    assert_eq!(e.message, "label=\"iOS 버전\" has no identifier to read");
    let e = script_call(&mut c, "read_field", json!({"take": "label"})).await.unwrap_err();
    assert_eq!(e.message, "read_field needs `selector`");
    let f = script_call(&mut c, "wait_for", json!({"selector": "iOS 버전", "timeout_ms": "soon"})).await.unwrap();
    assert_eq!(f["element"]["id"], "v");
}
