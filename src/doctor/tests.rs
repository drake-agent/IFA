use super::*;
use crate::wireless::Report;

fn report(flags: [Option<bool>; 4], changed: &[&str], detail: &str) -> Report {
    let keys = ["SupportsWifi", "SupportsWifiSyncing", "EnableWifiConnections", "EnableWifiDebugging"];
    Report {
        supported: None,
        flags: keys.iter().zip(flags).map(|(k, v)| (k.to_string(), v)).collect(),
        changed: changed.iter().map(|s| s.to_string()).collect(),
        errors: vec![],
        detail: detail.into(),
    }
}

fn facts(connection: Option<&str>, listing: Result<(bool, bool), String>, r: Option<Report>) -> WifiFacts {
    WifiFacts { connection: connection.map(str::to_string), listing, report: r }
}

// device-protocol.md acceptance 17.
#[test]
fn the_wifi_check() {
    let c = wifi_check(&facts(Some("wifi"), Ok((false, false)), None), false);
    assert_eq!((c.status, c.auto_fixed, c.user_action.is_none(), c.required), (Status::Info, false, true, false));
    let d = c.detail.unwrap();
    assert!(d.contains("no usbmuxd Network entry") && d.contains("direct IP route selected"), "{d}");

    let off = report([Some(true), Some(true), Some(false), Some(false)], &[], "com.apple.mobile.wireless_lockdown: …");
    let c = wifi_check(&facts(Some("usb"), Ok((true, false)), Some(off)), false);
    assert_eq!((c.status, c.required), (Status::Warn, false));
    let a = c.user_action.unwrap();
    for want in [
        "EnableWifiConnections",
        "EnableWifiDebugging",
        "ifa setup --fix-wifi",
        "ifa doctor --fix-wifi",
        "Finder",
        "Connect via network",
    ] {
        assert!(a.contains(want), "{want} missing in {a}");
    }
    assert!(!a.contains("AP/") && !a.contains("mDNS"));

    let on = report([Some(true), Some(true), Some(true), Some(true)], &[], "x");
    let a = wifi_check(&facts(Some("usb"), Ok((true, false)), Some(on)), false).user_action.unwrap();
    assert!(a.contains("AP/") && a.contains("_apple-mobdev2._tcp.local."));

    let c = wifi_check(&facts(Some("usb"), Err("usbmuxd ListDevices timed out after 3 s".into()), None), false);
    assert_eq!(c.status, Status::Warn);
    assert!(c.detail.unwrap().contains("ListDevices timed out"));
    assert!(!c.user_action.unwrap().contains("AP/"));

    let unknown = report(
        [Some(true), Some(true), Some(true), None],
        &[],
        "com.apple.mobile.wireless_lockdown: SupportsWifi=true; SupportsWifiSyncing=true; EnableWifiConnections=true; EnableWifiDebugging=unknown",
    );
    assert!(
        wifi_check(&facts(Some("usb"), Ok((true, false)), Some(unknown)), false)
            .detail
            .unwrap()
            .contains("EnableWifiDebugging=unknown")
    );

    let fixed = || {
        report(
            [Some(true), Some(true), Some(true), Some(true)],
            &["EnableWifiDebugging"],
            "EnableWifiDebugging=true; enabled and read back: EnableWifiDebugging",
        )
    };
    let c = wifi_check(&facts(Some("usb"), Ok((true, false)), Some(fixed())), false);
    assert_eq!((c.status, c.auto_fixed), (Status::Warn, true));
    let c = wifi_check(&facts(Some("usb"), Ok((true, true)), Some(fixed())), false);
    assert_eq!((c.status, c.auto_fixed), (Status::Ok, true));
    let d = c.detail.unwrap();
    assert!(
        d.contains("reachable over Wi-Fi as well as USB") && d.contains("enabled and read back: EnableWifiDebugging")
    );

    let unsupported = report([Some(false), Some(false), Some(false), Some(false)], &[], "x");
    let a = wifi_check(&facts(Some("usb"), Ok((true, false)), Some(unsupported)), false).user_action.unwrap();
    assert!(a.starts_with("The device reports SupportsWifi=false"));

    let c = wifi_check(&facts(None, Ok((false, false)), None), false);
    assert_eq!((c.status, c.detail.as_deref()), (Status::Skipped, Some("phone not reachable")));
}

fn launched(foreground: bool) -> Option<Result<Launched, String>> {
    Some(Ok(Launched { foreground, pid: Some(77) }))
}

fn unlock_text(checks: &[Check]) -> bool {
    checks.iter().any(|c| {
        let s = format!("{:?}{:?}", c.user_action, c.detail);
        s.contains("Unlock") || s.contains("잠금을 풀")
    })
}

fn get<'a>(checks: &'a [Check], name: &str) -> &'a Check {
    checks.iter().find(|c| c.check == name).unwrap()
}

// device-protocol.md acceptance 18.
#[test]
fn lock_logic() {
    for locked in [Some(false), None] {
        for ko in [false, true] {
            let f = LockFacts {
                locked,
                ddi_ok: true,
                launch: launched(false),
                reading: Some(Err("no accessibility tree within 14000 ms".into())),
            };
            let (checks, tree_ok) = lock_checks(&f, ko);
            assert!(!tree_ok);
            assert_eq!(get(&checks, "accessibility_tree").status, Status::Fail);
            assert!(!unlock_text(&checks), "{checks:?}");
            let unlocked = get(&checks, "screen_unlocked");
            if locked == Some(false) {
                assert_eq!((unlocked.status, unlocked.detail.as_deref()), (Status::Ok, Some("lockdown: not locked")));
            } else {
                assert_ne!(unlocked.status, Status::Fail);
            }
        }
    }

    let f = LockFacts { locked: Some(true), ddi_ok: true, launch: None, reading: None };
    let (checks, _) = lock_checks(&f, false);
    assert_eq!(checks.len(), 1);
    assert_eq!((checks[0].check, checks[0].status), ("screen_unlocked", Status::Fail));
    assert!(checks[0].user_action.is_some());

    let other = Some(Ok(Seen { pids: vec![12], elements: 30 }));
    let f = LockFacts { locked: Some(false), ddi_ok: true, launch: launched(false), reading: other };
    let (checks, _) = lock_checks(&f, false);
    let s = get(&checks, "settings_in_front");
    assert_eq!(
        (s.status, s.detail.as_deref()),
        (Status::Fail, Some("Settings was launched but another screen is in front"))
    );

    let after = Some(Ok(Seen { pids: vec![77], elements: 30 }));
    let f = LockFacts { locked: None, ddi_ok: true, launch: launched(false), reading: after };
    let (checks, tree_ok) = lock_checks(&f, false);
    assert!(tree_ok);
    assert!(checks.iter().all(|c| c.status == Status::Ok), "{checks:?}");
    assert_eq!(
        get(&checks, "screen_unlocked").detail.as_deref(),
        Some("lockdown did not say; Settings came to the front")
    );
    assert_eq!(get(&checks, "accessibility_tree").detail.as_deref(), Some("30 elements"));

    let f = LockFacts {
        locked: Some(false),
        ddi_ok: true,
        launch: launched(true),
        reading: Some(Ok(Seen { pids: vec![], elements: 9 })),
    };
    assert!(lock_checks(&f, false).0.iter().all(|c| c.status == Status::Ok));

    let f = LockFacts { locked: Some(false), ddi_ok: false, launch: None, reading: None };
    let (checks, _) = lock_checks(&f, false);
    assert_eq!(get(&checks, "screen_unlocked").detail.as_deref(), Some("developer services unavailable"));

    let f = LockFacts {
        locked: Some(false),
        ddi_ok: true,
        launch: Some(Err("launch_failed".into())),
        reading: Some(Ok(Seen { pids: vec![], elements: 3 })),
    };
    let (checks, _) = lock_checks(&f, false);
    assert_eq!(get(&checks, "settings_in_front").status, Status::Fail);
}

#[test]
fn checks_and_the_result() {
    let checks = vec![
        pairing_check(&Ok(()), false),
        ddi_check(&Ddi::Ready { installed: Some("Xcode".into()) }, false),
        ddi_check(
            &Ddi::Missing {
                services: vec!["a".into()],
                error: Some("cryptex install failed: x; image mounter: y".into()),
            },
            false,
        ),
        developer_mode_check(&DevMode::Off { revealed: true }, false),
        auto_lock_check(false),
    ];
    assert_eq!(checks[1].detail.as_deref(), Some("installed the developer disk image (Xcode)"));
    assert!(checks[1].auto_fixed);
    assert_eq!(checks[2].detail.as_deref(), Some("missing services: a; cryptex install failed: x; image mounter: y"));
    assert_eq!(checks[3].detail.as_deref(), Some("the Developer Mode switch was made visible in Settings"));
    let r = result("U", Some("usb"), &checks);
    assert_eq!(r["ready"], false);
    assert_eq!(r["failing"], json!(["developer_disk_image", "developer_mode"]));
    let first = &r["checks"][0];
    assert_eq!(first, &json!({"check": "pairing", "status": "ok", "required": true, "auto_fixed": false}));
    assert_eq!(r["checks"][4]["status"], "info");
}

#[test]
fn the_app_rules_check_lists_and_warns() {
    let compile = |t: &str| crate::rules::Rules::compile(&crate::config::Config::parse(t).unwrap().rules);
    let c = rules_check(&compile(""), false);
    assert_eq!((c.check, c.status, c.required), ("app_rules", Status::Info, false));
    let c = rules_check(&compile("[[rules]]\napp = \"test.fixture.notes\"\ndeny = [\"Delete\"]"), false);
    assert_eq!(c.status, Status::Info);
    let d = c.detail.unwrap();
    assert!(d.starts_with("1 rule(s)") && d.contains("test.fixture.notes") && d.contains("Delete"), "{d}");
    let c = rules_check(
        &compile("[[rules]]\napp = \"a\"\ndeny = [\"\", \"Delete\"]\n[[rules]]\napp = \"*\"\ndeny = []"),
        false,
    );
    assert_eq!(c.status, Status::Warn);
    let a = c.user_action.unwrap();
    assert!(a.contains("rule 0: an empty word in deny never matches"), "{a}");
    assert!(a.contains("rule 1: it has no deny entry that can match"), "{a}");
    assert!(!a.contains("rule 0: it has"), "{a}");
    let c = rules_check(&compile("[[rules]]\napp = \"a\"\ndeny = [{ label_regex = \"(\" }]"), false);
    assert_eq!(c.status, Status::Fail);
    let human = crate::human::doctor_text(
        &json!({"ok": true, "checks": [rules_check(&compile("[[rules]]\napp = \"a\"\nmode = \"read-only\""), false).to_json()]}),
    );
    assert!(human.contains("app_rules") && human.contains("read-only"), "{human}");
}

#[tokio::test]
async fn touch_test_propagates_unknown_and_mid_test_pause() {
    use std::sync::Arc;

    use crate::codes;
    use crate::config::Config;
    use crate::device::fake::Fake;
    use crate::device::pause::PauseWatch;
    use crate::device::session::Session;
    use crate::model::tree::{AppInfo, Element, Rect, Screen};
    use crate::reply::Outcome;

    let screen = |label: &str| Screen {
        width: 390.0,
        height: 844.0,
        apps: vec![AppInfo { pid: 1, name: Some("Settings".into()), bundle_id: Some("com.apple.Preferences".into()) }],
        elements: vec![
            Element {
                role: "StaticText".into(),
                label: Some(label.into()),
                frame: Some(Rect { x: 20.0, y: 120.0, w: 200.0, h: 30.0 }),
                ..Default::default()
            },
            Element {
                role: "Button".into(),
                label: Some("General".into()),
                frame: Some(Rect { x: 20.0, y: 180.0, w: 200.0, h: 44.0 }),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // 1. Lost touch response (Outcome::Unknown) must propagate as Err(Unknown), never Ok(Fail).
    let fake = Fake::new();
    let s0 = screen("Top");
    fake.with(|s| {
        s.current = Some(s0.clone());
        s.fail_gesture = Some(Fail::unknown(codes::INPUT_FAILED, "lost touch response"));
    });
    let cfg = Arc::new(Config::default());
    let mut ctx = Ctx::new("PHONE-DOC".into(), cfg.clone(), Session::new(fake.link(), cfg.clone()));
    let err = touch_test(&mut ctx, &s0, false).await.unwrap_err();
    assert_eq!(err.outcome, Outcome::Unknown);

    // 2. Global pause written right after first scroll must abort second scroll with paused_for_human + Unknown.
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("state.json");
    std::fs::write(&state_path, r#"{"paused":{}}"#).unwrap();

    let fake2 = Fake::new();
    let s1 = screen("Scrolled");
    fake2.with(|s| {
        s.current = Some(s0.clone());
        s.on_input.push_back(Some(s1));
        s.read_cost = Duration::from_millis(80);
    });
    let mut session2 = Session::new(fake2.link(), cfg.clone());
    session2.set_pause(Some(PauseWatch::new("PHONE-DOC", vec![state_path.clone()])));
    let mut ctx2 = Ctx::new("PHONE-DOC".into(), cfg, session2);

    let writer_path = state_path.clone();
    let watch_fake = fake2.clone();
    let writer = tokio::spawn(async move {
        while watch_fake.with(|s| s.gestures.is_empty()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::write(&writer_path, r#"{"paused":{"default":{"paused":true,"reason":"Human takeover"}}}"#).unwrap();
    });
    let err2 = touch_test(&mut ctx2, &s0, false).await.unwrap_err();
    writer.await.unwrap();
    assert_eq!(err2.code, codes::PAUSED_FOR_HUMAN);
    assert_eq!(err2.outcome, Outcome::Unknown);
    assert_eq!(fake2.with(|s| s.gestures.len()), 1, "second scroll must not run after pause");
}
