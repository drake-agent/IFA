//! The daemon's end of the client connection (a Unix socket or a Windows named
//! pipe): opens it and hands each connection to the request path.

use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use super::Daemon;
use super::request::serve;
#[cfg(unix)]
use super::response::Back;
use crate::client::Endpoint;
use crate::log;

#[cfg(unix)]
pub(super) type Listener = tokio::net::UnixListener;

#[cfg(unix)]
pub(super) fn bind(ep: &Endpoint) -> Result<Listener, String> {
    let _ = std::fs::remove_file(&ep.sock);
    let l = tokio::net::UnixListener::bind(&ep.sock).map_err(|e| format!("{}: {e}", ep.sock.display()))?;
    crate::paths::set_mode(&ep.sock, 0o600).map_err(|e| format!("{}: {e}", ep.sock.display()))?;
    Ok(l)
}

#[cfg(unix)]
pub(super) async fn accept_loop(listener: Listener, daemon: Arc<Daemon>) {
    loop {
        match listener.accept().await {
            Ok((s, _)) => {
                let d = daemon.clone();
                let back = Back::of(&s);
                tokio::spawn(async move { serve(d, Box::new(s), back).await });
            }
            Err(e) => {
                log::line(&format!("connection error: {e}"));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[cfg(windows)]
pub(super) type Listener = tokio::net::windows::named_pipe::NamedPipeServer;

#[cfg(windows)]
fn pipe_server(ep: &Endpoint, first: bool) -> std::io::Result<Listener> {
    tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .create(&ep.sock)
}

#[cfg(windows)]
pub(super) fn bind(ep: &Endpoint) -> Result<Listener, String> {
    pipe_server(ep, true).map_err(|e| format!("{}: {e}", ep.sock.display()))
}

#[cfg(windows)]
pub(super) async fn accept_loop(mut server: Listener, daemon: Arc<Daemon>) {
    loop {
        if let Err(e) = server.connect().await {
            log::line(&format!("connection error: {e}"));
            continue;
        }
        let next = match pipe_server(&daemon.ep, false) {
            Ok(n) => n,
            Err(e) => {
                log::line(&format!("connection error: {e}"));
                return;
            }
        };
        let conn = std::mem::replace(&mut server, next);
        let d = daemon.clone();
        tokio::spawn(async move { serve(d, Box::new(conn), None).await });
    }
}
