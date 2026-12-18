//! `config.toml`: every key optional, unknown top-level keys ignored, read
//! per CLI call and once at daemon start. `[[rules]]` is strict: an entry
//! that does not fit its shape fails the whole file.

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
    /// `[[rules]]`: per-app limits the input gate judges (`rules`).
    pub rules: Vec<AppRule>,
}

/// One `[[rules]]` entry. Selectors in `deny` and `allow` are parsed when
/// the rules are compiled (`rules::Rules::compile`), above this layer.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppRule {
    /// A bundle id, or `*` for every app.
    pub app: String,
    #[serde(default)]
    pub deny: Vec<RuleEntry>,
    /// When set, only controls matching it may be pressed.
    #[serde(default)]
    pub allow: Option<Vec<RuleEntry>>,
    #[serde(default)]
    pub mode: Option<RuleMode>,
}

/// A label word, or a selector in the object form (an inline table).
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(untagged)]
pub enum RuleEntry {
    Word(String),
    Selector(serde_json::Map<String, serde_json::Value>),
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, serde::Serialize)]
pub enum RuleMode {
    #[serde(rename = "read-only")]
    ReadOnly,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DndConfig {
    pub focus: Option<String>,
    pub control: Option<String>,
}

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
            input_idle_secs: 120,
            idle_exit_secs: 1800,
            screen_video: false,
            restart_accessibility: true,
            record_max_secs: 1800,
        }
    }
}

impl DaemonConfig {
    /// The idle limit the daemon applies: never under 30 s.
    pub fn idle_exit(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.idle_exit_secs.max(30))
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
    /// Messenger apps where a plain chat send control (`보내기` / `Send`) is
    /// allowed when no finance or payment UI is on screen, by bundle id (or
    /// its prefix) or by the name the phone shows.
    pub allow_chat_send_apps: Vec<String>,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            extra_words: Vec::new(),
            extra_finance_apps: Vec::new(),
            allow_chat_send_apps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ScriptConfig {
    pub timeout_secs: u64,
    pub memory_mb: u64,
    /// Scripts and batches pass the readiness gate unless a request says otherwise.
    pub check_ready: bool,
}

impl Default for ScriptConfig {
    fn default() -> Self {
        ScriptConfig { timeout_secs: 300, memory_mb: 64, check_ready: false }
    }
}

impl Config {
    /// Parse config text; the error is the reason only (no path).
    pub fn parse(text: &str) -> Result<Config, String> {
        let config: Config = toml::from_str(text).map_err(|e| e.message().to_string())?;
        for (i, rule) in config.rules.iter().enumerate() {
            if rule.app.trim().is_empty() {
                return Err(format!("rules[{i}].app is empty: write a bundle id or \"*\""));
            }
        }
        Ok(config)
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
        assert_eq!((c.daemon.idle_exit_secs, c.daemon.idle_exit().as_secs()), (1800, 1800));
        assert_eq!((c.script.timeout_secs, c.script.memory_mb), (300, 64));
        assert_eq!((c.daemon.input_idle_secs, c.daemon.record_max_secs), (120, 1800));
        assert!(c.daemon.restart_accessibility && !c.daemon.screen_video && c.guard.enabled);
        assert_eq!(c.dnd.focus, None);
        let c = Config::parse(
            r#"
            udid = "fixture-handset-7"
            daemon = { screen_video = true, record_max_secs = 600, input_idle_secs = 0 }
            dnd = { control = "Quiet Hours", focus = "Reading" }
        "#,
        )
        .unwrap();
        assert_eq!(c.udid(), Some("fixture-handset-7"));
        assert_eq!((c.daemon.idle_exit_secs, c.daemon.input_idle_secs, c.daemon.record_max_secs), (1800, 0, 600));
        assert!(c.daemon.screen_video && c.daemon.restart_accessibility && c.guard.enabled);
        assert_eq!(c.dnd.control.as_deref(), Some("Quiet Hours"));
        assert_eq!(c.dnd.focus.as_deref(), Some("Reading"));
        assert_eq!(c.script.timeout_secs, 300);
        let c = Config::parse("[legacy]\nudid = 'stale'\ndaemon = { idle_exit_secs = 5 }\nguard = { enabled = false }")
            .unwrap();
        assert_eq!((c.udid(), c.daemon.idle_exit_secs, c.guard.enabled), (None, 1800, true));
        let c = Config::parse(
            "udid = ''\nguard = { enabled = false }\ndaemon = { idle_exit_secs = 0, restart_accessibility = false }",
        )
        .unwrap();
        assert_eq!((c.udid(), c.daemon.idle_exit_secs, c.daemon.idle_exit().as_secs()), (None, 0, 30));
        assert!(!c.guard.enabled && !c.daemon.restart_accessibility);
        assert!(Config::parse("udid = 7").is_err());
        assert!(Config::parse("daemon = { idle_exit_secs = -1 }").is_err());
    }

    #[test]
    fn rules_parse_strictly() {
        for none in ["", "rules = []"] {
            assert!(Config::parse(none).unwrap().rules.is_empty());
        }
        let c = Config::parse(
            r#"
            [[rules]]
            app = "test.fixture.notes"
            deny = ["Delete", { label = "Trash", role = "button" }]
            [[rules]]
            app = "*"
            allow = []
            mode = "read-only"
        "#,
        )
        .unwrap();
        assert_eq!(c.rules.len(), 2);
        assert!(
            matches!(&c.rules[0].deny[..], [RuleEntry::Word(w), RuleEntry::Selector(m)] if w == "Delete" && m["role"] == "button")
        );
        assert_eq!((c.rules[1].allow.as_ref().map(Vec::len), c.rules[1].mode), (Some(0), Some(RuleMode::ReadOnly)));
        for bad in [
            "rules = 5",
            "rules = [5]",
            "[[rules]]\ndeny = [\"x\"]",
            "[[rules]]\napp = \"\"",
            "[[rules]]\napp = \"  \"",
            "[[rules]]\napp = 7",
            "[[rules]]\napp = \"a\"\ndeny = \"x\"",
            "[[rules]]\napp = \"a\"\ndeny = [5]",
            "[[rules]]\napp = \"a\"\nallow = [true]",
            "[[rules]]\napp = \"a\"\nmode = \"readonly\"",
            "[[rules]]\napp = \"a\"\nmode = 1",
            "[[rules]]\napp = \"a\"\nblock = [\"x\"]",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
        assert!(Config::parse("[[rules]]\napp = \"\"").unwrap_err().contains("rules[0].app"));
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "[[rules]]\napp = \"a\"\nmode = \"readonly\"").unwrap();
        assert!(Config::load_from(&p).unwrap_err().starts_with(&p.display().to_string()));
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
