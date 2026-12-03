//! `ifa connect --ip <address>`: verify a paired phone at an address over a
//! paired lockdown session and save the address (device-protocol.md §2.8).
//! Stopping the phone's daemon afterwards is the CLI's part.

use async_trait::async_trait;
use serde_json::json;

use crate::addr::{self, WifiAddr};
use crate::i18n::t;
use crate::paths;
use crate::reply::Fields;
use crate::reply::{Fail, Res, obj};
use crate::route::{self, Identity};
use crate::usbmux;

/// Reads the pairing record and runs the identity check at an address.
#[async_trait]
pub trait Probe: Sync {
    async fn identify(&self, udid: &str, addr: &WifiAddr) -> Result<Identity, Fail>;
}

/// The real probe: usbmuxd `ReadPairRecord`, then the 25 s paired-session
/// identity check over direct TCP.
pub struct DirectProbe;

#[async_trait]
impl Probe for DirectProbe {
    async fn identify(&self, udid: &str, addr: &WifiAddr) -> Result<Identity, Fail> {
        let pairing = usbmux::read_pair_record(udid).await.map_err(|e| {
            Fail::not_sent(crate::codes::NOT_PAIRED, format!("cannot get this phone's pairing record: {e}"))
        })?;
        let provider = route::tcp_provider(addr, pairing);
        route::identity_with_provider(&provider, route::IDENTITY_LIMIT).await.map_err(|f| f.hint(identity_hint()))
    }
}

pub fn identity_hint() -> String {
    t(
        "아이폰을 깨워 잠금을 해제하고 IP 주소가 맞는지 확인하세요. 처음 페어링한다면 USB로 연결한 뒤 폰에서 '이 컴퓨터 신뢰'를 탭하세요.",
        "Wake and unlock the iPhone, then check its IP address. For first-time pairing, connect over USB and tap Trust This Computer on the phone.",
    )
}

pub fn success_hint() -> String {
    t(
        "주소가 저장되었습니다. 같은 UDID를 read, doctor, MCP, 스크립트에 사용해 주세요. 개발자 서비스가 준비되었는지는 doctor로 확인해 주세요.",
        "The address has been saved. Use the same UDID with read, doctor, MCP and scripts. Use doctor to check whether developer services are ready.",
    )
}

pub async fn run(udid: &str, ip: &str) -> Res<Fields> {
    run_with(udid, ip, &DirectProbe).await
}

/// `run` with the probe given (tests use a fake).
pub async fn run_with(udid: &str, ip: &str, probe: &dyn Probe) -> Res<Fields> {
    if !paths::valid_udid(udid) {
        return Err(Fail::invalid("UDID must contain only ASCII letters, digits and hyphens"));
    }
    let addr = WifiAddr::parse(ip).map_err(Fail::invalid)?;
    let identity = probe.identify(udid, &addr).await?;
    if !identity.udid.eq_ignore_ascii_case(udid) {
        return Err(Fail::not_sent(crate::codes::WIFI_DEVICE_MISMATCH, "the address belongs to a different iPhone")
            .hint(identity_hint())
            .with("expected_udid", udid)
            .with("observed_udid", identity.udid));
    }
    addr::save(udid, &addr).map_err(|e| {
        Fail::not_sent(crate::codes::CONNECTION_SAVE_FAILED, format!("cannot save the verified address: {e}"))
    })?;
    Ok(obj([
        ("udid", json!(udid)),
        ("connection", json!("wifi")),
        ("source", json!("direct_ip")),
        ("ip", json!(addr.to_string())),
        ("paired", json!(true)),
        ("udid_verified", json!(true)),
        ("address_saved", json!(true)),
        ("ios_version", json!(identity.ios_version)),
        ("model", json!(identity.model)),
        ("hint", json!(success_hint())),
    ]))
}
