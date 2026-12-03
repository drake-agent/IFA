//! Reading the screen on a real iPhone: speed, identifiers, unasked dumps,
//! the axauditd restart and the list stride. All are ignored; run them with
//! a phone attached (see REAL-PHONE.md):
//!
//!     IFA_REAL_UDID=<udid> cargo test --test real_phone_reading -- --ignored --test-threads=1

mod phone;

use idevice::ReadWrite;
use idevice::core_device::AppServiceClient;
use ifa::device::phone::tunnel::{self, Tunnel};
use phone::{CALCULATOR, SETTINGS, SIGCONT, SIGSTOP, calculator_value, label, phone, phone_with, sleep_ms};
use serde_json::Value;

#[test]
#[ignore = "REAL-PHONE: accessibility.md 16 — `ifa read` on Settings answers within about 1-2 s; `ifa read --full` includes identifiers; a reading after Calculator keys shows them (unasked dumps, when the phone sends them, are not taken as answers)"]
fn accessibility_t16_real_phone_reading() {
    // Real case: `ifa read` on the Settings top list, then Calculator keys tapped with the daemon tracing (IFA_TRACE=1).
    let p = phone_with(&[("IFA_TRACE", "1")]);
    p.stop();
    p.launch(SETTINGS, true);
    p.ok(&["read"]);
    sleep_ms(1500);
    let r = p.ok(&["read"]);
    let ms = r["elapsed_ms"].as_u64().expect("elapsed_ms");
    assert!(ms <= 2500, "`ifa read` on Settings took {ms} ms; expected about 1-2 s");
    assert!(r["count"].as_u64().unwrap_or(0) > 5, "Settings read with few elements: {r}");

    let full = p.ok(&["read", "--full"]);
    assert_eq!(full["pass"], "full", "{full}");
    let with_ids = full["elements"].as_array().unwrap().iter().filter(|e| e.get("identifier").is_some()).count();
    assert!(with_ids > 0, "`ifa read --full` on Settings has no identifiers");

    p.launch(CALCULATOR, true);
    p.ok(&["tap", "7"]);
    p.ok(&["read"]);
    let mark = p.log_mark();
    for key in ["1", "2", "3"] {
        p.ok(&["tap", key, "--no-wait"]);
    }
    sleep_ms(3000);
    let log = p.log_since(mark);
    let dumps = log.lines().filter(|l| l.contains("first pass")).count();
    let unasked = log.lines().filter(|l| l.contains("first pass") && l.ends_with("unasked")).count();
    let asked = log.lines().filter(|l| l.contains("accessibility request") || l.contains("asking again")).count();
    if unasked == 0 && dumps <= asked {
        // iOS 27.2 sent none; then the check is that no stale dump is taken as the screen.
        eprintln!("note: Calculator sent no unasked dump for 3 keys ({dumps} dumps for {asked} requests)");
    }
    let shown = calculator_value(&p.elements(true));
    assert_eq!(shown.as_deref(), Some("7123"), "after keys 7, 1, 2, 3 the reading shows {shown:?}; daemon log:\n{log}");
    p.stop();
}

type Apps = AppServiceClient<Box<dyn ReadWrite>>;

/// The pid of the phone's `axauditd`.
async fn axauditd(apps: &mut Apps) -> u32 {
    let procs = apps.list_processes().await.expect("list the phone's processes");
    procs
        .iter()
        .find(|p| p.executable_url.as_ref().is_some_and(|u| u.relative.trim_end_matches('/').ends_with("/axauditd")))
        .map(|p| p.pid)
        .expect("axauditd is not among the phone's processes")
}

/// Run a blocking `ifa` call off the runtime that carries the test's tunnel.
async fn call(p: &phone::Phone, args: &[&str]) -> Value {
    let (p, args) = (p.clone(), args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
    tokio::task::spawn_blocking(move || p.run(&args.iter().map(String::as_str).collect::<Vec<_>>()))
        .await
        .expect("ifa call")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "REAL-PHONE: accessibility.md 17 — with axauditd silent, one reading ends it and the next succeeds; a second stall within 2 minutes reports ax_restart_skipped \"it was ended less than 2 minutes ago\""]
async fn accessibility_t17_real_phone_restart() {
    // Real case: the phone's axauditd frozen with SIGSTOP (it stays alive but answers nothing) while Settings is in front.
    let p = phone();
    p.stop();
    p.launch(SETTINGS, false);
    let r = call(&p, &["read"]).await;
    assert_eq!(r["ok"], true, "{r}");
    let before = p.status()["ax_restarts"].as_i64().expect("ax_restarts");

    let t = Tunnel::open(&p.udid).await.unwrap_or_else(|e| panic!("a second tunnel to the phone: {e}"));
    let mut apps: Apps = tunnel::client(&t, "com.apple.coredevice.appservice").await.expect("app service");

    let first = axauditd(&mut apps).await;
    apps.send_signal(first, SIGSTOP).await.expect("stop axauditd");
    let one = call(&p, &["read"]).await;
    let restarts = p.status()["ax_restarts"].as_i64().unwrap();
    let next = call(&p, &["read"]).await;
    let _ = apps.send_signal(first, SIGCONT).await;
    assert_eq!(restarts, before + 1, "a silent axauditd was not ended once (first read: {one})");
    assert_eq!(next["ok"], true, "the reading after the restart failed: {next}");

    let second = axauditd(&mut apps).await;
    assert_ne!(second, first, "axauditd still has the old pid {first}");
    apps.send_signal(second, SIGSTOP).await.expect("stop the new axauditd");
    let stalled = call(&p, &["read"]).await;
    let _ = apps.send_signal(second, SIGCONT).await;
    assert_eq!(stalled["ok"], false, "{stalled}");
    assert_eq!(stalled["error"]["code"], "ax_timeout", "{stalled}");
    assert_eq!(stalled["ax_restart_skipped"], "it was ended less than 2 minutes ago", "{stalled}");
    assert_eq!(p.status()["ax_restarts"].as_i64().unwrap(), before + 1, "axauditd was ended twice within 2 minutes");
    let after = call(&p, &["read"]).await;
    assert_eq!(after["ok"], true, "reading after axauditd resumed: {after}");
    t.close().await;
    p.stop();
}

/// Labels of the on-screen buttons of a reading, top to bottom.
fn buttons(elements: &[Value]) -> Vec<String> {
    elements
        .iter()
        .filter(|e| e["role"] == "button" && e["on_screen"] == true && !label(e).is_empty())
        .map(|e| label(e).to_string())
        .collect()
}

#[test]
#[ignore = "REAL-PHONE: scripting.md §6.3 — the read_list stride constants on the iOS Settings list (no row skipped)"]
fn scripting_s6_3_stride_on_phone() {
    // Real case: the Settings top list walked one scroll step at a time, then read again with `readList` from the top.
    let p = phone();
    p.launch(SETTINGS, true);
    let mut walked: Vec<String> = Vec::new();
    for _ in 0..40 {
        for b in buttons(&p.elements(false)) {
            if !walked.contains(&b) {
                walked.push(b);
            }
        }
        if p.ok(&["scroll", "down"])["screen_changed"] != true {
            break;
        }
    }
    assert!(walked.len() > 15, "the Settings list has only {} rows: {walked:?}", walked.len());

    p.launch(SETTINGS, true);
    let dir = tempfile::tempdir().unwrap();
    let js = dir.path().join("stride.js");
    std::fs::write(&js, "return readList({row: \"role=button\", max_scrolls: 40, limit: 500});\n").unwrap();
    let r = p.ok(&["script", js.to_str().unwrap()]);
    let out = &r["outputs"];
    assert_eq!(out["ended"], "end_of_list", "{out}");
    let rows: Vec<String> =
        out["rows"].as_array().expect("rows").iter().filter_map(|r| r["label"].as_str().map(String::from)).collect();
    let missing: Vec<&String> = walked.iter().filter(|w| !rows.contains(w)).collect();
    assert!(missing.is_empty(), "readList skipped rows {missing:?} (stride too long); read {rows:?}");
    let mut repeated: Vec<&String> = rows.iter().filter(|r| rows.iter().filter(|x| x == r).count() > 1).collect();
    repeated.dedup();
    assert!(repeated.is_empty(), "readList repeated rows {repeated:?}");
}
