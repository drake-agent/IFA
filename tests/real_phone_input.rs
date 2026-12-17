//! Input and the tunnel on a real iPhone: two-finger gestures, a 60 s stall,
//! no lost input over Wi-Fi, sleep, and a flow recorded by hand. All are
//! ignored; run them with a phone attached (see REAL-PHONE.md):
//!
//!     IFA_REAL_UDID=<udid> cargo test --test real_phone_input -- --ignored --test-threads=1

mod phone;

use phone::{CALCULATOR, MAPS, SETTINGS, calculator_value, label, label_selector, phone, phone_with, sleep_ms, y};
use serde_json::Value;

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1.0
}

#[test]
#[ignore = "REAL-PHONE: device-protocol.md §10.3 — two-finger contacts 0/1 and per-axis normalization pinch and turn the map"]
fn device_protocol_s10_3_two_finger_on_phone() {
    // Real case: `ifa pinch` out, in and a turn on the Maps map, at the middle and off the middle of the screen.
    let p = phone();
    p.launch(MAPS, false);
    let (w, h) = p.screen();
    let cases: [(&[&str], (f64, f64)); 3] = [
        (&["--scale", "2"], (w / 2.0, h / 2.0)),
        (
            &["--scale", "0.5", "--at", &format!("{},{}", (w * 0.3).round(), (h * 0.4).round())],
            ((w * 0.3).round(), (h * 0.4).round()),
        ),
        (
            &["--rotate", "45", "--at", &format!("{},{}", (w * 0.6).round(), (h * 0.55).round())],
            ((w * 0.6).round(), (h * 0.55).round()),
        ),
    ];
    for (args, (cx, cy)) in cases {
        let mut all = vec!["pinch"];
        all.extend_from_slice(args);
        let r = p.ok(&all);
        assert_eq!(r["sent"], true, "{r}");
        assert_eq!(r["screen_changed"], true, "the map did not move for `ifa {}`: {r}", all.join(" "));
        let c = &r["center"];
        let (x, yy) = (c[0].as_f64().unwrap_or(-1.0), c[1].as_f64().unwrap_or(-1.0));
        assert!(close(x, cx) && close(yy, cy), "pinch centre {c} is not ({cx}, {cy}): {r}");
    }
}

#[test]
#[ignore = "REAL-PHONE: device-protocol.md 26 — an open tunnel connection survives a 60 s stall with no acknowledgements"]
fn device_protocol_t26_real_phone_stall() {
    // Real case: the daemon frozen with SIGSTOP for 60 s while a syslog capture streams, so its TCP stack acks nothing.
    let p = phone();
    p.stop();
    p.launch(SETTINGS, false);
    p.ok(&["syslog", "start"]);
    p.ok(&["read"]);
    let before = p.connects();
    p.freeze_daemon(60);
    sleep_ms(3000);
    p.ok(&["read"]);
    assert_eq!(p.connects(), before, "the tunnel did not survive the 60 s stall: the daemon reconnected");
    let r = p.ok(&["syslog", "read"]);
    assert!(r["count"].as_u64().unwrap_or(0) > 0, "the capture heard nothing after the stall: {r}");
    p.ok(&["syslog", "stop"]);
    p.stop();
}

/// The Settings row to open: a button in the middle of the screen whose
/// label appears once.
fn a_row(elements: &[Value], h: f64) -> (String, f64) {
    let rows: Vec<&Value> =
        elements.iter().filter(|e| e["role"] == "button" && y(e) > h * 0.25 && y(e) < h * 0.6).collect();
    let row = rows
        .iter()
        .find(|e| !label(e).is_empty() && elements.iter().filter(|o| label(o) == label(e)).count() == 1)
        .unwrap_or_else(|| panic!("no Settings row to open in the middle of the screen"));
    (label(row).to_string(), y(row))
}

#[test]
#[ignore = "REAL-PHONE: device-protocol.md 27 — over Wi-Fi, a new input session per command: 40 taps, 40 back-swipes, 40 first drags, keys 700 ms after the keyboard; none lost"]
fn device_protocol_t27_no_lost_input_over_wifi() {
    // Real case: a phone reached over Wi-Fi (IFA_PREFER=wifi), each `ifa` command its own input session.
    // `input_idle_secs = 0` closes the input session at the end of every command, so every
    // input below is the first one on a new session (the default keeps one session 120 s).
    let config = tempfile::tempdir().unwrap();
    std::fs::write(config.path().join("config.toml"), "[daemon]\ninput_idle_secs = 0\n").unwrap();
    let config_dir = config.path().to_string_lossy().to_string();
    let p = phone_with(&[("IFA_PREFER", "wifi"), ("IFA_CONFIG_DIR", &config_dir)]);
    p.stop();
    p.require_wifi();

    // 40 taps: 1 (+ 1) x 19 = → 20; a lost 1 or + changes the sum.
    p.launch(CALCULATOR, true);
    p.ok(&["tap", "id=One"]);
    let after_first = p.status();
    assert_eq!(after_first["input_session"], false, "the input session outlived its command: {after_first}");
    for _ in 0..19 {
        p.ok(&["tap", "id=Add"]);
        p.ok(&["tap", "id=One"]);
    }
    p.ok(&["tap", "id=Equals"]);
    let shown = calculator_value(&p.elements(true));
    assert_eq!(shown.as_deref(), Some("20"), "40 taps over Wi-Fi: Calculator shows {shown:?}, not 20");

    // 40 back-swipes: open a Settings row, swipe back from the left edge.
    p.launch(SETTINGS, true);
    let (w, h) = p.screen();
    let (row, row_y) = a_row(&p.elements(false), h);
    let back = format!("4,{},{},{}", (h / 2.0).round(), (w * 0.8).round(), (h / 2.0).round());
    for i in 0..40 {
        let t = p.ok(&["tap", &label_selector(&row)]);
        assert_eq!(t["screen_changed"], true, "tap {i} on {row:?} was lost: {t}");
        let s = p.ok(&["swipe", &back, "--drag"]);
        assert_eq!(s["screen_changed"], true, "back-swipe {i} was lost: {s}");
        let home = p.elements(false);
        assert!(
            home.iter().any(|e| label(e) == row && (y(e) - row_y).abs() <= 3.0),
            "after back-swipe {i} the Settings list is not back"
        );
    }

    // 40 first drags, each on a new session: up and down the list.
    for i in 0..40 {
        let dir = if i % 2 == 0 { "up" } else { "down" };
        let s = p.ok(&["swipe", dir, "--drag"]);
        assert_eq!(s["screen_changed"], true, "drag {i} ({dir}) was lost: {s}");
    }

    // Keys right after the keyboard registers (700 ms).
    p.launch(SETTINGS, true);
    p.ok(&["tap", "role=search_field"]);
    for k in ["a", "b", "c"] {
        p.ok(&["key", k]);
    }
    sleep_ms(500);
    let field = p.elements(false).into_iter().find(|e| e["role"] == "search_field").expect("search field");
    assert_eq!(field["value"], "abc", "keys right after the keyboard registered were lost: {field}");
    p.launch(SETTINGS, true);
}

#[test]
#[ignore = "REAL-PHONE: device-protocol.md 28 — the phone asleep over Wi-Fi: the next command rebuilds the tunnel, nothing is replayed, an unknown fate is reported"]
fn device_protocol_t28_sleep_rebuilds_without_replay() {
    // Real case: a phone over Wi-Fi put to sleep with `ifa button lock` and left asleep for 30 s;
    // it may wake still locked.
    let p = phone_with(&[("IFA_PREFER", "wifi")]);
    p.stop();
    p.require_wifi();
    p.launch(CALCULATOR, true);
    p.ok(&["tap", "id=Five"]);
    let before = p.connects();
    let mark = p.log_mark();
    p.ok(&["button", "lock"]);
    sleep_ms(30_000);
    // The phone may wake still locked: then the read answers `ax_timeout` with
    // `phone_locked: true`. Either way the tunnel must be rebuilt once.
    let r = p.run(&["read"]);
    assert_eq!(p.connects(), before + 1, "the tunnel was not rebuilt after the phone slept: {r}");
    let locked = r["error"]["code"] == "ax_timeout" && r["phone_locked"] == true;
    assert!(r["ok"] == true || locked, "the first command after sleep neither read nor said the phone is locked: {r}");
    let log = p.log_since(mark);
    assert!(!log.contains("sending again"), "input was sent again after the phone woke:\n{log}");

    // Input as the first command after sleep: it goes out on the rebuilt
    // tunnel, or the result says whether it may have gone out. A phone that
    // woke locked refuses `button lock`; it goes back to sleep on its own.
    if !locked {
        p.ok(&["button", "lock"]);
    }
    sleep_ms(30_000);
    let again = p.connects();
    let b = p.run(&["button", "home"]);
    if b["ok"] != true {
        assert!(b["outcome"] == "unknown" || b["outcome"] == "not_sent", "a failed input without its fate: {b}");
        assert!(b["error"]["code"].is_string(), "{b}");
    }
    assert_eq!(p.connects(), again + 1, "the input after sleep did not rebuild the tunnel: {b}");
    println!("unlock the phone before the next check");
}

/// Whether the screen's title (a header element) reads `title`.
fn shows_title(elements: &[Value], title: &str) -> bool {
    elements.iter().any(|e| e["role"] == "header" && label(e) == title)
}

#[test]
#[ignore = "REAL-PHONE: scripting.md §1.7 — record Settings › 일반 › 정보 tapped by hand, replay it with `ifa run`, it ends on 정보"]
fn scripting_s1_7_record_by_hand_and_replay() {
    // Real case: a person shows a flow once on a Korean-language phone; an agent replays the saved script.
    // The saved script goes to a config folder of this test's own, never the personal library.
    let config = tempfile::tempdir().expect("a config folder");
    let p = phone_with(&[("IFA_CONFIG_DIR", &config.path().to_string_lossy())]);
    p.launch(SETTINGS, true);
    let r = p.ok(&["record-script", "start", "--name", "real-settings-about"]);
    assert_eq!(r["state"], "recording", "{r}");
    eprintln!("On the phone, by hand: tap 일반, then 정보. Waiting up to 120 s for 정보 to show.");
    let mut shown = false;
    for _ in 0..120 {
        if shows_title(&p.elements(false), "정보") {
            shown = true;
            break;
        }
        sleep_ms(1000);
    }
    assert!(shown, "정보 did not show within 120 s");
    sleep_ms(2000);
    let r = p.ok(&["record-script", "stop"]);
    assert_eq!(r["unknown_steps"], 0, "{r}");
    let path = r["path"].as_str().expect("the saved path");
    assert!(path.starts_with(&*config.path().to_string_lossy()), "saved outside the test's folder: {path}");
    let text = std::fs::read_to_string(path).expect("the saved script");
    for want in ["launch(\"com.apple.Preferences\", { restart: true });", "\"label\":\"일반\"", "\"label\":\"정보\""]
    {
        assert!(text.contains(want), "the script lacks {want}: {text}");
    }

    // Away from Settings, then the replay brings it back to 정보.
    p.launch(CALCULATOR, false);
    let r = p.ok(&["run", "real-settings-about"]);
    assert_eq!(r["ok"], true, "{r}");
    assert!(shows_title(&p.elements(false), "정보"), "the replay did not end on 정보");
    p.stop();
}
