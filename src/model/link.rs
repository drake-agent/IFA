//! The seam between commands and a phone. The real phone (`device::phone`)
//! implements it over idevice; tests implement it with a fake. Everything
//! here is raw: the money guard is judged above, in `gate`, before any
//! input method is called.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::model::display::ActiveDisplay;
use crate::model::gesture::{Gesture, KeyCombo};
use crate::model::tree::{BuildOptions, Screen};
use crate::reply::Res;

/// How old a reading may be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fresh {
    /// Always ask the phone.
    Force,
    /// Accept the latest first-pass reading this young (and not older than
    /// the last "screen changed" mark).
    MaxAge(Duration),
}

/// One built reading.
#[derive(Debug, Clone)]
pub struct Reading {
    pub screen: Screen,
    /// First-pass dumps received on this accessibility connection.
    pub seq: u64,
    /// Whether the second pass (identifiers) was merged in.
    pub full: bool,
    /// When its first pass arrived.
    pub at: Instant,
}

/// An installed app.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppEntry {
    pub bundle_identifier: String,
    pub name: String,
    pub version: Option<String>,
    pub first_party: bool,
    pub removable: bool,
    /// The bundle's install path as the phone gives it (may be a `file://` URL).
    pub path: Option<String>,
}

/// Whether an app selector names a bundle id rather than a display name: it
/// holds a `.` and no literal space.
pub fn looks_like_bundle_id(selector: &str) -> bool {
    selector.contains('.') && !selector.contains(' ')
}

/// How a display name is compared with the name asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayName {
    /// NFC, then lowercase; surrounding spaces count.
    Literal,
    /// NFC, then trimmed, then lowercase.
    Trimmed,
}

impl DisplayName {
    /// `s` folded for comparison under this policy.
    fn fold(self, s: &str) -> String {
        use unicode_normalization::UnicodeNormalization;
        let nfc: String = s.nfc().collect();
        match self {
            DisplayName::Literal => nfc.to_lowercase(),
            DisplayName::Trimmed => nfc.trim().to_lowercase(),
        }
    }
}

/// The apps whose display name matches `name` under `how`, in list order.
pub(crate) fn apps_named<'a>(name: &str, apps: &'a [AppEntry], how: DisplayName) -> Vec<&'a AppEntry> {
    let want = how.fold(name);
    apps.iter().filter(|a| how.fold(&a.name) == want).collect()
}

/// What `launch` asks for.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LaunchRequest {
    pub bundle_id: String,
    /// Kill the running app first.
    pub restart: bool,
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    /// A link for the app to open.
    pub url: Option<String>,
}

/// What the clipboard held, as far as ifa may know.
#[derive(Debug, Clone, PartialEq)]
pub enum Clip {
    Empty,
    Text(String),
    Image {
        kind: String,
        bytes: Vec<u8>,
    },
    /// Copied in an app (bytes only promised): never read.
    AppContent,
    /// Could not be told.
    Unknown,
}

/// RTP datagrams of a video stream, with their arrival times.
pub struct VideoFeed {
    pub rx: mpsc::Receiver<(Instant, Vec<u8>)>,
    /// The client session id the stream was started under.
    pub session_id: String,
}

/// One log as the phone sent it (syslog.md §4, before formatting).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RawLog {
    /// Unix seconds of the device time.
    pub unix_secs: i64,
    /// The sub-second field (microseconds in practice; clamp to 999 999).
    pub sub: u32,
    pub pid: u32,
    pub filename: String,
    pub image_name: String,
    /// `debug`, `info`, `notice`, `error` or `fault`.
    pub level: String,
    pub label: Option<(String, String)>,
    pub message: String,
}

/// What the log stream yields.
#[derive(Debug, Clone, PartialEq)]
pub enum LogItem {
    Entry(RawLog),
    /// An entry the library could not parse; the stream goes on.
    Unparsed,
    /// The stream ended with this error.
    End(String),
}

/// A running log stream. Dropping `reset` (or sending on it) resets the
/// connection with a TCP RST; `reset_done` fires once the reset went out.
pub struct SyslogFeed {
    pub rx: mpsc::Receiver<LogItem>,
    pub reset: tokio::sync::oneshot::Sender<()>,
    pub reset_done: tokio::sync::oneshot::Receiver<()>,
}

/// How the reason a capture or recording ends with starts when the
/// connection was reset (`reset_reason`); a recording then leaves the
/// phone's streams to the housekeeping.
pub const RESET_PREFIX: &str = "the connection to the phone was reset";

/// The end reason for a reset whose own reason is `reason`.
pub fn reset_reason(reason: &str) -> String {
    format!("{RESET_PREFIX}: {reason}")
}

/// A reset of the connection: why, and the newest tunnel it dropped.
/// Tunnels are numbered as they open; what started on a later tunnel lives on.
#[derive(Debug, Clone, PartialEq)]
pub struct Reset {
    pub reason: String,
    pub tunnel: u64,
}

/// Normalize a device install or executable path so it compares: drop
/// `file://`, decode `%XX` escapes of exactly two hex digits (as UTF-8,
/// lossy; anything else after `%` stays literal), strip trailing `/` (a lone
/// `/` stays), drop a leading `/private` component.
pub fn normalize_path(p: &str) -> String {
    let p = p.strip_prefix("file://").unwrap_or(p);
    let bytes = p.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let pair = &bytes[i + 1..i + 3];
            if pair.iter().all(u8::is_ascii_hexdigit) {
                let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
                out.push(hex(pair[0]) * 16 + hex(pair[1]));
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let mut s = String::from_utf8_lossy(&out).into_owned();
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    match s.strip_prefix("/private") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.to_string(),
        _ => s,
    }
}

/// The battery as lockdown reports it; each part `None` when not readable.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Battery {
    /// Percent, 0 to 100.
    pub level: Option<u8>,
    pub charging: Option<bool>,
}

/// One fresh accessibility read that never restarts anything.
#[derive(Debug, Clone, PartialEq)]
pub enum AxProbe {
    /// Something came back; the screen when a reading could be built.
    Answered(Option<Screen>),
    /// The read reached its own give-up on an open connection and nothing came.
    Silent,
    /// The connection closed during the read.
    Closed,
    /// The connection could not be opened.
    NotStarted,
}

/// Pause check invoked right before hardware input reports leave.
pub type PauseCheck = std::sync::Arc<dyn Fn() -> Res<()> + Send + Sync>;

/// A phone, raw.
#[async_trait]
pub trait Link: Send {
    /// Update the pause check run right before hardware input reports leave.
    fn set_pause_check(&mut self, _check: Option<PauseCheck>) {}

    // ---- reading ----
    /// A reading (accessibility.md §4). `full` waits for the second pass.
    async fn read(&mut self, fresh: Fresh, full: bool, opts: BuildOptions) -> Res<Reading>;
    /// The newest built reading, without asking the phone.
    fn latest(&self) -> Option<Reading>;
    /// Something changed the screen: older readings may not be reused.
    fn mark_changed(&mut self);
    /// Whether the phone sent unasked dumps within this long before now.
    fn unasked_within(&self, within: Duration) -> bool;
    /// One attribute of one element (accessibility.md §3), decoded to JSON
    /// (`raw` form); `None` = no such attribute or element gone.
    async fn attribute(&mut self, key: (i64, u64), attribute: u32, limit: Duration) -> Res<Option<Value>>;
    /// lockdown `PasswordProtected`; `None` = not known.
    async fn password_protected(&mut self) -> Option<bool>;
    /// Whether the phone's route opens and lockdown answers on it; why not.
    async fn route_answers(&mut self) -> Result<(), String>;
    /// lockdown's battery domain.
    async fn battery(&mut self) -> Battery;
    /// A fresh accessibility read that restarts nothing and drops no session.
    async fn ax_probe(&mut self) -> AxProbe;

    // ---- input (raw; judge with the gate first) ----
    /// Open the input session if needed; how long that took.
    async fn ensure_input(&mut self) -> Res<Duration>;
    fn input_open(&self) -> bool;
    async fn close_input(&mut self);
    /// Send one gesture (device-protocol.md §10.4, §10.8 resend rule inside).
    async fn send_gesture(&mut self, gesture: &Gesture) -> Res<()>;
    async fn keyboard_attach(&mut self) -> Res<()>;
    async fn keyboard_press(&mut self, combos: &[KeyCombo]) -> Res<()>;
    async fn keyboard_detach(&mut self) -> Res<()>;
    /// Touchscreens the phone has (0 = not known yet).
    fn touchscreens(&self) -> usize;
    /// The display in use (only asked on a multi-display phone).
    async fn active_display(&mut self) -> Res<ActiveDisplay>;

    // ---- clipboard ----
    async fn clipboard_peek(&mut self) -> Clip;
    async fn clipboard_set(&mut self, clip: &Clip) -> Res<()>;
    /// Restore `saved` only if the clipboard still holds `expected_typed`, checked right before writing.
    async fn clipboard_restore_if(&mut self, expected_typed: &str, saved: &Clip) -> Res<bool> {
        if self.clipboard_peek().await != Clip::Text(expected_typed.to_string()) {
            return Ok(false);
        }
        self.clipboard_set(saved).await.map(|()| true)
    }

    // ---- apps ----
    async fn list_apps(&mut self, refresh: bool) -> Res<Vec<AppEntry>>;
    /// Whether `list_apps` keeps its own list (and honors `refresh`), so a
    /// session over this link keeps none and asks it every time.
    fn caches_apps(&self) -> bool {
        false
    }
    /// Launch; the pid. A failure is `unknown` `launch_failed`.
    async fn launch(&mut self, req: &LaunchRequest) -> Res<i64>;

    // ---- media ----
    async fn screenshot(&mut self, display_unique_id: Option<&str>) -> Res<Vec<u8>>;
    async fn video_start(&mut self, display: i64, session_id: &str) -> Res<VideoFeed>;
    /// The display service's `getmediastreamserverstatus` answer.
    async fn media_status(&mut self) -> Res<plist::Value>;
    /// Stop streams by name, or all (`None`).
    async fn media_stop(&mut self, ids: Option<&[u64]>) -> Res<()>;

    // ---- syslog ----
    async fn syslog_start(&mut self, pid: Option<u32>) -> Res<SyslogFeed>;

    // ---- session ----
    /// `udid`, `connection`, `tunnel`, `accessibility`, `input_session`, `connects`, `ax_restarts`.
    fn status(&self) -> Value;
    /// `usb`, `wifi`, or none yet.
    fn connection(&self) -> Option<String>;
    /// Drop tunnel, accessibility and input (a budget overrun, a lost tunnel).
    async fn reset(&mut self, reason: &str);
    /// A reset since the last call (what ran on the tunnels it dropped ends with it).
    fn take_reset(&mut self) -> Option<Reset>;
    /// The number of the current (or last) tunnel; each new tunnel's is higher.
    fn tunnel(&self) -> u64;
    /// Housekeeping every 5 s when no command runs.
    async fn tick(&mut self);
    /// After every command (input idle 0, abandoned connections).
    async fn after_command(&mut self);
    /// `IFA_DEBUG=1` only.
    async fn debug_drop_tunnel(&mut self) -> bool;
    async fn debug_media_status(&mut self) -> Res<String>;
    /// Orderly close before the daemon exits.
    async fn shutdown(&mut self);
}
