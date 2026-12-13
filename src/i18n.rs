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
        let text = bounded_output(std::process::Command::new("defaults").args(["read", "-g", "AppleLanguages"]))?;
        let first = text.split(['(', ',', ')', '\n']).map(|s| s.trim().trim_matches('"')).find(|s| !s.is_empty())?;
        Some(first.to_string())
    }
    #[cfg(windows)]
    {
        let text = bounded_output(std::process::Command::new("reg").args([
            "query",
            r"HKCU\Control Panel\International",
            "/v",
            "LocaleName",
        ]))?;
        text.lines().find(|l| l.contains("LocaleName")).and_then(|l| l.split_whitespace().last()).map(str::to_string)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

/// How long the system language lookup may take before ifa uses the locale
/// variables instead (a stuck lookup must not hold the process up).
#[cfg(any(target_os = "macos", windows))]
const LOOKUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The standard output of a short command, or `None` when it cannot start or
/// has not ended within [`LOOKUP_LIMIT`] (then it is killed).
#[cfg(any(target_os = "macos", windows))]
fn bounded_output(cmd: &mut std::process::Command) -> Option<String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let until = std::time::Instant::now() + LOOKUP_LIMIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut text = String::new();
    child.stdout.take()?.read_to_string(&mut text).ok()?;
    Some(text)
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

    // Real case: a system language lookup that hangs is given up on.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_stuck_lookup_is_given_up() {
        let started = std::time::Instant::now();
        assert_eq!(bounded_output(std::process::Command::new("sleep").arg("30")), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(bounded_output(std::process::Command::new("echo").arg("ko")).as_deref(), Some("ko\n"));
    }
}
