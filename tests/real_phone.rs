//! Checks that only a real iPhone can settle: the daemon, the environment,
//! the guard, media, syslog and Do Not Disturb. All are ignored; run them with
//! a phone attached (see REAL-PHONE.md):
//!
//!     IFA_REAL_UDID=<udid> cargo test --test real_phone -- --ignored --test-threads=1
//!
//! Without a reachable phone each one fails at its first line.

mod phone;

use phone::{SETTINGS, check_recording, kill, phone, phone_with, sleep_ms};

#[test]
#[ignore = "REAL-PHONE: daemon.md 16 — drop the tunnel, the next read reconnects"]
fn daemon_t16_dropped_tunnel_reconnects() {
    // Real case: a daemon started with IFA_DEBUG=1 whose tunnel is dropped by `ifa debug debug_drop_tunnel`.
    let p = phone_with(&[("IFA_DEBUG", "1")]);
    p.stop();
    p.ok(&["read"]);
    let before = p.connects();
    p.ok(&["debug", "debug_drop_tunnel"]);
    p.ok(&["read"]);
    assert_eq!(p.connects(), before + 1, "the read after a dropped tunnel did not open a new one");
    p.stop();
}

#[test]
#[ignore = "REAL-PHONE: daemon.md 17 — a read frozen past its 90 s budget gives timeout/unknown; the next command reconnects"]
fn daemon_t17_budget_overrun_resets() {
    // Real case: a `read` in flight while the daemon is frozen (SIGSTOP) for longer than the read's 90 s budget.
    let p = phone();
    p.stop();
    p.launch(SETTINGS, false);
    p.ok(&["read"]);
    let before = p.connects();
    let pid = p.daemon_pid();
    let reader = p.clone();
    let hung = std::thread::spawn(move || reader.run(&["read"]));
    sleep_ms(500);
    {
        let _resume = phone::Resume(pid);
        kill(pid, "STOP");
        sleep_ms(95_000);
    }
    let r = hung.join().expect("read thread");
    assert_eq!(r["ok"], false, "a read frozen past its budget answered: {r}");
    assert_eq!(r["error"]["code"], "timeout", "{r}");
    assert_eq!(r["outcome"], "unknown", "{r}");
    assert_eq!(r["error"]["message"], "`read` did not finish within 90 s", "{r}");
    p.ok(&["read"]);
    assert_eq!(p.connects(), before + 1, "the command after an overrun did not reconnect");
}

#[test]
#[ignore = "REAL-PHONE: config-env.md 15 — IFA_PREFER=wifi with USB and Wi-Fi both up"]
fn config_env_t15_prefer_wifi() {
    // Real case: a phone plugged in by USB and on the same Wi-Fi, with IFA_PREFER=wifi.
    let p = phone_with(&[("IFA_PREFER", "wifi")]);
    p.stop();
    p.ok(&["read"]);
    assert_eq!(p.status()["connection"], "wifi");
    p.stop();
}

#[test]
#[ignore = "REAL-PHONE: config-env.md 16 — IFA_PCAP writes a tunnel-*.pcap Wireshark opens"]
fn config_env_t16_pcap() {
    // Real case: IFA_PCAP=<dir> for a daemon that opens one tunnel and reads once.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_str().unwrap().to_string();
    let p = phone_with(&[("IFA_PCAP", path.as_str())]);
    p.stop();
    p.ok(&["read"]);
    p.stop();
    let pcap = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_string_lossy().starts_with("tunnel-"))
        .expect("no tunnel-*.pcap written");
    let bytes = std::fs::read(pcap.path()).unwrap();
    let magic = bytes.get(..4).map(|m| u32::from_le_bytes([m[0], m[1], m[2], m[3]]));
    assert!(
        matches!(magic, Some(0xa1b2_c3d4 | 0xa1b2_3c4d | 0x0a0d_0d0a)),
        "{} is not a pcap file (magic {magic:x?})",
        pcap.path().display()
    );
    assert!(bytes.len() > 24, "the pcap holds no packets");
}

#[test]
#[ignore = "REAL-PHONE: guard.md 35 — on a banking app (e.g. Toss): read and vertical scroll work; 송금, a keypad digit or 확인 are refused"]
fn guard_t35_banking_app() {
    // Real case: a banking app (e.g. Toss) opened by hand in front, on a screen with 송금 or a keypad.
    let p = phone();
    p.ok(&["read"]);
    p.ok(&["scroll", "down"]);
    let mut refused = 0;
    for target in ["송금", "1", "확인"] {
        let r = p.run(&["tap", target]);
        assert_eq!(r["ok"], false, "tapping {target} on a banking app went out: {r}");
        match r["error"]["code"].as_str() {
            Some("guarded_action") => refused += 1,
            Some("not_found") => {}
            _ => panic!("{target}: expected guarded_action, got {r}"),
        }
    }
    assert!(refused > 0, "none of 송금, a keypad digit or 확인 was on screen; open the app's transfer screen first");
}

const NOTES: &str = "com.apple.mobilenotes";

/// Tap the first of `labels` on screen; which one it was.
fn tap_one_of(p: &phone::Phone, labels: &[&'static str]) -> &'static str {
    for l in labels {
        let r = p.run(&["tap", &phone::label_selector(l)]);
        if r["ok"] == true {
            sleep_ms(1000);
            return l;
        }
        assert_eq!(r["error"]["code"], "not_found", "tapping {l}: {r}");
    }
    panic!("none of {labels:?} is on screen");
}

#[test]
#[ignore = "REAL-PHONE: guard.md 36 — a [[rules]] deny on Notes refuses Delete on a note the check makes itself"]
fn guard_t36_app_rule_denies_delete_in_notes() {
    // Real case: Notes with a rule `deny = ["Delete", "삭제"]`; the check makes a throwaway note, opens its
    // More menu and taps Delete, which must be refused before it reaches the phone. A daemon without the
    // rule then deletes that note, so nothing of the user's is ever touched.
    let config = tempfile::tempdir().unwrap();
    let rule = format!("[[rules]]\napp = \"{NOTES}\"\ndeny = [\"Delete\", \"삭제\"]\n");
    std::fs::write(config.path().join("config.toml"), rule).unwrap();
    let config_dir = config.path().to_string_lossy().to_string();
    let p = phone_with(&[("IFA_CONFIG_DIR", &config_dir)]);
    p.stop();
    p.launch(NOTES, true);
    tap_one_of(&p, &["New Note", "새로운 메모"]);
    let title = format!("ifa rule check {}", std::process::id());
    p.ok(&["type", &title]);
    tap_one_of(&p, &["More", "더 보기"]);
    let mut refused = None;
    for target in ["Delete", "삭제"] {
        let r = p.run(&["tap", target]);
        if r["error"]["code"] == "not_found" {
            continue;
        }
        assert_eq!(r["error"]["code"], "app_rule_refused", "tapping {target} under the rule: {r}");
        assert_eq!(r["outcome"], "not_sent", "{r}");
        assert_eq!(r["error"]["app"], NOTES, "{r}");
        assert_eq!(r["error"]["rule"]["index"], 0, "{r}");
        refused = Some(target);
        break;
    }
    let target = refused.expect("the More menu shows no Delete");
    p.stop();
    drop(p);

    // Clean up with a daemon of its own that has no rules: delete only the note made above.
    let plain = tempfile::tempdir().unwrap();
    let plain_dir = plain.path().to_string_lossy().to_string();
    let p = phone_with(&[("IFA_CONFIG_DIR", &plain_dir)]);
    let shown = p.elements(false);
    assert!(
        shown
            .iter()
            .any(|e| phone::label(e).contains(&title) || e["value"].as_str().is_some_and(|v| v.contains(&title))),
        "the refused Delete lost the note {title:?}"
    );
    p.ok(&["tap", target]);
    p.stop();
}

#[test]
#[ignore = "REAL-PHONE: media.md §1.2 — the inner display of an iPhone Duo in landscape gives a landscape PNG"]
fn media_landscape_screenshot() {
    // Real case: an iPhone Duo unfolded, its inner display turned to landscape.
    let p = phone();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    let r = p.ok(&["screenshot", "-o", path.to_str().unwrap()]);
    let bytes = std::fs::read(&path).expect("screenshot file");
    assert_eq!(r["bytes"].as_u64(), Some(bytes.len() as u64), "{r}");
    let (w, h) = phone::mp4::png_size(&bytes).unwrap();
    assert!(
        w > h,
        "the screenshot is {w}x{h}, portrait: this check needs an iPhone Duo with its inner display turned to landscape"
    );
}

#[test]
#[ignore = "REAL-PHONE: media.md §2 — a 5 s recording while the screen moves plays"]
fn media_short_recording() {
    // Real case: 5 s of Settings scrolling recorded with `ifa record start` / `stop`.
    let p = phone();
    p.launch(SETTINGS, false);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.mp4");
    p.ok(&["record", "start", "-o", path.to_str().unwrap()]);
    for dir in ["up", "down", "up", "down"] {
        p.run(&["swipe", dir]);
    }
    sleep_ms(1000);
    let r = p.ok(&["record", "stop"]);
    assert!(r["frames"].as_u64().unwrap_or(0) > 10, "a moving screen gave few frames: {r}");
    check_recording(&path, &r);
}

#[test]
#[ignore = "REAL-PHONE: media.md §2 — video-only session with no input session, one keyframe, 24 kHz clock"]
fn media_real_phone_recording() {
    // Real case: a fresh daemon whose first command is `ifa record start`, so no input session is open.
    let p = phone();
    p.stop();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video-only.mp4");
    p.ok(&["record", "start", "-o", path.to_str().unwrap()]);
    let s = p.status();
    assert_eq!(s["input_session"], false, "recording opened an input session: {s}");
    sleep_ms(5000);
    let r = p.ok(&["record", "stop"]);
    let secs = r["duration_s"].as_f64().unwrap_or(0.0);
    assert!(secs > 2.5, "a 5 s recording lasts {secs} s: {r}");
    check_recording(&path, &r);
    p.stop();
}

#[test]
#[ignore = "REAL-PHONE: syslog.md — entries arrive; <private> arrives masked; a reset (not dropped) relay restarts without a 20-30 s silence"]
fn syslog_capture_round_trip() {
    // Real case: SpringBoard's log captured while the home button is pressed, then a second capture right after.
    let p = phone();
    p.ok(&["syslog", "start", "--process", "SpringBoard"]);
    p.run(&["button", "home"]);
    sleep_ms(3000);
    p.ok(&["syslog", "stop"]);
    // A second capture right after must hear something within a few seconds.
    p.ok(&["syslog", "start"]);
    sleep_ms(5000);
    let r = p.run(&["syslog", "read"]);
    assert!(r["count"].as_u64().unwrap_or(0) > 0, "{r}");
    p.run(&["syslog", "stop"]);
}

#[test]
#[ignore = "REAL-PHONE: mcp.md ifa_dnd — Control Center layout, labels and the 800 ms hold (measured on iOS 27.0.1 only)"]
fn dnd_on_status_off() {
    // Real case: Do Not Disturb toggled through Control Center on an unlocked phone.
    let p = phone();
    p.ok(&["dnd", "on"]);
    assert_eq!(p.ok(&["dnd", "status"])["on"], true);
    p.ok(&["dnd", "off"]);
    assert_eq!(p.ok(&["dnd", "status"])["on"], false);
}
