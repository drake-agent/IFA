//! The HTTP side of `ifa view`: one page and one stream, on 127.0.0.1 only.
//! A request must name this server in its `Host` header, so a page of
//! another site that points a name of its own at 127.0.0.1 gets nothing.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::hub::Hub;

/// The longest request head read.
const MAX_HEAD: usize = 8 * 1024;
/// How long a request head may take to arrive.
const HEAD_LIMIT: Duration = Duration::from_secs(5);
/// A write to a tab that takes longer than this drops the tab.
const WRITE_LIMIT: Duration = Duration::from_secs(5);

pub async fn serve(listener: TcpListener, port: u16, token: String, hub: Arc<Hub>) {
    let token: Arc<str> = token.into();
    loop {
        match listener.accept().await {
            Ok((s, peer)) => {
                if !peer.ip().is_loopback() {
                    continue;
                }
                let (hub, token) = (hub.clone(), token.clone());
                tokio::spawn(async move { conn(s, port, &token, hub).await });
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// What a request asks for.
#[derive(Debug, PartialEq)]
pub enum Route {
    Page,
    Stream,
    NotFound,
    /// Not a GET.
    Method,
    /// A `Host` that is not this server.
    Forbidden,
    /// The stream asked without this run's token.
    Unauthorized,
    Bad,
}

/// Route a request head.
pub fn route(head: &str, port: u16, token: &str) -> Route {
    let mut lines = head.split("\r\n");
    let Some(first) = lines.next() else { return Route::Bad };
    let mut parts = first.split(' ');
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else { return Route::Bad };
    let host = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.trim().to_ascii_lowercase());
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !host.is_some_and(|h| ours.contains(&h)) {
        return Route::Forbidden;
    }
    if method != "GET" {
        return Route::Method;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    match path {
        "/" | "/index.html" => Route::Page,
        "/stream" if query.split('&').any(|kv| kv.strip_prefix("t=").is_some_and(|t| same(t, token))) => Route::Stream,
        "/stream" => Route::Unauthorized,
        _ => Route::NotFound,
    }
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn read_head(s: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let read = async {
        loop {
            let n = s.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                return Some(String::from_utf8_lossy(&buf[..end]).to_string());
            }
            if buf.len() > MAX_HEAD {
                return None;
            }
        }
    };
    tokio::time::timeout(HEAD_LIMIT, read).await.ok().flatten()
}

fn plain(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn conn(mut s: TcpStream, port: u16, token: &str, hub: Arc<Hub>) {
    let _ = s.set_nodelay(true);
    let Some(head) = read_head(&mut s).await else { return };
    let answer = match route(&head, port, token) {
        Route::Page => format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
             Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
             connect-src 'self'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n{}",
            super::PAGE.len(),
            super::PAGE
        ),
        Route::Stream => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\n\
                        X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n";
            if s.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            stream(s, hub).await;
            return;
        }
        Route::NotFound => plain("404 Not Found", "not found\n"),
        Route::Method => plain("405 Method Not Allowed", "only GET\n"),
        Route::Forbidden => plain("403 Forbidden", "this server answers only http://127.0.0.1 or localhost\n"),
        Route::Unauthorized => plain("401 Unauthorized", "open the URL that `ifa view` printed\n"),
        Route::Bad => plain("400 Bad Request", "bad request\n"),
    };
    let _ = s.write_all(answer.as_bytes()).await;
    let _ = s.shutdown().await;
}

/// One tab's stream: the hub's records until the tab goes away.
async fn stream(s: TcpStream, hub: Arc<Hub>) {
    let (mut rd, mut wr) = s.into_split();
    let mut rx = hub.join();
    let mut buf = [0u8; 256];
    loop {
        tokio::select! {
            rec = rx.recv() => match rec {
                Some(bytes) => {
                    let sent = tokio::time::timeout(WRITE_LIMIT, wr.write_all(&bytes)).await;
                    if !matches!(sent, Ok(Ok(()))) {
                        return;
                    }
                }
                None => return,
            },
            n = rd.read(&mut buf) => match n {
                Ok(n) if n > 0 => {}
                _ => return,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(target: &str, host: &str) -> String {
        format!("GET {target} HTTP/1.1\r\nHost: {host}\r\nAccept: */*")
    }

    const T: &str = "0123456789abcdef";

    #[test]
    fn routes_and_hosts() {
        assert_eq!(route(&head("/", "127.0.0.1:7000"), 7000, T), Route::Page);
        assert_eq!(route(&head("/index.html", "localhost:7000"), 7000, T), Route::Page);
        assert_eq!(route(&head("/stream?x=1&t=0123456789abcdef", "LOCALHOST:7000"), 7000, T), Route::Stream);
        assert_eq!(route(&head("/stream", "127.0.0.1:7000"), 7000, T), Route::Unauthorized);
        assert_eq!(route(&head("/stream?t=0123456789abcdee", "127.0.0.1:7000"), 7000, T), Route::Unauthorized);
        assert_eq!(route(&head("/stream?t=", "127.0.0.1:7000"), 7000, T), Route::Unauthorized);
        assert_eq!(route(&head("/stream?t=0123456789abcdef", "attacker.example:7000"), 7000, T), Route::Forbidden);
        assert_eq!(route(&head("/other", "127.0.0.1:7000"), 7000, T), Route::NotFound);
        assert_eq!(route(&head("/", "attacker.example:7000"), 7000, T), Route::Forbidden);
        assert_eq!(route(&head("/", "127.0.0.1:7001"), 7000, T), Route::Forbidden);
        assert_eq!(route(&head("/", "127.0.0.1"), 7000, T), Route::Forbidden);
        assert_eq!(route("GET / HTTP/1.1\r\nAccept: */*", 7000, T), Route::Forbidden);
        assert_eq!(route("POST / HTTP/1.1\r\nHost: 127.0.0.1:7000", 7000, T), Route::Method);
        assert_eq!(route("nonsense", 7000, T), Route::Bad);
    }
}
