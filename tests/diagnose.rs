//! `ifa diagnose` (device-protocol.md §17 and acceptance 24; cli.md §7.3).

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ifa::diagnose::{self, Options};
use plist::Value as P;
use serde_json::Value;

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    p
}

/// A PATH holding only the given fake tools (put back when the sandbox drops).
fn fake_path(s: &Sandbox, tools: &[(&str, &str)]) -> PathBuf {
    let bin = s.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (n, b) in tools {
        script(&bin, n, b);
    }
    s.set("PATH", &bin.display().to_string());
    bin
}

fn opts(out: &Path, command: &[&str]) -> Options {
    Options {
        output: Some(out.to_path_buf()),
        wifi: false,
        duration: 30,
        command_timeout: 120,
        command: command.iter().map(|s| s.to_string()).collect(),
        udid: None,
    }
}

fn report(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

const NO_DEVICE_JSON: &str = r#"{"ok":false,"outcome":"not_sent","error":{"code":"no_device","message":"no iPhone is connected"},"elapsed_ms":1}"#;

#[tokio::test]
async fn device_protocol_t24_no_device_with_reproduction() {
    let mux =
        fake_mux(Arc::new(|k, _, _| if k == "ListDevices" { Reply::Plist(list(vec![])) } else { number(2) }), None)
            .await;
    let s = Sandbox::with_env(&mux.addr);
    let exe = script(s.dir.path(), "fake-ifa", &format!("echo '{NO_DEVICE_JSON}'\nexit 1"));
    fake_path(&s, &[]);
    let out = s.dir.path().join("r.txt");
    let r = diagnose::run_with(opts(&out, &["read"]), &exe, std::future::pending()).await.unwrap();
    assert_eq!(r["interrupted"], false);
    assert_eq!(r["hint"], "Attach this file to your GitHub issue.");
    let rep = report(&out);
    assert_eq!(rep["schema_version"], 1);
    assert_eq!(rep["status"], "complete");
    assert_eq!(rep["selected_udid"], Value::Null);
    assert_eq!(rep["reproduction"]["exit_code"], 1);
    assert_eq!(rep["reproduction"]["result"]["error"]["code"], "no_device");
    assert_eq!(rep["reproduction"]["args"], serde_json::json!(["read"]));
    assert!(!rep["bonjour"]["error"].is_null());
    assert_eq!(rep["snapshots"][0]["selection"], "no_device");
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("could not be tested"));
    assert!(text.ends_with("}\n"));
    let pid_files = std::fs::read_dir(s.state())
        .map(|d| d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "pid")).count())
        .unwrap_or(0);
    assert_eq!(pid_files, 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test]
async fn device_protocol_t24_wifi_observation_with_a_disappearing_usb_phone() {
    let mux = fake_mux(
        Arc::new(|k, _, n| match k {
            "ListDevices" if n == 1 => Reply::Plist(list(vec![row(4, "PHONE-1", "USB", None)])),
            "ListDevices" => Reply::Plist(list(vec![])),
            "ReadPairRecord" => pair_record_reply(),
            "Connect" => Reply::Lockdown,
            _ => number(2),
        }),
        Some(Arc::new(|req: &plist::Dictionary| match req.get("Request").and_then(P::as_string) {
            Some("StartSession") => Some(dict(&[("EnableSessionSSL", false.into())])),
            Some("GetValue") => Some(match req.get("Key").and_then(P::as_string) {
                Some("EnableWifiConnections") => dict(&[("Value", false.into())]),
                _ => dict(&[("Value", "x".into())]),
            }),
            _ => Some(dict(&[("Error", "InvalidService".into())])),
        })),
    )
    .await;
    let s = Sandbox::with_env(&mux.addr);
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = target.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok(c) = target.accept().await {
            drop(c);
        }
    });
    let reached = format!("aa:bb can be reached at 127.0.0.1.:{port} (interface 0)");
    fake_path(
        &s,
        &[(
            "dns-sd",
            &format!(
                "if [ \"$1\" = \"-B\" ]; then echo 'Browsing'; echo '12:00:00.000  Add  2  6 local.  _apple-mobdev2._tcp.  aa:bb@Phone with spaces'; exec /bin/sleep 30; fi\necho '{reached}'"
            ),
        )],
    );
    let exe = script(s.dir.path(), "fake-ifa", "echo '{\"ok\":true}'");
    let out = s.dir.path().join("w.txt");
    let mut o = opts(&out, &["devices"]);
    o.wifi = true;
    o.duration = 2;
    diagnose::run_with(o, &exe, std::future::pending()).await.unwrap();
    let rep = report(&out);
    let base = &rep["snapshots"][0]["probes"][0];
    assert_eq!(base["values"]["EnableWifiConnections"], false, "{base}");
    assert_eq!(rep["snapshots"][1]["listing"]["devices"], serde_json::json!([]));
    assert_eq!(rep["snapshots"][0]["phase"], "before");
    assert_eq!(rep["snapshots"][1]["phase"], "after");
    assert_eq!(rep["snapshots"].as_array().unwrap().len(), 2);
    let timeline = rep["discovery_timeline"].as_array().unwrap();
    assert!(!timeline.is_empty());
    assert!(timeline.iter().all(|t| t["listing"]["devices"] == serde_json::json!([])));
    let inst = &rep["bonjour"]["instances"][0];
    assert_eq!(inst["name"], "aa:bb@Phone with spaces");
    assert_eq!(inst["tcp_probes"][0]["ok"], true, "{inst}");
    let findings = rep["findings"].to_string();
    assert!(findings.contains("EnableWifiConnections=false"));
    assert!(findings.contains("Verify their identity"));
    assert!(std::fs::read_to_string(&out).unwrap().contains("no cached Wi-Fi address"));
    assert!(rep["reproduction"]["args"].to_string().contains("PHONE-1"));
}

#[tokio::test]
async fn device_protocol_t24_malformed_listing_and_bad_config() {
    let mux = fake_mux(
        Arc::new(
            |k, _, _| if k == "ListDevices" { Reply::Plist(dict(&[("DeviceList", "bad".into())])) } else { number(2) },
        ),
        None,
    )
    .await;
    let s = Sandbox::with_env(&mux.addr);
    fake_path(&s, &[]);
    std::fs::create_dir_all(s.config()).unwrap();
    std::fs::write(s.config().join("config.toml"), "udid = 5").unwrap();
    let out = s.dir.path().join("m.txt");
    diagnose::run_with(opts(&out, &[]), Path::new("/nonexistent"), std::future::pending()).await.unwrap();
    let rep = report(&out);
    assert_eq!(rep["status"], "complete");
    assert!(rep["config"]["error"].is_string());
    assert_eq!(rep["snapshots"][0]["raw_usbmuxd"]["DeviceList"], "bad");
    assert_eq!(rep["snapshots"][0]["listing"]["ok"], false);
    assert!(rep["snapshots"][0]["listing"]["error"].as_str().unwrap().contains("usbmuxd.ListDevices"));
}

#[tokio::test]
async fn device_protocol_t24_unreachable_usbmuxd() {
    let s = Sandbox::with_env("127.0.0.1:0");
    fake_path(&s, &[]);
    let out = s.dir.path().join("u.txt");
    let r = diagnose::run_with(opts(&out, &[]), Path::new("/nonexistent"), std::future::pending()).await.unwrap();
    let rep = report(&out);
    assert!(rep["snapshots"][0]["listing"]["error"].as_str().unwrap().contains("usbmuxd.connect"));
    assert!(r["findings"].to_string().contains("usbmuxd could not be reached"));
}

#[tokio::test]
async fn device_protocol_t24_interrupt_existing_file_and_nesting() {
    let mux =
        fake_mux(Arc::new(|k, _, _| if k == "ListDevices" { Reply::Plist(list(vec![])) } else { number(2) }), None)
            .await;
    let s = Sandbox::with_env(&mux.addr);
    fake_path(&s, &[]);
    let out = s.dir.path().join("i.txt");
    let mut o = opts(&out, &[]);
    o.wifi = true;
    let started = Instant::now();
    let r = diagnose::run_with(o, Path::new("/nonexistent"), tokio::time::sleep(Duration::from_millis(1500)))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(r["interrupted"], true);
    let rep = report(&out);
    assert_eq!(rep["status"], "interrupted");
    assert!(rep["recent_events"].is_array());

    std::fs::write(&out, "keep me").unwrap();
    let f = diagnose::run_with(opts(&out, &[]), Path::new("/x"), std::future::pending()).await.unwrap_err();
    assert_eq!(f.code, "diagnostic_file");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "keep me");

    let nested = s.dir.path().join("n.txt");
    let f = diagnose::run_with(opts(&nested, &["--udid", "X", "diagnose"]), Path::new("/x"), std::future::pending())
        .await
        .unwrap_err();
    assert_eq!(f.code, "invalid_argument");
    assert!(f.message.contains("cannot be nested"));
    assert!(!nested.exists());
}

#[tokio::test]
async fn device_protocol_t24_captured_command_limits() {
    let dir = tempfile::tempdir().unwrap();
    let slow = script(dir.path(), "slow", "echo partial-out\necho partial-err >&2\n/bin/sleep 30");
    let started = Instant::now();
    let c = diagnose::run_captured(&slow.display().to_string(), &[], Duration::from_secs(1)).await;
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert!(c.timed_out);
    assert_eq!(c.stdout.trim(), "partial-out");
    assert_eq!(c.stderr.trim(), "partial-err");

    let big =
        script(dir.path(), "big", "/usr/bin/head -c 300000 /dev/zero | /usr/bin/tr '\\0' a\necho final-error\nexit 7");
    let c = diagnose::run_captured(&big.display().to_string(), &[], Duration::from_secs(20)).await;
    assert_eq!(c.exit_code, Some(7));
    assert!(c.stdout_truncated);
    assert!(c.stdout.trim_end().ends_with("final-error"));
    assert_eq!(c.stdout.len(), 256 * 1024);
    assert!(c.output_pipes_closed);
}
