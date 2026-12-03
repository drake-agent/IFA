//! Telling a silent phone from a parser problem, and when to end axauditd
//! (accessibility.md §4.3).
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::ax::conn::ReadFailure;
use crate::i18n::t;
use crate::reply::Fail;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stall {
    /// Nothing came during the reading.
    Silent,
    /// Only empty dumps came (also what a locked phone may send).
    EmptyOnly,
    /// Something came that was not understood: the parser, not the daemon.
    None,
}

/// What came during one reading → the kind of stall.
pub fn classify(empty: usize, unparsed: usize) -> Stall {
    if unparsed > 0 {
        Stall::None
    } else if empty > 0 {
        Stall::EmptyOnly
    } else {
        Stall::Silent
    }
}

/// The least time between two restarts of the phone's accessibility daemon.
pub const RESTART_GAP: Duration = Duration::from_secs(120);

pub const SKIP_ALREADY: &str = "it was already ended once during this reading";
pub const SKIP_SYSTEM_UI: &str = "the home screen or a system panel was in front";
pub const SKIP_UNHELPFUL: &str = "ending it last time did not help";
pub const SKIP_RECENT: &str = "it was ended less than 2 minutes ago";
pub const SKIP_DISABLED: &str = "[daemon] restart_accessibility = false";
pub const SKIP_FAILED: &str = "ending it failed";

/// Restart bookkeeping across readings.
#[derive(Debug, Default)]
pub struct RestartGate {
    pub last: Option<Instant>,
    pub unhelpful: bool,
}

impl RestartGate {
    /// `None` = restart now; else the exact skip reason.
    pub fn skip_reason(
        &self,
        already_this_reading: bool,
        system_ui_in_front: bool,
        enabled: bool,
    ) -> Option<&'static str> {
        self.skip_reason_at(Instant::now(), already_this_reading, system_ui_in_front, enabled)
    }

    /// The same, judged at `now`.
    pub fn skip_reason_at(
        &self,
        now: Instant,
        already_this_reading: bool,
        system_ui_in_front: bool,
        enabled: bool,
    ) -> Option<&'static str> {
        if already_this_reading {
            Some(SKIP_ALREADY)
        } else if system_ui_in_front {
            Some(SKIP_SYSTEM_UI)
        } else if self.unhelpful {
            Some(SKIP_UNHELPFUL)
        } else if self.last.is_some_and(|l| now.saturating_duration_since(l) < RESTART_GAP) {
            Some(SKIP_RECENT)
        } else if !enabled {
            Some(SKIP_DISABLED)
        } else {
            None
        }
    }

    /// A restart was sent at `at`.
    pub fn restarted(&mut self, at: Instant) {
        self.last = Some(at);
    }

    /// The reading after a restart still failed.
    pub fn did_not_help(&mut self) {
        self.unhelpful = true;
    }

    /// A reading succeeded: a later restart may help again.
    pub fn reading_succeeded(&mut self) {
        self.unhelpful = false;
    }
}

/// `gave no answer` / `sent only empty answers (<n>)`.
pub fn how(stall: Stall, empty: usize) -> String {
    match stall {
        Stall::EmptyOnly => format!("sent only empty answers ({empty})"),
        _ => "gave no answer".into(),
    }
}

/// The stderr line after ending the daemon (without the time stamp prefix).
pub fn restarted_line(stall: Stall, empty: usize, waited: Duration, pid: u64) -> String {
    format!(
        "the phone's accessibility daemon {} for {:.1} s; ended it (pid {pid}) so the phone starts a new one",
        how(stall, empty),
        waited.as_secs_f64()
    )
}

/// The stderr line when ending the daemon failed (without the time stamp prefix).
pub fn restart_failed_line(stall: Stall, empty: usize, waited: Duration, error: &str) -> String {
    format!(
        "the phone's accessibility daemon {} for {:.1} s and could not be restarted: {error}",
        how(stall, empty),
        waited.as_secs_f64()
    )
}

/// The final `ax_timeout` failure with its hint and fields.
pub fn ax_timeout(
    failure: &ReadFailure,
    phone_locked: Option<bool>,
    stall: Stall,
    system_ui: bool,
    unhelpful: bool,
    skipped: Option<&str>,
) -> Fail {
    let ReadFailure { waited_ms, empty, unparsed, .. } = failure;
    let message = format!("no accessibility tree within {waited_ms} ms ({empty} empty, {unparsed} not understood)");
    let locked = match phone_locked {
        Some(b) => Value::Bool(b),
        None => Value::Null,
    };
    let fail = Fail::not_sent(crate::codes::AX_TIMEOUT, message).with("phone_locked", locked);
    if phone_locked == Some(true) {
        return fail.hint(t("폰이 잠겨 있습니다. 잠금을 풀어 주세요.", "The phone is locked. Unlock it."));
    }
    if stall == Stall::None {
        return fail.hint(t(
            "화면 읽기 응답을 이해하지 못했습니다. `ifa read --raw`로 확인하세요.",
            "The screen-reading answers were not understood. Look with `ifa read --raw`.",
        ));
    }
    let hint = if system_ui {
        t(
            "폰의 화면 읽기 서비스가 응답하지 않습니다. 홈 화면이나 제어 센터 같은 시스템 화면이 앞에 있습니다. 화면 기록 중에는 제어 센터가 읽히지 않습니다. `ifa button home`으로 닫거나 `ifa launch`로 앱을 띄운 뒤 다시 읽으세요. 이 두 명령은 화면을 못 읽어도 나갑니다.",
            "The phone's screen-reading service is not answering, and the home screen or a system panel such as Control Center is in front. Control Center cannot be read while the screen is being recorded. Close it with `ifa button home` or bring an app up with `ifa launch`, then read again; both go out without a reading.",
        )
    } else if unhelpful {
        t(
            "폰의 화면 읽기 서비스를 다시 띄워도 응답이 없습니다. 폰을 잠갔다가 다시 풀어 주세요.",
            "The phone's screen-reading service did not answer after a restart either. Lock the phone and unlock it again.",
        )
    } else {
        t(
            "폰의 화면 읽기 서비스(axauditd)가 응답하지 않습니다. 폰이 잠긴 것은 아닙니다. 잠시 뒤 다시 시도하세요. ifa가 2분에 한 번까지 그 서비스를 다시 띄웁니다.",
            "The phone's screen-reading service (axauditd) is not answering. The phone is not locked. Try again shortly; ifa restarts that service at most every 2 minutes.",
        )
    };
    fail.hint(hint).with("ax_restart_skipped", skipped.unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply::Outcome;

    #[test]
    fn accessibility_t14_stall_classification() {
        assert_eq!(classify(0, 0), Stall::Silent);
        assert_eq!(classify(3, 0), Stall::EmptyOnly);
        assert_eq!(classify(0, 1), Stall::None);
        assert_eq!(classify(2, 1), Stall::None);
    }

    #[test]
    fn skip_reasons_in_order() {
        let now = Instant::now();
        let mut g = RestartGate::default();
        assert_eq!(g.skip_reason_at(now, false, false, true), None);
        assert_eq!(g.skip_reason_at(now, false, false, false), Some(SKIP_DISABLED));
        g.restarted(now);
        assert_eq!(g.skip_reason_at(now + Duration::from_secs(119), false, false, true), Some(SKIP_RECENT));
        assert_eq!(g.skip_reason_at(now + Duration::from_secs(120), false, false, true), None);
        g.did_not_help();
        assert_eq!(g.skip_reason_at(now, false, false, true), Some(SKIP_UNHELPFUL));
        assert_eq!(g.skip_reason_at(now, false, true, true), Some(SKIP_SYSTEM_UI));
        assert_eq!(g.skip_reason_at(now, true, true, true), Some(SKIP_ALREADY));
        g.reading_succeeded();
        assert_eq!(g.skip_reason_at(now, false, false, true), Some(SKIP_RECENT));
        assert_eq!(SKIP_RECENT, "it was ended less than 2 minutes ago");
    }

    #[test]
    fn timeout_failure_shape() {
        let seen = |waited_ms, empty, unparsed| ReadFailure { closed: false, waited_ms, empty, unparsed };
        let f = ax_timeout(&seen(14000, 3, 0), Some(false), Stall::EmptyOnly, false, false, Some(SKIP_RECENT));
        assert_eq!(f.code, "ax_timeout");
        assert_eq!(f.outcome, Outcome::NotSent);
        assert_eq!(f.message, "no accessibility tree within 14000 ms (3 empty, 0 not understood)");
        assert_eq!(f.extra["phone_locked"], Value::Bool(false));
        assert_eq!(f.extra["ax_restart_skipped"], Value::String(SKIP_RECENT.into()));
        assert!(f.hint.is_some());

        let tried = ax_timeout(&seen(1, 0, 0), None, Stall::Silent, false, false, None);
        assert_eq!(tried.extra["phone_locked"], Value::Null);
        assert_eq!(tried.extra["ax_restart_skipped"], Value::String(String::new()));

        let locked = ax_timeout(&seen(1, 2, 0), Some(true), Stall::EmptyOnly, false, false, None);
        assert!(!locked.extra.contains_key("ax_restart_skipped"));
        let parser = ax_timeout(&seen(1, 0, 2), Some(false), Stall::None, false, false, None);
        assert!(!parser.extra.contains_key("ax_restart_skipped"));
        assert!(parser.hint.unwrap().contains("ifa read --raw"));
    }

    #[test]
    fn restart_lines() {
        let l = restarted_line(Stall::EmptyOnly, 3, Duration::from_millis(14_000), 88);
        assert_eq!(
            l,
            "the phone's accessibility daemon sent only empty answers (3) for 14.0 s; ended it (pid 88) so the phone starts a new one"
        );
        let f = restart_failed_line(Stall::Silent, 0, Duration::from_secs(6), "boom");
        assert_eq!(f, "the phone's accessibility daemon gave no answer for 6.0 s and could not be restarted: boom");
    }
}
