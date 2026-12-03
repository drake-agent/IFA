//! The real phone the ignored REAL-PHONE tests run against, driven through
//! the `ifa` binary exactly as a user's shell would (REAL-PHONE.md).
//!
//! [`phone`] fails at once, with the reason, when `IFA_REAL_UDID` is unset or
//! `ifa devices` does not list that phone as ready: a test never passes
//! without a phone. Every `ifa` call has a time limit, so nothing hangs.
//!
//! A test that changes the daemon's environment ([`phone_with`]) gets a
//! daemon of its own in a temporary state folder, stopped when the test ends,
//! so the user's own `ifa` commands never reach a daemon with test settings.
// Each test binary uses only part of these helpers.
#![allow(dead_code)]

pub mod mp4;

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::Value;

/// The longest one `ifa` call may take before the test fails (the daemon's
/// 90 s budget plus room for a reconnect).
pub const CALL_LIMIT: Duration = Duration::from_secs(150);

/// `ifa stop` waits up to 90 s for a running command to finish; allow more.
const STOP_LIMIT: Duration = Duration::from_secs(120);

/// Darwin signal numbers (the phone and this Mac).
pub const SIGSTOP: u32 = 17;
pub const SIGCONT: u32 = 19;

pub const SETTINGS: &str = "com.apple.Preferences";
pub const CALCULATOR: &str = "com.apple.calculator";
pub const MAPS: &str = "com.apple.Maps";

#[derive(Clone)]
pub struct Phone {
    pub udid: String,
    env: Vec<(String, String)>,
    own: Option<Arc<OwnDaemon>>,
}

/// The state folder (socket, log, cached address) of a test's own daemon.
/// When the last copy of its [`Phone`] is dropped, also while a failing test
/// unwinds, the daemon is stopped and the folder removed: its socket lives
/// only there, so no later user command can attach to it.
struct OwnDaemon {
    udid: String,
    env: Vec<(String, String)>,
    dir: tempfile::TempDir,
    /// Set once the user's daemon is stopped and this one may run. Before that
    /// nothing is stopped on drop: on Windows the pipe is `ifa-<udid>` whatever
    /// the state folder, so a stop would end the user's daemon instead.
    in_use: AtomicBool,
}

impl Drop for OwnDaemon {
    fn drop(&mut self) {
        if !self.in_use.load(Ordering::SeqCst) {
            return;
        }
        if let Err(e) = run_ifa(&self.udid, &self.env, &["stop"], STOP_LIMIT) {
            eprintln!("could not stop the test daemon in {}: {e}", self.dir.path().display());
        }
    }
}

/// A fresh state folder for a test daemon, seeded with what the user's state
/// folder already knows about this phone (its Wi-Fi address, touch screens,
/// the downloaded disk image) so the test daemon connects the same way.
fn own_state_dir(udid: &str) -> tempfile::TempDir {
    // Under /tmp: a Unix socket path must stay short.
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let dir = tempfile::Builder::new().prefix("ifa-phone").tempdir_in(base).expect("test state folder");
    let user = ifa::paths::state_dir();
    for suffix in [".addr", ".touchscreens"] {
        let name = format!("{udid}{suffix}");
        let _ = std::fs::copy(user.join(&name), dir.path().join(&name));
    }
    // Elsewhere the test daemon fetches the disk image again if it needs it.
    #[cfg(unix)]
    if user.join("ddi").is_dir() {
        let _ = std::os::unix::fs::symlink(user.join("ddi"), dir.path().join("ddi"));
    }
    dir
}

/// Whether the user's own daemon for this phone answers on its socket.
#[cfg(unix)]
fn user_daemon_answers(udid: &str) -> bool {
    std::os::unix::net::UnixStream::connect(ifa::client::Endpoint::for_udid(udid).sock).is_ok()
}

#[cfg(not(unix))]
fn user_daemon_answers(_udid: &str) -> bool {
    unreachable!("the real-phone checks run on Unix only")
}

/// Sends SIGCONT to a process when dropped, so a failing check never
/// leaves the daemon stopped.
pub struct Resume(pub u64);

impl Drop for Resume {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg("-CONT").arg(self.0.to_string()).status();
    }
}

/// Send a signal to a process on this Mac.
pub fn kill(pid: u64, signal: &str) {
    let st = Command::new("kill").arg(format!("-{signal}")).arg(pid.to_string()).status().expect("kill");
    assert!(st.success(), "kill -{signal} {pid} failed");
}

/// The phone named by `IFA_REAL_UDID`, checked reachable now.
pub fn phone() -> Phone {
    phone_with(&[])
}

/// The same, with extra environment for every `ifa` call (and so for the
/// daemon those calls start). Any extra environment changes the daemon, so
/// the phone gets a daemon of its own ([`OwnDaemon`]); once the phone is
/// found ready, the user's daemon is stopped so only one daemon drives it.
pub fn phone_with(env: &[(&str, &str)]) -> Phone {
    phone_named("IFA_REAL_UDID", env)
}

/// The second phone of a check over two phones, named by `IFA_REAL_UDID2`.
pub fn second_phone() -> Phone {
    phone_named("IFA_REAL_UDID2", &[])
}

fn phone_named(var: &str, env: &[(&str, &str)]) -> Phone {
    let udid = std::env::var(var).unwrap_or_default();
    if udid.trim().is_empty() {
        panic!(
            "no phone to test against: set {var} to the UDID of a paired, unlocked iPhone \
             (`ifa devices` lists it; see REAL-PHONE.md)"
        );
    }
    let mut env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    if !cfg!(unix) {
        // The daemon's named pipe is `ifa-<udid>` whatever the state folder, so a
        // test daemon would share the user's own commands and captures.
        panic!("the real-phone checks need a daemon of their own, which only a Unix host can run beside yours");
    }
    // On Unix every check gets a daemon of its own, so it never touches yours.
    let own = Some({
        let dir = own_state_dir(&udid);
        env.push(("IFA_STATE_DIR".to_string(), dir.path().to_string_lossy().into_owned()));
        Arc::new(OwnDaemon { udid: udid.clone(), env: env.clone(), dir, in_use: AtomicBool::new(false) })
    });
    let p = Phone { udid, env, own };
    let listing = p.run_for(&["devices"], Duration::from_secs(30));
    let devices = listing["devices"].as_array().cloned().unwrap_or_default();
    let found = devices.iter().find(|d| d["udid"] == p.udid.as_str());
    match found {
        Some(d) if d["ready"] == true => {
            if user_daemon_answers(&p.udid) {
                // Never stop it here: it may be recording or capturing for the user.
                panic!(
                    "your ifa daemon for {0} is running and this check needs the phone to itself: \
                     when nothing of yours is running on it, run `ifa --udid {0} stop` and try again",
                    p.udid
                );
            }
            if let Some(own) = &p.own {
                own.in_use.store(true, Ordering::SeqCst);
            }
            p
        }
        Some(d) => panic!("phone {} is not ready: state {} ({d})", p.udid, d["state"]),
        None => {
            let seen: Vec<String> = devices
                .iter()
                .map(|d| format!("{} ({})", d["udid"].as_str().unwrap_or("?"), d["state"].as_str().unwrap_or("?")))
                .collect();
            let error = listing.get("discovery_error").filter(|e| !e.is_null());
            panic!(
                "phone {} is not reachable: `ifa devices` lists {}{}",
                p.udid,
                if seen.is_empty() { "no phone".to_string() } else { seen.join(", ") },
                error.map(|e| format!("; discovery error: {e}")).unwrap_or_default()
            )
        }
    }
}

impl Phone {
    /// `ifa --udid <udid> <args>`: the printed JSON (Null when none).
    pub fn run(&self, args: &[&str]) -> Value {
        self.run_for(args, CALL_LIMIT)
    }

    /// The same with its own time limit; past it the call is killed and the
    /// test fails.
    pub fn run_for(&self, args: &[&str], limit: Duration) -> Value {
        run_ifa(&self.udid, &self.env, args, limit).unwrap_or_else(|e| panic!("{e}"))
    }

    /// `ifa <args>` without `--udid`, in this phone's test state folder (a
    /// run over several phones starts their daemons there).
    pub fn run_unpinned(&self, args: &[&str], limit: Duration) -> Value {
        run_ifa_args(&self.env, args, limit).unwrap_or_else(|e| panic!("{e}"))
    }

    /// Stop the daemon `udid` has in this phone's test state folder.
    pub fn stop_other(&self, udid: &str) {
        if let Err(e) = run_ifa(udid, &self.env, &["stop"], STOP_LIMIT) {
            eprintln!("could not stop the test daemon of {udid}: {e}");
        }
    }

    /// Run and require `ok: true`.
    pub fn ok(&self, args: &[&str]) -> Value {
        let r = self.run(args);
        assert_eq!(r["ok"], true, "`ifa {}` failed: {r}", args.join(" "));
        r
    }

    /// Stop the phone's daemon (the next call starts a fresh one).
    pub fn stop(&self) {
        self.run(&["stop"]);
    }

    /// `ifa debug status`: connection, connects, ax_restarts, pid, …
    pub fn status(&self) -> Value {
        self.ok(&["debug", "status"])
    }

    pub fn connects(&self) -> i64 {
        self.status()["connects"].as_i64().expect("connects")
    }

    /// Fail unless the daemon reaches the phone over Wi-Fi.
    pub fn require_wifi(&self) {
        self.ok(&["read"]);
        let s = self.status();
        assert_eq!(
            s["connection"], "wifi",
            "this check needs the phone over Wi-Fi: unplug USB or start with IFA_PREFER=wifi ({s})"
        );
    }

    /// The pid of this phone's daemon on the Mac.
    pub fn daemon_pid(&self) -> u64 {
        self.status()["pid"].as_u64().expect("daemon pid")
    }

    /// Freeze the daemon for `secs` (no command runs, its TCP stack sends
    /// no acknowledgement), then let it go on.
    pub fn freeze_daemon(&self, secs: u64) {
        let pid = self.daemon_pid();
        let _resume = Resume(pid);
        kill(pid, "STOP");
        sleep_ms(secs * 1000);
    }

    /// The state folder of the daemon this phone's calls reach.
    pub fn state_dir(&self) -> PathBuf {
        self.own.as_ref().map(|o| o.dir.path().to_path_buf()).unwrap_or_else(ifa::paths::state_dir)
    }

    /// The daemon's log file (`<state dir>/<udid>.log`).
    pub fn log_path(&self) -> PathBuf {
        self.state_dir().join(format!("{}.log", self.udid))
    }

    /// Bytes in the daemon log now: a mark for [`Phone::log_since`].
    pub fn log_mark(&self) -> u64 {
        std::fs::metadata(self.log_path()).map(|m| m.len()).unwrap_or(0)
    }

    /// The daemon log written after `mark`.
    pub fn log_since(&self, mark: u64) -> String {
        let all = std::fs::read(self.log_path()).unwrap_or_default();
        String::from_utf8_lossy(all.get(mark as usize..).unwrap_or_default()).into_owned()
    }

    /// Bring an app to the front (a fresh process with `restart`).
    pub fn launch(&self, bundle: &str, restart: bool) {
        let mut args = vec!["launch", bundle];
        if restart {
            args.push("--restart");
        }
        self.ok(&args);
        sleep_ms(1500);
    }

    /// One fresh reading's elements, with identifiers when `full`.
    pub fn elements(&self, full: bool) -> Vec<Value> {
        let r = if full { self.ok(&["read", "--full"]) } else { self.ok(&["read"]) };
        r["elements"].as_array().cloned().unwrap_or_default()
    }

    /// The screen size in points.
    pub fn screen(&self) -> (f64, f64) {
        let r = self.ok(&["read"]);
        (r["screen"]["width"].as_f64().expect("width"), r["screen"]["height"].as_f64().expect("height"))
    }
}

/// `ifa --udid <udid> <args>` with `env`: the printed JSON (Null when none),
/// or why it gave none in time (the call is then killed). Never panics, so a
/// drop can use it while a failing test unwinds.
fn run_ifa(udid: &str, env: &[(String, String)], args: &[&str], limit: Duration) -> Result<Value, String> {
    let all: Vec<&str> = ["--udid", udid].into_iter().chain(args.iter().copied()).collect();
    run_ifa_args(env, &all, limit)
}

fn run_ifa_args(env: &[(String, String)], args: &[&str], limit: Duration) -> Result<Value, String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ifa"));
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not run ifa: {e}"))?;
    let pid = child.id();
    let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err("ifa has no stdout or stderr".to_string());
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let errs = std::thread::spawn(move || {
            let mut e = Vec::new();
            let _ = err.read_to_end(&mut e);
            e
        });
        let mut o = Vec::new();
        let _ = out.read_to_end(&mut o);
        let e = errs.join().unwrap_or_default();
        let _ = child.wait();
        let _ = tx.send((o, e));
    });
    let Ok((o, e)) = rx.recv_timeout(limit) else {
        let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
        return Err(format!("`ifa {}` did not return within {} s", args.join(" "), limit.as_secs()));
    };
    Ok(serde_json::from_slice(&o)
        .unwrap_or_else(|_| Value::String(format!("no JSON; stderr: {}", String::from_utf8_lossy(&e).trim()))))
}

pub fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Label of an element ("" when none).
pub fn label(e: &Value) -> &str {
    e["label"].as_str().unwrap_or("")
}

/// The y of an element's frame (0 when none).
pub fn y(e: &Value) -> f64 {
    e["frame"]["y"].as_f64().unwrap_or(0.0)
}

/// A selector for exactly this label.
pub fn label_selector(text: &str) -> String {
    format!("label=\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The recording at `path` is a playable video-only MP4 that matches the
/// `record stop` report: one HEVC video track on the 24 kHz clock, the
/// report's frame count as samples, exactly one sync sample (media.md §2.5).
pub fn check_recording(path: &std::path::Path, report: &Value) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("no recording at {}: {e}", path.display()));
    assert_eq!(report["bytes"].as_u64(), Some(bytes.len() as u64), "file size differs from the report: {report}");
    let f = mp4::facts(&bytes).unwrap_or_else(|e| panic!("{} is not a valid MP4: {e}", path.display()));
    assert_eq!(f.tracks, vec!["vide".to_string()], "expected one video track and nothing else: {f:?}");
    assert!(f.codec == "hvc1" || f.codec == "hev1", "video is not HEVC: {f:?}");
    assert_eq!(f.timescale, 24_000, "the video clock is not 24 kHz: {f:?}");
    let frames = report["frames"].as_u64().expect("frames");
    assert!(frames > 0, "the recording has no frames: {report}");
    assert_eq!(u64::from(f.samples), frames, "samples in the file differ from the report's frames: {f:?} {report}");
    assert_eq!(report["keyframes"], 1, "the phone should send exactly one keyframe: {report}");
    assert_eq!(f.sync_samples.unwrap_or(f.samples), 1, "the file should have one sync sample: {f:?}");
    let secs = f.duration as f64 / 24_000.0;
    let said = report["duration_s"].as_f64().expect("duration_s");
    assert!((secs - said).abs() < 0.05, "file lasts {secs:.3} s, report says {said} s");
}

/// Calculator's display value, from the `StandardInputView;value:<n>` identifier.
/// The number Calculator shows, without its digit grouping (iOS shows `7,123`).
pub fn calculator_value(elements: &[Value]) -> Option<String> {
    elements.iter().find_map(|e| {
        let shown = e["identifier"].as_str()?.strip_prefix("StandardInputView;value:")?;
        Some(shown.chars().filter(|c| *c != ',' && !c.is_whitespace()).collect())
    })
}
