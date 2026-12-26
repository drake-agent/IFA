//! usbmuxd: our own ListDevices (plist framing, row parsing that keeps IPv6
//! scopes and reports bad rows), ReadPairRecord, and choosing the phone a
//! command works on (cli.md §5).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use idevice::ReadWrite;
use idevice::pairing_file::PairingFile;
use idevice::usbmuxd::UsbmuxdAddr;
use plist::{Dictionary, Value as Plist};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::addr::WifiAddr;
use crate::codes;
use crate::events;
use crate::i18n::t;
use crate::reply::{Fail, Res};

/// The label ifa gives itself to usbmuxd, lockdown and providers.
pub const LABEL: &str = "ifa";

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub device_id: u32,
    pub udid: String,
    pub connection: Conn,
    pub address: Option<crate::addr::WifiAddr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conn {
    Usb,
    Network,
    Unknown,
}

impl Conn {
    /// `usb`, `wifi` or `unknown`.
    pub fn word(self) -> &'static str {
        match self {
            Conn::Usb => "usb",
            Conn::Network => "wifi",
            Conn::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
}

impl Listing {
    /// One `(udid, connection word)` per UDID in listing order; `usb` wins,
    /// then `wifi`, then `unknown`.
    pub fn summary(&self) -> Vec<(String, &'static str)> {
        let mut out: Vec<(String, Conn)> = Vec::new();
        for r in &self.rows {
            match out.iter_mut().find(|(u, _)| u.eq_ignore_ascii_case(&r.udid)) {
                Some((_, c)) => {
                    if rank(r.connection) < rank(*c) {
                        *c = r.connection;
                    }
                }
                None => out.push((r.udid.clone(), r.connection)),
            }
        }
        out.into_iter().map(|(u, c)| (u, c.word())).collect()
    }
}

fn rank(c: Conn) -> u8 {
    match c {
        Conn::Usb => 0,
        Conn::Network => 1,
        Conn::Unknown => 2,
    }
}

/// An error and its causes, joined by `: `.
pub fn err_text(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(c) = src {
        let t = c.to_string();
        if !s.contains(&t) {
            s.push_str(": ");
            s.push_str(&t);
        }
        src = c.source();
    }
    s
}

/// The usbmuxd address (`USBMUXD_SOCKET_ADDRESS` or the platform default).
pub fn address() -> Result<UsbmuxdAddr, String> {
    UsbmuxdAddr::from_env_var().map_err(|_| "invalid USBMUXD_SOCKET_ADDRESS".to_string())
}

/// How one request/reply exchange is bounded and named.
#[derive(Debug, Clone, Copy)]
pub struct Exchange {
    /// Request name, e.g. `ListDevices`; the step is `usbmuxd.<name>`.
    pub name: &'static str,
    pub tag: u32,
    pub max_len: u32,
    pub limit: Duration,
}

pub const LIST_DEVICES: Exchange =
    Exchange { name: "ListDevices", tag: 0, max_len: 16 * 1024 * 1024, limit: Duration::from_secs(4) };
pub const READ_PAIR_RECORD: Exchange =
    Exchange { name: "ReadPairRecord", tag: 0, max_len: 16 * 1024 * 1024, limit: Duration::from_secs(12) };

/// One framed plist message: 16-byte header then XML.
pub fn frame(body: &Dictionary, tag: u32) -> Vec<u8> {
    let mut xml = Vec::new();
    let _ = plist::to_writer_xml(&mut xml, &Plist::Dictionary(body.clone()));
    let mut out = Vec::with_capacity(16 + xml.len());
    out.extend_from_slice(&(xml.len() as u32 + 16).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&xml);
    out
}

/// Check a reply header; the body length on success.
pub fn check_header(h: &[u8; 16], ex: &Exchange) -> Result<usize, String> {
    let word = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    let len = word(0);
    if len < 16 || len > ex.max_len {
        return Err(format!("invalid {} frame length {len}", ex.name));
    }
    if word(4) != 1 || word(8) != 8 || word(12) != ex.tag {
        return Err(format!("unexpected {} response header", ex.name));
    }
    Ok(len as usize - 16)
}

async fn connect_socket(addr: &UsbmuxdAddr) -> Result<Box<dyn ReadWrite>, String> {
    let started = Instant::now();
    match addr.to_socket().await {
        Ok(s) => Ok(s),
        Err(e) => {
            let msg = format!("usbmuxd.connect: {}", err_text(&e));
            events::record(
                "usbmuxd.connect",
                "error",
                started.elapsed().as_millis() as u64,
                json!({"context": format!("{addr:?}"), "error": msg}),
            );
            Err(msg)
        }
    }
}

/// Send one request and read its reply body (raw bytes), bounded and
/// recorded as the step `usbmuxd.<name>`.
pub async fn exchange_raw(addr: &UsbmuxdAddr, body: &Dictionary, ex: Exchange) -> Result<Vec<u8>, String> {
    let started = Instant::now();
    let step = format!("usbmuxd.{}", ex.name);
    let work = async {
        let mut sock = connect_socket(addr).await.map_err(|e| (e, true))?;
        sock.write_all(&frame(body, ex.tag)).await.map_err(|e| (e.to_string(), false))?;
        let mut h = [0u8; 16];
        sock.read_exact(&mut h).await.map_err(|e| (e.to_string(), false))?;
        let n = check_header(&h, &ex).map_err(|e| (e, false))?;
        let mut buf = vec![0u8; n];
        sock.read_exact(&mut buf).await.map_err(|e| (e.to_string(), false))?;
        Ok::<_, (String, bool)>(buf)
    };
    let res = match tokio::time::timeout(ex.limit, work).await {
        Ok(Ok(b)) => Ok(b),
        Ok(Err((e, true))) => Err(e),
        Ok(Err((e, false))) => Err(format!("{step}: {e}")),
        Err(_) => Err(format!("{step}: timed out after {} ms", ex.limit.as_millis())),
    };
    let ms = started.elapsed().as_millis() as u64;
    match &res {
        Ok(_) => events::record(&step, "ok", ms, json!({"context": ex.name})),
        Err(e) => events::record(&step, "error", ms, json!({"context": ex.name, "error": e})),
    }
    res
}

fn parse_dict(bytes: &[u8], step: &str) -> Result<Dictionary, String> {
    match plist::from_bytes::<Plist>(bytes) {
        Ok(Plist::Dictionary(d)) => Ok(d),
        Ok(_) => Err(format!("{step}: reply is not a dictionary")),
        Err(e) => Err(format!("{step}: {e}")),
    }
}

/// The ListDevices request body.
pub fn list_request() -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("MessageType".into(), "ListDevices".into());
    d.insert("ClientVersionString".into(), LABEL.into());
    d.insert("kLibUSBMuxVersion".into(), Plist::Integer(3.into()));
    d
}

/// List devices at the usbmuxd of the environment.
pub async fn list_devices() -> Result<Listing, String> {
    let addr = address()?;
    list_devices_at(&addr).await
}

pub async fn list_devices_at(addr: &UsbmuxdAddr) -> Result<Listing, String> {
    let body = exchange_raw(addr, &list_request(), LIST_DEVICES).await?;
    let reply = parse_dict(&body, "usbmuxd.ListDevices")?;
    let listing = parse_listing(&reply)?;
    if !listing.warnings.is_empty() {
        events::record("discovery", "warning", 0, json!({"warnings": listing.warnings}));
    }
    Ok(listing)
}

/// Rows of a ListDevices reply; bad rows become warnings.
pub fn parse_listing(reply: &Dictionary) -> Result<Listing, String> {
    let Some(Plist::Array(list)) = reply.get("DeviceList") else {
        return Err("ListDevices response has no DeviceList array".into());
    };
    let mut out = Listing::default();
    for (i, item) in list.iter().enumerate() {
        match parse_row(item) {
            Ok(r) => out.rows.push(r),
            Err(e) => out.warnings.push(format!("DeviceList[{i}]: {e}")),
        }
    }
    if !list.is_empty() && out.rows.is_empty() {
        return Err(format!("no usable DeviceList entries: {}", out.warnings.join("; ")));
    }
    Ok(out)
}

fn unsigned(v: Option<&Plist>) -> Option<u64> {
    v.and_then(|v| v.as_unsigned_integer())
}

pub fn parse_row(item: &Plist) -> Result<Row, String> {
    let d = item.as_dictionary().ok_or("not a dictionary")?;
    let device_id = unsigned(d.get("DeviceID")).ok_or("missing DeviceID")? as u32;
    let props = d.get("Properties").and_then(Plist::as_dictionary);
    let get = |k: &str| props.and_then(|p| p.get(k));
    let udid =
        get("SerialNumber").and_then(Plist::as_string).filter(|s| !s.is_empty()).ok_or("missing SerialNumber")?;
    let ctype = get("ConnectionType").and_then(Plist::as_string).ok_or("missing ConnectionType")?;
    let connection = match ctype {
        "USB" => Conn::Usb,
        "Network" => Conn::Network,
        _ => Conn::Unknown,
    };
    let mut address = None;
    if connection == Conn::Network {
        let raw = get("NetworkAddress").and_then(Plist::as_data).ok_or("missing NetworkAddress")?;
        let index = unsigned(get("InterfaceIndex")).unwrap_or(0) as u32;
        address = Some(decode_sockaddr(raw, index)?);
    }
    Ok(Row { device_id, udid: udid.to_string(), connection, address })
}

/// Decode a raw socket address as usbmuxd hands it over.
pub fn decode_sockaddr(b: &[u8], interface_index: u32) -> Result<WifiAddr, String> {
    if b.len() < 2 {
        return Err("missing socket address family".into());
    }
    let family = if b[0] == 16 || b[0] == 28 { u16::from(b[1]) } else { u16::from_le_bytes([b[0], b[1]]) };
    match family {
        2 if b.len() >= 16 => {
            let ip = IpAddr::V4(Ipv4Addr::new(b[4], b[5], b[6], b[7]));
            WifiAddr::new(ip, 0)
        }
        30 | 10 | 23 if b.len() >= 28 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&b[8..24]);
            let mut scope = u32::from_ne_bytes([b[24], b[25], b[26], b[27]]);
            let link_local = octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80;
            let embedded = u32::from(u16::from_be_bytes([octets[2], octets[3]]));
            if link_local && embedded != 0 && (scope == 0 || scope == embedded) {
                scope = embedded;
                octets[2] = 0;
                octets[3] = 0;
            }
            if scope == 0 {
                scope = interface_index;
            }
            WifiAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), scope)
        }
        f => Err(format!("unsupported or truncated network socket address (family {f}, {} bytes)", b.len())),
    }
}

/// The pairing record for a UDID from Apple's store, through usbmuxd.
pub async fn read_pair_record(udid: &str) -> Result<PairingFile, String> {
    let addr = address()?;
    read_pair_record_at(&addr, udid, READ_PAIR_RECORD.limit).await
}

pub async fn read_pair_record_at(addr: &UsbmuxdAddr, udid: &str, limit: Duration) -> Result<PairingFile, String> {
    let mut req = Dictionary::new();
    req.insert("MessageType".into(), "ReadPairRecord".into());
    req.insert("PairRecordID".into(), udid.into());
    req.insert("ClientVersionString".into(), LABEL.into());
    req.insert("kLibUSBMuxVersion".into(), Plist::Integer(3.into()));
    let ex = Exchange { limit, ..READ_PAIR_RECORD };
    let body = exchange_raw(addr, &req, ex).await?;
    let reply = parse_dict(&body, "usbmuxd.ReadPairRecord")?;
    match reply.get("PairRecordData").and_then(Plist::as_data) {
        Some(d) => PairingFile::from_bytes(d).map_err(|e| format!("usbmuxd.ReadPairRecord: {}", err_text(&e))),
        None => {
            let n = unsigned(reply.get("Number")).map(|n| format!(" (result {n})")).unwrap_or_default();
            Err(format!("usbmuxd.ReadPairRecord: no pairing record for {udid}{n}"))
        }
    }
}

/// English and Korean hints for `no_device`.
pub fn no_device_hint() -> String {
    t(
        "폰을 USB로 연결하거나, 무선 검색이 되도록 컴퓨터와 같은 LAN에 두고 화면을 켜세요. USB로 페어링한 폰이 검색에 나타나지 않으면 `ifa --udid <UDID> connect --ip <폰 IP>` 명령으로 주소를 검증해 저장할 수 있습니다. 처음 설정할 때 쓰는 명령은 `ifa setup`입니다.",
        "Connect the phone over USB, or keep it on the same LAN as the computer and wake its screen for wireless discovery. If a USB-paired phone is missing from the results, you can verify and save its address with `ifa --udid <UDID> connect --ip <phone IP>`. For first-time setup, run `ifa setup`.",
    )
}

pub fn multiple_devices_hint() -> String {
    t(
        "`--udid <UDID>` 옵션으로 폰 하나를 지정하거나 ~/.config/ifa/config.toml에 `udid = \"…\"` 설정을 추가하세요.",
        "Select one phone with `--udid <UDID>`, or add `udid = \"…\"` to ~/.config/ifa/config.toml.",
    )
}

/// The phone named by `--udid`, `IFA_UDID` or the config's `udid`, in that
/// order (cli.md §5 steps 1–3), without listing phones. The config is read
/// only when the first two are empty; one that fails to load is
/// `config_invalid`. A named UDID that is not ASCII letters, digits and `-`
/// is `invalid_argument` (daemon file names are built from it).
pub fn chosen(flag: Option<&str>) -> Res<Option<String>> {
    let named = if let Some(u) = flag.filter(|u| !u.is_empty()) {
        Some(u.to_string())
    } else if let Some(u) = crate::env::udid() {
        Some(u)
    } else {
        let config = crate::config::Config::load().map_err(|e| Fail::not_sent(codes::CONFIG_INVALID, e))?;
        config.udid().map(str::to_string)
    };
    match named {
        Some(u) if !crate::paths::valid_udid(&u) => {
            Err(Fail::invalid(format!("`{u}` is not a UDID (only ASCII letters, digits and `-`)")))
        }
        named => Ok(named),
    }
}

/// `chosen` where a broken config counts as no choice: the chosen phone of
/// `devices` and `diagnose` (config-env.md §1).
pub fn chosen_lenient(flag: Option<&str>) -> Option<String> {
    chosen(flag).ok().flatten()
}

/// The phone a command works on (cli.md §5): `chosen`, else the only phone
/// usbmuxd lists. The one phone chooser of ifa.
pub async fn select_phone(flag: Option<&str>) -> Res<String> {
    if let Some(u) = chosen(flag)? {
        return Ok(u);
    }
    only_phone().await
}

/// Step 4 of the selection alone: the one phone usbmuxd lists, or why
/// there is not exactly one. Never reads the flag, env or config.
pub async fn only_phone() -> Res<String> {
    let listed = listed_phones(|n| n == 1).await?;
    match listed.as_slice() {
        [(udid, _)] => Ok(udid.clone()),
        several => Err(Fail::not_sent(codes::MULTIPLE_DEVICES, format!("{} iPhones are connected", several.len()))
            .hint(multiple_devices_hint())
            .with("devices", devices_json(several))),
    }
}

/// Every phone usbmuxd lists, one UDID each, in listing order; none is
/// `no_device`. Never reads the flag, env or config.
pub async fn all_phones() -> Res<Vec<String>> {
    Ok(listed_phones(|n| n > 0).await?.into_iter().map(|(udid, _)| udid).collect())
}

fn devices_json(listed: &[(String, &'static str)]) -> Value {
    listed.iter().map(|(u, c)| json!({"udid": u, "connection": c})).collect()
}

/// The phones usbmuxd lists, at least one, with the `device_selection` event
/// noted; `fits` says whether that many phones answer the caller.
async fn listed_phones(fits: fn(usize) -> bool) -> Res<Vec<(String, &'static str)>> {
    let started = Instant::now();
    let listing = match list_devices().await {
        Ok(l) => l,
        Err(e) => {
            events::record(
                "device_selection",
                "error",
                started.elapsed().as_millis() as u64,
                json!({"devices": [], "count": 0, "error": e}),
            );
            return Err(Fail::not_sent(codes::USBMUXD_UNREACHABLE, e));
        }
    };
    let summary = listing.summary();
    let ms = started.elapsed().as_millis() as u64;
    let status = if fits(summary.len()) { "ok" } else { "error" };
    events::record("device_selection", status, ms, json!({"devices": devices_json(&summary), "count": summary.len()}));
    if summary.is_empty() {
        return Err(Fail::not_sent(codes::NO_DEVICE, "no iPhone is connected").hint(no_device_hint()));
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v6_sockaddr(sa_len: bool, family: u8, addr: [u8; 16], scope: u32) -> Vec<u8> {
        let mut b = vec![0u8; 28];
        if sa_len {
            b[0] = 28;
            b[1] = family;
        } else {
            b[0] = family;
        }
        b[8..24].copy_from_slice(&addr);
        b[24..28].copy_from_slice(&scope.to_ne_bytes());
        b
    }

    const FE80_1234: [u8; 16] = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0x34];

    #[test]
    fn device_protocol_t1_frame_lengths() {
        for len in [0u32, 15, 16 * 1024 * 1024 + 1] {
            let mut h = [0u8; 16];
            h[0..4].copy_from_slice(&len.to_le_bytes());
            h[4] = 1;
            h[8] = 8;
            assert_eq!(check_header(&h, &LIST_DEVICES).unwrap_err(), format!("invalid ListDevices frame length {len}"));
        }
        let mut h = [0u8; 16];
        h[0] = 16;
        h[4] = 1;
        h[8] = 8;
        h[12] = 9;
        assert_eq!(check_header(&h, &LIST_DEVICES).unwrap_err(), "unexpected ListDevices response header");
        h[12] = 0;
        assert_eq!(check_header(&h, &LIST_DEVICES).unwrap(), 0);
    }

    #[test]
    fn device_protocol_t3_network_addresses() {
        for fam in [10u8, 23, 30] {
            for sa_len in [false, true] {
                let a = decode_sockaddr(&v6_sockaddr(sa_len, fam, FE80_1234, 12), 0).unwrap();
                assert_eq!(a.to_string(), "fe80::1234%12", "family {fam} sa_len {sa_len}");
            }
        }
        assert_eq!(decode_sockaddr(&v6_sockaddr(true, 30, FE80_1234, 0), 7).unwrap().to_string(), "fe80::1234%7");
        assert!(decode_sockaddr(&v6_sockaddr(true, 30, FE80_1234, 0), 0).is_err());
        for n in [2usize, 16, 27] {
            let b = v6_sockaddr(true, 30, FE80_1234, 12);
            assert!(decode_sockaddr(&b[..n], 0).unwrap_err().contains("unsupported or truncated"));
        }
        assert_eq!(decode_sockaddr(&[2], 0).unwrap_err(), "missing socket address family");
        // BSD embedded scope in bytes 2–3.
        let mut emb = FE80_1234;
        emb[3] = 5;
        assert_eq!(decode_sockaddr(&v6_sockaddr(true, 30, emb, 0), 0).unwrap().to_string(), "fe80::1234%5");
        // IPv4 with sa_len 16.
        let mut v4 = vec![16u8, 2, 0xf2, 0x3e, 192, 0, 2, 1];
        v4.resize(16, 0);
        assert_eq!(decode_sockaddr(&v4, 0).unwrap().to_string(), "192.0.2.1");
    }

    fn row(id: u64, udid: &str, ctype: &str, net: Option<Vec<u8>>) -> Plist {
        let mut p = Dictionary::new();
        p.insert("SerialNumber".into(), udid.into());
        p.insert("ConnectionType".into(), ctype.into());
        if let Some(n) = net {
            p.insert("NetworkAddress".into(), Plist::Data(n));
        }
        let mut d = Dictionary::new();
        d.insert("DeviceID".into(), Plist::Integer(id.into()));
        d.insert("Properties".into(), Plist::Dictionary(p));
        Plist::Dictionary(d)
    }

    #[test]
    fn device_protocol_t2_bad_rows() {
        let mut reply = Dictionary::new();
        reply.insert(
            "DeviceList".into(),
            Plist::Array(vec![row(1, "PHONE", "USB", None), row(2, "OTHER", "Network", None)]),
        );
        let l = parse_listing(&reply).unwrap();
        assert_eq!(l.rows.len(), 1);
        assert_eq!(l.rows[0].connection, Conn::Usb);
        assert_eq!(l.warnings, vec!["DeviceList[1]: missing NetworkAddress"]);
        let mut bad = Dictionary::new();
        bad.insert("DeviceList".into(), "bad".into());
        assert_eq!(parse_listing(&bad).unwrap_err(), "ListDevices response has no DeviceList array");
        let mut all_bad = Dictionary::new();
        all_bad.insert("DeviceList".into(), Plist::Array(vec![row(2, "", "USB", None)]));
        assert_eq!(
            parse_listing(&all_bad).unwrap_err(),
            "no usable DeviceList entries: DeviceList[0]: missing SerialNumber"
        );
    }
}
