//! The one integration-test sandbox and its fakes.
//!
//! A [`Sandbox`] is a short folder under /tmp holding the state (`s`) and
//! config (`c`) folders. Tests that run the `ifa` binary pass them to the
//! child through [`Sandbox::cmd`]; tests that call the library in-process
//! open the sandbox with [`Sandbox::with_env`], which points this process's
//! `IFA_STATE_DIR`/`IFA_CONFIG_DIR` at the same folders and the usbmuxd
//! address at a fake, under one lock, and puts every variable back on drop.
//!
//! The fakes: a daemon answering canned lines on the phone's socket
//! ([`FakeDaemon`]), and a TCP usbmuxd that can also act as the phone's
//! lockdown after `Connect` ([`fake_mux`]), with a pairing record that parses.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use plist::{Dictionary, Value as P};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const UDID: &str = "FAKE-0001";

/// The commands of `ifa --help` in order, then clap's `help`.
pub const COMMAND_ORDER: &[&str] = &[
    "devices",
    "connect",
    "diagnose",
    "setup",
    "doctor",
    "ready",
    "read",
    "find",
    "tap",
    "swipe",
    "pinch",
    "scroll",
    "type",
    "key",
    "button",
    "launch",
    "apps",
    "screenshot",
    "record",
    "view",
    "record-script",
    "batch",
    "script",
    "run",
    "scripts",
    "mcp",
    "dnd",
    "syslog",
    "stop",
    "help",
];

/// Held by every sandbox that changes this process's environment.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// The process environment of an in-process sandbox, put back on drop.
struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn set(&mut self, k: &str, v: Option<&str>) {
        if !self.saved.iter().any(|(s, _)| s == k) {
            self.saved.push((k.to_string(), std::env::var(k).ok()));
        }
        // SAFETY: every test touching the environment holds ENV_LOCK.
        unsafe {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..).rev() {
            // SAFETY: ENV_LOCK is still held.
            unsafe {
                match v {
                    Some(v) => std::env::set_var(&k, v),
                    None => std::env::remove_var(&k),
                }
            }
        }
    }
}

/// A short folder under /tmp (socket paths must stay under ~104 bytes).
pub struct Sandbox {
    pub dir: tempfile::TempDir,
    env: Option<Mutex<EnvGuard>>,
}

impl Sandbox {
    /// A sandbox for running the `ifa` binary; this process's env is untouched.
    pub fn new() -> Sandbox {
        let dir = tempfile::Builder::new().prefix("ifa").tempdir_in("/tmp").unwrap();
        std::fs::create_dir_all(dir.path().join("c")).unwrap();
        Sandbox { dir, env: None }
    }

    /// A sandbox for in-process tests: this process's env points at its
    /// folders and at the usbmuxd `usbmuxd`, with no phone chosen.
    pub fn with_env(usbmuxd: &str) -> Sandbox {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = Sandbox::new();
        let mut env = EnvGuard { saved: Vec::new(), _lock: lock };
        env.set("USBMUXD_SOCKET_ADDRESS", Some(usbmuxd));
        env.set("IFA_STATE_DIR", Some(&s.state().display().to_string()));
        env.set("IFA_CONFIG_DIR", Some(&s.config().display().to_string()));
        env.set("IFA_LANG", Some("en"));
        env.set("IFA_UDID", None);
        env.set("IFA_PREFER", None);
        s.env = Some(Mutex::new(env));
        s
    }

    /// Set a variable in this process until the sandbox drops (in-process sandboxes only).
    pub fn set(&self, k: &str, v: &str) {
        self.env.as_ref().expect("an in-process sandbox").lock().unwrap().set(k, Some(v));
    }

    pub fn state(&self) -> PathBuf {
        self.dir.path().join("s")
    }
    pub fn config(&self) -> PathBuf {
        self.dir.path().join("c")
    }
    /// `<state>/<lower-case udid>.<ext>`: the daemon names its files by the
    /// ASCII-lowercased UDID.
    pub fn file(&self, udid: &str, ext: &str) -> PathBuf {
        self.state().join(format!("{}.{ext}", udid.to_ascii_lowercase()))
    }
    pub fn sock(&self, udid: &str) -> PathBuf {
        self.file(udid, "sock")
    }

    /// `ifa` with the sandbox env, `IFA_UDID` set, English, no stdin.
    pub fn cmd(&self) -> Command {
        self.cmd_bin(Path::new(env!("CARGO_BIN_EXE_ifa")))
    }

    pub fn cmd_bin(&self, bin: &Path) -> Command {
        let mut c = Command::new(bin);
        for (k, _) in std::env::vars() {
            if k.starts_with("IFA_") || k == "USBMUXD_SOCKET_ADDRESS" {
                c.env_remove(k);
            }
        }
        c.env("IFA_STATE_DIR", self.state())
            .env("IFA_CONFIG_DIR", self.config())
            .env("IFA_UDID", UDID)
            .env("IFA_LANG", "en")
            .stdin(Stdio::null());
        c
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    /// Stop any real daemon this sandbox started.
    pub fn stop(&self) {
        let _ = self.run(&["stop"]);
    }

    /// Start a fake daemon for `UDID`.
    pub fn fake_daemon(&self, reply: impl Fn(&Value) -> Option<String> + Send + 'static) -> FakeDaemon {
        std::fs::create_dir_all(self.state()).unwrap();
        FakeDaemon::start(&self.sock(UDID), reply)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if self.file(UDID, "pid").exists() {
            self.stop();
        }
    }
}

/// The JSON object a command printed.
pub fn json_out(o: &Output) -> Value {
    let text = String::from_utf8_lossy(&o.stdout);
    serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("not JSON ({e}): {text:?} / {}", String::from_utf8_lossy(&o.stderr)))
}

pub fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

// ---- a fake daemon ----

/// A fake daemon: records each request line and each connection.
pub struct FakeDaemon {
    pub requests: Arc<Mutex<Vec<Value>>>,
    pub connections: Arc<Mutex<usize>>,
}

impl FakeDaemon {
    pub fn start(path: &Path, reply: impl Fn(&Value) -> Option<String> + Send + 'static) -> FakeDaemon {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(Mutex::new(0));
        let (r, c) = (requests.clone(), connections.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                *c.lock().unwrap() += 1;
                let mut line = String::new();
                {
                    let mut reader = BufReader::new(&mut s);
                    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                        continue;
                    }
                }
                let v: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                r.lock().unwrap().push(v.clone());
                if let Some(out) = reply(&v) {
                    let _ = s.write_all(out.as_bytes());
                    let _ = s.write_all(b"\n");
                }
                // Drop closes the connection.
            }
        });
        FakeDaemon { requests, connections }
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    pub fn connections(&self) -> usize {
        *self.connections.lock().unwrap()
    }
}

/// A fake daemon reply: `{"ok":true,"outcome":"done","elapsed_ms":1}` to every request.
pub fn ok_reply(_: &Value) -> Option<String> {
    Some(r#"{"ok":true,"outcome":"done","elapsed_ms":1}"#.to_string())
}

/// Read all of a child's stdout.
pub fn read_all(mut r: impl Read) -> String {
    let mut s = String::new();
    let _ = r.read_to_string(&mut s);
    s
}

pub fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let until = std::time::Instant::now() + limit;
    while std::time::Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    f()
}

#[cfg(unix)]
pub fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

// ---- a fake usbmuxd and lockdown ----

pub fn pem(tag: &str) -> Vec<u8> {
    format!("-----BEGIN {tag}-----\nAAAA\n-----END {tag}-----\n").into_bytes()
}

/// A pairing record that parses (the certificates are not real).
pub fn fake_pair_record() -> Vec<u8> {
    let mut d = Dictionary::new();
    d.insert("DeviceCertificate".into(), P::Data(pem("CERTIFICATE")));
    d.insert("HostPrivateKey".into(), P::Data(pem("RSA PRIVATE KEY")));
    d.insert("HostCertificate".into(), P::Data(pem("CERTIFICATE")));
    d.insert("RootPrivateKey".into(), P::Data(pem("RSA PRIVATE KEY")));
    d.insert("RootCertificate".into(), P::Data(pem("CERTIFICATE")));
    d.insert("SystemBUID".into(), "BUID".into());
    d.insert("HostID".into(), "HOST".into());
    d.insert("EscrowBag".into(), P::Data(vec![1, 2, 3]));
    d.insert("WiFiMACAddress".into(), "00:00:00:00:00:00".into());
    let mut out = Vec::new();
    plist::to_writer_xml(&mut out, &P::Dictionary(d)).unwrap();
    out
}

pub fn row(id: u64, udid: &str, ctype: &str, net: Option<Vec<u8>>) -> P {
    let mut p = Dictionary::new();
    p.insert("SerialNumber".into(), udid.into());
    p.insert("ConnectionType".into(), ctype.into());
    if let Some(n) = net {
        p.insert("NetworkAddress".into(), P::Data(n));
    }
    let mut d = Dictionary::new();
    d.insert("DeviceID".into(), P::Integer(id.into()));
    d.insert("Properties".into(), P::Dictionary(p));
    P::Dictionary(d)
}

pub fn v4(a: [u8; 4]) -> Vec<u8> {
    let mut b = vec![16u8, 2, 0, 0, a[0], a[1], a[2], a[3]];
    b.resize(16, 0);
    b
}

pub fn list(rows: Vec<P>) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("DeviceList".into(), P::Array(rows));
    d
}

pub fn dict(pairs: &[(&str, P)]) -> Dictionary {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// What the fake usbmuxd answers to one request.
pub enum Reply {
    Plist(Dictionary),
    /// Raw bytes (a bad header), then the connection stays open.
    Raw(Vec<u8>),
    /// Accept a `Connect`, then serve lockdown on the same socket.
    Lockdown,
    /// Say nothing.
    Silent,
}

pub type Handler = Arc<dyn Fn(&str, &Dictionary, usize) -> Reply + Send + Sync>;
pub type LockdownHandler = Arc<dyn Fn(&Dictionary) -> Option<Dictionary> + Send + Sync>;

pub struct FakeMux {
    pub addr: String,
    pub seen: Arc<Mutex<Vec<String>>>,
}

impl FakeMux {
    pub fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

async fn read_mux<R: AsyncRead + Unpin>(r: &mut R) -> Option<(u32, Dictionary)> {
    let mut h = [0u8; 16];
    r.read_exact(&mut h).await.ok()?;
    let len = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
    let tag = u32::from_le_bytes(h[12..16].try_into().unwrap());
    let mut body = vec![0u8; len.saturating_sub(16)];
    r.read_exact(&mut body).await.ok()?;
    Some((tag, plist::from_bytes(&body).ok()?))
}

/// Serve lockdown-style frames (4-byte BE length + XML plist).
pub async fn serve_lockdown<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, h: LockdownHandler) {
    loop {
        let mut len = [0u8; 4];
        if s.read_exact(&mut len).await.is_err() {
            return;
        }
        let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
        if s.read_exact(&mut body).await.is_err() {
            return;
        }
        let Ok(req) = plist::from_bytes::<Dictionary>(&body) else { return };
        if let Some(reply) = h(&req) {
            let mut xml = Vec::new();
            plist::to_writer_xml(&mut xml, &P::Dictionary(reply)).unwrap();
            let _ = s.write_all(&(xml.len() as u32).to_be_bytes()).await;
            let _ = s.write_all(&xml).await;
        }
    }
}

pub async fn fake_mux(handler: Handler, lockdown: Option<LockdownHandler>) -> FakeMux {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let handler = handler.clone();
            let seen = seen2.clone();
            let lockdown = lockdown.clone();
            tokio::spawn(async move {
                while let Some((tag, req)) = read_mux(&mut sock).await {
                    let kind = req.get("MessageType").and_then(P::as_string).unwrap_or("").to_string();
                    let n = {
                        let mut s = seen.lock().unwrap();
                        s.push(kind.clone());
                        s.iter().filter(|k| **k == kind).count()
                    };
                    match handler(&kind, &req, n) {
                        Reply::Plist(d) => {
                            let _ = sock.write_all(&ifa::usbmux::frame(&d, tag)).await;
                        }
                        Reply::Raw(b) => {
                            let _ = sock.write_all(&b).await;
                        }
                        Reply::Lockdown => {
                            let ok = dict(&[("MessageType", "Result".into()), ("Number", P::Integer(0.into()))]);
                            let _ = sock.write_all(&ifa::usbmux::frame(&ok, tag)).await;
                            if let Some(h) = lockdown {
                                serve_lockdown(sock, h).await;
                            }
                            return;
                        }
                        Reply::Silent => {}
                    }
                }
            });
        }
    });
    FakeMux { addr, seen }
}

/// A usbmuxd on the unix socket `path` for tests that run the binary: it
/// answers every request with a listing of `count` USB phones.
pub fn fake_usbmuxd(path: &Path, count: usize) {
    fake_usbmuxd_by(path, move |_| (count, Duration::ZERO));
}

/// As [`fake_usbmuxd`], but the `n`th request (from 1) is answered after a
/// delay with a listing of the first phones: `plan(n) = (count, delay)`.
pub fn fake_usbmuxd_by(path: &Path, plan: impl Fn(usize) -> (usize, Duration) + Send + 'static) {
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        let mut n = 0;
        for s in l.incoming() {
            let Ok(mut s) = s else { break };
            n += 1;
            let (count, delay) = plan(n);
            std::thread::sleep(delay);
            let mut header = [0u8; 16];
            if s.read_exact(&mut header).is_err() {
                continue;
            }
            let len = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
            let tag = u32::from_le_bytes(header[12..16].try_into().unwrap());
            let mut body = vec![0u8; len.saturating_sub(16)];
            let _ = s.read_exact(&mut body);
            let mut rows = Vec::new();
            for i in 0..count {
                let udid = format!("0000810{i}-000A11112222333{i}");
                let mut props = Dictionary::new();
                props.insert("ConnectionType".into(), "USB".into());
                props.insert("DeviceID".into(), P::Integer((i as i64 + 1).into()));
                props.insert("SerialNumber".into(), udid.clone().into());
                props.insert("UDID".into(), udid.into());
                props.insert("ProductID".into(), P::Integer(4776.into()));
                props.insert("LocationID".into(), P::Integer(0.into()));
                let mut d = Dictionary::new();
                d.insert("DeviceID".into(), P::Integer((i as i64 + 1).into()));
                d.insert("MessageType".into(), "Attached".into());
                d.insert("Properties".into(), P::Dictionary(props));
                rows.push(P::Dictionary(d));
            }
            let _ = s.write_all(&ifa::usbmux::frame(&list(rows), tag));
        }
    });
}

pub fn number(n: u64) -> Reply {
    Reply::Plist(dict(&[("MessageType", "Result".into()), ("Number", P::Integer(n.into()))]))
}

pub fn pair_record_reply() -> Reply {
    Reply::Plist(dict(&[("PairRecordData", P::Data(fake_pair_record()))]))
}
