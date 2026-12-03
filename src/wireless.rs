//! Wireless lockdown flags (device-protocol.md §13): read them over the
//! phone's USB entry after a paired session and, when asked, turn on the
//! enable flags of a phone that supports Wi-Fi.

use std::future::Future;
use std::time::Duration;

use idevice::IdeviceService;
use idevice::lockdown::LockdownClient;
use idevice::usbmuxd::{Connection, UsbmuxdDevice};
use plist::Value as Plist;

use crate::usbmux::{self, Conn, LABEL, err_text};

pub const DOMAIN: &str = "com.apple.mobile.wireless_lockdown";
pub const KEYS: [&str; 4] = ["SupportsWifi", "SupportsWifiSyncing", "EnableWifiConnections", "EnableWifiDebugging"];
const STEP: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Default)]
pub struct Report {
    /// `Some(true)` either support flag true; `Some(false)` both false; `None` unknown.
    pub supported: Option<bool>,
    /// `(key, value)` in the four keys' order; `None` = unknown.
    pub flags: Vec<(String, Option<bool>)>,
    /// Keys enabled and read back true.
    pub changed: Vec<String>,
    pub errors: Vec<String>,
    /// The `com.apple.mobile.wireless_lockdown: …` detail line.
    pub detail: String,
}

impl Report {
    pub fn flag(&self, key: &str) -> Option<bool> {
        self.flags.iter().find(|(k, _)| k == key).and_then(|(_, v)| *v)
    }

    /// Enable keys that read false.
    pub fn disabled(&self) -> Vec<String> {
        KEYS[2..].iter().filter(|k| self.flag(k) == Some(false)).map(|k| k.to_string()).collect()
    }

    fn finish(mut self) -> Report {
        if self.flags.is_empty() {
            self.flags = KEYS.iter().map(|k| (k.to_string(), None)).collect();
        }
        let flags = self.flags.iter().map(|(k, v)| {
            let word = match v {
                Some(true) => "true",
                Some(false) => "false",
                None => "unknown",
            };
            format!("{k}={word}")
        });
        let changed = (!self.changed.is_empty()).then(|| format!("enabled and read back: {}", self.changed.join(", ")));
        let parts: Vec<String> = flags.chain(changed).chain(self.errors.iter().cloned()).collect();
        self.detail = format!("{DOMAIN}: {}", parts.join("; "));
        self
    }
}

enum Read {
    Value(Option<bool>),
    TimedOut,
}

async fn read_flag(lockdown: &mut LockdownClient, key: &str, errors: &mut Vec<String>) -> Read {
    match tokio::time::timeout(STEP, lockdown.get_value(Some(key), Some(DOMAIN))).await {
        Err(_) => {
            errors.push(format!("GetValue({key}): timed out"));
            Read::TimedOut
        }
        Ok(Ok(Plist::Boolean(b))) => Read::Value(Some(b)),
        Ok(Ok(_)) => {
            errors.push(format!("GetValue({key}): expected a boolean"));
            Read::Value(None)
        }
        Ok(Err(e)) => {
            errors.push(format!("GetValue({key}): {}", err_text(&e)));
            Read::Value(None)
        }
    }
}

/// The flag work over an open (paired) lockdown connection.
pub async fn flags_over(lockdown: &mut LockdownClient, fix: bool) -> Report {
    let mut r = Report::default();
    for key in KEYS {
        match read_flag(lockdown, key, &mut r.errors).await {
            Read::Value(v) => r.flags.push((key.to_string(), v)),
            Read::TimedOut => {
                r.flags.push((key.to_string(), None));
                for rest in KEYS.iter().skip(r.flags.len()) {
                    r.flags.push((rest.to_string(), None));
                }
                return r.finish();
            }
        }
    }
    let (a, b) = (r.flag(KEYS[0]), r.flag(KEYS[1]));
    r.supported = if a == Some(true) || b == Some(true) {
        Some(true)
    } else if a == Some(false) && b == Some(false) {
        Some(false)
    } else {
        None
    };
    if !fix {
        return r.finish();
    }
    if r.supported != Some(true) {
        r.errors.push("wireless support not confirmed; no flags were changed".into());
        return r.finish();
    }
    for key in r.disabled() {
        let set = format!("SetValue({key}=true)");
        match tokio::time::timeout(STEP, lockdown.set_value(key.as_str(), Plist::Boolean(true), Some(DOMAIN))).await {
            Err(_) => {
                r.errors.push(format!("{set}: timed out"));
                break;
            }
            Ok(Err(e)) => {
                r.errors.push(format!("{set}: {}", err_text(&e)));
                continue;
            }
            Ok(Ok(())) => {}
        }
        match read_flag(lockdown, &key, &mut r.errors).await {
            Read::TimedOut => break,
            Read::Value(Some(true)) => {
                r.changed.push(key.clone());
                if let Some(slot) = r.flags.iter_mut().find(|(k, _)| *k == key) {
                    slot.1 = Some(true);
                }
            }
            Read::Value(Some(false)) => r.errors.push(format!("{set}: read back false")),
            Read::Value(None) => {}
        }
    }
    r.finish()
}

fn failed(error: String) -> Report {
    Report { errors: vec![error], ..Report::default() }.finish()
}

/// Read (and with `fix`, enable) the flags over the phone's USB entry.
pub async fn inspect(udid: &str, fix: bool) -> Report {
    let mux = match usbmux::address() {
        Ok(m) => m,
        Err(e) => return failed(e),
    };
    let listing = match usbmux::list_devices_at(&mux).await {
        Ok(l) => l,
        Err(e) => return failed(e),
    };
    let Some(row) = listing.rows.iter().find(|r| r.connection == Conn::Usb && r.udid.eq_ignore_ascii_case(udid)) else {
        return failed(format!("device {udid} has no USB connection"));
    };
    let dev = UsbmuxdDevice { connection_type: Connection::Usb, udid: row.udid.clone(), device_id: row.device_id };
    let provider = dev.to_provider(mux.clone(), LABEL);
    let mut lockdown = match tokio::time::timeout(STEP, LockdownClient::connect(&provider)).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => return failed(format!("wireless lockdown connect: {}", err_text(&e))),
        Err(_) => return failed("wireless lockdown connect: timed out".into()),
    };
    let pairing = match usbmux::read_pair_record_at(&mux, &row.udid, STEP).await {
        Ok(p) => p,
        Err(e) => return failed(format!("wireless pairing record: {e}")),
    };
    match tokio::time::timeout(STEP, lockdown.start_session(&pairing)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return failed(format!("wireless lockdown session: {}", err_text(&e))),
        Err(_) => return failed("wireless lockdown session: timed out".into()),
    }
    flags_over(&mut lockdown, fix).await
}

/// Poll a probe every 250 ms for up to 4 s. A probe still running at the
/// end fails with `usbmuxd Network discovery timed out`.
pub async fn wait_network_with<F, Fut>(mut probe: F) -> Result<bool, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        match tokio::time::timeout_at(deadline, probe()).await {
            Err(_) => return Err("usbmuxd Network discovery timed out".into()),
            Ok(true) => return Ok(true),
            Ok(false) => {}
        }
        let next = tokio::time::Instant::now() + Duration::from_millis(250);
        if next >= deadline {
            tokio::time::sleep_until(deadline).await;
            return Ok(false);
        }
        tokio::time::sleep_until(next).await;
    }
}

/// Wait up to 4 s for a usbmuxd `Network` row for the UDID.
pub async fn wait_network(udid: &str) -> Result<bool, String> {
    let udid = udid.to_string();
    wait_network_with(|| {
        let udid = udid.clone();
        async move {
            usbmux::list_devices().await.is_ok_and(|l| {
                l.rows.iter().any(|r| r.connection == Conn::Network && r.udid.eq_ignore_ascii_case(&udid))
            })
        }
    })
    .await
}
