//! The accessibility service's DTX channel (accessibility.md §1) as an
//! `AxWire`, and ending `axauditd` (§4.3).

use std::time::Duration;

use async_trait::async_trait;
use idevice::ReadWrite;
use idevice::dvt::message::AuxValue;
use idevice::dvt::remote_server::RemoteServerClient;

use super::tunnel::{ServiceError, Tunnel};
use super::util::within;
use crate::ax::conn::AxWire;
use crate::model::link::normalize_path;

pub const AX_SERVICE: &str = "com.apple.accessibility.axAuditDaemon.remoteAXService";
const FROM_DEVICE: &str = "processDataFromRemoteDevice:";

/// DTX channel 0 of the accessibility service.
pub struct DtxWire {
    client: RemoteServerClient<Box<dyn ReadWrite>>,
}

impl DtxWire {
    /// Connect to the service; the error text is the reason.
    pub async fn connect(tunnel: &Tunnel) -> Result<DtxWire, String> {
        match tunnel.stream(AX_SERVICE).await {
            Ok(stream) => Ok(DtxWire { client: RemoteServerClient::new(stream) }),
            Err(ServiceError::Missing(_)) => Err(format!("the phone does not offer {AX_SERVICE}")),
            Err(ServiceError::Connect(e)) => Err(e),
        }
    }
}

/// The payload of a phone → host message, if it is one we read.
pub fn payload(msg: &idevice::dvt::message::Message) -> Option<Vec<u8>> {
    let selector = msg.data.as_ref().and_then(|d| d.as_string())?;
    if selector != FROM_DEVICE {
        return None;
    }
    match msg.aux.as_ref()?.values.first()? {
        AuxValue::Array(bytes) => Some(bytes.clone()),
        _ => None,
    }
}

#[async_trait]
impl AxWire for DtxWire {
    async fn send_request(&mut self) -> Result<(), String> {
        self.client
            .call_method(0, Some("clientNeedsAccessibility:"), Some(vec![AuxValue::archived_value(true)]), false)
            .await
            .map_err(|e| format!("clientNeedsAccessibility: failed: {e}"))
    }

    async fn send_question(&mut self, archive: Vec<u8>) -> Result<(), String> {
        self.client
            .call_method(0, Some("processDataFromHost:"), Some(vec![AuxValue::Array(archive)]), false)
            .await
            .map_err(|e| format!("processDataFromHost: failed: {e}"))
    }

    async fn recv(&mut self) -> Result<Vec<u8>, String> {
        loop {
            let msg = self.client.read_message(0).await.map_err(|e| e.to_string())?;
            if let Some(bytes) = payload(&msg) {
                return Ok(bytes);
            }
        }
    }
}

/// End the phone's `axauditd`: SIGABRT, 1.5 s, SIGKILL (errors of the
/// second ignored). The pid that was ended.
pub async fn end_axauditd(tunnel: &Tunnel) -> Result<u32, String> {
    let mut apps = super::apps::connect(tunnel).await?;
    let procs = within(Duration::from_secs(10), apps.list_processes()).await?;
    let pid = procs
        .iter()
        .find(|p| p.executable_url.as_ref().is_some_and(|u| normalize_path(&u.relative).ends_with("/axauditd")))
        .map(|p| p.pid)
        .ok_or("axauditd is not among the phone's processes")?;
    within(Duration::from_secs(10), apps.send_signal(pid, 6)).await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let _ = within(Duration::from_secs(10), apps.send_signal(pid, 9)).await;
    Ok(pid)
}
