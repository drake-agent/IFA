//! Human-takeover pause gate: reads Fleet's atomic `state.json` before every
//! device input so pausing a phone stops already-running scripts and batches
//! before their next touch, key, text or launch reaches the phone.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

struct StrictJson(Value);

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictJson;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("strict JSON without duplicate keys")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Bool(v)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Number(v.into())))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Number(v.into())))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if !v.is_finite() || v.abs() > 1e308 {
                    return Err(E::custom("number out of range"));
                }
                serde_json::Number::from_f64(v)
                    .map(|n| StrictJson(Value::Number(n)))
                    .ok_or_else(|| E::custom("non-finite number"))
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::String(v.to_string())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::String(v)))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(StrictJson(v)) = seq.next_element()? {
                    out.push(v);
                }
                Ok(StrictJson(Value::Array(out)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = serde_json::Map::new();
                while let Some((k, StrictJson(v))) = map.next_entry::<String, StrictJson>()? {
                    if out.contains_key(&k) {
                        return Err(serde::de::Error::custom("duplicate key"));
                    }
                    out.insert(k, v);
                }
                Ok(StrictJson(Value::Object(out)))
            }
        }
        deserializer.deserialize_any(V)
    }
}

use crate::codes;
use crate::i18n::t;
use crate::reply::{Fail, Res};

static HOLD_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> Option<u64> {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(d.as_millis()).ok()
}

type FileTime = (u64, u32);

fn file_mtime_ns(path: &Path) -> Option<FileTime> {
    let mtime = std::fs::metadata(path).ok()?.modified().ok()?;
    let d = mtime.duration_since(UNIX_EPOCH).ok()?;
    Some((d.as_secs(), d.subsec_nanos()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileSnap {
    path: PathBuf,
    token: Option<String>,
    #[serde(default)]
    default_token: Option<String>,
    mtime: Option<FileTime>,
}

fn parse_token_ts_ms(token: &str) -> Option<u64> {
    let (head, tail) = token.split_once(':')?;
    if head.is_empty() || tail.is_empty() || !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    head.parse::<u64>().ok()
}

fn is_fresh_resume_token(
    now_token: &str,
    before_token: Option<&str>,
    now_mtime: FileTime,
    before_mtime: Option<FileTime>,
    hold_mtime: Option<FileTime>,
    hold_ts_ms: Option<u64>,
) -> bool {
    if Some(now_token) == before_token {
        return false;
    }
    if let Some(bm) = before_mtime
        && now_mtime < bm
    {
        return false;
    }
    if let Some(hm) = hold_mtime
        && now_mtime < hm
    {
        return false;
    }
    if let Some(now_ts) = parse_token_ts_ms(now_token) {
        if let Some(ht) = hold_ts_ms
            && now_ts < ht
        {
            return false;
        }
        if let Some(bt) = before_token.and_then(parse_token_ts_ms)
            && now_ts < bt
        {
            return false;
        }
    }
    true
}

/// Per-phone snapshot of watched pause files taken before/after a command that may
/// end with `outcome=unknown`. Blocks further input on this phone until THIS phone
/// receives a fresh explicit `resumed[udid]` token on a watched file written no
/// earlier than this hold (or `resumed["default"]` when the hold originated from an
/// unnamed default-scoped request).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct UnknownHold {
    udid: String,
    reason: String,
    #[serde(default)]
    allow_default_resume: bool,
    #[serde(default)]
    hold_mtime: Option<FileTime>,
    #[serde(default)]
    hold_ts_ms: Option<u64>,
    snapshots: Vec<FileSnap>,
}

impl UnknownHold {
    pub(crate) fn snapshot(
        udid: &str,
        files: &[PathBuf],
        reason: impl Into<String>,
        allow_default_resume: bool,
    ) -> Self {
        let snapshots = files
            .iter()
            .map(|p| FileSnap {
                path: p.clone(),
                token: read_resume_token(p, udid, false),
                default_token: allow_default_resume.then(|| read_resume_token(p, "default", true)).flatten(),
                mtime: file_mtime_ns(p),
            })
            .collect();
        UnknownHold {
            udid: udid.to_string(),
            reason: reason.into(),
            allow_default_resume,
            hold_mtime: None,
            hold_ts_ms: now_ms(),
            snapshots,
        }
    }

    pub(crate) fn save(&mut self, path: &Path) -> std::io::Result<()> {
        let seq = HOLD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        // Stamp with the filesystem's own mtime clock so comparisons stay monotonic even under coarse ticks.
        std::fs::write(&tmp, b"{}")?;
        self.hold_mtime = file_mtime_ns(&tmp);
        self.hold_ts_ms = now_ms();
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        if let Err(err) = std::fs::write(&tmp, bytes) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn load(path: &Path) -> Option<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => return None,
            Err(_) => {
                return Some(UnknownHold {
                    udid: String::new(),
                    reason: "unreadable daemon unknown-outcome hold file".into(),
                    allow_default_resume: false,
                    hold_mtime: None,
                    hold_ts_ms: None,
                    snapshots: Vec::new(),
                });
            }
        };
        let mut hold: UnknownHold = match serde_json::from_str(&text) {
            Ok(h) => h,
            Err(_) => {
                return Some(UnknownHold {
                    udid: String::new(),
                    reason: "corrupt daemon unknown-outcome hold file".into(),
                    allow_default_resume: false,
                    hold_mtime: None,
                    hold_ts_ms: None,
                    snapshots: Vec::new(),
                });
            }
        };
        if hold.hold_mtime.is_none() {
            hold.hold_mtime = file_mtime_ns(path);
        }
        if hold.is_active() {
            Some(hold)
        } else {
            let _ = std::fs::remove_file(path);
            None
        }
    }

    pub(crate) fn allows_default_resume(&self) -> bool {
        self.allow_default_resume
    }

    pub(crate) fn is_active(&self) -> bool {
        for snap in &self.snapshots {
            let Some(now_mtime) = file_mtime_ns(&snap.path) else { continue };
            if let Some(now_token) = read_resume_token(&snap.path, &self.udid, false)
                && is_fresh_resume_token(
                    &now_token,
                    snap.token.as_deref(),
                    now_mtime,
                    snap.mtime,
                    self.hold_mtime,
                    self.hold_ts_ms,
                )
            {
                return false;
            }
            if self.allow_default_resume
                && let Some(now_default) = read_resume_token(&snap.path, "default", true)
                && is_fresh_resume_token(
                    &now_default,
                    snap.default_token.as_deref(),
                    now_mtime,
                    snap.mtime,
                    self.hold_mtime,
                    self.hold_ts_ms,
                )
            {
                return false;
            }
        }
        true
    }
}

/// Read a phone's explicit `resumed[udid]` token (or `resumed["default"]` when `match_default` is true).
/// Returns `None` if the file is missing, unreadable, unparseable, or lacks a token.
fn read_resume_token(path: &Path, target: &str, match_default: bool) -> Option<String> {
    let text = read_state(path).ok()??;
    let StrictJson(Value::Object(root)) = serde_json::from_str::<StrictJson>(&text).ok()? else {
        return None;
    };
    root.get("resumed").and_then(Value::as_object).and_then(|map| {
        map.iter()
            .find(|(k, _)| {
                if match_default {
                    k.eq_ignore_ascii_case("default")
                } else {
                    !k.eq_ignore_ascii_case("default") && k.eq_ignore_ascii_case(target)
                }
            })
            .and_then(|(_, v)| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

/// Phone identity and the `state.json` path(s) consulted before every input.
#[derive(Debug, Clone, Default)]
pub struct PauseWatch {
    udid: String,
    files: Vec<PathBuf>,
    hold: Option<UnknownHold>,
    in_flight_hold: Option<PathBuf>,
    in_flight_default_scope: bool,
}

impl PauseWatch {
    /// Watch `files` for a pause covering `udid` (or the global `"default"` pause).
    pub fn new(udid: impl Into<String>, files: Vec<PathBuf>) -> Self {
        let mut deduped = Vec::new();
        for file in files {
            if !file.as_os_str().is_empty() && !deduped.contains(&file) {
                deduped.push(file);
            }
        }
        PauseWatch {
            udid: udid.into(),
            files: deduped,
            hold: None,
            in_flight_hold: None,
            in_flight_default_scope: false,
        }
    }

    pub(crate) fn with_hold(mut self, hold: Option<UnknownHold>) -> Self {
        self.hold = hold;
        self
    }

    pub(crate) fn with_in_flight_hold(mut self, path: Option<PathBuf>, default_scope: bool) -> Self {
        self.in_flight_hold = path;
        self.in_flight_default_scope = default_scope;
        self
    }

    pub(crate) fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Return `Err(PAUSED_FOR_HUMAN)` if any watched state file pauses this phone
    /// or cannot be read/parsed safely (fail closed).
    pub fn check(&self) -> Res<()> {
        for path in &self.files {
            check_file(path, &self.udid)?;
        }
        if let Some(hold) = &self.hold
            && hold.is_active()
        {
            return Err(paused_err(&hold.reason));
        }
        if let Some(hold_path) = &self.in_flight_hold
            && !self.files.is_empty()
        {
            let mut h = UnknownHold::snapshot(
                &self.udid,
                &self.files,
                "previous input ended abruptly before finishing: inspect the screen before resuming",
                self.in_flight_default_scope,
            );
            if let Err(err) = h.save(hold_path) {
                return Err(paused_err(&format!("cannot persist daemon unknown-outcome hold ({err})")));
            }
        }
        Ok(())
    }
}

fn paused_err(reason: &str) -> Fail {
    Fail::not_sent(
        codes::PAUSED_FOR_HUMAN,
        format!("Device automation is paused for human control: {reason}. Resume when ready."),
    )
    .hint(t(
        "사람 제어 중이라 입력을 멈췄습니다. 준비되면 일시정지를 해제한 뒤 다시 실행하세요.",
        "Device automation is paused for human control. Resume the phone when ready.",
    ))
}

fn read_state(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        #[cfg(windows)]
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            std::thread::sleep(std::time::Duration::from_millis(5));
            std::fs::read_to_string(path).map(Some)
        }
        Err(e) => Err(e),
    }
}

fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 128 && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn check_file(path: &Path, udid: &str) -> Res<()> {
    let text = match read_state(path) {
        Ok(Some(text)) => text,
        Ok(None) => return Ok(()),
        Err(_) => return Err(paused_err("Cannot read Fleet pause state")),
    };
    let StrictJson(root) =
        serde_json::from_str::<StrictJson>(&text).map_err(|_| paused_err("Cannot read Fleet pause state"))?;
    let Some(obj) = root.as_object() else {
        return Err(paused_err("Invalid Fleet pause state"));
    };
    let Some(paused_val) = obj.get("paused") else {
        return Err(paused_err("Invalid Fleet pause state"));
    };
    let Some(paused_map) = paused_val.as_object() else {
        return Err(paused_err("Invalid Fleet pause state"));
    };

    let mut seen_keys = HashSet::new();
    let mut matched_reason = None;
    for (key, entry) in paused_map {
        let is_default = key.eq_ignore_ascii_case("default");
        let reason = active_reason(key, entry, is_default)?;
        if !seen_keys.insert(key.to_ascii_lowercase()) {
            return Err(paused_err("Invalid Fleet pause state"));
        }
        let is_phone = !udid.is_empty() && key.eq_ignore_ascii_case(udid);
        if (is_phone || is_default) && matched_reason.is_none() {
            matched_reason = reason;
        }
    }
    if let Some(reason) = matched_reason {
        return Err(paused_err(&reason));
    }
    Ok(())
}

fn active_reason(key: &str, entry: &Value, is_default: bool) -> Res<Option<String>> {
    if !is_valid_key(key) {
        return Err(paused_err("Invalid Fleet pause state"));
    }
    let Some(obj) = entry.as_object() else {
        return Err(paused_err("Invalid Fleet pause state"));
    };
    match obj.get("udid") {
        None => {}
        Some(Value::Null) if is_default => {}
        Some(Value::String(u)) if !is_default && u.eq_ignore_ascii_case(key) => {}
        _ => return Err(paused_err("Invalid Fleet pause state")),
    }
    let persistent = match obj.get("persistent") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err(paused_err("Invalid Fleet pause state")),
    };
    let owner_pid = match obj.get("ownerPid") {
        None => None,
        Some(v) => match v.as_u64().and_then(|p| i32::try_from(p).ok()).filter(|&p| p > 0) {
            Some(p) => Some(p as u32),
            None => return Err(paused_err("Invalid Fleet pause state")),
        },
    };
    match obj.get("reason") {
        None | Some(Value::Null) | Some(Value::String(_)) => {}
        _ => return Err(paused_err("Invalid Fleet pause state")),
    }
    match obj.get("pausedAt") {
        None | Some(Value::Null) | Some(Value::String(_)) => {}
        _ => return Err(paused_err("Invalid Fleet pause state")),
    }
    match obj.get("paused") {
        Some(Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => {}
        _ => return Err(paused_err("Invalid Fleet pause state")),
    }
    if is_default
        && !persistent
        && let Some(pid) = owner_pid
        && !owner_alive(pid)
    {
        return Ok(None);
    }
    let reason = obj.get("reason").and_then(Value::as_str).unwrap_or("Human takeover requested");
    Ok(Some(reason.to_string()))
}

#[cfg(unix)]
fn owner_alive(pid: u32) -> bool {
    let Ok(p) = i32::try_from(pid) else { return true };
    // SAFETY: signal 0 only probes process existence; no signal is delivered.
    let r = unsafe { libc::kill(p, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn owner_alive(_pid: u32) -> bool {
    // Fail closed when PID liveness cannot be probed without spawning a subprocess.
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply::Outcome;

    fn write_state(dir: &Path, content: &str) -> PathBuf {
        let p = dir.join("state.json");
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn missing_file_allows_input() {
        let dir = tempfile::tempdir().unwrap();
        let watch = PauseWatch::new("phone-a", vec![dir.path().join("state.json")]);
        assert!(watch.check().is_ok());
    }

    #[test]
    fn named_pause_blocks_matching_phone_case_insensitively_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_state(
            dir.path(),
            r#"{"version":1,"paused":{"phone-a":{"udid":"phone-a","paused":true,"reason":"OTP entry"}}}"#,
        );
        let err = PauseWatch::new("PHONE-A", vec![p.clone()]).check().unwrap_err();
        assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
        assert_eq!(err.outcome, Outcome::NotSent);
        assert!(err.message.contains("OTP entry"));

        assert!(PauseWatch::new("phone-b", vec![p]).check().is_ok());
    }

    #[test]
    fn default_pause_respects_live_owner_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let live_pid = std::process::id();
        let p = write_state(
            dir.path(),
            &format!(
                r#"{{"version":1,"paused":{{"default":{{"paused":true,"reason":"takeover","ownerPid":{live_pid}}}}}}}"#
            ),
        );
        let err = PauseWatch::new("phone-a", vec![p.clone()]).check().unwrap_err();
        assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);

        let persistent = write_state(
            dir.path(),
            r#"{"version":1,"paused":{"default":{"paused":true,"reason":"unverified","persistent":true,"ownerPid":99999999}}}"#,
        );
        let err = PauseWatch::new("phone-a", vec![persistent]).check().unwrap_err();
        assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
        assert!(err.message.contains("unverified"));
    }

    #[cfg(unix)]
    #[test]
    fn expired_non_persistent_default_pause_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let dead_pid = child.id();
        let _ = child.wait();
        let p = write_state(
            dir.path(),
            &format!(
                r#"{{"version":1,"paused":{{"default":{{"paused":true,"reason":"stale","ownerPid":{dead_pid}}}}}}}"#
            ),
        );
        assert!(PauseWatch::new("phone-a", vec![p]).check().is_ok());
    }

    #[test]
    fn corrupted_or_unreadable_state_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        for bad in [
            "{not json",
            "[]",
            r#"{"version":1}"#,
            r#"{"paused":null}"#,
            r#"{"paused":[]}"#,
            r#"{"paused":{"other":5}}"#,
            r#"{"paused":{"other":{}}}"#,
            r#"{"paused":{"fake":{}}}"#,
            r#"{"paused":{"fake":{"paused":null}}}"#,
            r#"{"paused":{"phone-a":{"udid":"PHONE-B","paused":true}}}"#,
            r#"{"paused":{"phone-a":{"udid":null,"paused":true}}}"#,
            r#"{"paused":{"phone-a":{"udid":123,"paused":true}}}"#,
            r#"{"paused":{"default":{"udid":"phone-a","paused":true}}}"#,
            r#"{"paused":{"default":{"paused":true,"ownerPid":"invalid"}}}"#,
            r#"{"paused":{"default":{"paused":true,"ownerPid":0}}}"#,
            r#"{"paused":{"default":{"paused":true,"ownerPid":-1}}}"#,
            r#"{"paused":{"default":{"paused":true,"ownerPid":null}}}"#,
            r#"{"paused":{"default":{"paused":true,"ownerPid":999999.0}}}"#,
            r#"{"paused":{"default":{"paused":true,"ownerPid":1e5}}}"#,
            r#"{"paused":{"phone-a":{"paused":true,"reason":{"toString":null}}}}"#,
            r#"{"paused":{"phone-b":{"paused":false,"reason":"\ud800"}}}"#,
            r#"{"paused":{"phone-b":{"paused":false,"reason":"\ud800","reason":"ok"}}}"#,
            r#"{"paused":{"phone-b":{"paused":false,"pausedAt":1e999}}}"#,
            r#"{"paused":{"phone-b":{"paused":false,"pausedAt":123}}}"#,
            r#"{"paused":{"k":{"udid":"K","paused":false}}}"#,
            r#"{"paused":{"default":{"paused":false},"DEFAULT":{"paused":false}}}"#,
            r#"{"paused":{"phone-a":{"paused":false},"PHONE-A":{"paused":false}}}"#,
            r#"{"paused":{"phone-a":{"paused":true},"phone-a":{"paused":false}}}"#,
            r#"{"paused":{"phone-a":{"paused":true,"paused":false}}}"#,
            r#"{"paused":{},"x":1.7976931348623158e308}"#,
            "\u{FEFF}{\"paused\":{}}",
            r#"{"paused":{"default":{"paused":true,"persistent":"true","ownerPid":99999999}}}"#,
            r#"{"paused":{"default":{"paused":true,"persistent":1}}}"#,
            r#"{"paused":{"default":{"paused":true,"persistent":null}}}"#,
            r#"{"paused":{"other":{"paused":false,"ownerPid":"invalid"}}}"#,
            r#"{"paused":{"phone-a ":{"paused":true}}}"#,
            r#"{"paused":{"default ":{"paused":true}}}"#,
            r#"{"paused":{"":{"paused":true}}}"#,
            r#"{"paused":{"phone-a":"yes"}}"#,
        ] {
            let p = write_state(dir.path(), bad);
            let err = PauseWatch::new("phone-a", vec![p]).check().unwrap_err();
            assert_eq!(err.code, codes::PAUSED_FOR_HUMAN, "failed to reject {bad}");
            assert_eq!(err.outcome, Outcome::NotSent);
        }
        // A directory at state.json fails closed too.
        let as_dir = dir.path().join("as_dir");
        std::fs::create_dir(&as_dir).unwrap();
        let err = PauseWatch::new("phone-a", vec![as_dir]).check().unwrap_err();
        assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);

        // A dangling symlink at state.json fails closed.
        #[cfg(unix)]
        {
            let dangling = dir.path().join("dangling.json");
            std::os::unix::fs::symlink(dir.path().join("missing-target.json"), &dangling).unwrap();
            let err = PauseWatch::new("phone-a", vec![dangling]).check().unwrap_err();
            assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
        }

        // ownerPid: 1 is treated as alive and blocks input.
        let pid1 = write_state(dir.path(), r#"{"version":1,"paused":{"default":{"paused":true,"ownerPid":1}}}"#);
        let err = PauseWatch::new("phone-a", vec![pid1]).check().unwrap_err();
        assert_eq!(err.code, codes::PAUSED_FOR_HUMAN);
    }

    #[test]
    fn resume_clears_block() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_state(dir.path(), r#"{"version":1,"paused":{"phone-a":{"paused":true,"reason":"wait"}}}"#);
        let watch = PauseWatch::new("phone-a", vec![p.clone()]);
        assert_eq!(watch.check().unwrap_err().code, codes::PAUSED_FOR_HUMAN);
        write_state(dir.path(), r#"{"version":1,"paused":{}}"#);
        assert!(watch.check().is_ok());
    }
}
