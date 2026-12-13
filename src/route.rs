//! Connection candidates for a UDID and opening one: USB through usbmuxd, or
//! an authenticated direct Wi-Fi route with its heartbeat
//! (device-protocol.md §2.4, §2.5, §4).

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use idevice::heartbeat::HeartbeatClient;
use idevice::lockdown::LockdownClient;
use idevice::pairing_file::PairingFile;
use idevice::provider::{IdeviceProvider, TcpProvider};
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice};
use idevice::{Idevice, IdeviceError, IdeviceService};
use serde_json::json;

use crate::addr::{self, WifiAddr};
use crate::events;
use crate::reply::Fail;
use crate::usbmux::{self, Conn, LABEL, Listing, err_text};

/// lockdown's TCP port on the phone.
pub const LOCKDOWN_PORT: u16 = 62078;
/// The whole direct Wi-Fi identity check.
pub const IDENTITY_LIMIT: Duration = Duration::from_secs(25);
const STEP_LIMIT: Duration = Duration::from_secs(12);

/// An opened route to the phone.
pub struct Route {
    pub provider: Box<dyn IdeviceProvider>,
    /// `usb` or `wifi`.
    pub connection: String,
    /// `usbmuxd`, `cached_wifi_address` or `direct_ip`.
    pub source: String,
    pub address: Option<String>,
    /// Set once the Wi-Fi heartbeat ended (never for USB).
    pub heartbeat_ended: Option<Arc<AtomicBool>>,
    /// Dropping it stops the heartbeat.
    pub heartbeat: Option<tokio::task::JoinHandle<()>>,
}

impl Route {
    /// Whether the Wi-Fi heartbeat has ended (always false for USB).
    pub fn heartbeat_has_ended(&self) -> bool {
        self.heartbeat_ended.as_ref().is_some_and(|f| f.load(Ordering::SeqCst))
    }
}

/// What a paired session said about the phone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Identity {
    pub udid: String,
    pub ios_version: Option<String>,
    pub model: Option<String>,
}

/// Where a Wi-Fi candidate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Usbmuxd,
    Cached,
    Direct,
}

impl Source {
    pub fn word(self) -> &'static str {
        match self {
            Source::Usbmuxd => "usbmuxd",
            Source::Cached => "cached_wifi_address",
            Source::Direct => "direct_ip",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Candidate {
    /// `udid` is usbmuxd's own spelling, which names the pairing record.
    Usb {
        device_id: u32,
        udid: String,
    },
    Wifi {
        addr: WifiAddr,
        source: Source,
    },
}

impl Candidate {
    /// `USB` or `TCP <address> (<source>)`.
    pub fn describe(&self) -> String {
        match self {
            Candidate::Usb { .. } => "USB".into(),
            Candidate::Wifi { addr, source } => format!("TCP {addr} ({})", source.word()),
        }
    }

    /// Short form for tests and traces: `usb` or `<address>:<source>`.
    pub fn short(&self) -> String {
        match self {
            Candidate::Usb { .. } => "usb".into(),
            Candidate::Wifi { addr, source } => format!("{addr}:{}", source.word()),
        }
    }

    pub fn is_wifi(&self) -> bool {
        matches!(self, Candidate::Wifi { .. })
    }
}

/// Candidates for a UDID from a listing and the saved address, in order.
pub fn candidates(udid: &str, listing: Option<&Listing>, saved: Option<WifiAddr>, prefer_wifi: bool) -> Vec<Candidate> {
    let rows: Vec<_> =
        listing.map(|l| l.rows.iter().filter(|r| r.udid.eq_ignore_ascii_case(udid)).collect()).unwrap_or_default();
    let mut usb: Vec<Candidate> = Vec::new();
    let mut wifi: Vec<WifiAddr> = Vec::new();
    for r in rows {
        match (r.connection, &r.address) {
            (Conn::Usb, _) => {
                let c = Candidate::Usb { device_id: r.device_id, udid: r.udid.clone() };
                if !usb.contains(&c) {
                    usb.push(c);
                }
            }
            (Conn::Network, Some(a)) if !wifi.contains(a) => wifi.push(a.clone()),
            _ => {}
        }
    }
    wifi.sort_by_key(|a| !a.is_v4());
    let mut wifi: Vec<Candidate> =
        wifi.into_iter().map(|addr| Candidate::Wifi { addr, source: Source::Usbmuxd }).collect();
    if let Some(s) = saved
        && !wifi.iter().any(|c| matches!(c, Candidate::Wifi { addr, .. } if *addr == s))
    {
        wifi.push(Candidate::Wifi { addr: s, source: Source::Cached });
    }
    if prefer_wifi { wifi.into_iter().chain(usb).collect() } else { usb.into_iter().chain(wifi).collect() }
}

/// Words that mark an error as the connection's fault (device-protocol.md §15.2).
/// `adapter closed` is already covered by `closed`.
const TRANSPORT_WORDS: &[&str] = &[
    "broken pipe",
    "channel recv timeout",
    "connection reset",
    "not connected",
    "timed out",
    "closed",
    "unreachable",
    "eof",
];

/// Whether an error is worth one reset and retry (device-protocol.md §15.2).
pub fn is_transport_error(text: &str) -> bool {
    let t = text.to_lowercase();
    TRANSPORT_WORDS.iter().any(|w| t.contains(w))
}

/// Run one bounded step, recorded as an event of that name.
pub async fn step<T, E, F>(name: &str, limit: Duration, fut: F) -> Result<T, String>
where
    E: std::error::Error,
    F: Future<Output = Result<T, E>>,
{
    let started = Instant::now();
    let res = match tokio::time::timeout(limit, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(format!("{name}: {}", err_text(&e))),
        Err(_) => Err(format!("{name}: timed out after {} ms", limit.as_millis())),
    };
    let ms = started.elapsed().as_millis() as u64;
    match &res {
        Ok(_) => events::record(name, "ok", ms, json!({"context": name})),
        Err(e) => events::record(name, "error", ms, json!({"context": name, "error": e})),
    }
    res
}

// ---------------------------------------------------------------- identity

fn str_value(v: Result<plist::Value, IdeviceError>) -> Option<String> {
    v.ok().and_then(|v| v.as_string().map(str::to_string)).filter(|s| !s.is_empty())
}

/// The paired-session identity check (device-protocol.md §2.5 step 3) over
/// a provider, bounded by `limit` as a whole.
pub async fn identity_with_provider(provider: &dyn IdeviceProvider, limit: Duration) -> Result<Identity, Fail> {
    let work = async {
        let device = provider.connect(LOCKDOWN_PORT).await.map_err(|e| {
            Fail::not_sent(
                crate::codes::WIFI_CONNECT_FAILED,
                format!("cannot reach the iPhone's lockdown service: {}", err_text(&e)),
            )
        })?;
        let pairing = provider.get_pairing_file().await.map_err(|e| {
            Fail::not_sent(crate::codes::NOT_PAIRED, format!("cannot read the pairing record: {}", err_text(&e)))
        })?;
        identity_over(device, &pairing).await
    };
    match tokio::time::timeout(limit, work).await {
        Ok(r) => r,
        Err(_) => Err(Fail::not_sent(crate::codes::WIFI_CONNECT_FAILED, "direct Wi-Fi identity check timed out")),
    }
}

/// `StartSession`, then the identity values, then `StopSession` (2 s).
pub async fn identity_over(device: Idevice, pairing: &PairingFile) -> Result<Identity, Fail> {
    let mut lockdown = LockdownClient::new(device);
    lockdown.start_session(pairing).await.map_err(|e| {
        Fail::not_sent(
            crate::codes::WIFI_SESSION_FAILED,
            format!("cannot start a paired Wi-Fi session: {}", err_text(&e)),
        )
    })?;
    let udid = str_value(lockdown.get_value(Some("UniqueDeviceID"), None).await).ok_or_else(|| {
        Fail::not_sent(crate::codes::WIFI_IDENTITY_UNAVAILABLE, "the paired session did not return a device UDID")
    })?;
    let ios_version = str_value(lockdown.get_value(Some("ProductVersion"), None).await);
    let model = str_value(lockdown.get_value(Some("ProductType"), None).await);
    let _ = tokio::time::timeout(Duration::from_secs(2), lockdown.stop_session()).await;
    Ok(Identity { udid, ios_version, model })
}

/// A direct TCP provider to a Wi-Fi address with a pairing record.
pub fn tcp_provider(addr: &WifiAddr, pairing: PairingFile) -> TcpProvider {
    TcpProvider {
        addr: addr.ip,
        scope_id: (!addr.is_v4()).then_some(addr.scope),
        pairing_file: pairing,
        label: LABEL.to_string(),
    }
}

/// Read `ProductVersion` / `ProductType` over a USB lockdown connection
/// (8 s connect, 5 s per value).
pub async fn usb_identity(provider: &dyn IdeviceProvider) -> (Option<String>, Option<String>) {
    let Ok(Ok(device)) = tokio::time::timeout(Duration::from_secs(8), provider.connect(LOCKDOWN_PORT)).await else {
        return (None, None);
    };
    let mut lockdown = LockdownClient::new(device);
    let version = usb_value(&mut lockdown, "ProductVersion").await;
    let model = usb_value(&mut lockdown, "ProductType").await;
    (version, model)
}

async fn usb_value(lockdown: &mut LockdownClient, key: &str) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(5), lockdown.get_value(Some(key), None)).await.ok().and_then(str_value)
}

// ---------------------------------------------------------------- heartbeat

/// Start the heartbeat on a connected client: first Marco (10 s), Polo, then
/// the background loop. The flag turns true when the loop ends.
pub async fn start_heartbeat(
    mut client: HeartbeatClient,
    udid: &str,
) -> Result<(Arc<AtomicBool>, tokio::task::JoinHandle<()>), String> {
    let interval = step("Heartbeat Marco", STEP_LIMIT, client.get_marco(10)).await?;
    step("Heartbeat Polo", STEP_LIMIT, client.send_polo()).await?;
    Ok(spawn_heartbeat(client, interval, udid))
}

async fn owner_gone(flag: &Arc<AtomicBool>) {
    loop {
        if Arc::strong_count(flag) <= 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The background half: wait for a Marco up to `interval + 5 s`, answer
/// Polo, repeat. Stops (closing the connection) when the flag's other owner
/// is dropped.
pub fn spawn_heartbeat(
    mut client: HeartbeatClient,
    first_interval: u64,
    udid: &str,
) -> (Arc<AtomicBool>, tokio::task::JoinHandle<()>) {
    let flag = Arc::new(AtomicBool::new(false));
    let mine = flag.clone();
    let udid = udid.to_string();
    let handle = tokio::spawn(async move {
        let started = Instant::now();
        let mut interval = first_interval;
        let error = loop {
            tokio::select! {
                r = client.get_marco(interval.saturating_add(5)) => match r {
                    Ok(i) => {
                        interval = i;
                        if let Err(e) = client.send_polo().await {
                            break err_text(&e);
                        }
                    }
                    Err(e) => break err_text(&e),
                },
                _ = owner_gone(&mine) => return,
            }
        };
        mine.store(true, Ordering::SeqCst);
        drop(client);
        events::record(
            "heartbeat",
            "closed",
            started.elapsed().as_millis() as u64,
            json!({"udid": udid, "error": error}),
        );
    });
    (flag, handle)
}

// ---------------------------------------------------------------- opening

async fn open_usb(udid: &str, device_id: u32, mux: &UsbmuxdAddr) -> Result<Route, String> {
    let dev = UsbmuxdDevice { connection_type: Connection::Usb, udid: udid.to_string(), device_id };
    let provider = dev.to_provider(mux.clone(), LABEL);
    step("usbmuxd.Connect", STEP_LIMIT, provider.connect(LOCKDOWN_PORT)).await?;
    Ok(Route {
        provider: Box::new(provider),
        connection: "usb".into(),
        source: "usbmuxd".into(),
        address: None,
        heartbeat_ended: None,
        heartbeat: None,
    })
}

/// Open an authenticated direct Wi-Fi route (never through usbmuxd Connect).
pub async fn open_wifi(udid: &str, addr: &WifiAddr, source: Source) -> Result<(Route, Identity), String> {
    // Pairing records go by the UDID as the phone spells it (upper case).
    let pairing = match usbmux::read_pair_record(udid).await {
        Ok(p) => Ok(p),
        Err(e) if udid != udid.to_ascii_uppercase() => {
            usbmux::read_pair_record(&udid.to_ascii_uppercase()).await.or(Err(e))
        }
        Err(e) => Err(e),
    }
    .map_err(|_| format!("no readable pairing record for device {udid}"))?;
    let provider = tcp_provider(addr, pairing);
    let identity = identity_with_provider(&provider, IDENTITY_LIMIT).await.map_err(|f| f.message)?;
    if !identity.udid.eq_ignore_ascii_case(udid) {
        return Err("paired-session UDID does not match the selected iPhone".into());
    }
    let client = step("Heartbeat", STEP_LIMIT, HeartbeatClient::connect(&provider)).await?;
    let (flag, handle) = start_heartbeat(client, udid).await?;
    let address = addr.to_string();
    events::record(
        "route",
        "ok",
        0,
        json!({"udid": udid, "transport": "tcp", "source": source.word(), "address": address}),
    );
    let route = Route {
        provider: Box::new(provider),
        connection: "wifi".into(),
        source: source.word().into(),
        address: Some(address),
        heartbeat_ended: Some(flag),
        heartbeat: Some(handle),
    };
    Ok((route, identity))
}

/// Try candidates in order; only setup falls through. Failures are
/// `(description, error)` pairs.
pub async fn try_candidates<T, F, Fut>(cands: &[Candidate], mut open: F) -> Result<T, Vec<(String, String)>>
where
    F: FnMut(Candidate) -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let mut fails = Vec::new();
    for c in cands {
        match open(c.clone()).await {
            Ok(v) => return Ok(v),
            Err(e) => fails.push((c.describe(), e)),
        }
    }
    Err(fails)
}

/// The text when every candidate failed.
pub fn all_failed(udid: &str, discovery_error: Option<&str>, fails: &[(String, String)]) -> String {
    let list: Vec<String> = fails.iter().map(|(d, e)| format!("{d}: {e}")).collect();
    let core = format!("no usable connection: {}", list.join("; "));
    match discovery_error {
        Some(e) => format!("discovery unavailable: {e}; {core}"),
        None => format!("connection candidates for {udid} failed: {core}"),
    }
}

/// The text when there is nothing to try.
pub fn no_candidates(udid: &str, discovery_error: Option<&str>) -> String {
    match discovery_error {
        Some(e) => format!("device {udid}: discovery failed ({e}); no cached Wi-Fi address"),
        None => format!("device {udid} is not connected (usbmuxd does not list it); no cached Wi-Fi address"),
    }
}

/// Open the best route, with the Wi-Fi identity when the route is Wi-Fi.
pub async fn open_with_identity(udid: &str) -> Result<(Route, Option<Identity>), String> {
    let listing = usbmux::list_devices().await;
    let discovery_error = listing.as_ref().err().cloned();
    let saved = addr::load_saved(udid);
    let cands = candidates(udid, listing.as_ref().ok(), saved, crate::env::prefer_wifi());
    if cands.is_empty() {
        return Err(no_candidates(udid, discovery_error.as_deref()));
    }
    let mux = usbmux::address()?;
    let res = try_candidates(&cands, |c| {
        let mux = mux.clone();
        async move {
            match c {
                Candidate::Usb { device_id, udid } => open_usb(&udid, device_id, &mux).await.map(|r| (r, None)),
                Candidate::Wifi { addr, source } => open_wifi(udid, &addr, source).await.map(|(r, i)| (r, Some(i))),
            }
        }
    })
    .await;
    res.map_err(|fails| all_failed(udid, discovery_error.as_deref(), &fails))
}

pub async fn open(udid: &str) -> Result<Route, String> {
    open_with_identity(udid).await.map(|(r, _)| r)
}

/// Call once the command that used a Wi-Fi route finished its setup: the
/// verified address is saved.
pub fn confirm(udid: &str, route: &Route) {
    if route.connection != "wifi" || route.heartbeat_has_ended() {
        return;
    }
    if let Some(a) = route.address.as_deref().and_then(|a| WifiAddr::parse(a).ok())
        && addr::load_saved(udid).as_ref() != Some(&a)
    {
        let _ = addr::save(udid, &a);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usbmux::Row;

    fn net(udid: &str, a: &str) -> Row {
        Row { device_id: 9, udid: udid.into(), connection: Conn::Network, address: Some(WifiAddr::parse(a).unwrap()) }
    }

    #[test]
    fn device_protocol_t5_candidates() {
        let l = Listing {
            rows: vec![
                net("OTHER", "192.0.2.2"),
                net("PHONE", "fe80::1%7"),
                net("PHONE", "192.0.2.1"),
                Row { device_id: 3, udid: "PHONE".into(), connection: Conn::Usb, address: None },
                net("PHONE", "192.0.2.1"),
            ],
            warnings: vec![],
        };
        let short = |v: Vec<Candidate>| v.iter().map(Candidate::short).collect::<Vec<_>>();
        let c = candidates("PHONE", Some(&l), Some(WifiAddr::parse("192.0.2.2").unwrap()), false);
        assert_eq!(short(c), ["usb", "192.0.2.1:usbmuxd", "fe80::1%7:usbmuxd", "192.0.2.2:cached_wifi_address"]);
        let c = candidates("PHONE", Some(&l), Some(WifiAddr::parse("192.0.2.1").unwrap()), true);
        assert_eq!(short(c), ["192.0.2.1:usbmuxd", "fe80::1%7:usbmuxd", "usb"]);
    }

    #[tokio::test]
    async fn device_protocol_t6_candidate_fallthrough() {
        let usb = Candidate::Usb { device_id: 1, udid: "PHONE".into() };
        let saved = Candidate::Wifi { addr: WifiAddr::parse("192.0.2.1").unwrap(), source: Source::Cached };
        let mut tried = Vec::new();
        let r = try_candidates(&[usb.clone(), saved.clone()], |c| {
            tried.push(c.short());
            async move { if c.is_wifi() { Ok(c.short()) } else { Err("usb refused".to_string()) } }
        })
        .await;
        assert_eq!(r.unwrap(), "192.0.2.1:cached_wifi_address");
        assert_eq!(tried, ["usb", "192.0.2.1:cached_wifi_address"]);

        let mut tried = Vec::new();
        let r = try_candidates(&[usb.clone(), saved], |c| {
            tried.push(c.short());
            async move { Ok::<_, String>(c.short()) }
        })
        .await;
        assert_eq!(r.unwrap(), "usb");
        assert_eq!(tried, ["usb"]);

        let a = Candidate::Wifi { addr: WifiAddr::parse("192.0.2.1").unwrap(), source: Source::Usbmuxd };
        let b = Candidate::Wifi { addr: WifiAddr::parse("fe80::1%7").unwrap(), source: Source::Cached };
        let fails = try_candidates(&[a, b], |c| async move { Err::<(), _>(format!("refused {}", c.short())) })
            .await
            .unwrap_err();
        let text = all_failed("PHONE", None, &fails);
        assert_eq!(
            text,
            "connection candidates for PHONE failed: no usable connection: TCP 192.0.2.1 (usbmuxd): refused \
             192.0.2.1:usbmuxd; TCP fe80::1%7 (cached_wifi_address): refused fe80::1%7:cached_wifi_address"
        );
        assert!(all_failed("P", Some("boom"), &fails).starts_with("discovery unavailable: boom; no usable connection"));
        assert_eq!(
            no_candidates("P", None),
            "device P is not connected (usbmuxd does not list it); no cached Wi-Fi address"
        );
        assert_eq!(no_candidates("P", Some("x")), "device P: discovery failed (x); no cached Wi-Fi address");
    }

    #[test]
    fn device_protocol_t23_transport_errors() {
        for e in ["Broken pipe", "adapter closed", "EOF", "device socket io failed: early eof", "timed out"] {
            assert!(is_transport_error(e), "{e}");
        }
        assert!(!is_transport_error("permission denied"));
    }
}
