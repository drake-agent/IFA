//! guard.md, through actions and the gate.

use serde_json::json;

use super::{ctx, ctx_with, drag, duo, field_screen, guarded, system, tap_at};
use crate::actions;
use crate::config::Config;
use crate::device::fake::{Fake, el, screen};
use crate::model::display::{Canvas, Rotation, Space};
use crate::model::gesture::Gesture;
use crate::model::link::{AppEntry, Fresh};
use crate::model::tree::Screen;
use crate::registry::script_call;
use crate::reply::{Fields, Outcome, Res};

#[tokio::test(start_paused = true)]
async fn guard_t6_installed_app_name_makes_a_finance_app() {
    let mut field = el("f", "text_field", Some("금액"), (0.0, 100.0, 400.0, 40.0));
    field.focused = true;
    let fake = Fake::showing(screen("MyBank", 400.0, 800.0, vec![field]));
    fake.with(|s| {
        s.apps =
            vec![AppEntry { bundle_identifier: "com.kbstar.x".into(), name: "MyBank".into(), ..Default::default() }]
    });
    let mut c = ctx(&fake);
    let m = guarded(crate::typing::run(&mut c, json!({"text": "100"})).await);
    assert_eq!(m, "ifa does not press this: typing in a finance app");
    assert_eq!(fake.with(|s| (s.clip_peeks, s.clip_sets.len(), s.attaches)), (0, 0, 0));
}

#[tokio::test(start_paused = true)]
async fn guard_t7_tap_on_text_inside_buy_button() {
    let s = screen(
        "당근",
        400.0,
        800.0,
        vec![
            el("b", "button", Some("구매하기"), (0.0, 700.0, 400.0, 60.0)),
            el("t", "text", Some("지금"), (150.0, 710.0, 40.0, 20.0)),
        ],
    );
    let fake = Fake::showing(s);
    let mut c = ctx(&fake);
    for target in ["160,715", "지금"] {
        let e = actions::tap(&mut c, json!({"target": target})).await.unwrap_err();
        assert_eq!(e.code, "guarded_action");
        assert_eq!(e.message, "ifa does not press this: money action `구매`");
        assert_eq!(e.extra["element"]["id"], "b");
        assert_eq!(e.outcome, Outcome::NotSent);
        assert_eq!(crate::reply::exit_code(&e.to_json(0)), 1);
    }
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn guard_t9_finance_app_needs_a_named_control() {
    let mut hinted = el("h", "button", None, (0.0, 300.0, 50.0, 50.0));
    hinted.hint = Some("두 번 탭하여 활성화".into());
    let s = screen(
        "토스",
        400.0,
        800.0,
        vec![
            el("u", "button", None, (300.0, 0.0, 100.0, 50.0)),
            el("row", "cell", Some("홍길동"), (0.0, 100.0, 400.0, 60.0)),
            hinted,
        ],
    );
    let fake = Fake::showing(s);
    let mut c = ctx(&fake);
    let m = guarded(actions::tap(&mut c, json!({"target": "350,20"})).await);
    assert_eq!(m, "ifa does not press this: an unnamed control in a finance app");
    actions::tap(&mut c, json!({"target": "홍길동", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
    guarded(actions::tap(&mut c, json!({"target": "20,320"})).await);
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn guard_t10_nine_point_rounding_and_edge_button() {
    let fake =
        Fake::showing(screen("Shop", 400.0, 800.0, vec![el("p", "button", Some("Pay"), (100.0, 100.0, 44.0, 50.0))]));
    let mut c = ctx(&fake);
    guarded(actions::tap(&mut c, json!({"target": "99.999,120"})).await);
    let fake =
        Fake::showing(screen("Toss", 400.0, 800.0, vec![el("h", "button", Some("Help"), (0.0, 100.0, 44.0, 50.0))]));
    let mut c = ctx(&fake);
    actions::tap(&mut c, json!({"target": "0.5,120", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn guard_t11_double_tap_refused_even_unread_and_sent_when_off() {
    let fake = Fake::showing(screen("Notes", 400.0, 800.0, vec![]));
    let mut c = ctx(&fake);
    actions::read(&mut c, json!({})).await.unwrap();
    fake.with(|s| {
        s.current = None;
        s.changed = true;
    });
    let m = guarded(actions::tap(&mut c, json!({"target": "10,10", "double": true})).await);
    assert_eq!(m, "ifa does not press this: a double tap (its second touch cannot be checked)");
    let fake = Fake::showing(screen("Notes", 400.0, 800.0, vec![]));
    let mut c = ctx_with(&fake, Config::parse("[guard]\nenabled = false\n").unwrap());
    actions::tap(&mut c, json!({"target": "10,10", "double": true, "no_wait": true})).await.unwrap();
    assert!(matches!(fake.gestures()[0], Gesture::DoubleTap { .. }));
}

#[tokio::test(start_paused = true)]
async fn guard_t12_point_that_is_not_a_number_before_any_read() {
    let fake = Fake::showing(screen("Notes", 400.0, 800.0, vec![]));
    let mut c = ctx(&fake);
    let e = c.session.press(tap_at(f64::NAN, 10.0)).await.unwrap_err();
    assert_eq!(e.message, "ifa does not press this: a touch at a point that is not a number");
    assert_eq!(fake.with(|s| s.phone_reads), 0);
}

#[tokio::test(start_paused = true)]
async fn guard_t13_blind_touch_only_after_a_system_panel() {
    let fake = Fake::new();
    let mut c = ctx(&fake);
    let e = c.session.press(tap_at(10.0, 10.0)).await.unwrap_err();
    assert_eq!(e.message, "ifa does not press this: a touch on a screen ifa cannot read");
    fake.with(|s| s.current = Some(system(screen("x", 400.0, 800.0, vec![]))));
    c.session.reading(Fresh::Force, false, Default::default()).await.unwrap();
    fake.with(|s| {
        s.current = None;
        s.changed = true;
    });
    c.session.press(tap_at(10.0, 10.0)).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
    // Something was touched since: no second blind touch.
    guarded(c.session.press(tap_at(10.0, 10.0)).await.map(|_| Fields::new()));
}

#[tokio::test(start_paused = true)]
async fn guard_t14_touch_aimed_on_another_display() {
    let fake = Fake::showing(screen("Notes", 951.0, 669.0, vec![]));
    fake.with(|s| {
        s.touchscreens = 2;
        s.display = Some(Ok(duo(Rotation::R270)));
    });
    let mut c = ctx(&fake);
    let at_rot0 = Canvas { display: Some(duo(Rotation::R0)), size: (669.0, 951.0), space: Space::Screen };
    let m = guarded(
        c.session
            .press(Gesture::Tap { on: at_rot0.clone(), at: (10.0, 10.0), hold_ms: 50 })
            .await
            .map(|_| Fields::new()),
    );
    assert_eq!(m, "ifa does not press this: a touch aimed on a display other than the one checked");
    fake.with(|s| s.display = None);
    guarded(c.session.press(Gesture::Tap { on: at_rot0, at: (10.0, 10.0), hold_ms: 50 }).await.map(|_| Fields::new()));
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn guard_t15_slide_to_pay_and_scroll_over_buy() {
    let s = screen(
        "당근",
        400.0,
        800.0,
        vec![
            el("slider", "adjustable", Some("슬라이더"), (0.0, 80.0, 400.0, 40.0)),
            el("pay", "text", Some("결제"), (70.0, 90.0, 15.0, 20.0)),
            el("buy", "button", Some("구매하기"), (0.0, 700.0, 400.0, 60.0)),
        ],
    );
    let fake = Fake::showing(s);
    let mut c = ctx(&fake);
    let ok = |r: Res<()>| r.map(|_| Fields::new());
    guarded(ok(c.session.press(drag((0.0, 100.0), (400.0, 100.0))).await));
    guarded(ok(c.session.press(drag((20.0, 720.0), (380.0, 720.0))).await));
    c.session.press(drag((200.0, 600.0), (200.0, 200.0))).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn guard_t16_finance_app_drags() {
    let s = screen(
        "토스",
        400.0,
        800.0,
        vec![
            el("r1", "button", Some("스타벅스 -5,600원"), (0.0, 500.0, 400.0, 60.0)),
            el("s", "adjustable", Some("금액"), (0.0, 650.0, 400.0, 40.0)),
            el("ok", "button", Some("확인"), (0.0, 740.0, 400.0, 50.0)),
        ],
    );
    let fake = Fake::showing(s);
    let mut c = ctx(&fake);
    let ok = |r: Res<()>| r.map(|_| Fields::new());
    c.session.press(drag((200.0, 544.0), (200.0, 256.0))).await.unwrap();
    let m = guarded(ok(c.session.press(drag((20.0, 400.0), (380.0, 400.0))).await));
    assert_eq!(m, "ifa does not press this: a sideways drag in a finance app");
    let m = guarded(ok(c.session.press(drag((200.0, 670.0), (200.0, 300.0))).await));
    assert_eq!(m, "ifa does not press this: a slider in a finance app");
    let m = guarded(ok(c.session.press(drag((200.0, 760.0), (202.0, 764.0))).await));
    assert!(m.contains("confirming `확인`"), "{m}");
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn guard_t17_turned_display_sideways_as_seen() {
    let fake =
        Fake::showing(screen("Toss", 951.0, 669.0, vec![el("r", "cell", Some("Account"), (0.0, 0.0, 951.0, 669.0))]));
    fake.with(|s| {
        s.touchscreens = 2;
        s.display = Some(Ok(duo(Rotation::R270)));
    });
    let mut c = ctx(&fake);
    let on = Canvas { display: Some(duo(Rotation::R270)), size: (951.0, 669.0), space: Space::Screen };
    let d = |from, to| Gesture::Drag { on: on.clone(), from, to, duration_ms: 300, flick: false };
    c.session.press(d((400.0, 500.0), (400.0, 150.0))).await.unwrap();
    guarded(c.session.press(d((100.0, 300.0), (800.0, 300.0))).await.map(|_| Fields::new()));
    assert_eq!(fake.gestures().len(), 1);
}

fn safari_checkout() -> Screen {
    screen(
        "Safari",
        400.0,
        800.0,
        vec![
            el("pay", "button", Some("결제하기"), (0.0, 100.0, 400.0, 60.0)),
            el("go", "key", Some("Go"), (300.0, 750.0, 100.0, 50.0)),
            el("a", "key", Some("a"), (0.0, 750.0, 40.0, 50.0)),
        ],
    )
}

#[tokio::test(start_paused = true)]
async fn guard_t18_return_and_go_beside_a_pay_button() {
    let fake = Fake::showing(safari_checkout());
    let mut c = ctx(&fake);
    let m = guarded(actions::key(&mut c, json!({"key": "Return"})).await);
    assert_eq!(m, "ifa does not press this: submitting while money action `결제` is on screen");
    guarded(actions::tap(&mut c, json!({"target": "350,770"})).await);
    actions::tap(&mut c, json!({"target": "20,770", "no_wait": true})).await.unwrap();
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);
    assert_eq!(fake.gestures().len(), 1);
    let fake =
        Fake::showing(screen("Safari", 400.0, 800.0, vec![el("s", "button", Some("검색"), (0.0, 700.0, 400.0, 60.0))]));
    let mut c = ctx(&fake);
    let f = actions::key(&mut c, json!({"key": "Return"})).await.unwrap();
    assert_eq!(f["key"], "Return");
    assert_eq!(fake.with(|s| s.key_presses.len()), 1);
}

#[tokio::test(start_paused = true)]
async fn guard_t19_keys_and_typing_in_a_finance_app() {
    let mut field = el("f", "text_field", None, (0.0, 100.0, 400.0, 40.0));
    field.focused = true;
    let fake = Fake::showing(screen("토스", 400.0, 800.0, vec![field]));
    let mut c = ctx(&fake);
    let m = guarded(actions::key(&mut c, json!({"key": "a"})).await);
    assert_eq!(m, "ifa does not press this: typing in a finance app");
    let m = guarded(crate::typing::run(&mut c, json!({"text": "100"})).await);
    assert_eq!(m, "ifa does not press this: typing in a finance app");
    assert_eq!(fake.with(|s| (s.clip_peeks, s.clip_sets.len(), s.key_presses.len())), (0, 0, 0));
}

#[tokio::test(start_paused = true)]
async fn guard_t20_type_submit_refused_after_the_paste() {
    let fake = Fake::showing(field_screen(Some("")));
    let mut after = field_screen(Some("100"));
    after.elements.push(el("pay", "button", Some("결제하기"), (0.0, 700.0, 400.0, 60.0)));
    fake.with(|s| {
        s.answer((1, 42), 53, Ok(Some(json!("100"))));
        s.on_input.push_back(Some(after));
    });
    let mut c = ctx(&fake);
    let e = script_call(&mut c, "type", json!({"text": "100", "submit": true})).await.unwrap_err();
    assert_eq!(e.code, "guarded_action");
    assert_eq!(e.outcome, Outcome::Unknown);
    assert_eq!(e.extra["text_typed"], true);
    assert_eq!(e.extra["return_sent"], false);
    assert_eq!(fake.with(|s| s.key_presses.len()), 1, "only the paste went out");
}

#[tokio::test(start_paused = true)]
async fn guard_t21_tap_list_second_refused_is_unknown() {
    let s = screen(
        "Safari",
        400.0,
        800.0,
        vec![
            el("n", "button", Some("다음"), (0.0, 0.0, 400.0, 60.0)),
            el("p", "button", Some("결제하기"), (0.0, 700.0, 400.0, 60.0)),
        ],
    );
    let fake = Fake::showing(s);
    let mut c = ctx(&fake);
    let e = script_call(&mut c, "tap", json!({"target": ["다음", "결제하기"]})).await.unwrap_err();
    assert_eq!(e.code, "guarded_action");
    assert_eq!(e.outcome, Outcome::Unknown);
    assert_eq!(e.extra["taps_sent"], 1);
    assert_eq!(crate::reply::exit_code(&e.to_json(0)), 2);
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn guard_t22_only_config_widens_or_turns_it_off() {
    let s = screen(
        "앱",
        400.0,
        800.0,
        vec![
            el("r", "button", Some("예약하기"), (0.0, 100.0, 400.0, 60.0)),
            el("s", "button", Some("송금"), (0.0, 300.0, 400.0, 60.0)),
        ],
    );
    let fake = Fake::showing(s.clone());
    let mut c = ctx_with(&fake, Config::parse("[guard]\nextra_words = [\"예약\"]\n").unwrap());
    guarded(actions::tap(&mut c, json!({"target": "예약하기"})).await);
    let fake = Fake::showing(s);
    let mut c = ctx_with(&fake, Config::parse("[guard]\nenabled = false\n").unwrap());
    actions::tap(&mut c, json!({"target": "송금", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn guard_t23_script_tap_on_send_money_is_refused() {
    let fake =
        Fake::showing(screen("앱", 400.0, 800.0, vec![el("s", "button", Some("송금"), (0.0, 300.0, 400.0, 60.0))]));
    let mut c = ctx(&fake);
    guarded(script_call(&mut c, "tap", json!({"target": "송금"})).await);
    guarded(script_call(&mut c, "tap", json!({"target": {"label": "송금"}, "settle": false})).await);
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn guard_t24_button_and_launch_never_refused_and_tap_rereads() {
    let mut app = screen("토스", 400.0, 800.0, vec![el("h", "button", Some("홈"), (0.0, 100.0, 400.0, 60.0))]);
    app.apps[0].pid = 100;
    let fake = Fake::showing(app);
    let mut c = ctx(&fake);
    actions::button(&mut c, json!({"button": "home"})).await.unwrap();
    assert_eq!(fake.gestures()[0], Gesture::Button { page: 0x0C, usage: 0x40, hold_ms: 80 });
    let f = actions::launch(&mut c, json!({"app": "viva.republica.toss"})).await.unwrap();
    assert_eq!(f["foreground"], true);
    let reads = fake.with(|s| s.phone_reads);
    fake.with(|s| s.changed = true);
    actions::tap(&mut c, json!({"target": "홈", "no_wait": true})).await.unwrap();
    assert!(fake.with(|s| s.phone_reads) > reads);
}

// Real case: Settings on an iPhone with iOS 27, where the "지갑 및 Apple Pay" row sat
// under the default start of `ifa scroll down` and the guard refused the drag.
#[tokio::test(start_paused = true)]
async fn guard_scroll_starts_beside_a_money_row() {
    let row = el("pay", "button", Some("지갑 및 Apple Pay"), (0.0, 520.0, 400.0, 60.0));
    let fake = Fake::showing(screen("설정", 400.0, 800.0, vec![row]));
    let mut c = ctx(&fake);
    actions::scroll(&mut c, json!({"direction": "down"})).await.unwrap();
    let sent = fake.gestures();
    assert_eq!(sent.len(), 1);
    let Gesture::Drag { from, to, .. } = &sent[0] else { panic!("not a drag: {:?}", sent[0]) };
    assert!(!(520.0..=580.0).contains(&from.1), "started on the money row: {from:?}");
    assert!(((from.1 - to.1) - 0.36 * 800.0).abs() < 0.5, "travel changed: {from:?} -> {to:?}");

    // Money rows under every start the scroll may use: refused, nothing sent.
    let rows: Vec<_> = (0..10)
        .map(|i| el(&format!("p{i}"), "button", Some("Apple Pay"), (0.0, 380.0 + 40.0 * i as f64, 400.0, 40.0)))
        .collect();
    let fake = Fake::showing(screen("설정", 400.0, 800.0, rows));
    let mut c = ctx(&fake);
    guarded(actions::scroll(&mut c, json!({"direction": "down"})).await);
    assert!(fake.gestures().is_empty());
}
