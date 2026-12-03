//! `config.toml`: every key optional, unknown keys ignored, read per CLI call
//! and once at daemon start.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub udid: Option<String>,
    pub dnd: DndConfig,
    pub daemon: DaemonConfig,
    pub script: ScriptConfig,
    pub guard: GuardConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DndConfig {
    pub focus: Option<String>,
    pub control: Option<String>,
}

/// `[daemon]`. The field names and types are the keys people write in
/// `config.toml`, so they are a public contract and stay as declared.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub input_idle_secs: u64,
    pub idle_exit_secs: u64,
    pub screen_video: bool,
    pub restart_accessibility: bool,
    pub record_max_secs: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        DaemonConfig {
            input_idle_secs: Self::DEFAULT_INPUT_IDLE_SECS,
            idle_exit_secs: Self::DEFAULT_IDLE_EXIT_SECS,
            screen_video: false,
            restart_accessibility: true,
            record_max_secs: Self::DEFAULT_RECORD_MAX_SECS,
        }
    }
}

impl DaemonConfig {
    /// `input_idle_secs` when `config.toml` does not set it.
    pub const DEFAULT_INPUT_IDLE_SECS: u64 = 120;
    /// `idle_exit_secs` when `config.toml` does not set it.
    pub const DEFAULT_IDLE_EXIT_SECS: u64 = 1800;
    /// `record_max_secs` when `config.toml` does not set it.
    pub const DEFAULT_RECORD_MAX_SECS: u64 = 1800;
    /// The shortest idle limit the daemon applies, whatever `idle_exit_secs` says.
    pub const MIN_IDLE_EXIT_SECS: u64 = 30;

    /// The idle limit the daemon applies: never under `MIN_IDLE_EXIT_SECS`.
    pub fn idle_exit(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.idle_exit_secs.max(Self::MIN_IDLE_EXIT_SECS))
    }
}

/// `[guard]`: the money guard (`guard`), whose rules read it.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct GuardConfig {
    /// Off only when the person writes `enabled = false` themselves.
    pub enabled: bool,
    /// More words that make a control a money action, anywhere.
    pub extra_words: Vec<String>,
    /// More apps treated as finance apps, by bundle id (or its prefix) or by
    /// the name the phone shows.
    pub extra_finance_apps: Vec<String>,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self { enabled: true, extra_words: Vec::new(), extra_finance_apps: Vec::new() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ScriptConfig {
    pub timeout_secs: u64,
    pub memory_mb: u64,
}

impl Default for ScriptConfig {
    fn default() -> Self {
        ScriptConfig { timeout_secs: 300, memory_mb: 64 }
    }
}

impl Config {
    /// Parse config text; the error is the reason only (no path).
    pub fn parse(text: &str) -> Result<Config, String> {
        toml::from_str(text).map_err(|e| e.message().to_string())
    }

    /// Load from a file. Missing → defaults. Error text: `<path>: <reason>`.
    pub fn load_from(path: &Path) -> Result<Config, String> {
        let at_path = |reason: &dyn std::fmt::Display| format!("{}: {reason}", path.display());
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(at_path(&e)),
        };
        Config::parse(&text).map_err(|reason| at_path(&reason))
    }

    pub fn path() -> PathBuf {
        crate::paths::config_dir().join("config.toml")
    }

    pub fn load() -> Result<Config, String> {
        Config::load_from(&Config::path())
    }

    /// `udid`, with an empty value counting as not set.
    pub fn udid(&self) -> Option<&str> {
        self.udid.as_deref().filter(|u| !u.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_partial_files() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.daemon.idle_exit_secs, 1800);
        assert_eq!(c.daemon.idle_exit().as_secs(), 1800);
        assert_eq!(c.script.timeout_secs, 300);
        assert_eq!(c.script.memory_mb, 64);
        assert_eq!(c.daemon.input_idle_secs, 120);
        assert_eq!(c.daemon.record_max_secs, 1800);
        assert!(c.daemon.restart_accessibility && !c.daemon.screen_video);
        assert!(c.guard.enabled);

        let c = Config::parse("udid = \"X\"\n[daemon]\ninput_idle_secs = 0\n").unwrap();
        assert_eq!(c.udid(), Some("X"));
        assert_eq!(c.daemon.input_idle_secs, 0);
        assert_eq!(c.daemon.idle_exit_secs, 1800);

        let c = Config::parse("[dnd]\nfocus = \"업무\"\n").unwrap();
        assert_eq!(c.dnd.focus.as_deref(), Some("업무"));

        let c = Config::parse("[safety]\nonly_apps = [\"com.apple.Preferences\"]\ndnd = false\n").unwrap();
        assert!(c.guard.enabled);

        assert!(!Config::parse("[guard]\nenabled = false\n").unwrap().guard.enabled);
        assert!(Config::parse("udid = 5").is_err());
        assert!(Config::parse("[daemon]\nidle_exit_secs = -1").is_err());
        assert_eq!(Config::parse("[daemon]\nidle_exit_secs = 10").unwrap().daemon.idle_exit().as_secs(), 30);
        assert_eq!(Config::parse("udid = \"\"").unwrap().udid(), None);
    }

    #[test]
    fn load_reports_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        assert!(Config::load_from(&p).unwrap().guard.enabled);
        std::fs::write(&p, "udid = 5").unwrap();
        let e = Config::load_from(&p).unwrap_err();
        assert!(e.starts_with(&p.display().to_string()), "{e}");
    }
}
