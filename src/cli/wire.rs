//! The CLI's calls into the no-daemon commands: devices and diagnose
//! (`connect` is `client::connect_wifi`, shared with the MCP server).

use crate::reply::{Fields, Res};

/// `ifa devices` (`devices::run(selected)`).
pub async fn devices(selected: Option<String>) -> Res<Fields> {
    crate::devices::run(selected).await
}

/// What `ifa diagnose` was asked for.
#[derive(Debug, Clone)]
pub struct Diagnose {
    /// Absolute report path.
    pub output: String,
    pub wifi: bool,
    pub duration_secs: u64,
    pub command_timeout_secs: u64,
    /// The ifa command after `--` (already checked not to nest).
    pub command: Vec<String>,
    pub selected: Option<String>,
}

/// `ifa diagnose` (`diagnose::{Options, run}`).
pub async fn diagnose(d: Diagnose) -> Res<Fields> {
    crate::diagnose::run(crate::diagnose::Options {
        output: Some(std::path::PathBuf::from(d.output)),
        wifi: d.wifi,
        duration: d.duration_secs,
        command_timeout: d.command_timeout_secs,
        command: d.command,
        udid: d.selected,
    })
    .await
}
