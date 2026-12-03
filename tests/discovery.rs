//! Discovery, routes, connect, devices, heartbeat, wireless flags and phone
//! selection (device-protocol.md §2–4, §13; cli.md §5, §7.1; config-env.md 9;
//! guard.md 27).

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use common::*;
use ifa::addr::{self, WifiAddr};
use ifa::connect::{self, Probe};
use ifa::reply::Fail;
use ifa::route::{self, Identity};
use plist::{Dictionary, Value as P};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn empty_list() -> Handler {
    Arc::new(|kind, _, _| match kind {
        "ListDevices" => Reply::Plist(list(vec![])),
        _ => number(2),
    })
}

#[tokio::test]
async fn device_protocol_t1_header_lengths_over_the_wire() {
    for len in [0u32, 15, 16 * 1024 * 1024 + 1] {
        let mut h = vec![0u8; 16];
        h[0..4].copy_from_slice(&len.to_le_bytes());
        h[4] = 1;
        h[8] = 8;
        let hb = h.clone();
        let mux = fake_mux(Arc::new(move |_, _, _| Reply::Raw(hb.clone())), None).await;
        let _s = Sandbox::with_env(&mux.addr);
        let started = std::time::Instant::now();
        let e = ifa::usbmux::list_devices().await.unwrap_err();
        assert_eq!(e, format!("usbmuxd.ListDevices: invalid ListDevices frame length {len}"));
        assert!(started.elapsed() < Duration::from_secs(2), "no body was waited for");
    }
}

#[tokio::test]
async fn device_protocol_t7_devices_with_a_saved_address() {
    let mux = fake_mux(empty_list(), None).await;
    let s = Sandbox::with_env(&mux.addr);
    addr::save("TEST-PHONE", &WifiAddr::parse("192.0.2.1").unwrap()).unwrap();
    addr::save("OTHER", &WifiAddr::parse("192.0.2.9").unwrap()).unwrap();
    let r = ifa::devices::run(Some("TEST-PHONE".into())).await.unwrap();
    assert_eq!(r["count"], 1);
    let e = &r["devices"][0];
    assert_eq!(e["source"], "cached_wifi_address");
    assert_eq!(e["listed_by_usbmuxd"], false);
    assert_eq!(e["ready"], false);
    assert_eq!(e["paired"], false);
    assert_eq!(e["state"], "not paired");
    assert_eq!(e["ip"], "192.0.2.1");
    let r = ifa::devices::run(None).await.unwrap();
    assert_eq!(r["count"], 0);
    assert_eq!(r["selected"], serde_json::Value::Null);
    drop(s);
}

#[tokio::test]
async fn device_protocol_t8_bad_listing_falls_back_to_saved_address() {
    let mux = fake_mux(
        Arc::new(|kind, _, _| match kind {
            "ListDevices" => Reply::Plist(dict(&[("Number", P::Integer(1.into()))])),
            _ => number(2),
        }),
        None,
    )
    .await;
    let s = Sandbox::with_env(&mux.addr);
    addr::save("TEST-PHONE", &WifiAddr::parse("192.0.2.1").unwrap()).unwrap();
    let before = std::fs::read(s.state().join("TEST-PHONE.addr")).unwrap();
    let r = ifa::devices::run(Some("TEST-PHONE".into())).await.unwrap();
    assert_eq!(r["count"], 1);
    assert!(r["discovery_error"].as_str().unwrap().contains("DeviceList"));
    let e = route::open("TEST-PHONE").await.err().unwrap();
    assert!(e.contains("pairing record"), "{e}");
    assert!(e.starts_with("discovery unavailable: "), "{e}");
    assert!(mux.seen().contains(&"ReadPairRecord".to_string()));
    assert!(!mux.seen().contains(&"Connect".to_string()));
    assert_eq!(std::fs::read(s.state().join("TEST-PHONE.addr")).unwrap(), before);
}

struct FakeProbe(Result<Identity, Fail>);

#[async_trait]
impl Probe for FakeProbe {
    async fn identify(&self, _udid: &str, _addr: &WifiAddr) -> Result<Identity, Fail> {
        self.0.clone()
    }
}

fn ident(udid: &str) -> Identity {
    Identity { udid: udid.into(), ios_version: Some("27.1".into()), model: Some("iPhone18,1".into()) }
}

#[tokio::test]
async fn device_protocol_t9_connect_keeps_the_old_address_on_failure() {
    let mux = fake_mux(empty_list(), None).await;
    let s = Sandbox::with_env(&mux.addr);
    let file = s.state().join("TEST-PHONE.addr");
    addr::save("TEST-PHONE", &WifiAddr::parse("192.0.2.1").unwrap()).unwrap();

    let f = connect::run("TEST-PHONE", "192.0.2.2").await.unwrap_err();
    assert_eq!(f.code, "not_paired");
    assert_eq!(f.outcome.as_str(), "not_sent");
    assert!(f.message.starts_with("cannot get this phone's pairing record: "), "{}", f.message);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "192.0.2.1");

    for fail in [
        Fail::not_sent("wifi_session_failed", "cannot start a paired Wi-Fi session: x"),
        Fail::not_sent("wifi_identity_unavailable", "the paired session did not return a device UDID"),
    ] {
        let f = connect::run_with("TEST-PHONE", "192.0.2.2", &FakeProbe(Err(fail.clone()))).await.unwrap_err();
        assert_eq!(f.code, fail.code);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "192.0.2.1");
    }
    let f = connect::run_with("TEST-PHONE", "192.0.2.2", &FakeProbe(Ok(ident("ANOTHER")))).await.unwrap_err();
    assert_eq!(f.code, "wifi_device_mismatch");
    assert_eq!(f.message, "the address belongs to a different iPhone");
    assert_eq!(f.extra["expected_udid"], "TEST-PHONE");
    assert_eq!(f.extra["observed_udid"], "ANOTHER");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "192.0.2.1");

    let ok = connect::run_with("TEST-PHONE", "192.0.2.2", &FakeProbe(Ok(ident("test-phone")))).await.unwrap();
    assert_eq!(ok["source"], "direct_ip");
    assert_eq!(ok["ip"], "192.0.2.2");
    assert_eq!(ok["address_saved"], true);
    assert_eq!(ok["ios_version"], "27.1");
    assert!(ok.get("daemon_stopped").is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "192.0.2.2");
    let names: Vec<_> = std::fs::read_dir(s.state())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("TEST-PHONE"))
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");

    // guard.md 27 / config-env.md 8: the saved address is private.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(s.state()).unwrap().permissions().mode() & 0o777, 0o700);
    }
}

#[tokio::test]
async fn device_protocol_t9_config_env_t9_invalid_udid_and_unwritable_file() {
    let mux = fake_mux(empty_list(), None).await;
    let s = Sandbox::with_env(&mux.addr);
    let f = connect::run_with("../escape", "192.0.2.2", &FakeProbe(Ok(ident("x")))).await.unwrap_err();
    assert_eq!(f.code, "invalid_argument");
    assert_eq!(f.message, "UDID must contain only ASCII letters, digits and hyphens");
    assert!(!s.state().exists());

    let f = connect::run_with("TEST-PHONE", "fe80::1", &FakeProbe(Ok(ident("TEST-PHONE")))).await.unwrap_err();
    assert_eq!(f.message, "a link-local IPv6 address needs a numeric interface, e.g. fe80::1%12");

    std::fs::create_dir_all(s.state().join("TEST-PHONE.addr")).unwrap();
    std::fs::write(s.state().join("TEST-PHONE.addr").join("keep"), "x").unwrap();
    let f = connect::run_with("TEST-PHONE", "192.0.2.2", &FakeProbe(Ok(ident("TEST-PHONE")))).await.unwrap_err();
    assert_eq!(f.code, "connection_save_failed");
    assert!(f.message.starts_with("cannot save the verified address: "));
    assert_eq!(std::fs::read_to_string(s.state().join("TEST-PHONE.addr").join("keep")).unwrap(), "x");
    let names: Vec<_> = std::fs::read_dir(s.state())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("TEST-PHONE"))
        .collect();
    assert_eq!(names.len(), 1, "no temp file left: {names:?}");
}

#[tokio::test]
async fn device_protocol_t10_network_row_never_uses_connect() {
    let mux = fake_mux(
        Arc::new(|kind, _, _| match kind {
            "ListDevices" => Reply::Plist(list(vec![row(5, "PHONE", "Network", Some(v4([192, 0, 2, 1])))])),
            _ => number(2),
        }),
        None,
    )
    .await;
    let s = Sandbox::with_env(&mux.addr);
    assert!(route::open("PHONE").await.is_err());
    let seen = mux.seen();
    assert!(seen.contains(&"ReadPairRecord".to_string()), "{seen:?}");
    assert!(!seen.contains(&"Connect".to_string()), "{seen:?}");
    assert!(!s.state().join("PHONE.addr").exists());
}

#[tokio::test]
async fn device_protocol_t11_usb_first_unless_prefer_wifi() {
    let handler: Handler = Arc::new(|kind, _, _| match kind {
        "ListDevices" => Reply::Plist(list(vec![row(3, "PHONE", "USB", None)])),
        "Connect" => number(3),
        _ => number(2),
    });
    for (prefer, first) in [(None, "Connect"), (Some("WiFi"), "ReadPairRecord")] {
        let mux = fake_mux(handler.clone(), None).await;
        let s = Sandbox::with_env(&mux.addr);
        if let Some(p) = prefer {
            s.set("IFA_PREFER", p);
        }
        addr::save("PHONE", &WifiAddr::parse("192.0.2.1").unwrap()).unwrap();
        let e = route::open("PHONE").await.err().unwrap();
        assert!(e.contains("USB: ") && e.contains("TCP 192.0.2.1 (cached_wifi_address)"), "{e}");
        let seen: Vec<String> = mux.seen().into_iter().filter(|k| k == "Connect" || k == "ReadPairRecord").collect();
        assert_eq!(seen[0], first, "{seen:?}");
        assert_eq!(seen.len(), 2, "{seen:?}");
    }
}

#[tokio::test]
async fn cli_t12_phone_selection() {
    let mux = fake_mux(empty_list(), None).await;
    let s = Sandbox::with_env(&mux.addr);
    let f = ifa::usbmux::select_phone(None).await.unwrap_err();
    assert_eq!((f.code.as_str(), f.message.as_str()), ("no_device", "no iPhone is connected"));
    assert!(f.hint.unwrap().contains("ifa setup"));
    assert_eq!(ifa::usbmux::select_phone(Some("X")).await.unwrap(), "X");
    s.set("IFA_UDID", "Y");
    assert_eq!(ifa::usbmux::select_phone(Some("")).await.unwrap(), "Y");
    drop(s);

    let two = fake_mux(
        Arc::new(|kind, _, _| match kind {
            "ListDevices" => Reply::Plist(list(vec![
                row(1, "A", "USB", None),
                row(2, "A", "Network", Some(v4([192, 0, 2, 1]))),
                row(3, "B", "Network", Some(v4([192, 0, 2, 2]))),
            ])),
            _ => number(2),
        }),
        None,
    )
    .await;
    let s = Sandbox::with_env(&two.addr);
    let f = ifa::usbmux::select_phone(None).await.unwrap_err();
    assert_eq!(f.code, "multiple_devices");
    assert_eq!(f.message, "2 iPhones are connected");
    assert_eq!(
        f.extra["devices"],
        serde_json::json!([{"udid": "A", "connection": "usb"}, {"udid": "B", "connection": "wifi"}])
    );
    std::fs::create_dir_all(s.config()).unwrap();
    std::fs::write(s.config().join("config.toml"), "udid = 5").unwrap();
    let f = ifa::usbmux::select_phone(None).await.unwrap_err();
    assert_eq!(f.code, "config_invalid");
    assert!(f.message.starts_with(&s.config().join("config.toml").display().to_string()));
    drop(s);

    let s = Sandbox::with_env("127.0.0.1:1");
    let f = ifa::usbmux::select_phone(None).await.unwrap_err();
    assert_eq!(f.code, "usbmuxd_unreachable");
    assert!(f.message.contains("usbmuxd.connect"), "{}", f.message);
    drop(s);
}

// ------------------------------------------------------------ identity check

#[derive(Debug)]
struct LoopbackProvider(u16, idevice::pairing_file::PairingFile);

impl idevice::provider::IdeviceProvider for LoopbackProvider {
    fn connect(
        &self,
        _port: u16,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<idevice::Idevice, idevice::IdeviceError>> + Send>>
    {
        let port = self.0;
        Box::pin(async move {
            let s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
            Ok(idevice::Idevice::new(Box::new(s), "ifa"))
        })
    }
    fn label(&self) -> &str {
        "ifa"
    }
    fn get_pairing_file(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<idevice::pairing_file::PairingFile, idevice::IdeviceError>> + Send>,
    > {
        let p = self.1.clone();
        Box::pin(async move { Ok(p) })
    }
}

#[tokio::test]
async fn device_protocol_t9_identity_check_failures() {
    let pf = idevice::pairing_file::PairingFile::from_bytes(&fake_pair_record()).unwrap();
    // Nothing listening.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let f =
        route::identity_with_provider(&LoopbackProvider(port, pf.clone()), Duration::from_secs(5)).await.unwrap_err();
    assert_eq!(f.code, "wifi_connect_failed");
    assert!(f.message.starts_with("cannot reach the iPhone's lockdown service: "));

    // A lockdown that refuses the session.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            let h: LockdownHandler = Arc::new(|req: &Dictionary| match req.get("Request").and_then(P::as_string) {
                Some("StartSession") => Some(dict(&[("EnableSessionSSL", false.into())])),
                Some("GetValue") => Some(dict(&[("Value", "27.1".into())])),
                _ => None,
            });
            tokio::spawn(serve_lockdown(s, h));
        }
    });
    let f =
        route::identity_with_provider(&LoopbackProvider(port, pf.clone()), Duration::from_secs(5)).await.unwrap_err();
    assert_eq!(f.code, "wifi_session_failed");
    assert!(f.message.starts_with("cannot start a paired Wi-Fi session: "), "{}", f.message);

    // A lockdown that never answers: the whole check is bounded.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut keep = Vec::new();
        while let Ok((s, _)) = l.accept().await {
            keep.push(s);
        }
    });
    let f = route::identity_with_provider(&LoopbackProvider(port, pf), Duration::from_millis(300)).await.unwrap_err();
    assert_eq!((f.code.as_str(), f.message.as_str()), ("wifi_connect_failed", "direct Wi-Fi identity check timed out"));
}

// ------------------------------------------------------------ heartbeat

fn lockdown_frame(d: Dictionary) -> Vec<u8> {
    let mut xml = Vec::new();
    plist::to_writer_xml(&mut xml, &P::Dictionary(d)).unwrap();
    let mut out = (xml.len() as u32).to_be_bytes().to_vec();
    out.extend(xml);
    out
}

async fn read_frame(s: &mut tokio::io::DuplexStream) -> Option<Dictionary> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await.ok()?;
    let mut b = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut b).await.ok()?;
    plist::from_bytes(&b).ok()
}

fn heartbeat_pair() -> (idevice::heartbeat::HeartbeatClient, tokio::io::DuplexStream) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let client = idevice::heartbeat::HeartbeatClient::new(idevice::Idevice::new(Box::new(a), "ifa"));
    (client, b)
}

fn marco(i: u64) -> Vec<u8> {
    lockdown_frame(dict(&[("Command", "Marco".into()), ("Interval", P::Integer(i.into()))]))
}

#[tokio::test]
async fn device_protocol_t12_heartbeat_marco_polo_and_drop() {
    let (client, mut phone) = heartbeat_pair();
    phone.write_all(&marco(1)).await.unwrap();
    let started = tokio::spawn(async move { route::start_heartbeat(client, "PHONE").await });
    assert_eq!(read_frame(&mut phone).await.unwrap().get("Command").and_then(P::as_string), Some("Polo"));
    let (flag, _handle) = started.await.unwrap().unwrap();
    phone.write_all(&marco(1)).await.unwrap();
    assert_eq!(read_frame(&mut phone).await.unwrap().get("Command").and_then(P::as_string), Some("Polo"));
    assert!(!flag.load(Ordering::SeqCst));
    drop(flag);
    let mut b = [0u8; 1];
    let n = tokio::time::timeout(Duration::from_secs(2), phone.read(&mut b)).await.unwrap().unwrap();
    assert_eq!(n, 0, "the owner's drop closes the stream");
}

#[tokio::test]
async fn device_protocol_t12_heartbeat_silence_closes_after_grace() {
    let (client, _phone) = heartbeat_pair();
    let (flag, handle) = route::spawn_heartbeat(client, 1, "PHONE");
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert!(!flag.load(Ordering::SeqCst));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(flag.load(Ordering::SeqCst), "closed after interval + 5 s");
    handle.await.unwrap();
}

#[tokio::test]
async fn device_protocol_t13_sleepy_time_or_eof_ends_heartbeat_quickly() {
    for sleepy in [true, false] {
        let (client, mut phone) = heartbeat_pair();
        let (flag, _h) = route::spawn_heartbeat(client, 10, "PHONE");
        if sleepy {
            phone.write_all(&lockdown_frame(dict(&[("Command", "SleepyTime".into())]))).await.unwrap();
        } else {
            drop(phone);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(flag.load(Ordering::SeqCst), "sleepy={sleepy}");
    }
}

// ------------------------------------------------------------ wireless flags

type Writes = Arc<std::sync::Mutex<Vec<String>>>;

/// A fake lockdown holding the four flags; `None` = MissingValue,
/// `Some(Err)` = a non-boolean value. Returns the client and the writes seen.
fn flags_device(
    values: [Option<Result<bool, &'static str>>; 4],
    prohibited: Option<&'static str>,
    sticky_false: bool,
    silent: bool,
) -> (idevice::lockdown::LockdownClient, Writes) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let writes: Writes = Arc::default();
    let w = writes.clone();
    let state = Arc::new(std::sync::Mutex::new(values));
    let h: LockdownHandler = Arc::new(move |req: &Dictionary| {
        if silent {
            return None;
        }
        let key = req.get("Key").and_then(P::as_string).unwrap_or_default().to_string();
        let i = ifa::wireless::KEYS.iter().position(|k| *k == key)?;
        match req.get("Request").and_then(P::as_string) {
            Some("GetValue") => Some(match state.lock().unwrap()[i] {
                None => dict(&[("Error", "MissingValue".into())]),
                Some(Ok(v)) => dict(&[("Value", v.into())]),
                Some(Err(s)) => dict(&[("Value", s.into())]),
            }),
            Some("SetValue") => {
                w.lock().unwrap().push(key.clone());
                if prohibited == Some(key.as_str()) {
                    return Some(dict(&[("Error", "SetProhibited".into())]));
                }
                if !sticky_false {
                    state.lock().unwrap()[i] = Some(Ok(true));
                }
                Some(dict(&[]))
            }
            _ => None,
        }
    });
    tokio::spawn(serve_lockdown(b, h));
    (idevice::lockdown::LockdownClient::new(idevice::Idevice::new(Box::new(a), "ifa")), writes)
}

const T: Option<Result<bool, &str>> = Some(Ok(true));
const F: Option<Result<bool, &str>> = Some(Ok(false));

#[tokio::test]
async fn device_protocol_t14_wireless_flags() {
    use ifa::wireless::flags_over;
    let (mut l, w) = flags_device([T, T, F, F], None, false, false);
    let r = flags_over(&mut l, false).await;
    assert_eq!(r.disabled(), ["EnableWifiConnections", "EnableWifiDebugging"]);
    assert!(w.lock().unwrap().is_empty());
    assert_eq!(r.supported, Some(true));

    let (mut l, w) = flags_device([T, T, F, F], None, false, false);
    let r = flags_over(&mut l, true).await;
    assert_eq!(r.changed, ["EnableWifiConnections", "EnableWifiDebugging"]);
    assert_eq!(w.lock().unwrap().len(), 2);
    assert!(r.detail.contains("enabled and read back: EnableWifiConnections, EnableWifiDebugging"), "{}", r.detail);

    let (mut l, w) = flags_device([T, T, T, T], None, false, false);
    assert!(flags_over(&mut l, true).await.changed.is_empty());
    assert!(w.lock().unwrap().is_empty());

    let (mut l, _) = flags_device([F, T, T, F], None, false, false);
    assert_eq!(flags_over(&mut l, true).await.changed, ["EnableWifiDebugging"]);

    for values in [[F, F, F, F], [None, F, F, F]] {
        let (mut l, w) = flags_device(values, None, false, false);
        let r = flags_over(&mut l, true).await;
        assert!(w.lock().unwrap().is_empty());
        if values[0].is_none() {
            assert!(r.detail.contains("MissingValue"), "{}", r.detail);
        }
    }

    let (mut l, _) = flags_device([T, T, Some(Err("false")), T], None, false, false);
    let r = flags_over(&mut l, false).await;
    assert_eq!(r.flag("EnableWifiConnections"), None);
    assert!(r.detail.contains("EnableWifiConnections=unknown"));
    assert!(r.errors.contains(&"GetValue(EnableWifiConnections): expected a boolean".to_string()));

    let (mut l, w) = flags_device([T, T, F, F], Some("EnableWifiConnections"), false, false);
    let r = flags_over(&mut l, true).await;
    assert!(r.errors.iter().any(|e| e.starts_with("SetValue(EnableWifiConnections=true)")), "{:?}", r.errors);
    assert_eq!(r.changed, ["EnableWifiDebugging"]);
    assert_eq!(w.lock().unwrap().len(), 2);

    let (mut l, _) = flags_device([T, T, F, T], None, true, false);
    let r = flags_over(&mut l, true).await;
    assert!(r.changed.is_empty());
    assert!(r.detail.contains("read back false"));

    let (mut l, _) = flags_device([T, T, T, T], None, false, true);
    let r = flags_over(&mut l, false).await;
    assert_eq!(r.errors, ["GetValue(SupportsWifi): timed out"]);
}

#[tokio::test]
async fn device_protocol_t15_network_wait() {
    use ifa::wireless::wait_network_with;
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = n.clone();
    let r = wait_network_with(|| {
        let c = c.clone();
        async move { c.fetch_add(1, Ordering::SeqCst) + 1 == 3 }
    })
    .await;
    assert_eq!(r, Ok(true));
    assert_eq!(n.load(Ordering::SeqCst), 3);

    let start = tokio::time::Instant::now();
    assert_eq!(wait_network_with(|| async { false }).await, Ok(false));
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(4) && took < Duration::from_millis(4400), "{took:?}");

    let r = wait_network_with(std::future::pending::<bool>).await;
    assert_eq!(r, Err("usbmuxd Network discovery timed out".to_string()));
}

#[tokio::test]
#[ignore = "REAL-PHONE: a paired phone on USB with Wi-Fi flags readable"]
async fn device_protocol_t14_real_phone_flags() {
    // Real case: a paired iPhone plugged in by USB whose wireless lockdown flags are read.
    let Some(flag) = std::env::var("IFA_REAL_UDID").ok().filter(|u| !u.trim().is_empty()) else {
        panic!("no phone to test against: set IFA_REAL_UDID to the UDID of a paired iPhone on USB (see REAL-PHONE.md)");
    };
    let udid = ifa::usbmux::select_phone(Some(&flag))
        .await
        .unwrap_or_else(|e| panic!("no phone reachable over USB: {}: {}", e.code, e.message));
    let r = ifa::wireless::inspect(&udid, false).await;
    assert!(r.errors.is_empty(), "wireless flags of {udid} not read over USB: {:?}", r.errors);
    assert!(r.supported.is_some() && r.flags.iter().all(|(_, v)| v.is_some()), "flags unknown: {r:?}");
    assert!(r.detail.starts_with("com.apple.mobile.wireless_lockdown: SupportsWifi="), "{}", r.detail);
}
