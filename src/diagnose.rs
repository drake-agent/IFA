//! `ifa diagnose`: a connection evidence file for an issue
//! (device-protocol.md §17, cli.md §7.3). Needs no reachable phone and
//! never starts the daemon.

mod capture;
mod probe;

pub use capture::{Captured, capture as run_captured};

use std::future::Future;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::clock;
use crate::i18n::t;
use crate::paths;
use crate::reply::Fields;
use crate::reply::{Fail, Outcome, Res, obj};
use crate::usbmux::Conn;

pub struct Options {
    pub output: Option<PathBuf>,
    pub wifi: bool,
    pub duration: u64,
    pub command_timeout: u64,
    pub command: Vec<String>,
    pub udid: Option<String>,
}

pub const NESTED: &str = "diagnose can capture a finite ifa command; diagnose, daemon, mcp and setup cannot be nested";

pub const F_USBMUXD: &str = "usbmuxd could not be reached or listed devices; inspect the original listing error.";
pub const F_COUNTS: &str = "Raw and parsed usbmuxd device counts differ. Inspect NetworkAddress parsing and the discovery timeline for a device transition.";
pub const F_WIFI_OFF: &str =
    "The phone reported EnableWifiConnections=false. The Wi-Fi setting is not enabled on the phone.";
pub const F_HANDSHAKE: &str = "A pairing/session handshake failed; inspect lockdown.start_session's original error.";
pub const F_NO_BASELINE: &str = "No USB baseline was available for the selected phone. Run --wifi with USB connected to capture its wireless settings before unplugging.";
pub const F_USB_STILL: &str =
    "USB was still listed after observation. The reproduction may have used USB; the wireless path was not isolated.";
pub const F_NO_BONJOUR: &str = "Bonjour could not be tested (dns-sd unavailable or failed). This is not evidence that the phone did not advertise.";
pub const F_ADS_ONLY: &str = "usbmuxd has no Wi-Fi entry for the selected phone, while mobdev2 advertisements were seen. Verify their identity, then investigate host registration/pairing.";
pub const F_NOTHING: &str = "No Wi-Fi usbmuxd entry or mobdev2 advertisement was observed. Compare the phone's wireless setting, network multicast, and host discovery on another Wi-Fi network.";
pub const F_TIMEOUT: &str = "The reproduction command timed out. It was run only once; its action may still have reached the phone. Inspect the output before retrying.";

/// The ifa command after `--` names a command that may not run inside diagnose.
pub fn is_nested(command: &[String]) -> bool {
    let mut it = command.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--udid" => {
                it.next();
            }
            s if s.starts_with("--udid=") || s.starts_with('-') => {}
            s => return matches!(s, "diagnose" | "daemon" | "mcp" | "setup"),
        }
    }
    false
}

/// What the run learned along the way, for the findings.
#[derive(Default)]
struct Seen {
    usbmuxd_failed: bool,
    counts_differ: bool,
    usb_before: bool,
    usb_after: bool,
    network_seen: bool,
}

struct State {
    report: Map<String, Value>,
    file: std::fs::File,
    seen: Seen,
    /// The first write that failed; the run then ends with `diagnostic_file`.
    save_error: Option<String>,
    /// What the reproduced command did to the phone: unknown from its start until
    /// its reply says otherwise. None when no command was run.
    repro: Option<Outcome>,
}

type Shared = Arc<Mutex<State>>;

fn lock(s: &Shared) -> std::sync::MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn save(&mut self) {
        let mut text = serde_json::to_string_pretty(&Value::Object(self.report.clone())).unwrap_or_default();
        text.push('\n');
        let written = self.file.set_len(0).and_then(|_| self.file.rewind()).and_then(|_| {
            self.file.write_all(text.as_bytes())?;
            self.file.sync_all()
        });
        if let (Err(e), None) = (written, &self.save_error) {
            self.save_error = Some(e.to_string());
        }
    }
}

impl State {
    /// The `diagnostic_file` failure when a save failed. Its outcome is the
    /// reproduced command's, so a caller never resends input that went out.
    fn save_failure(&self, path: &Path) -> Option<Fail> {
        let e = self.save_error.as_ref()?;
        let fail = Fail::not_sent(crate::codes::DIAGNOSTIC_FILE, format!("{}: {e}", path.display()));
        Some(fail.outcome(self.repro.unwrap_or(Outcome::NotSent)))
    }
}

fn set(s: &Shared, key: &str, value: Value) {
    let mut st = lock(s);
    st.report.insert(key.to_string(), value);
    st.save();
}

fn default_output() -> PathBuf {
    let name = format!("ifa-diagnostics-{}-{}.txt", clock::stamp_utc(clock::unix_now()), std::process::id());
    PathBuf::from(paths::absolute(&name))
}

fn build_stamp() -> String {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let s = std::panic::catch_unwind(crate::build::stamp).unwrap_or_else(|_| "unknown".into());
    std::panic::set_hook(hook);
    s
}

async fn environment() -> Value {
    let vars: Map<String, Value> = crate::env::recorded().into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    let mux = crate::env::usbmuxd_address().unwrap_or_else(|| match idevice::usbmuxd::UsbmuxdAddr::default() {
        #[cfg(unix)]
        idevice::usbmuxd::UsbmuxdAddr::UnixSocket(p) => p,
        idevice::usbmuxd::UsbmuxdAddr::TcpSocket(a) => a.to_string(),
    });
    json!({
        "ifa_version": env!("CARGO_PKG_VERSION"),
        "build": build_stamp(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "variables": vars,
        "usbmuxd_address": mux,
        "host_commands": capture::run_host_commands().await,
    })
}

fn config_section() -> Value {
    let path = crate::config::Config::path();
    match crate::config::Config::load() {
        Err(e) => json!({"path": path.display().to_string(), "error": e}),
        Ok(_) => {
            let values = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
                .and_then(|t| serde_json::to_value(t).ok())
                .unwrap_or_else(|| json!({}));
            json!({"path": path.display().to_string(), "values": values})
        }
    }
}

fn tail_lines(path: &Path, n: usize) -> Vec<String> {
    let text = std::fs::read(path).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].iter().map(|s| s.to_string()).collect()
}

fn recent_events() -> Value {
    let dir = paths::state_dir().join("events");
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
                .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
                .collect()
        })
        .unwrap_or_default();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    Value::Array(
        files
            .into_iter()
            .take(8)
            .map(|(_, p)| json!({"file": p.display().to_string(), "lines": tail_lines(&p, 40)}))
            .collect(),
    )
}

fn daemon_logs(udid: Option<&str>) -> Value {
    let Some(u) = udid.filter(|u| paths::valid_udid(u)) else { return json!([]) };
    let p = paths::state_file(&paths::daemon_key(u), ".log");
    if !p.exists() {
        return json!([]);
    }
    json!([{"file": p.display().to_string(), "lines": tail_lines(&p, 200)}])
}

fn note_listing(seen: &mut Seen, listed: &probe::Listed, udid: Option<&str>) {
    match &listed.listing {
        Err(_) => seen.usbmuxd_failed = true,
        Ok(l) => {
            if listed.raw_count.is_some_and(|n| n != l.rows.len()) {
                seen.counts_differ = true;
            }
            if let Some(u) = udid
                && l.rows.iter().any(|r| r.connection == Conn::Network && r.udid.eq_ignore_ascii_case(u))
            {
                seen.network_seen = true;
            }
        }
    }
}

fn has_usb(listed: &probe::Listed, udid: &str) -> bool {
    listed.rows_for(udid).iter().any(|r| r.connection == Conn::Usb)
}

async fn timeline(s: Shared, seconds: u64, udid: Option<String>) {
    let start = tokio::time::Instant::now();
    for i in 0..seconds {
        let listed = probe::list_raw().await;
        {
            let mut st = lock(&s);
            note_listing(&mut st.seen, &listed, udid.as_deref());
            let entry = json!({"at": clock::now_iso(), "unix_ms": clock::unix_ms(), "listing": listed.listing_json()});
            if let Some(Value::Array(a)) = st.report.get_mut("discovery_timeline") {
                a.push(entry);
            }
            st.save();
        }
        tokio::time::sleep_until(start + Duration::from_secs(i + 1)).await;
    }
}

async fn collect(s: Shared, opts: &Options, exe: &Path) {
    set(&s, "environment", environment().await);
    set(&s, "config", config_section());
    let explicit = opts.udid.clone();
    if opts.wifi {
        eprintln!(
            "{}",
            t(
                "USB 연결 상태를 기준값으로 기록하고 있어요. 아직은 케이블을 뽑지 마세요.",
                "Capturing the USB baseline. Leave the cable plugged in for now."
            )
        );
    }
    let defer = !opts.wifi && !opts.command.is_empty();
    let (before, listed, selected) = probe::snapshot(explicit.as_deref(), !defer).await;
    {
        let mut st = lock(&s);
        note_listing(&mut st.seen, &listed, selected.as_deref());
        st.seen.usb_before = selected.as_deref().is_some_and(|u| has_usb(&listed, u));
        st.report.insert("selected_udid".into(), json!(selected));
        st.report.insert("snapshots".into(), json!([phase("before", before)]));
        st.save();
    }
    let window = if opts.wifi { opts.duration } else { 5 };
    if opts.wifi {
        eprintln!(
            "{}",
            t(
                &format!("이제 USB 케이블을 뽑으세요. {window}초 동안 검색 및 Bonjour 변화를 기록합니다."),
                &format!(
                    "Disconnect the USB cable now. Changes in discovery and Bonjour will be recorded for {window} seconds."
                ),
            )
        );
        let (_, b) =
            tokio::join!(timeline(s.clone(), window, selected.clone()), capture::bonjour(Duration::from_secs(window)));
        set(&s, "bonjour", b);
    } else {
        set(&s, "bonjour", capture::bonjour(Duration::from_secs(window)).await);
    }
    if !opts.command.is_empty() {
        let mut args = Vec::new();
        let has_udid = opts.command.iter().any(|a| a == "--udid" || a.starts_with("--udid="));
        if let (Some(u), false) = (&selected, has_udid) {
            args.push("--udid".to_string());
            args.push(u.clone());
        }
        args.extend(opts.command.iter().cloned());
        let program = exe.display().to_string();
        lock(&s).repro = Some(Outcome::Unknown);
        let c = capture::capture(&program, &args, Duration::from_secs(opts.command_timeout)).await;
        let mut m = c.to_json();
        let parsed = serde_json::from_str::<Value>(c.stdout.trim()).ok();
        let outcome = parsed.as_ref().and_then(|v| v.get("outcome")?.as_str()).and_then(Outcome::parse);
        lock(&s).repro = Some(outcome.unwrap_or(Outcome::Unknown));
        m.insert("result".into(), json!(parsed));
        set(&s, "reproduction", Value::Object(m));
    }
    let (after, listed, _) = probe::snapshot(selected.as_deref(), true).await;
    {
        let mut st = lock(&s);
        note_listing(&mut st.seen, &listed, selected.as_deref());
        st.seen.usb_after = selected.as_deref().is_some_and(|u| has_usb(&listed, u));
        if let Some(Value::Array(snaps)) = st.report.get_mut("snapshots") {
            snaps.push(phase("after", after));
        }
        st.save();
    }
    set(&s, "system_logs", capture::system_logs().await);
    set(&s, "recent_events", recent_events());
    set(&s, "daemon_logs", daemon_logs(selected.as_deref()));
}

/// A snapshot as one entry of the `snapshots` array, which keeps run order.
fn phase(name: &str, mut snap: Map<String, Value>) -> Value {
    snap.insert("phase".into(), json!(name));
    Value::Object(snap)
}

fn probes_of(report: &Map<String, Value>) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(Value::Array(snaps)) = report.get("snapshots") {
        for snap in snaps {
            if let Some(Value::Array(p)) = snap.get("probes") {
                out.extend(p.iter().cloned());
            }
        }
    }
    out
}

fn findings(report: &Map<String, Value>, seen: &Seen, wifi: bool) -> Vec<String> {
    let mut f = Vec::new();
    let selected = report.get("selected_udid").is_some_and(|v| !v.is_null());
    let probes = probes_of(report);
    if seen.usbmuxd_failed {
        f.push(F_USBMUXD);
    }
    if seen.counts_differ {
        f.push(F_COUNTS);
    }
    if probes.iter().any(|p| p["values"]["EnableWifiConnections"] == json!(false)) {
        f.push(F_WIFI_OFF);
    }
    let handshake_failed = probes.iter().any(|p| {
        p["checks"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["stage"] == "lockdown.start_session" && c["ok"] == false))
    });
    if handshake_failed {
        f.push(F_HANDSHAKE);
    }
    if wifi && selected && !seen.usb_before {
        f.push(F_NO_BASELINE);
    }
    if wifi && selected && seen.usb_after {
        f.push(F_USB_STILL);
    }
    let bonjour = report.get("bonjour");
    let bonjour_failed = bonjour.is_some_and(|b| !b["error"].is_null());
    if bonjour_failed {
        f.push(F_NO_BONJOUR);
    }
    let ads = bonjour.and_then(|b| b["instances"].as_array()).is_some_and(|a| !a.is_empty());
    if wifi && selected && !seen.network_seen {
        if ads {
            f.push(F_ADS_ONLY);
        } else if !bonjour_failed && bonjour.is_some() {
            f.push(F_NOTHING);
        }
    }
    if report.get("reproduction").is_some_and(|r| r["timed_out"] == true) {
        f.push(F_TIMEOUT);
    }
    f.into_iter().map(str::to_string).collect()
}

pub async fn run(opts: Options) -> Res<Fields> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ifa"));
    run_with(opts, &exe, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

/// `run` with the ifa program to reproduce with and the interrupt given.
pub async fn run_with(opts: Options, exe: &Path, interrupt: impl Future<Output = ()>) -> Res<Fields> {
    if is_nested(&opts.command) {
        return Err(Fail::invalid(NESTED));
    }
    if !(1..=300).contains(&opts.duration) || !(1..=900).contains(&opts.command_timeout) {
        return Err(Fail::invalid("--duration takes 1..300 and --command-timeout 1..900 seconds"));
    }
    let path = match &opts.output {
        Some(p) => PathBuf::from(paths::absolute(&p.to_string_lossy())),
        None => default_output(),
    };
    let file = paths::create_private_new(&path)
        .map_err(|e| Fail::not_sent(crate::codes::DIAGNOSTIC_FILE, format!("{}: {e}", path.display())))?;
    eprintln!(
        "{}",
        t(
            &format!("진단 정보를 모으는 중: {}", path.display()),
            &format!("Collecting diagnostics: {}", path.display())
        )
    );
    let started = clock::unix_now();
    let report = obj([
        ("schema_version", json!(1)),
        ("status", json!("collecting")),
        ("started_at", json!(clock::iso_utc(started))),
        ("started_unix_ms", json!(started.as_millis() as u64)),
        ("finished_at", Value::Null),
        ("wifi_observation", json!(opts.wifi)),
        ("observation_seconds", json!(if opts.wifi { opts.duration } else { 5 })),
        ("environment", Value::Null),
        ("config", Value::Null),
        ("selected_udid", Value::Null),
        ("snapshots", json!([])),
        ("discovery_timeline", json!([])),
        ("bonjour", Value::Null),
        ("reproduction", Value::Null),
        ("system_logs", Value::Null),
        ("recent_events", json!([])),
        ("daemon_logs", json!([])),
        ("findings", json!([])),
    ]);
    let shared: Shared =
        Arc::new(Mutex::new(State { report, file, seen: Seen::default(), save_error: None, repro: None }));
    lock(&shared).save();
    let interrupted = tokio::select! {
        _ = collect(shared.clone(), &opts, exe) => false,
        _ = interrupt => true,
    };
    let mut st = lock(&shared);
    if interrupted {
        st.report.insert("status".into(), json!("interrupted"));
        st.report.insert("interrupt".into(), json!({"at": clock::now_iso(), "signal": "SIGINT"}));
        st.report.insert("recent_events".into(), recent_events());
    } else {
        st.report.insert("status".into(), json!("complete"));
    }
    st.report.insert("finished_at".into(), json!(clock::now_iso()));
    let found = findings(&st.report, &st.seen, opts.wifi);
    st.report.insert("findings".into(), json!(found));
    st.save();
    if let Some(f) = st.save_failure(&path) {
        return Err(f);
    }
    Ok(obj([
        ("report", json!(path.display().to_string())),
        ("interrupted", json!(interrupted)),
        ("findings", json!(found)),
        ("hint", json!(t("이 파일을 GitHub 이슈에 첨부하세요.", "Attach this file to your GitHub issue."))),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_protocol_t24_nested_commands() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_nested(&v(&["--udid", "X", "diagnose"])));
        assert!(is_nested(&v(&["setup"])));
        assert!(is_nested(&v(&["--human", "mcp"])));
        assert!(!is_nested(&v(&["read"])));
        assert!(!is_nested(&v(&["--udid", "daemon", "read"])));
    }

    // Real case: the output disk fills up mid-run, so a stage's write of the report fails.
    #[test]
    fn device_protocol_t24_failed_save_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.txt");
        std::fs::write(&path, "").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let mut st =
            State { report: obj([("a", json!(1))]), file, seen: Seen::default(), save_error: None, repro: None };
        st.save();
        let first = st.save_error.clone().expect("a write to a read-only handle fails");
        st.save();
        assert_eq!(st.save_error, Some(first));
    }

    // Real case: `ifa diagnose -- button volume_up` pressed the button, then the full
    // disk failed the report; the failure must not say the input is safe to resend.
    #[test]
    fn device_protocol_t24_failed_save_keeps_the_input_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.txt");
        std::fs::write(&path, "").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let mut st = State { report: Map::new(), file, seen: Seen::default(), save_error: None, repro: None };
        assert!(st.save_failure(&path).is_none());
        st.save_error = Some("No space left on device".into());
        let cases = [
            (None, Outcome::NotSent),
            (Some(Outcome::Done), Outcome::Done),
            (Some(Outcome::Unknown), Outcome::Unknown),
            (Some(Outcome::NotSent), Outcome::NotSent),
        ];
        for (repro, want) in cases {
            st.repro = repro;
            let f = st.save_failure(&path).unwrap();
            assert_eq!(f.code, crate::codes::DIAGNOSTIC_FILE);
            assert_eq!(f.outcome, want, "{repro:?}");
        }
    }
}
