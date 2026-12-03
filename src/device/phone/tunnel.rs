//! The CoreDevice tunnel: route, CoreDeviceProxy, the userspace TCP stack,
//! RSD (device-protocol.md §5), liveness (§15.1) and service connections
//! by name (§6).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use idevice::{IdeviceService, ReadWrite};
use serde_json::json;

use super::util::within;
use crate::route::Route;

/// Each tunnel step's limit.
pub const STEP: Duration = Duration::from_secs(12);

/// Why a service could not be reached.
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceError {
    /// RSD does not list it.
    Missing(String),
    /// Connecting failed: the error text.
    Connect(String),
}

/// Start the `IFA_PCAP` capture of one tunnel as `<dir>/<udid>-tunnel-<ms>.pcap`.
/// It never touches an existing file: a name already taken, a phone id that
/// is not a plain file-name part, or any other failure is a warning and the
/// tunnel runs without a capture. Returns the file it writes to.
pub async fn start_capture(
    adapter: &mut idevice::tcp::adapter::Adapter,
    dir: &std::path::Path,
    udid: &str,
    ms: u64,
) -> Option<std::path::PathBuf> {
    if !crate::paths::valid_udid(udid) {
        tracing::warn!("no packet capture: the phone id is not a plain file name");
        return None;
    }
    let path = dir.join(format!("{udid}-tunnel-{ms}.pcap"));
    match adapter.pcap(&path).await {
        Ok(()) => Some(path),
        Err(e) => {
            tracing::warn!("cannot write the packet capture {}: {e}", path.display());
            None
        }
    }
}

/// An open tunnel and everything that lives with it.
pub struct Tunnel {
    pub handle: AdapterHandle,
    pub handshake: RsdHandshake,
    /// `usb` or `wifi`.
    pub connection: String,
    pub open_ms: u64,
    heartbeat_ended: Option<Arc<AtomicBool>>,
    /// Kept for lockdown questions and so the Wi-Fi heartbeat runs.
    pub route: Option<Route>,
}

fn record(stage: &str, status: &str, started: Instant, details: serde_json::Value) {
    crate::events::record(stage, status, started.elapsed().as_millis() as u64, details);
}

/// Run one numbered step with its limit, recording it; errors read `<step>: <e>`.
async fn step<T, E: std::fmt::Display>(
    name: &str,
    fut: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, String> {
    let started = Instant::now();
    match within(STEP, fut).await {
        Ok(v) => {
            record(name, "ok", started, json!({}));
            Ok(v)
        }
        Err(e) => {
            record(name, "error", started, json!({"error": e}));
            Err(format!("{name}: {e}"))
        }
    }
}

impl Tunnel {
    /// Bring a tunnel up for this phone; the error is the whole chain.
    pub fn open(udid: &str) -> Boxed<'_, Result<Tunnel, String>> {
        Box::pin(async move {
            let route = step("Route", async { crate::route::open(udid).await }).await?;
            Tunnel::over(route, udid).await
        })
    }

    /// Bring a tunnel up over an opened route to the phone `udid`.
    pub fn over(route: Route, udid: &str) -> Boxed<'static, Result<Tunnel, String>> {
        Box::pin(Tunnel::bring_up(route, udid.to_string()))
    }

    async fn bring_up(route: Route, udid: String) -> Result<Tunnel, String> {
        let started = Instant::now();
        let proxy = step("CoreDeviceProxy", async { CoreDeviceProxy::connect(&*route.provider).await }).await?;
        let info = proxy.tunnel_info().clone();
        info.client_address.parse::<std::net::IpAddr>().map_err(|e| format!("tunnel client address: {e}"))?;
        info.server_address.parse::<std::net::IpAddr>().map_err(|e| format!("tunnel server address: {e}"))?;
        let mut adapter = proxy.create_software_tunnel().map_err(|e| format!("TCP stack: {e}"))?;
        if let Some(dir) = crate::env::pcap_dir() {
            start_capture(&mut adapter, &dir, &udid, crate::clock::unix_ms()).await;
        }
        let mut handle = adapter.to_async_handle();
        let rsd_port = info.server_rsd_port;
        let stream = step("RSD connect", async { handle.connect(rsd_port).await }).await?;
        let handshake = step("RSD handshake", async { RsdHandshake::new(stream).await }).await?;
        let open_ms = started.elapsed().as_millis() as u64;
        Ok(Tunnel {
            handle,
            handshake,
            connection: route.connection.clone(),
            open_ms,
            heartbeat_ended: route.heartbeat_ended.clone(),
            route: Some(route),
        })
    }

    /// A tunnel from parts (tests, and probes that bring their own route).
    pub fn from_parts(
        handle: AdapterHandle,
        handshake: RsdHandshake,
        connection: &str,
        heartbeat_ended: Option<Arc<AtomicBool>>,
    ) -> Tunnel {
        Tunnel { handle, handshake, connection: connection.into(), open_ms: 0, heartbeat_ended, route: None }
    }

    /// `heartbeat ended` or `tunnel task ended` once the tunnel is dead.
    pub async fn dead_reason(&self) -> Option<&'static str> {
        if self.heartbeat_ended.as_ref().is_some_and(|f| f.load(Ordering::SeqCst)) {
            return Some("heartbeat ended");
        }
        // The stack's task answers a bind at once while it runs; a send to a
        // task that ended fails at once. A busy task counts as alive.
        match tokio::time::timeout(Duration::from_millis(300), self.handle.bind_udp(0)).await {
            Ok(Err(_)) => Some("tunnel task ended"),
            _ => None,
        }
    }

    pub fn offers(&self, name: &str) -> bool {
        self.handshake.services.contains_key(name)
    }

    pub fn features(&self, name: &str) -> Vec<String> {
        self.handshake.services.get(name).and_then(|s| s.features.clone()).unwrap_or_default()
    }

    pub fn port(&self, name: &str) -> Option<u16> {
        self.handshake.services.get(name).map(|s| s.port)
    }

    /// One TCP connection to a service by name (12 s).
    pub async fn stream(&self, name: &str) -> Result<Box<dyn ReadWrite>, ServiceError> {
        let port = self.port(name).ok_or_else(|| ServiceError::Missing(name.to_string()))?;
        let mut handle = self.handle.clone();
        match within(STEP, async move { handle.connect(port).await }).await {
            Ok(s) => Ok(Box::new(s)),
            Err(e) => Err(ServiceError::Connect(e)),
        }
    }

    /// Stop the stack (everything opened on it dies with it).
    pub async fn close(mut self) {
        let _ = self.handle.close().await;
    }

    /// Close the stack under its open connections, as a pulled cable would.
    pub async fn sever(&self) {
        let mut h = self.handle.clone();
        let _ = h.close().await;
    }
}

/// A boxed future that is `Send` (keeps generic service futures from
/// spoiling the `Send` proof of the callers' futures).
pub type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// A connected client of an RSD service, built from a fresh stream.
pub fn client<'a, T: idevice::RsdService + Send + 'a>(
    tunnel: &'a Tunnel,
    name: &'a str,
) -> Boxed<'a, Result<T, ServiceError>> {
    Box::pin(async move {
        let stream = tunnel.stream(name).await?;
        within(STEP, T::from_stream(stream)).await.map_err(ServiceError::Connect)
    })
}

#[cfg(test)]
pub mod testing {
    //! A tunnel over an in-memory pipe, for tests.
    use super::*;
    use std::collections::HashMap;

    /// A tunnel whose peer is the returned end of a pipe. Dropping that end
    /// ends the stack's task.
    pub fn fake(heartbeat: Option<Arc<AtomicBool>>) -> (Tunnel, tokio::io::DuplexStream) {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let adapter =
            idevice::tcp::adapter::Adapter::new(Box::new(ours), "fd00::1".parse().unwrap(), "fd00::2".parse().unwrap());
        let handshake = RsdHandshake {
            services: HashMap::new(),
            protocol_version: 0,
            properties: HashMap::new(),
            uuid: String::new(),
        };
        (Tunnel::from_parts(adapter.to_async_handle(), handshake, "wifi", heartbeat), theirs)
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    fn adapter() -> (idevice::tcp::adapter::Adapter, tokio::io::DuplexStream) {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let a =
            idevice::tcp::adapter::Adapter::new(Box::new(ours), "fd00::1".parse().unwrap(), "fd00::2".parse().unwrap());
        (a, theirs)
    }

    #[tokio::test]
    async fn capture_name_carries_the_phone() {
        let dir = tempfile::tempdir().unwrap();
        let (mut a, _peer) = adapter();
        let path = start_capture(&mut a, dir.path(), "00000000-AAAAAAAAAAAAAAAA", 1700000000000).await.unwrap();
        assert_eq!(path, dir.path().join("00000000-AAAAAAAAAAAAAAAA-tunnel-1700000000000.pcap"));
        // The libpcap global header is written at once.
        assert_eq!(std::fs::read(&path).unwrap()[..4], 0xa1b2c3d4_u32.to_le_bytes());
    }

    #[tokio::test]
    async fn capture_never_overwrites_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let taken = dir.path().join("00000000-AAAAAAAAAAAAAAAA-tunnel-1700000000000.pcap");
        std::fs::write(&taken, b"another run's capture").unwrap();
        let (mut a, _peer) = adapter();
        assert_eq!(start_capture(&mut a, dir.path(), "00000000-AAAAAAAAAAAAAAAA", 1700000000000).await, None);
        assert_eq!(std::fs::read(&taken).unwrap(), b"another run's capture");
    }

    #[tokio::test]
    async fn capture_skips_a_phone_id_that_is_not_a_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let (mut a, _peer) = adapter();
        assert_eq!(start_capture(&mut a, dir.path(), "../escape", 1).await, None);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
