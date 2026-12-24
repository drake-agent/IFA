//! Every environment variable ifa reads (config-env.md §2), and the only
//! place that reads them: a variable is a name in `VARIABLES` and one
//! function here. `tests/layers.rs` fails on an environment read anywhere
//! else in src/.

use std::path::PathBuf;
use std::time::Duration;

/// Every variable the binary reads, in the order of config-env.md §2
/// (2.1, 2.2, the state and config dirs of 2.3, then 2.4).
pub const VARIABLES: &[&str] = &[
    "IFA_UDID",
    "IFA_LANG",
    "IFA_PREFER",
    "USBMUXD_SOCKET_ADDRESS",
    "IFA_LOG",
    "IFA_TRACE",
    "IFA_DEBUG",
    "IFA_PCAP",
    "IFA_DUMP_DIR",
    "IFA_REUSE_MS",
    "IFA_INPUT_WARMUP_MS",
    "IFA_INPUT_PRIME",
    "IFA_REOPEN_GAP_MS",
    "IFA_TODAY",
    "IFA_STATE_DIR",
    "IFA_CONFIG_DIR",
    "IFA_FLEET_STATE_DIR",
    "HOME",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "LC_ALL",
    "LC_MESSAGES",
    "LANG",
];

/// The variables `diagnose` records when set (config-env.md §2, last paragraph).
pub const RECORDED: &[&str] = &[
    "IFA_UDID",
    "IFA_PREFER",
    "IFA_LOG",
    "IFA_TRACE",
    "IFA_STATE_DIR",
    "IFA_CONFIG_DIR",
    "IFA_INPUT_WARMUP_MS",
    "IFA_INPUT_PRIME",
    "IFA_REUSE_MS",
    "IFA_REOPEN_GAP_MS",
    "IFA_PCAP",
    "IFA_DUMP_DIR",
    "USBMUXD_SOCKET_ADDRESS",
];

/// The value as set, even when empty.
fn raw(name: &str) -> Option<String> {
    debug_assert!(VARIABLES.contains(&name), "{name} is not in env::VARIABLES");
    std::env::var(name).ok()
}

/// The value when set and not empty ("empty = unset").
fn nonempty(name: &str) -> Option<String> {
    raw(name).filter(|v| !v.is_empty())
}

/// A path when set and not empty (not necessarily UTF-8).
fn path(name: &str) -> Option<PathBuf> {
    debug_assert!(VARIABLES.contains(&name), "{name} is not in env::VARIABLES");
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Whole milliseconds; unset or unparsable gives the default.
fn millis(name: &str, default_ms: u64) -> Duration {
    Duration::from_millis(raw(name).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default_ms))
}

/// `1` turns it on (spaces around it allowed); anything else is off.
fn flag(name: &str) -> bool {
    raw(name).is_some_and(|v| v.trim() == "1")
}

/// `IFA_UDID`: the phone when `--udid` is not given.
pub fn udid() -> Option<String> {
    nonempty("IFA_UDID")
}

/// `IFA_LANG`, when set and not empty.
pub fn lang() -> Option<String> {
    nonempty("IFA_LANG")
}

/// The first of `LC_ALL`, `LC_MESSAGES`, `LANG` that is not blank.
pub fn locale() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(|k| raw(k).filter(|v| !v.trim().is_empty()))
}

/// `IFA_PREFER=wifi` (any case): Wi-Fi routes before USB.
pub fn prefer_wifi() -> bool {
    raw("IFA_PREFER").is_some_and(|v| v.trim().eq_ignore_ascii_case("wifi"))
}

/// `USBMUXD_SOCKET_ADDRESS` as set (idevice parses it for the connection).
pub fn usbmuxd_address() -> Option<String> {
    raw("USBMUXD_SOCKET_ADDRESS")
}

/// `IFA_LOG`, default `warn`.
pub fn log_filter() -> String {
    nonempty("IFA_LOG").unwrap_or_else(|| "warn".into())
}

/// `IFA_TRACE=1`: timing lines (`log::trace`).
pub fn trace() -> bool {
    flag("IFA_TRACE")
}

/// `IFA_DEBUG=1`: the daemon's debug commands.
pub fn debug() -> bool {
    flag("IFA_DEBUG")
}

/// `IFA_PCAP`: the folder for tunnel packet captures.
pub fn pcap_dir() -> Option<PathBuf> {
    path("IFA_PCAP")
}

/// `IFA_DUMP_DIR`: the folder for raw accessibility payloads.
pub fn dump_dir() -> Option<PathBuf> {
    path("IFA_DUMP_DIR")
}

/// `IFA_REUSE_MS`, default 1500: how old a reading may be and still be reused.
pub fn reuse() -> Duration {
    millis("IFA_REUSE_MS", 1500)
}

/// `IFA_INPUT_WARMUP_MS`, default 300.
pub fn input_warmup() -> Duration {
    millis("IFA_INPUT_WARMUP_MS", 300)
}

/// `IFA_REOPEN_GAP_MS`, default 2000.
pub fn reopen_gap() -> Duration {
    millis("IFA_REOPEN_GAP_MS", 2000)
}

/// `IFA_INPUT_PRIME=0` turns the primer off; anything else keeps it on.
pub fn input_prime() -> bool {
    raw("IFA_INPUT_PRIME").is_none_or(|v| v.trim() != "0")
}

/// `IFA_TODAY` as set (`clock::today` parses it).
pub fn today() -> Option<String> {
    raw("IFA_TODAY")
}

/// `IFA_STATE_DIR`.
pub fn state_dir() -> Option<PathBuf> {
    nonempty("IFA_STATE_DIR").map(PathBuf::from)
}

/// `IFA_CONFIG_DIR`.
pub fn config_dir() -> Option<PathBuf> {
    nonempty("IFA_CONFIG_DIR").map(PathBuf::from)
}

/// `IFA_FLEET_STATE_DIR`.
pub fn fleet_state_dir() -> Option<PathBuf> {
    nonempty("IFA_FLEET_STATE_DIR").map(PathBuf::from)
}

/// `HOME`, then `USERPROFILE`.
pub fn home() -> Option<PathBuf> {
    nonempty("HOME").or_else(|| nonempty("USERPROFILE")).map(PathBuf::from)
}

/// `LOCALAPPDATA` (Windows state dir base).
pub fn local_app_data() -> Option<PathBuf> {
    nonempty("LOCALAPPDATA").map(PathBuf::from)
}

/// `APPDATA` (Windows config dir base).
pub fn app_data() -> Option<PathBuf> {
    nonempty("APPDATA").map(PathBuf::from)
}

/// The `RECORDED` variables that are set, with their values.
pub fn recorded() -> Vec<(&'static str, String)> {
    RECORDED.iter().filter_map(|k| raw(k).map(|v| (*k, v))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The backticked names in the first cell of every table row of
    /// config-env.md §2, and the names in its closing `diagnose` sentence.
    fn spec() -> (Vec<String>, Vec<String>) {
        let text = include_str!("../spec/config-env.md");
        let start = text.find("## 2. Environment variables").unwrap();
        let end = text[start..].find("## 3.").unwrap() + start;
        let section = &text[start..end];
        let ticked = |s: &str| -> Vec<String> { s.split('`').skip(1).step_by(2).map(str::to_string).collect() };
        let mut table = Vec::new();
        for line in section.lines() {
            if let Some(cell) = line.strip_prefix("| `") {
                let cell = format!("`{}", cell.split(" |").next().unwrap());
                table.extend(ticked(&cell));
            }
        }
        let recorded = section.split("records the values of exactly these variables when set:").nth(1).unwrap();
        (table, ticked(recorded))
    }

    #[test]
    fn the_variables_are_the_spec_tables() {
        let (table, recorded) = spec();
        let read: Vec<&str> = table.iter().map(String::as_str).collect();
        assert_eq!(VARIABLES, read.as_slice());
        assert_eq!(RECORDED, recorded.iter().map(String::as_str).collect::<Vec<_>>().as_slice());
    }
}
