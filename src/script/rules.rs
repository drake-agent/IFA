//! The rules a run applies to each call (scripting.md §1.2–§1.4): hints,
//! script-only refusals, the front-app check, "launch must land", input
//! counting, recording ownership, stopping after `unknown`, the time limit.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::Calls;
use super::engine::Reply;
use crate::registry::{Input, front_checked, input_of};
use crate::reply::Fail;

pub(super) struct RunState {
    stop: Arc<AtomicBool>,
    deadline: Instant,
    pub calls: u64,
    pub inputs_sent: u64,
    pub launched_pid: Option<i64>,
    pub owns_recording: bool,
    /// The call whose outcome was `unknown`, which stopped the run.
    pub stopped: Option<(String, Value)>,
    pub stopped_at: Option<Instant>,
    pub timed_out: bool,
    pub last_summary: Option<Value>,
}

enum Timed<T> {
    Done(T),
    TimeUp,
}

impl RunState {
    pub fn new(stop: Arc<AtomicBool>, deadline: Instant) -> RunState {
        RunState {
            stop,
            deadline,
            calls: 0,
            inputs_sent: 0,
            launched_pid: None,
            owns_recording: false,
            stopped: None,
            stopped_at: None,
            timed_out: false,
            last_summary: None,
        }
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if self.stopped_at.is_none() {
            self.stopped_at = Some(Instant::now());
        }
    }

    /// The wall-clock limit passed.
    pub fn time_up(&mut self) {
        self.timed_out = true;
        self.halt();
    }

    async fn timed<T>(&self, fut: impl std::future::Future<Output = T>) -> Timed<T> {
        tokio::select! {
            v = fut => Timed::Done(v),
            _ = tokio::time::sleep_until(self.deadline) => Timed::TimeUp,
        }
    }

    /// A call was cut off at the time limit.
    async fn cut_off(&mut self, cmd: &str, inputs_before: Option<u64>, calls: &mut dyn Calls) -> Reply {
        let sent =
            inputs_before.zip(calls.session_inputs()).map(|(a, b)| b > a).unwrap_or_else(|| input_of(cmd) != Input::No);
        if sent {
            self.inputs_sent += 1;
            calls.note_run_inputs(self.inputs_sent);
        }
        self.time_up();
        calls.reset(&format!("the script ran out of time during `{cmd}`")).await;
        Reply::Stop
    }

    /// One call from the script.
    pub async fn handle(&mut self, cmd: &str, args: Value, calls: &mut dyn Calls) -> Reply {
        self.calls += 1;
        if self.stopped_at.is_some() {
            return Reply::Stop;
        }
        let mut args = match args {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let hint = args.remove("hint").and_then(|h| h.as_str().map(str::to_string));
        let inputs_before = calls.session_inputs();
        let result = match self.before(cmd, &args, calls).await {
            Timed::TimeUp => return self.cut_off(cmd, inputs_before, calls).await,
            Timed::Done(Some(refused)) => refused,
            Timed::Done(None) => {
                let action = args.get("action").and_then(Value::as_str).map(str::to_string);
                match self.timed(calls.call(cmd, Value::Object(args))).await {
                    Timed::TimeUp => return self.cut_off(cmd, inputs_before, calls).await,
                    Timed::Done(v) => {
                        let sent_on_session = inputs_before.zip(calls.session_inputs()).map(|(a, b)| b > a);
                        let v = self.after(cmd, action.as_deref(), v, sent_on_session);
                        calls.note_run_inputs(self.inputs_sent);
                        v
                    }
                }
            }
        };
        if self.inputs_sent > 0
            && result.pointer("/error/code").and_then(Value::as_str) != Some(crate::codes::PAUSED_FOR_HUMAN)
            && let Err(f) = calls.check_pause()
        {
            let mut f = f.after_input();
            if let Some(cr) = result.get("clipboard_restored") {
                f = f.with("clipboard_restored", cr.clone());
            } else if calls.clipboard_unrestored() {
                f = f.with("clipboard_restored", false);
            }
            return self.answer(cmd, f.to_json(0), hint);
        }
        self.answer(cmd, result, hint)
    }

    /// Refusals checked before the call is sent; `Some` holds the failure.
    async fn before(&mut self, cmd: &str, args: &Map<String, Value>, calls: &mut dyn Calls) -> Timed<Option<Value>> {
        let sends = crate::registry::map_sends_input(cmd, args);
        if (sends || self.inputs_sent > 0)
            && let Err(f) = calls.check_pause()
        {
            return Timed::Done(Some(if self.inputs_sent > 0 { f.after_input() } else { f }.to_json(0)));
        }
        if cmd == "syslog"
            && let Err(f) = crate::syslog::args::refuse_script_output(args)
        {
            return Timed::Done(Some(f.to_json(0)));
        }
        if cmd == "record" && args.contains_key("path") {
            let f = Fail::invalid("a script cannot choose the file; the recording goes to ifa's state directory");
            return Timed::Done(Some(f.to_json(0)));
        }
        let Some(pid) = self.launched_pid.filter(|_| front_checked(cmd)) else {
            return Timed::Done(None);
        };
        match self.timed(calls.front_apps()).await {
            Timed::TimeUp => Timed::TimeUp,
            Timed::Done(res) => {
                if (sends || self.inputs_sent > 0)
                    && let Err(f) = calls.check_pause()
                {
                    return Timed::Done(Some(if self.inputs_sent > 0 { f.after_input() } else { f }.to_json(0)));
                }
                match res {
                    Err(envelope) => Timed::Done(Some(envelope)),
                    Ok((pids, names, summary)) => {
                        if pids.contains(&pid) {
                            Timed::Done(None)
                        } else {
                            Timed::Done(Some(unexpected_app(&names, summary).to_json(0)))
                        }
                    }
                }
            }
        }
    }

    /// Bookkeeping on the answer: launch must land, recording, inputs.
    fn after(&mut self, cmd: &str, action: Option<&str>, mut v: Value, sent_on_session: Option<bool>) -> Value {
        let ok = v.get("ok") == Some(&Value::Bool(true));
        if cmd == "launch" && ok {
            if v.get("foreground") == Some(&Value::Bool(true)) {
                self.launched_pid = v.get("pid").and_then(Value::as_i64);
            } else {
                let mut f =
                    Fail::unknown(crate::codes::LAUNCH_NOT_VERIFIED, "the app was launched but is not in front");
                if let Some(o) = v.as_object() {
                    for (k, val) in o {
                        if !matches!(k.as_str(), "ok" | "outcome" | "error" | "elapsed_ms") {
                            f.extra.insert(k.clone(), val.clone());
                        }
                    }
                }
                let elapsed = v.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0);
                v = f.to_json(elapsed);
            }
        }
        if cmd == "record" {
            match action {
                Some("start") if ok => self.owns_recording = true,
                Some("stop") => self.owns_recording = false,
                _ => {}
            }
        }
        if sent_on_session.unwrap_or_else(|| counts_as_input(input_of(cmd), &v)) {
            self.inputs_sent += 1;
        }
        v
    }

    /// Hand the answer back, or stop the run after an `unknown`.
    fn answer(&mut self, cmd: &str, mut v: Value, hint: Option<String>) -> Reply {
        let ok = v.get("ok") == Some(&Value::Bool(true));
        if !ok {
            if let Some(h) = hint
                && let Some(err) = v.get_mut("error").and_then(Value::as_object_mut)
            {
                err.insert("hint".into(), json!(h));
            }
            if let Some(s) = v.get("screen_summary").filter(|s| !s.is_null()) {
                self.last_summary = Some(s.clone());
            }
            let outcome_unknown = v.get("outcome").and_then(Value::as_str) == Some("unknown");
            let paused = v.pointer("/error/code").and_then(Value::as_str) == Some(crate::codes::PAUSED_FOR_HUMAN);
            if outcome_unknown || paused {
                self.stopped = Some((cmd.to_string(), v));
                self.halt();
                return Reply::Stop;
            }
        }
        Reply::Answer(v)
    }
}

fn counts_as_input(input: Input, v: &Value) -> bool {
    if input == Input::No {
        return false;
    }
    let zero_scrolls = v.get("scrolls").and_then(Value::as_u64) == Some(0);
    if v.get("ok") == Some(&Value::Bool(true)) {
        return !zero_scrolls;
    }
    let outcome = v.get("outcome").and_then(Value::as_str);
    if matches!(outcome, Some("done") | Some("unknown")) {
        return true;
    }
    let code = v.pointer("/error/code").and_then(Value::as_str);
    input == Input::SendsEvenFailing
        && !zero_scrolls
        && code != Some(crate::codes::INVALID_ARGUMENT)
        && code != Some(crate::codes::PAUSED_FOR_HUMAN)
}

pub(crate) fn unexpected_app(names: &[String], summary: Value) -> Fail {
    Fail::not_sent(crate::codes::UNEXPECTED_APP, format!("another app came to the front: {}", names.join(", ")))
        .hint(crate::i18n::t(
            "알림 배너나 집중 모드 화면이 앞을 가렸을 수 있습니다. 화면을 확인하고 앱을 다시 앞으로 가져오세요.",
            "A notification banner or a Focus screen may have come in front. Check the screen and bring the app back.",
        ))
        .with("screen_summary", summary)
}
