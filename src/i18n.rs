//! Korean or English guidance text, chosen once per process.

use std::sync::OnceLock;

static KOREAN: OnceLock<bool> = OnceLock::new();

fn starts_ko(s: &str) -> bool {
    s.trim().to_ascii_lowercase().starts_with("ko")
}

/// The choice by `IFA_LANG` (`lang`), the system language list, then the
/// locale variables (`locale`, `env::locale`).
pub fn decide(lang: Option<String>, system: &dyn Fn() -> Option<String>, locale: &dyn Fn() -> Option<String>) -> bool {
    lang.or_else(system).or_else(locale).is_some_and(|v| starts_ko(&v))
}

/// The first entry of the user's system language list.
fn system_language() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("defaults").args(["read", "-g", "AppleLanguages"]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let first = text.split(['(', ',', ')', '\n']).map(|s| s.trim().trim_matches('"')).find(|s| !s.is_empty())?;
        Some(first.to_string())
    }
    #[cfg(windows)]
    {
        let out = std::process::Command::new("reg")
            .args(["query", r"HKCU\Control Panel\International", "/v", "LocaleName"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines().find(|l| l.contains("LocaleName")).and_then(|l| l.split_whitespace().last()).map(str::to_string)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

pub fn is_korean() -> bool {
    *KOREAN.get_or_init(|| decide(crate::env::lang(), &system_language, &crate::env::locale))
}

/// Pick the Korean or the English text.
pub fn t(ko: &str, en: &str) -> String {
    if is_korean() { ko.to_string() } else { en.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_order() {
        let none = || None;
        let ko_sys = || Some("ko-KR".to_string());
        let ko_locale = || Some("ko_KR.UTF-8".to_string());
        let lang = |v: &str| Some(v.to_string());
        assert!(decide(lang("KO"), &none, &none));
        assert!(!decide(lang("en-US"), &ko_sys, &ko_locale));
        assert!(decide(None, &ko_sys, &none));
        assert!(!decide(None, &|| Some("en".into()), &ko_locale));
        assert!(decide(None, &none, &ko_locale));
        assert!(!decide(None, &none, &none));
    }
}
