//! The `wifi` check (device-protocol.md §16.1): usbmuxd's rows for the
//! phone and its wireless flags, read (and with `--fix-wifi` set) over USB.

use std::time::Duration;

use super::{Check, Status, pick};
use crate::wireless::Report;

/// What the `wifi` check is judged on.
#[derive(Debug, Clone)]
pub(super) struct WifiFacts {
    /// The route doctor opened: `usb`, `wifi`, or none.
    pub connection: Option<String>,
    /// usbmuxd rows for the phone: (USB entry, Network entry), or the error.
    pub listing: Result<(bool, bool), String>,
    /// The wireless flags, when they were inspected over USB.
    pub report: Option<Report>,
}

fn flag(report: Option<&Report>, key: &str) -> Option<bool> {
    report.and_then(|r| r.flags.iter().find(|(k, _)| k == key).and_then(|(_, v)| *v))
}

pub(super) fn wifi_check(f: &WifiFacts, ko: bool) -> Check {
    let report = f.report.as_ref();
    let network = matches!(f.listing, Ok((_, true)));
    let wifi_route = f.connection.as_deref() == Some("wifi");
    let flags_read = report.is_some_and(|r| r.flags.iter().any(|(_, v)| v.is_some()));
    if f.connection.is_none() && !flags_read && !network {
        return Check::new("wifi", false, Status::Skipped).detail("phone not reachable");
    }
    let mut parts = vec![match &f.listing {
        Ok((_, true)) if f.connection.as_deref() == Some("usb") => "reachable over Wi-Fi as well as USB".to_string(),
        Ok((_, true)) => "usbmuxd Network entry present".to_string(),
        Ok((_, false)) => "no usbmuxd Network entry".to_string(),
        Err(e) => format!("could not check usbmuxd Network entry: {e}"),
    }];
    if let Some(r) = report.filter(|r| !r.detail.is_empty()) {
        parts.push(r.detail.clone());
    }
    if wifi_route && !network {
        parts.push("direct IP route selected; reachability is checked by the required checks".into());
    }
    let detail = parts.join("; ");
    let fixed = report.is_some_and(|r| !r.changed.is_empty());
    let warn =
        |action: String| Check::new("wifi", false, Status::Warn).detail(detail.clone()).action(action).fixed(fixed);

    if f.listing.is_err() {
        return warn(pick(
            ko,
            "usbmuxd에서 무선 연결 정보를 읽어 오지 못했어요. 컴퓨터의 Apple 기기 서비스와 USB 연결 상태를 점검한 다음 `ifa doctor`를 다시 실행하세요.",
            "Could not query wireless connections from usbmuxd. Check the computer's Apple device service and USB connection, then run `ifa doctor` again.",
        ));
    }
    if network {
        return Check::new("wifi", false, Status::Ok).detail(detail).fixed(fixed);
    }
    if wifi_route {
        return Check::new("wifi", false, Status::Info).detail(detail);
    }
    if flag(report, "SupportsWifi") == Some(false) && flag(report, "SupportsWifiSyncing") == Some(false) {
        return warn(pick(
            ko,
            "기기에서 SupportsWifi=false, SupportsWifiSyncing=false로 보고하고 있어요. 무선 설정은 자동으로 변경하지 않았어요. USB로 연결해서 사용하세요.",
            "The device reports SupportsWifi=false and SupportsWifiSyncing=false. Wireless settings were not changed automatically. Use USB.",
        ));
    }
    let off: Vec<&str> = ["EnableWifiConnections", "EnableWifiDebugging"]
        .into_iter()
        .filter(|k| flag(report, k) == Some(false))
        .collect();
    if !off.is_empty() {
        let keys = off.join(" / ");
        return warn(if ko {
            format!(
                "기기의 무선 디버깅/Wi-Fi 연결 플래그({keys})가 꺼져 있어요. USB 연결을 유지한 상태에서 `ifa setup --fix-wifi` 또는 `ifa doctor --fix-wifi`를 실행하세요. 직접 설정하려면 Finder의 \"Wi-Fi 연결 시 이 iPhone 보기\"(Windows에서는 Apple Devices)와 Xcode의 \"Connect via network\"를 확인하세요. 자동 설정에 실패한 경우에는 detail에서 내용을 확인하세요."
            )
        } else {
            format!(
                "The device's wireless debugging/Wi-Fi connection flags ({keys}) are off. With USB connected, run `ifa setup --fix-wifi` or `ifa doctor --fix-wifi`. For manual setup, check Finder's \"Show this iPhone when on Wi-Fi\" (Apple Devices on Windows) and Xcode's \"Connect via network\". Any automatic setup failure is in detail."
            )
        });
    }
    if flag(report, "EnableWifiConnections") == Some(true) && flag(report, "EnableWifiDebugging") == Some(true) {
        return warn(pick(
            ko,
            "EnableWifiConnections와 EnableWifiDebugging이 모두 켜져 있는데 usbmuxd에 Network 연결이 보이지 않아요. 같은 LAN에 연결되어 있는지, AP/클라이언트 격리가 설정되어 있는지, mDNS/Bonjour(_apple-mobdev2._tcp.local.)가 차단되어 있는지 확인하세요. 폰 IP를 알고 있다면 `ifa --udid <UDID> connect --ip <폰 IP>`로 등록하세요. 설정을 방금 켰다면 잠시 기다린 뒤 `ifa doctor`를 다시 실행하세요.",
            "EnableWifiConnections and EnableWifiDebugging are both on, but usbmuxd has no Network connection. Check the same LAN, AP/client isolation, and whether mDNS/Bonjour (_apple-mobdev2._tcp.local.) is blocked. If the phone IP is known, register it with `ifa --udid <UDID> connect --ip <phone IP>`. If just enabled, run `ifa doctor` again shortly.",
        ));
    }
    warn(pick(
        ko,
        "기기의 무선 플래그를 확인할 수 없었어요(detail 참고). USB로 연결하고 기기 잠금을 해제한 뒤, 이 컴퓨터를 신뢰하도록 설정하고 `ifa doctor`를 다시 실행하세요. 무선 설정은 Finder/Apple Devices와 Xcode의 \"Connect via network\"에서도 확인하세요.",
        "Could not confirm the device's wireless flags (see detail). Connect by USB, unlock and trust this computer, then run `ifa doctor` again. Wireless settings can also be checked in Finder/Apple Devices and Xcode's \"Connect via network\".",
    ))
}

pub(super) async fn wifi_facts(udid: &str, connection: Option<String>, fix: bool) -> WifiFacts {
    let listing = match tokio::time::timeout(Duration::from_secs(3), crate::usbmux::list_devices()).await {
        Ok(Ok(l)) => {
            let rows = l.rows.iter().filter(|r| r.udid.eq_ignore_ascii_case(udid));
            let (mut usb, mut net) = (false, false);
            for r in rows {
                match r.connection {
                    crate::usbmux::Conn::Usb => usb = true,
                    crate::usbmux::Conn::Network => net = true,
                    crate::usbmux::Conn::Unknown => {}
                }
            }
            Ok((usb, net))
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err("usbmuxd ListDevices timed out after 3 s".to_string()),
    };
    let mut report = None;
    let mut listing = listing;
    if let Ok((true, net)) = listing {
        let r = crate::wireless::inspect(udid, fix).await;
        if !r.changed.is_empty() && !net && matches!(crate::wireless::wait_network(udid).await, Ok(true)) {
            listing = Ok((true, true));
        }
        report = Some(r);
    }
    WifiFacts { connection, listing, report }
}
