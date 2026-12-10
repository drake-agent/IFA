//! `ifa devices` (cli.md §7.1, device-protocol.md §2.7): the phones usbmuxd
//! lists, plus the chosen phone's saved address, probed where allowed.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::addr;
use crate::reply::Fields;
use crate::reply::{Fail, Res, obj};
use crate::route;
use crate::usbmux::{self, Conn, Listing};

/// Entries from a listing, one per UDID.
pub fn entries(listing: &Listing) -> Vec<Map<String, Value>> {
    listing
        .summary()
        .into_iter()
        .map(|(udid, conn)| {
            let mut e = obj([
                ("udid", json!(udid)),
                ("connection", json!(conn)),
                ("source", json!("usbmuxd")),
                ("transport", json!(if conn == "wifi" { "tcp" } else { "usbmuxd" })),
                ("listed_by_usbmuxd", json!(true)),
            ]);
            if conn == "wifi" {
                let ip = listing
                    .rows
                    .iter()
                    .find(|r| r.connection == Conn::Network && r.udid.eq_ignore_ascii_case(&udid))
                    .and_then(|r| r.address.as_ref())
                    .map(|a| a.to_string());
                e.insert("ip".into(), json!(ip));
            }
            e
        })
        .collect()
}

async fn probe(entry: &mut Map<String, Value>) {
    let udid = entry["udid"].as_str().unwrap_or_default().to_string();
    let paired =
        matches!(tokio::time::timeout(Duration::from_secs(4), usbmux::read_pair_record(&udid)).await, Ok(Ok(_)));
    let mut version: Option<String> = None;
    let mut model: Option<String> = None;
    if paired {
        match route::open_with_identity(&udid).await {
            Ok((r, identity)) => {
                entry.insert("connection".into(), json!(r.connection));
                entry.insert("transport".into(), json!(if r.connection == "wifi" { "tcp" } else { "usbmuxd" }));
                entry.insert("source".into(), json!(r.source));
                if let Some(a) = &r.address {
                    entry.insert("ip".into(), json!(a));
                }
                match identity {
                    Some(i) => (version, model) = (i.ios_version, i.model),
                    None => (version, model) = route::usb_identity(r.provider.as_ref()).await,
                }
                route::confirm(&udid, &r);
            }
            Err(e) => {
                entry.insert("connection_error".into(), json!(e));
            }
        }
    }
    let ready = paired && version.is_some();
    let state = if !paired {
        "not paired"
    } else if ready {
        "ready"
    } else {
        "unreachable"
    };
    entry.insert("paired".into(), json!(paired));
    entry.insert("ios_version".into(), json!(version));
    entry.insert("model".into(), json!(model));
    entry.insert("ready".into(), json!(ready));
    entry.insert("state".into(), json!(state));
}

/// `selected`: the phone `usbmux::chosen_lenient` names, if any.
pub async fn run(selected: Option<String>) -> Res<Fields> {
    let (listing, discovery_error) = match usbmux::list_devices().await {
        Ok(l) => (l, None),
        Err(e) => (Listing::default(), Some(e)),
    };
    let mut list = entries(&listing);
    if let Some(sel) = &selected {
        let listed = list.iter().any(|e| e["udid"].as_str().is_some_and(|u| u.eq_ignore_ascii_case(sel)));
        if !listed && let Some(a) = addr::load_saved(sel) {
            list.push(obj([
                ("udid", json!(sel)),
                ("connection", json!("wifi")),
                ("source", json!("cached_wifi_address")),
                ("transport", json!("tcp")),
                ("listed_by_usbmuxd", json!(false)),
                ("ip", json!(a.to_string())),
            ]));
        }
    }
    if list.is_empty()
        && let Some(e) = &discovery_error
    {
        return Err(Fail::not_sent(crate::codes::USBMUXD_UNREACHABLE, e.clone()));
    }
    let selected_ref = selected.as_deref();
    futures::future::join_all(list.iter_mut().map(|e| async move {
        let contact = match selected_ref {
            None => true,
            Some(s) => e["udid"].as_str().is_some_and(|u| u.eq_ignore_ascii_case(s)),
        };
        if contact {
            probe(e).await;
        } else {
            e.insert("state".into(), json!("not selected"));
            e.insert("ready".into(), json!(false));
        }
    }))
    .await;
    Ok(obj([
        ("count", json!(list.len())),
        ("selected", json!(selected)),
        ("devices", Value::Array(list.into_iter().map(Value::Object).collect())),
        ("discovery_error", json!(discovery_error)),
        ("discovery_warnings", json!(listing.warnings)),
    ]))
}
