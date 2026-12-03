//! `config.toml`: every key optional, unknown keys ignored (except inside a
//! `[[rules]]` entry), read per CLI call and once at daemon start.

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
    /// `[[rules]]`: per-app limits the input gate holds to (`rules`).
    pub rules: Vec<AppRule>,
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
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self { enabled: true, extra_words: Vec::new(), extra_finance_apps: Vec::new() }
    }
}

/// One `[[rules]]` entry: what an agent may not do while `app` is in front.
/// A rule only refuses more; it never lets through what the money guard
/// refuses. Any key not listed here makes loading fail.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRule {
    /// A bundle id, or `*` for every app.
    pub app: String,
    /// Controls that must not be pressed or typed into.
    #[serde(default)]
    pub deny: Vec<RuleEntry>,
    /// When not empty, only controls matching one of these may be pressed.
    #[serde(default)]
    pub allow: Vec<RuleEntry>,
    #[serde(default)]
    pub mode: Option<RuleMode>,
}

impl AppRule {
    /// `*`: the rule holds in every app.
    pub fn every_app(&self) -> bool {
        self.app.trim() == "*"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum RuleMode {
    /// No touch, key or text while the app is in front.
    #[serde(rename = "read-only")]
    ReadOnly,
}

/// A `deny` or `allow` entry: a selector when the whole text is in selector
/// syntax (`label~="Trash" role=button`), else a word. Its `Deserialize` is
/// in `rules`, which knows selectors: one that does not parse fails loading.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleEntry {
    pub text: String,
    pub selector: bool,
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
        let config: Config = toml::from_str(text).map_err(|e| e.message().to_string())?;
        if let Some(i) = config.rules.iter().position(|r| r.app.trim().is_empty()) {
            return Err(format!("rules[{i}]: `app` is empty; write a bundle id or `*`"));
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
    fn app_rules_parse_or_fail_loading() {
        assert!(Config::parse("").unwrap().rules.is_empty());
        let c = Config::parse(
            "[[rules]]\napp = \"org.example.jotter\"\ndeny = [\"Delete\", \"label~=trash\"]\n[[rules]]\napp = \"*\"\nmode = \"read-only\"\n",
        )
        .unwrap();
        assert_eq!(c.rules.len(), 2);
        assert_eq!(c.rules[0].deny[0], RuleEntry { text: "Delete".into(), selector: false });
        assert!(c.rules[0].deny[1].selector && c.rules[0].allow.is_empty());
        assert!(c.rules[1].every_app() && c.rules[1].mode == Some(RuleMode::ReadOnly));
        for bad in [
            "[[rules]]\napp = \"a.b\"\nforbid = [\"x\"]",
            "[[rules]]\napp = \"a.b\"\nmode = \"quiet\"",
            "[[rules]]\napp = \"a.b\"\ndeny = \"Delete\"",
            "[[rules]]\napp = \"a.b\"\ndeny = [1]",
            "[[rules]]\napp = \"a.b\"\ndeny = [\"label/[/\"]",
            "[[rules]]\napp = \"a.b\"\nallow = [\"id=x\"]",
            "[[rules]]\ndeny = [\"x\"]",
            "[[rules]]\napp = \" \"",
            "rules = { app = \"a.b\" }",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
        let e = Config::parse("[[rules]]\napp = \"a.b\"\ndeny = [\"label/[/\"]").unwrap_err();
        assert!(e.contains("rule selector `label/[/`"), "{e}");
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
