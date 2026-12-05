//! view.md acceptance tests for `ifa view`, against a fake daemon.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::*;
use serde_json::{Value, json};

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start `ifa view --port 0`; the child and the start line.
fn start(sb: &Sandbox) -> (Running, Value) {
    let mut child =
        sb.cmd().args(["view", "--port", "0"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(out).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = rx.recv_timeout(Duration::from_secs(10)).expect("a start line");
    let v: Value = serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("{e}: {line:?}"));
    (Running(child), v)
}

fn port_of(v: &Value) -> u16 {
    let url = v["url"].as_str().unwrap();
    let rest = url.strip_prefix("http://127.0.0.1:").unwrap();
    rest.split('/').next().unwrap().parse().unwrap()
}

/// The viewing token in the printed URL.
fn token_of(v: &Value) -> String {
    let url = v["url"].as_str().unwrap();
    let t = url.split_once("/?t=").expect("a token in the URL").1;
    assert_eq!(t.len(), 32, "{url}");
    assert!(t.bytes().all(|b| b.is_ascii_hexdigit()), "{url}");
    t.to_string()
}

/// A raw request; the answer read until the server closes or `until` holds.
fn get(port: u16, head: &str, until: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    s.write_all(head.as_bytes()).unwrap();
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline && !until(&got) {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(_) => {}
        }
    }
    got
}

fn records(body: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 5 <= body.len() {
        let len = u32::from_be_bytes([body[at + 1], body[at + 2], body[at + 3], body[at + 4]]) as usize;
        if at + 5 + len > body.len() {
            break;
        }
        out.push((body[at], body[at + 5..at + 5 + len].to_vec()));
        at += 5 + len;
    }
    out
}

fn body_of(answer: &[u8]) -> &[u8] {
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n").map_or(answer.len(), |p| p + 4);
    &answer[end..]
}

#[test]
fn view_t02_a_port_in_use_is_listen_failed() {
    let sb = Sandbox::new();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let o = sb.run(&["view", "--port", &port]);
    assert_eq!(code(&o), 1);
    let v = json_out(&o);
    assert_eq!(v["error"]["code"], "listen_failed");
    assert_eq!(v["outcome"], "not_sent");
    assert!(v["error"]["message"].as_str().unwrap().starts_with("cannot listen on 127.0.0.1:"), "{v}");
}

#[test]
fn view_t03_routes_hosts_and_the_stream() {
    let sb = Sandbox::new();
    let setup = json!({"codec": "hvc1.1.6.L153.90", "description": "01", "width": 4, "height": 8,
                       "display": 1, "scale": 3.0, "turn": "rot0"});
    // The reply line, then one frame record (key, timestamp 1, one byte), ASCII only.
    let mut reply = json!({"ok": true, "outcome": "done", "elapsed_ms": 1});
    reply.as_object_mut().unwrap().extend(setup.as_object().unwrap().clone());
    let frame = String::from_utf8(vec![2, 0, 0, 0, 6, 1, 0, 0, 0, 1, b'A']).unwrap();
    let out = format!("{reply}\n{frame}");
    let daemon = sb.fake_daemon(move |req| (req["cmd"] == "view").then(|| out.clone()));
    let (_child, v) = start(&sb);
    assert_eq!(v["ok"], true);
    assert_eq!(v["udid"], UDID);
    let port = port_of(&v);
    let token = token_of(&v);
    // Nothing reaches the daemon before a tab opens the stream.
    std::thread::sleep(Duration::from_millis(300));
    assert!(daemon.requests.lock().unwrap().is_empty());

    let closed = |_: &[u8]| false;
    let a = get(port, &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"), closed);
    let a = String::from_utf8_lossy(&a);
    assert!(a.starts_with("HTTP/1.1 200") && a.contains("VideoDecoder"), "{a}");
    let a = get(port, &format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"), closed);
    assert!(a.starts_with(b"HTTP/1.1 200"));
    for host in ["attacker.example".to_string(), format!("attacker.example:{port}"), "127.0.0.1".to_string()] {
        let a = get(port, &format!("GET /stream HTTP/1.1\r\nHost: {host}\r\n\r\n"), closed);
        assert!(a.starts_with(b"HTTP/1.1 403"), "{host}: {}", String::from_utf8_lossy(&a));
    }
    let a = get(port, &format!("GET /x HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"), closed);
    assert!(a.starts_with(b"HTTP/1.1 404"));
    let a = get(port, &format!("POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"), closed);
    assert!(a.starts_with(b"HTTP/1.1 405"));

    // The stream needs this run's token; without it nothing reaches the daemon.
    for q in ["", "?t=", "?t=00000000000000000000000000000000"] {
        let a = get(port, &format!("GET /stream{q} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"), closed);
        assert!(a.starts_with(b"HTTP/1.1 401"), "{q}: {}", String::from_utf8_lossy(&a));
    }
    assert!(daemon.requests.lock().unwrap().is_empty());

    let has_frame = |got: &[u8]| records(body_of(got)).iter().any(|r| r.0 == 2);
    let a = get(port, &format!("GET /stream?t={token} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"), has_frame);
    assert!(a.starts_with(b"HTTP/1.1 200"));
    let recs = records(body_of(&a));
    let kinds: Vec<u8> = recs.iter().map(|r| r.0).collect();
    let cfg = kinds.iter().position(|k| *k == 1).expect("a config record");
    assert_eq!(serde_json::from_slice::<Value>(&recs[cfg].1).unwrap(), setup);
    assert_eq!(recs[cfg + 1].0, 3);
    assert_eq!(serde_json::from_slice::<Value>(&recs[cfg + 1].1).unwrap()["state"], "live");
    assert_eq!(recs[cfg + 2], (2, vec![1, 0, 0, 0, 1, b'A']));
    let req = daemon.requests.lock().unwrap()[0].clone();
    assert_eq!(req["cmd"], "view");
    assert_eq!(req["args"], json!({"display": null}));
}
