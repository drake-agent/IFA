//! `ifa view` (view.md): a small HTTP server on 127.0.0.1 that shows the
//! phone's screen live in a browser. One `view` stream from the daemon feeds
//! every open tab; a tab that joins after the stream's only keyframe gets a
//! fresh stream, which then replaces the old one for all tabs.

mod http;
mod hub;

use std::net::{Ipv4Addr, SocketAddr};

use tokio::net::TcpListener;

use crate::reply::{Fail, Res};

/// The page.
const PAGE: &str = include_str!("page.html");

/// Listen on 127.0.0.1 (`port` 0: any free port); the listener, the run's
/// viewing token and the URL that carries it.
pub async fn listen(port: u16) -> Res<(TcpListener, String, String)> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await.map_err(|e| {
        Fail::not_sent(crate::codes::LISTEN_FAILED, format!("cannot listen on 127.0.0.1:{port}: {e}"))
            .hint(crate::i18n::t("다른 --port를 고르세요.", "Pick another --port."))
    })?;
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let token = uuid::Uuid::new_v4().simple().to_string();
    let url = format!("http://127.0.0.1:{port}/?t={token}");
    Ok((listener, token, url))
}

/// Serve the page and the stream until Ctrl-C.
pub async fn serve(listener: TcpListener, token: String, udid: String, display: Option<i64>) {
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let hub = hub::Hub::start(udid, display);
    tokio::select! {
        _ = http::serve(listener, port, token, hub.clone()) => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    hub.stop();
}
