//! JS scripts (scripting.md §1). The code runs in QuickJS on its own thread
//! (`engine`); every phone call comes back here, where the run's rules are
//! applied (`rules`) before and after `Calls` answers it.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::reply::{Fail, Fields, Outcome, Res};

mod engine;
mod rules;
#[cfg(test)]
pub(crate) mod tests;

use engine::{End, Kept, Msg};
use rules::RunState;
pub(crate) use rules::unexpected_app;

#[async_trait]
pub trait Calls: Send {
    /// One call; the full result envelope (`ok`, `outcome`, `elapsed_ms`, …).
    async fn call(&mut self, cmd: &str, args: Value) -> Value;
    /// pids and names of the apps the latest reading lists, and a 6-label
    /// summary; `Err` holds a failure envelope when no reading could be taken.
    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value>;
    /// Stop a recording the run still owns with this reason; its report.
    async fn end_recording(&mut self, reason: &str) -> Value;
    /// A call was abandoned at the time limit: reset the phone connection.
    async fn reset(&mut self, reason: &str);
    /// The readiness check (`ready`'s answer), probing until `deadline`.
    async fn ready(&mut self, deadline: tokio::time::Instant) -> crate::reply::Fields;
    /// Check human-takeover pause state before an input call reads the screen.
    fn check_pause(&self) -> Res<()> {
        Ok(())
    }
    /// Number of inputs sent on the underlying session so far, when backed by a real session.
    fn session_inputs(&self) -> Option<u64> {
        None
    }
    /// Clear per-run pause/clipboard latches when a new script or batch starts.
    fn begin_run(&mut self) {}
    /// Whether an in-flight or just-finished paste left the phone clipboard unrestored.
    fn clipboard_unrestored(&self) -> bool {
        false
    }
    /// Record the run's step/call-level `inputs_sent` count for daemon timeout reporting.
    fn note_run_inputs(&mut self, _count: u64) {}
}

/// Limits of one run (`[script]` config, clamped here).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout_secs: u64,
    pub memory_mb: u64,
}

impl Limits {
    pub fn from_config(c: &crate::config::ScriptConfig) -> Limits {
        Limits { timeout_secs: c.timeout_secs, memory_mb: c.memory_mb }
    }
    /// Time 1..840 s, memory 8..1024 MiB.
    pub fn clamped(self) -> Limits {
        Limits { timeout_secs: self.timeout_secs.clamp(1, 840), memory_mb: self.memory_mb.clamp(8, 1024) }
    }
}

/// How long the engine may take to stop after the run ended.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// Run a script request `{code, args, script?, source?}`.
pub async fn run(request: Value, limits: Limits, calls: &mut dyn Calls) -> Res<Fields> {
    let l = limits.clamped();
    run_with(request, Duration::from_secs(l.timeout_secs), l.memory_mb, calls).await
}

/// Sets the stop flag when the run is dropped (its budget ran out), so the
/// engine thread does not go on alone.
struct StopOnDrop(Arc<AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// `run` with an exact time limit (tests use less than a second).
pub(crate) async fn run_with(request: Value, timeout: Duration, memory_mb: u64, calls: &mut dyn Calls) -> Res<Fields> {
    calls.begin_run();
    let Some(code) = request.get("code").and_then(Value::as_str) else {
        return Err(Fail::invalid("script needs `code`"));
    };
    let args = request.get("args").filter(|a| a.is_object()).cloned().unwrap_or_else(|| json!({}));
    let mut named = Map::new();
    for k in ["script", "source"] {
        if let Some(s) = request.get(k).and_then(Value::as_str) {
            named.insert(k.into(), json!(s));
        }
    }

    let stop = Arc::new(AtomicBool::new(false));
    let _guard = StopOnDrop(stop.clone());
    let kept = Arc::new(Mutex::new(Kept::default()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let deadline = Instant::now() + timeout;
    let mut st = RunState::new(stop.clone(), deadline);

    let started = engine::start(engine::Setup {
        code: code.to_string(),
        args,
        memory_mb,
        stop: stop.clone(),
        kept: kept.clone(),
        tx,
    });
    let end = if started.is_err() {
        Some(End::Broken("the script engine could not start".into()))
    } else {
        loop {
            let grace = st.stopped_at.map(|t| t + STOP_GRACE);
            let msg = tokio::select! {
                m = rx.recv() => m,
                _ = tokio::time::sleep_until(deadline), if st.stopped_at.is_none() => {
                    st.time_up();
                    continue;
                }
                _ = tokio::time::sleep_until(grace.unwrap_or(deadline)), if grace.is_some() => break None,
            };
            match msg {
                None => break Some(End::Broken("the script engine stopped unexpectedly".into())),
                Some(Msg::Finished(end)) => break Some(end),
                Some(Msg::Call { cmd, args, reply }) => {
                    let answer = st.handle(&cmd, args, calls).await;
                    let _ = reply.send(answer);
                }
            }
        }
    };
    stop.store(true, Ordering::SeqCst);

    let kept = std::mem::take(&mut *kept.lock().unwrap_or_else(|e| e.into_inner()));
    let mut fields = Map::new();
    fields.insert("outputs".into(), Value::Object(kept.outputs));
    fields.insert("logs".into(), json!(kept.logs));
    fields.insert("calls".into(), json!(st.calls));
    fields.insert("inputs_sent".into(), json!(st.inputs_sent));
    fields.extend(named);
    if st.owns_recording {
        let report = calls.end_recording("the script ended").await;
        fields.insert("recording".into(), report);
    }
    let clip_unrestored = calls.clipboard_unrestored();
    if (st.inputs_sent > 0 || st.timed_out)
        && st.stopped.is_none()
        && let Err(mut f) = calls.check_pause()
    {
        if st.inputs_sent > 0 {
            f = f.after_input();
        }
        f.extra.insert("reason".into(), json!({"code": f.code, "message": f.message}));
        return Err(failed(f, &st, fields, false, clip_unrestored));
    }
    finish(end, st, fields, clip_unrestored)
}

fn finish(end: Option<End>, st: RunState, mut fields: Fields, clip_unrestored: bool) -> Res<Fields> {
    if st.timed_out {
        let hint = if st.inputs_sent > 0 {
            crate::i18n::t(
                "[script] timeout_secs 를 늘리거나 스크립트를 나눠 주세요. 입력이 이미 나갔으니 다시 돌리기 전에 `ifa read` 로 화면을 먼저 확인하세요.",
                "Raise [script] timeout_secs or split the script. Input had already gone out: read the screen with `ifa read` before running it again.",
            )
        } else {
            crate::i18n::t(
                "[script] timeout_secs 를 늘리거나 스크립트를 나눠 주세요.",
                "Raise [script] timeout_secs or split the script.",
            )
        };
        let f = Fail::not_sent(crate::codes::SCRIPT_TIMEOUT, "the script ran longer than it is allowed to").hint(hint);
        return Err(failed(f, &st, fields, false, clip_unrestored));
    }
    if let Some((cmd, result)) = st.stopped.clone() {
        return Err(call_failed(&cmd, &result, None, &st, fields, clip_unrestored));
    }
    match end {
        None => Err(failed(
            Fail::not_sent(crate::codes::SCRIPT_ERROR, "the script did not stop"),
            &st,
            fields,
            true,
            clip_unrestored,
        )),
        Some(End::Broken(reason)) => {
            Err(failed(Fail::not_sent(crate::codes::SCRIPT_ERROR, reason), &st, fields, true, clip_unrestored))
        }
        Some(End::Returned(v)) => {
            if let Some(Value::Object(outputs)) = fields.get_mut("outputs") {
                match v {
                    Value::Object(m) => outputs.extend(m),
                    Value::Null => {}
                    other => {
                        outputs.insert("result".into(), other);
                    }
                }
            }
            if clip_unrestored {
                fields.insert("clipboard_restored".into(), json!(false));
            }
            Ok(fields)
        }
        Some(End::Threw(t)) => match t.call {
            Some((cmd, result)) => Err(call_failed(&cmd, &result, t.line, &st, fields, clip_unrestored)),
            None => {
                fields.insert("line".into(), json!(t.line));
                Err(failed(Fail::not_sent(crate::codes::SCRIPT_ERROR, t.message), &st, fields, true, clip_unrestored))
            }
        },
    }
}

/// The run's outcome, default hint, and the fields every failure carries.
fn failed(mut f: Fail, st: &RunState, fields: Fields, default_hint: bool, clip_unrestored: bool) -> Fail {
    if st.inputs_sent > 0 {
        f.outcome = Outcome::Unknown;
        if f.hint.is_none() && default_hint {
            f.hint = Some(after_input_hint());
        }
    }
    for (k, v) in fields {
        f.extra.entry(k).or_insert(v);
    }
    if clip_unrestored {
        f.extra.insert("clipboard_restored".into(), json!(false));
    }
    if !f.extra.contains_key("screen_summary") {
        f.extra.insert("screen_summary".into(), st.last_summary.clone().unwrap_or(Value::Null));
    }
    f
}

fn after_input_hint() -> String {
    crate::i18n::t(
        "스크립트가 입력을 보낸 뒤에 멈췄습니다. 다시 돌리기 전에 `ifa read` 로 화면을 확인하세요.",
        "The script stopped after it had sent input. Check the screen with `ifa read` before running it again.",
    )
}

/// `script_failed` for a call that failed and was not caught (or stopped the run).
fn call_failed(
    cmd: &str,
    result: &Value,
    line: Option<u64>,
    st: &RunState,
    fields: Fields,
    clip_unrestored: bool,
) -> Fail {
    let inner = Fail::from_json(result).unwrap_or_else(|| Fail::unknown(crate::codes::FAILED, "the call failed"));
    let code = if inner.code == crate::codes::PAUSED_FOR_HUMAN {
        crate::codes::PAUSED_FOR_HUMAN
    } else {
        crate::codes::SCRIPT_FAILED
    };
    let mut f = Fail::new(inner.outcome, code, format!("`{cmd}` failed: {}", inner.message));
    if inner.outcome != Outcome::Unknown {
        f.outcome = Outcome::NotSent;
    }
    f.hint = inner.hint.clone();
    f.extra.insert("failed_call".into(), json!({"cmd": cmd, "line": line, "outcome": inner.outcome.as_str()}));
    f.extra.insert("reason".into(), json!({"code": inner.code, "message": inner.message}));
    for (k, v) in fields {
        f.extra.entry(k).or_insert(v);
    }
    for (k, v) in inner.extra {
        f.extra.entry(k).or_insert(v);
    }
    failed(f, st, Map::new(), true, clip_unrestored)
}
