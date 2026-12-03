//! Running an outside command for the report: stdin closed, both outputs
//! drained at once keeping the last 256 KiB, killed on timeout with its
//! partial output kept, pipes given 1 s after exit. Also Bonjour browsing
//! with `dns-sd`.

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

/// Bytes of each output kept (the tail).
pub const KEEP: usize = 256 * 1024;

#[derive(Debug, Default)]
struct Tail {
    buf: Vec<u8>,
    dropped: bool,
}

impl Tail {
    fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        if self.buf.len() > 2 * KEEP {
            let cut = self.buf.len() - KEEP;
            self.buf.drain(..cut);
            self.dropped = true;
        }
    }
    fn finish(&self) -> (String, bool) {
        let (start, dropped) = if self.buf.len() > KEEP { (self.buf.len() - KEEP, true) } else { (0, self.dropped) };
        (String::from_utf8_lossy(&self.buf[start..]).to_string(), dropped)
    }
}

/// What one command did.
#[derive(Debug, Clone, Default)]
pub struct Captured {
    pub program: String,
    pub args: Vec<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub output_pipes_closed: bool,
    pub elapsed_ms: u64,
    pub error: Option<String>,
}

impl Captured {
    pub fn to_json(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("command".into(), json!(self.program));
        m.insert("args".into(), json!(self.args));
        m.insert("exit_code".into(), json!(self.exit_code));
        m.insert("timed_out".into(), json!(self.timed_out));
        m.insert("elapsed_ms".into(), json!(self.elapsed_ms));
        m.insert("stdout".into(), json!(self.stdout));
        m.insert("stderr".into(), json!(self.stderr));
        m.insert("stdout_truncated".into(), json!(self.stdout_truncated));
        m.insert("stderr_truncated".into(), json!(self.stderr_truncated));
        m.insert("output_pipes_closed".into(), json!(self.output_pipes_closed));
        if let Some(e) = &self.error {
            m.insert("error".into(), json!(e));
        }
        m
    }
}

fn drain<R: AsyncRead + Unpin + Send + 'static>(mut r: R, tail: Arc<Mutex<Tail>>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            match r.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => tail.lock().unwrap_or_else(|e| e.into_inner()).push(&chunk[..n]),
            }
        }
    })
}

#[cfg(unix)]
fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        // SAFETY: plain signal to the process group we created.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: Option<u32>) {}

/// Run a command once with a time limit.
pub async fn capture(program: &str, args: &[String], limit: Duration) -> Captured {
    let started = Instant::now();
    let mut out = Captured { program: program.to_string(), args: args.to_vec(), ..Captured::default() };
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            out.error = Some(format!("cannot start {program}: {e}"));
            out.elapsed_ms = started.elapsed().as_millis() as u64;
            return out;
        }
    };
    let pid = child.id();
    let so = Arc::new(Mutex::new(Tail::default()));
    let se = Arc::new(Mutex::new(Tail::default()));
    let r1 = child.stdout.take().map(|s| drain(s, so.clone()));
    let r2 = child.stderr.take().map(|s| drain(s, se.clone()));
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) => out.exit_code = status.code(),
        Ok(Err(e)) => out.error = Some(e.to_string()),
        Err(_) => {
            out.timed_out = true;
            kill_group(pid);
            let _ = child.start_kill();
            if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
                out.exit_code = status.code();
            }
        }
    }
    let readers = async {
        if let Some(r) = r1 {
            let _ = r.await;
        }
        if let Some(r) = r2 {
            let _ = r.await;
        }
    };
    out.output_pipes_closed = tokio::time::timeout(Duration::from_secs(1), readers).await.is_ok();
    (out.stdout, out.stdout_truncated) = so.lock().unwrap_or_else(|e| e.into_inner()).finish();
    (out.stderr, out.stderr_truncated) = se.lock().unwrap_or_else(|e| e.into_inner()).finish();
    out.elapsed_ms = started.elapsed().as_millis() as u64;
    out
}

/// The host commands of this platform: `(program, args)`.
pub fn host_commands() -> Vec<(&'static str, Vec<&'static str>)> {
    if cfg!(target_os = "macos") {
        vec![
            ("sw_vers", vec![]),
            ("uname", vec!["-a"]),
            ("ifconfig", vec![]),
            ("scutil", vec!["--nwi"]),
            ("scutil", vec!["--nc", "list"]),
            ("route", vec!["-n", "get", "default"]),
        ]
    } else if cfg!(windows) {
        vec![("cmd", vec!["/C", "ver"]), ("ipconfig", vec!["/all"]), ("route", vec!["print"])]
    } else {
        vec![("uname", vec!["-a"]), ("ip", vec!["address"]), ("ip", vec!["route"])]
    }
}

pub async fn run_host_commands() -> Vec<Value> {
    let mut out = Vec::new();
    for (p, a) in host_commands() {
        let args: Vec<String> = a.iter().map(|s| s.to_string()).collect();
        out.push(Value::Object(capture(p, &args, Duration::from_secs(6)).await.to_json()));
    }
    out
}

/// macOS: the last 10 minutes of usbmuxd, mDNSResponder and AMPDevicesAgent.
pub async fn system_logs() -> Value {
    if !cfg!(target_os = "macos") {
        return json!({"skipped": "not macOS"});
    }
    let args: Vec<String> = [
        "show",
        "--last",
        "10m",
        "--style",
        "compact",
        "--info",
        "--predicate",
        "process == 'usbmuxd' OR process == 'mDNSResponder' OR process == 'AMPDevicesAgent'",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    Value::Object(capture("log", &args, Duration::from_secs(10)).await.to_json())
}

// ---------------------------------------------------------------- Bonjour

pub const SERVICE: &str = "_apple-mobdev2._tcp";
pub const NOTE: &str = "A Bonjour advertisement may come from any device on the network. If no advertisement appears, this check cannot tell whether the phone, the local network, or the host blocked discovery.";

/// One browse line with the word `Add`: `(instance, interface)`.
pub fn parse_browse_line(line: &str) -> Option<(String, Option<u32>)> {
    let mut tokens: Vec<(usize, &str)> = Vec::new();
    let mut start = None;
    for (i, ch) in line.char_indices() {
        match (ch.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                tokens.push((s, &line[s..i]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        tokens.push((s, &line[s..]));
    }
    let at = tokens.iter().position(|(_, t)| *t == "Add")?;
    // Add, flags, interface, domain, service type, then the instance name.
    let (name_at, _) = *tokens.get(at + 5)?;
    let interface = tokens.get(at + 2).and_then(|(_, t)| t.parse().ok());
    Some((line[name_at..].trim().to_string(), interface))
}

/// `… can be reached at <host>:<port> (interface <n>)`.
pub fn parse_resolve_line(line: &str) -> Option<(String, u16, Option<u32>)> {
    let rest = &line[line.find("can be reached at ")? + "can be reached at ".len()..];
    let target = rest.split_whitespace().next()?;
    let (host, port) = target.rsplit_once(':')?;
    let port: u16 = port.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok()?;
    let interface = rest
        .find("(interface ")
        .and_then(|i| rest[i + "(interface ".len()..].split(')').next())
        .and_then(|n| n.trim().parse().ok());
    Some((host.trim_end_matches('.').to_string(), port, interface))
}

async fn tcp_probe(host: &str, port: u16, interface: Option<u32>) -> Vec<Value> {
    let addrs: Vec<std::net::SocketAddr> = match tokio::net::lookup_host((host, port)).await {
        Ok(a) => a.take(4).collect(),
        Err(e) => return vec![json!({"host": host, "ok": false, "error": e.to_string()})],
    };
    let mut out = Vec::new();
    for mut a in addrs {
        if let (std::net::SocketAddr::V6(v6), Some(n)) = (&mut a, interface)
            && (v6.ip().segments()[0] & 0xffc0) == 0xfe80
            && v6.scope_id() == 0
        {
            v6.set_scope_id(n);
        }
        let started = Instant::now();
        let r = tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(a)).await;
        let (ok, error) = match r {
            Ok(Ok(_)) => (true, None),
            Ok(Err(e)) => (false, Some(e.to_string())),
            Err(_) => (false, Some("timed out".to_string())),
        };
        out.push(json!({"address": a.to_string(), "ok": ok, "elapsed_ms": started.elapsed().as_millis() as u64, "error": error}));
    }
    out
}

/// Browse for `window`, then resolve up to 8 instances and TCP-probe them.
pub async fn bonjour(window: Duration) -> Value {
    let args: Vec<String> = ["-B", SERVICE, "local."].iter().map(|s| s.to_string()).collect();
    let browse = capture("dns-sd", &args, window).await;
    let mut out = Map::new();
    out.insert("command".into(), json!(format!("dns-sd -B {SERVICE} local.")));
    out.insert("window_seconds".into(), json!(window.as_secs()));
    let failed = browse.error.clone().or_else(|| {
        (!browse.timed_out && browse.exit_code != Some(0) && browse.stdout.trim().is_empty())
            .then(|| format!("dns-sd exited with {:?}: {}", browse.exit_code, browse.stderr.trim()))
    });
    let mut instances: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for line in browse.stdout.lines() {
        if let Some((name, interface)) = parse_browse_line(line)
            && !seen.contains(&name)
        {
            seen.push(name.clone());
            instances.push(json!({"name": name, "interface": interface}));
        }
    }
    for inst in instances.iter_mut().take(8) {
        let name = inst["name"].as_str().unwrap_or_default().to_string();
        let args = vec!["-L".to_string(), name, SERVICE.to_string(), "local.".to_string()];
        let resolved = capture("dns-sd", &args, Duration::from_secs(2)).await;
        let found = resolved.stdout.lines().find_map(parse_resolve_line);
        if let Some((host, port, interface)) = found {
            let probes = tcp_probe(&host, port, interface).await;
            inst["resolved"] = json!({"host": host, "port": port, "interface": interface});
            inst["tcp_probes"] = Value::Array(probes);
        } else {
            inst["resolved"] = Value::Null;
        }
    }
    out.insert("instances".into(), Value::Array(instances));
    out.insert("error".into(), json!(failed));
    out.insert("note".into(), json!(NOTE));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_protocol_t24_bonjour_lines() {
        let l = "12:00:00.000  Add        2   6 local.               _apple-mobdev2._tcp. aa:bb@Phone with spaces";
        assert_eq!(parse_browse_line(l), Some(("aa:bb@Phone with spaces".to_string(), Some(6))));
        assert_eq!(
            parse_browse_line("… Add 2 6 local. _apple-mobdev2._tcp. aa:bb@Phone with spaces").unwrap().0,
            "aa:bb@Phone with spaces"
        );
        assert_eq!(parse_browse_line("12:00:00.000  Rmv  0 6 local. _apple-mobdev2._tcp. aa:bb@Phone"), None);
        assert_eq!(
            parse_resolve_line("12:00:00.000  aa:bb can be reached at iPhone.local.:62078 (interface 6)"),
            Some(("iPhone.local".to_string(), 62078, Some(6)))
        );
    }
}
