//! Snapshots for the diagnose report: the raw usbmuxd listing, the parsed
//! one, and probes of the selected phone over each listed transport.

use std::future::Future;
use std::time::{Duration, Instant};

use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::lockdown::LockdownClient;
use idevice::mobile_image_mounter::ImageMounter;
use idevice::pairing_file::PairingFile;
use idevice::provider::IdeviceProvider;
use idevice::rsd::RsdHandshake;
use idevice::usbmuxd::{Connection, UsbmuxdDevice};
use idevice::{IdeviceError, IdeviceService};
use serde_json::{Map, Value, json};

use crate::addr::{self, WifiAddr};
use crate::route;
use crate::usbmux::{self, Conn, Exchange, LABEL, Listing, err_text};

const CHECK: Duration = Duration::from_secs(6);
const KEYS: [&str; 8] = [
    "ProductType",
    "ProductVersion",
    "BuildVersion",
    "DeviceName",
    "WiFiAddress",
    "PasswordProtected",
    "EnableWifiConnections",
    "EnableWifiDebugging",
];

/// A plist value as JSON (data as lowercase hex).
pub fn plist_json(v: &plist::Value) -> Value {
    use plist::Value as P;
    match v {
        P::Array(a) => Value::Array(a.iter().map(plist_json).collect()),
        P::Dictionary(d) => Value::Object(d.iter().map(|(k, v)| (k.clone(), plist_json(v))).collect()),
        P::Boolean(b) => json!(b),
        P::Data(d) => json!(d.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        P::Date(d) => json!(d.to_xml_format()),
        P::Real(r) => json!(r),
        P::Integer(i) => {
            i.as_signed().map(|n| json!(n)).or_else(|| i.as_unsigned().map(|n| json!(n))).unwrap_or(Value::Null)
        }
        P::String(s) => json!(s),
        P::Uid(u) => json!(u.get()),
        _ => Value::Null,
    }
}

/// What one listing turned out as.
pub struct Listed {
    pub raw: Value,
    pub listing: Result<Listing, String>,
    /// Entries in the raw `DeviceList` array, when there was one.
    pub raw_count: Option<usize>,
}

impl Listed {
    pub fn listing_json(&self) -> Value {
        match &self.listing {
            Ok(l) => {
                let devices: Vec<Value> = l
                    .rows
                    .iter()
                    .map(|r| {
                        json!({"udid": r.udid, "device_id": r.device_id, "connection": r.connection.word(),
                               "address": r.address.as_ref().map(|a| a.to_string())})
                    })
                    .collect();
                json!({"ok": true, "devices": devices, "warnings": l.warnings})
            }
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    pub fn rows_for(&self, udid: &str) -> Vec<usbmux::Row> {
        self.listing
            .as_ref()
            .map(|l| l.rows.iter().filter(|r| r.udid.eq_ignore_ascii_case(udid)).cloned().collect())
            .unwrap_or_default()
    }
}

/// ListDevices with tag 1, 16 B–1 MiB, 6 s; kept raw.
pub async fn list_raw() -> Listed {
    let ex = Exchange { name: "ListDevices", tag: 1, max_len: 1024 * 1024, limit: Duration::from_secs(6) };
    let addr = match usbmux::address() {
        Ok(a) => a,
        Err(e) => return Listed { raw: json!({"error": e}), listing: Err(e), raw_count: None },
    };
    let body = match usbmux::exchange_raw(&addr, &usbmux::list_request(), ex).await {
        Ok(b) => b,
        Err(e) => return Listed { raw: json!({"error": e}), listing: Err(e), raw_count: None },
    };
    let dict = match plist::from_bytes::<plist::Value>(&body) {
        Ok(plist::Value::Dictionary(d)) => d,
        Ok(other) => {
            let e = "usbmuxd.ListDevices: reply is not a dictionary".to_string();
            return Listed { raw: plist_json(&other), listing: Err(e), raw_count: None };
        }
        Err(e) => {
            let e = format!("usbmuxd.ListDevices: {e}");
            return Listed {
                raw: json!({"error": e, "bytes": String::from_utf8_lossy(&body)}),
                listing: Err(e),
                raw_count: None,
            };
        }
    };
    let raw_count = dict.get("DeviceList").and_then(|v| v.as_array()).map(Vec::len);
    let listing = usbmux::parse_listing(&dict).map_err(|e| format!("usbmuxd.ListDevices: {e}"));
    Listed { raw: plist_json(&plist::Value::Dictionary(dict)), listing, raw_count }
}

async fn check<T, F>(checks: &mut Vec<Value>, stage: &str, fut: F) -> Option<T>
where
    F: Future<Output = Result<T, IdeviceError>>,
{
    let started = Instant::now();
    let r = tokio::time::timeout(CHECK, fut).await;
    let ms = started.elapsed().as_millis() as u64;
    let (out, error) = match r {
        Ok(Ok(v)) => (Some(v), None),
        Ok(Err(e)) => (None, Some(err_text(&e))),
        Err(_) => (None, Some(format!("timed out after {} ms", CHECK.as_millis()))),
    };
    checks.push(json!({"stage": stage, "ok": out.is_some(), "elapsed_ms": ms, "error": error}));
    out
}

fn note_failed(checks: &mut Vec<Value>, stage: &str, why: &str) {
    checks.push(json!({"stage": stage, "ok": false, "elapsed_ms": 0, "error": why}));
}

async fn tunnel_services(provider: &dyn IdeviceProvider) -> Result<Vec<String>, IdeviceError> {
    let proxy = CoreDeviceProxy::connect(provider).await?;
    let port = proxy.tunnel_info().server_rsd_port;
    let adapter = proxy.create_software_tunnel()?;
    let mut handle = adapter.to_async_handle();
    let stream = handle.connect(port).await?;
    let rsd = RsdHandshake::new(stream).await?;
    let mut names: Vec<String> = rsd.services.keys().cloned().collect();
    names.sort();
    Ok(names)
}

/// Every check over one provider.
async fn checks_over(provider: &dyn IdeviceProvider, pairing: &PairingFile) -> (Vec<Value>, Map<String, Value>) {
    let mut checks = Vec::new();
    let mut values = Map::new();
    let lockdown = check(&mut checks, "lockdown.connect", LockdownClient::connect(provider)).await;
    if let Some(mut lockdown) = lockdown {
        check(&mut checks, "lockdown.start_session", lockdown.start_session(pairing)).await;
        for key in KEYS {
            let domain = key.starts_with("Enable").then_some(crate::wireless::DOMAIN);
            let stage = format!("lockdown.GetValue.{key}");
            if let Some(v) = check(&mut checks, &stage, lockdown.get_value(Some(key), domain)).await {
                let v = plist_json(&v);
                if let Some(c) = checks.last_mut() {
                    c["value"] = v.clone();
                }
                values.insert(key.to_string(), v);
            }
        }
    }
    let mounter = check(&mut checks, "image_mounter.connect", ImageMounter::connect(provider)).await;
    match mounter {
        Some(mut m) => {
            if let Some(on) = check(&mut checks, "developer_mode", m.query_developer_mode_status()).await
                && let Some(c) = checks.last_mut()
            {
                c["value"] = json!(on);
            }
        }
        None => note_failed(&mut checks, "developer_mode", "image mounter unavailable"),
    }
    let started = Instant::now();
    let tunnel = tokio::time::timeout(CHECK, tunnel_services(provider)).await;
    let ms = started.elapsed().as_millis() as u64;
    checks.push(match tunnel {
        Ok(Ok(names)) => json!({"stage": "tunnel", "ok": true, "elapsed_ms": ms, "error": null, "rsd_services": names}),
        Ok(Err(e)) => json!({"stage": "tunnel", "ok": false, "elapsed_ms": ms, "error": err_text(&e)}),
        Err(_) => json!({"stage": "tunnel", "ok": false, "elapsed_ms": ms, "error": "timed out after 6000 ms"}),
    });
    (checks, values)
}

async fn direct_tcp(addr: &WifiAddr) -> Value {
    let started = Instant::now();
    let r = tokio::time::timeout(CHECK, tokio::net::TcpStream::connect(addr.socket(route::LOCKDOWN_PORT))).await;
    let error = match r {
        Ok(Ok(_)) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("timed out after 6000 ms".to_string()),
    };
    json!({"ok": error.is_none(), "elapsed_ms": started.elapsed().as_millis() as u64, "error": error})
}

async fn pairing_check(checks: &mut Vec<Value>, udid: &str) -> Option<PairingFile> {
    let started = Instant::now();
    let r = usbmux::read_pair_record_at(&usbmux::address().ok()?, udid, CHECK).await;
    let ms = started.elapsed().as_millis() as u64;
    checks.push(json!({"stage": "pairing_record", "ok": r.is_ok(), "elapsed_ms": ms, "error": r.as_ref().err()}));
    r.ok()
}

/// Probe one transport of the selected phone.
pub async fn probe(udid: &str, row: Option<&usbmux::Row>, saved: Option<&WifiAddr>) -> Value {
    let mut checks = Vec::new();
    let pairing = pairing_check(&mut checks, udid).await;
    let mut out = Map::new();
    let (transport, addr) = match row {
        Some(r) if r.connection == Conn::Usb => ("usbmuxd", None),
        Some(r) => ("tcp", r.address.clone()),
        None => ("tcp", saved.cloned()),
    };
    out.insert("transport".into(), json!(transport));
    out.insert("source".into(), json!(if row.is_some() { "usbmuxd" } else { "cached_wifi_address" }));
    if let Some(a) = &addr {
        out.insert("address".into(), json!(a.to_string()));
        out.insert("direct_tcp".into(), direct_tcp(a).await);
    }
    let mut values = Map::new();
    match (row, pairing) {
        (Some(r), Some(p)) if r.connection == Conn::Usb => {
            if let Ok(mux) = usbmux::address() {
                let dev =
                    UsbmuxdDevice { connection_type: Connection::Usb, udid: r.udid.clone(), device_id: r.device_id };
                let provider = dev.to_provider(mux, LABEL);
                let (c, v) = checks_over(&provider, &p).await;
                checks.extend(c);
                values = v;
            }
        }
        (_, Some(p)) => {
            if let Some(a) = &addr {
                let provider = route::tcp_provider(a, p.clone());
                let (c, v) = checks_over(&provider, &p).await;
                checks.extend(c);
                values = v;
            }
        }
        (_, None) => note_failed(&mut checks, "lockdown.connect", "no pairing record; nothing else was tried"),
    }
    out.insert("checks".into(), Value::Array(checks));
    out.insert("values".into(), Value::Object(values));
    Value::Object(out)
}

/// One snapshot. `probes` false defers the probes (`probe_note`). With no
/// phone chosen, the only listed UDID is chosen; it is returned.
pub async fn snapshot(selected: Option<&str>, probes: bool) -> (Map<String, Value>, Listed, Option<String>) {
    let listed = list_raw().await;
    let mut snap = Map::new();
    snap.insert("at".into(), json!(crate::clock::now_iso()));
    snap.insert("raw_usbmuxd".into(), listed.raw.clone());
    snap.insert("listing".into(), listed.listing_json());
    let summary = listed.listing.as_ref().map(|l| l.summary()).unwrap_or_default();
    let udid = match selected {
        Some(u) => u.to_string(),
        None if summary.len() == 1 => summary[0].0.clone(),
        None => {
            let sel = if summary.is_empty() {
                crate::codes::NO_DEVICE
            } else {
                "multiple_devices; choose --udid to probe one"
            };
            snap.insert("selection".into(), json!(sel));
            return (snap, listed, None);
        }
    };
    let udid = udid.as_str();
    snap.insert("selection".into(), json!(udid));
    if !probes {
        snap.insert(
            "probe_note".into(),
            json!("probes deferred until after the reproduction command so its original failure is kept"),
        );
        return (snap, listed, Some(udid.to_string()));
    }
    let mut list = Vec::new();
    for row in listed.rows_for(udid) {
        list.push(probe(udid, Some(&row), None).await);
    }
    if list.is_empty() {
        match addr::load_saved(udid) {
            Some(a) => list.push(probe(udid, None, Some(&a)).await),
            None => {
                let err = listed.listing.as_ref().err().map(String::as_str);
                snap.insert("route_error".into(), json!(route::no_candidates(udid, err)));
            }
        }
    }
    snap.insert("probes".into(), Value::Array(list));
    (snap, listed, Some(udid.to_string()))
}
