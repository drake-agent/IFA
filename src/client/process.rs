//! Identify a possible daemon from an older version that does not take the phone lock.

use std::path::Path;

use super::Endpoint;

pub(super) fn probe(ep: &Endpoint) -> Probe {
    let text = match std::fs::read_to_string(&ep.pid) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Probe::Gone,
        Err(_) => return Probe::Unknown,
    };
    match text.trim().parse::<u32>() {
        Ok(pid) if pid > 1 && pid != std::process::id() => process_command(pid, &ep.udid),
        _ => Probe::Gone,
    }
}

/// What a look at a process found.
pub(super) enum Probe {
    /// No such process.
    Gone,
    /// Its command line could not be read or parsed reliably.
    Unknown,
    /// Its executable path and whether its arguments could name this phone's daemon.
    Found { program: String, daemon_args: bool },
}

pub(super) fn may_be_our_daemon(probe: Probe) -> bool {
    let program = match probe {
        Probe::Gone => return false,
        Probe::Unknown => return true,
        Probe::Found { daemon_args: false, .. } => return false,
        Probe::Found { program, .. } => program,
    };
    let ours = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let theirs = Path::new(&program).file_name().map(|n| n.to_string_lossy().to_lowercase());
    matches!((ours, theirs), (Some(a), Some(b)) if a == b)
}

/// Whether a process exists (a signal-0 probe sends nothing; one of another
/// user exists too).
#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let Ok(p) = i32::try_from(pid) else { return false };
    // SAFETY: signal 0 only checks that the process exists; nothing is sent.
    let r = unsafe { libc::kill(p, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(unix)]
fn process_command(pid: u32, udid: &str) -> Probe {
    if !process_exists(pid) {
        return Probe::Gone;
    }
    let ps = |field: &str| -> Option<String> {
        let out = std::process::Command::new("/bin/ps").args(["-o", field, "-p", &pid.to_string()]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    match (ps("comm="), ps("args=")) {
        (Some(program), Some(args)) => {
            let rest = args
                .strip_prefix(program.as_str())
                .unwrap_or_else(|| args.split_once(char::is_whitespace).map_or("", |(_, r)| r));
            let daemon_args = super::daemon_args_match(rest, udid);
            Probe::Found { program, daemon_args }
        }
        _ if process_exists(pid) => Probe::Unknown,
        _ => Probe::Gone,
    }
}

#[cfg(windows)]
fn process_command(pid: u32, udid: &str) -> Probe {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         $p = Get-CimInstance Win32_Process -Filter \"ProcessId = {pid}\"; \
         if ($p) {{ [string]$p.ExecutablePath; [string]$p.CommandLine }} else {{ 'gone' }}"
    );
    let Ok(out) =
        std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).output()
    else {
        return Probe::Unknown;
    };
    if !out.status.success() {
        return Probe::Unknown;
    }
    std::str::from_utf8(&out.stdout).map_or(Probe::Unknown, |text| windows_probe(text, udid))
}

#[cfg(any(windows, test))]
fn windows_probe(text: &str, udid: &str) -> Probe {
    let mut lines = text.lines();
    let (program, cmdline) = match (lines.next(), lines.next(), lines.next()) {
        (Some("gone"), None, None) => return Probe::Gone,
        (Some(exe), Some(cmd), None) if !exe.trim().is_empty() && !exe.contains(['\0', '\r']) => (exe, cmd),
        _ => return Probe::Unknown,
    };
    let Some(args) = windows_args(cmdline) else { return Probe::Unknown };
    let daemon_args = super::daemon_words_match(args.iter().skip(1).map(String::as_str), udid);
    Probe::Found { program: program.to_string(), daemon_args }
}

/// Windows argv[0] uses quotes only for grouping. In later arguments,
/// pairs of backslashes before a quote give one backslash each, and an
/// odd one escapes the quote. Keep empty arguments and reject open quotes.
#[cfg(any(windows, test))]
fn windows_args(cmdline: &str) -> Option<Vec<String>> {
    if cmdline.contains(['\0', '\r', '\n']) {
        return None;
    }
    let mut chars = cmdline.chars().peekable();
    let mut args = Vec::new();
    while chars.peek().is_some() {
        let mut arg = String::new();
        let mut quoted = false;
        while let Some(c) = chars.next() {
            match c {
                ' ' | '\t' if !quoted => break,
                '"' if !args.is_empty() && quoted && chars.next_if_eq(&'"').is_some() => arg.push('"'),
                '"' => quoted = !quoted,
                '\\' if !args.is_empty() => {
                    let mut n = 1;
                    while chars.next_if_eq(&'\\').is_some() {
                        n += 1;
                    }
                    if chars.peek() == Some(&'"') {
                        arg.extend(std::iter::repeat_n('\\', n / 2));
                        if n % 2 == 1 {
                            chars.next();
                            arg.push('"');
                        }
                    } else {
                        arg.extend(std::iter::repeat_n('\\', n));
                    }
                }
                _ => arg.push(c),
            }
        }
        if quoted || (args.is_empty() && arg.is_empty()) {
            return None;
        }
        args.push(arg);
        while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
    }
    (!args.is_empty()).then_some(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{Stop, clear_locked, own};

    fn windows_daemon(rest: &str) -> Probe {
        let exe = std::env::current_exe().unwrap();
        let output = format!("{}\r\n\"C:\\App A\\ifa.exe\"{rest}\r\n", exe.display());
        windows_probe(&output, "FAKE-0001")
    }

    #[test]
    fn windows_daemon_matches_quoted_udids() {
        for args in [
            r#" --udid FAKE-0002 daemon --udid "FAKE-0001""#,
            r#" daemon --udid="FAKE-0001""#,
            r#" "daemon" --udid "fake-0001""#,
            r#" daemon --udid "" --udid FAKE-0002"#,
        ] {
            let probe = windows_daemon(args);
            assert!(matches!(probe, Probe::Found { daemon_args: true, .. }), "{args}");
            assert!(may_be_our_daemon(probe), "{args}");
        }
        assert!(!may_be_our_daemon(windows_daemon(r#" daemon --udid "FAKE-0002""#)));
    }

    #[test]
    fn windows_args_keep_literal_quotes_and_backslashes() {
        let line = r#""C:\App A\ifa.exe" "App A" "" \" "App A\\" App\\\"B "App""B""#;
        assert_eq!(
            windows_args(line).unwrap(),
            [r"C:\App A\ifa.exe", "App A", "", "\"", "App A\\", r#"App\"B"#, "App\"B"]
        );
    }

    #[test]
    fn windows_probe_requires_a_complete_command_line() {
        assert!(matches!(windows_probe("gone\r\n", "FAKE-0001"), Probe::Gone));
        for output in [
            "",
            "ifa.exe\r\n",
            "ifa.exe\r\n\"ifa.exe daemon\r\n",
            "ifa.exe\r\nifa.exe daemon\r\n--udid FAKE-0002\r\n",
            "ifa.exe\r\nifa.exe daemon\0\r\n",
        ] {
            assert!(matches!(windows_probe(output, "FAKE-0001"), Probe::Unknown), "{output:?}");
        }
    }

    #[test]
    fn windows_daemon_with_an_unclosed_quote_keeps_the_pid_file() {
        let dir = tempfile::tempdir().unwrap();
        let ep = Endpoint::in_dir(dir.path(), "FAKE-0001");
        std::fs::write(&ep.pid, "42").unwrap();
        let probe = windows_daemon(r#" daemon --udid "FAKE-0002"#);
        assert!(matches!(probe, Probe::Unknown));
        let lock = own(&ep).unwrap().unwrap();
        assert_eq!(clear_locked(&ep, lock, probe), Stop::StillRunning);
        assert_eq!(std::fs::read_to_string(&ep.pid).unwrap(), "42");
    }
}
