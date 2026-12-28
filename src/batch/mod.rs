//! Batch steps (scripting.md §2): a list of steps run in order, stopping at
//! the first failure. Which kinds count as input and which run the front-app
//! check is in the registry (`registry::STEPS`).
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::reply::{Fail, Fields, Outcome, Res};
use crate::script::Calls;

mod steps;
#[cfg(test)]
mod tests;

struct Batch {
    records: Vec<Value>,
    outputs: Map<String, Value>,
    inputs_sent: u64,
    launched_pid: Option<i64>,
}

/// Where a failure came from.
struct At<'a> {
    index: usize,
    kind: &'a str,
    step: Value,
    started: Instant,
    hint: Option<String>,
    /// The step itself ran (not a shape error or the front-app check).
    ran: bool,
}

/// Run a batch request `{steps: [...]}`, dates substituted from today.
pub async fn run(request: Value, calls: &mut dyn Calls) -> Res<Fields> {
    run_on(request, calls, crate::clock::today()).await
}

/// The same, with the date the steps' `{{today.*}}` and `{{ago.*}}` use.
async fn run_on(request: Value, calls: &mut dyn Calls, today: crate::clock::Date) -> Res<Fields> {
    calls.begin_run();
    let Some(list) = request.get("steps").and_then(Value::as_array) else {
        return Err(Fail::invalid("batch needs a JSON array of steps"));
    };
    let mut b = Batch { records: Vec::new(), outputs: Map::new(), inputs_sent: 0, launched_pid: None };
    for (i, raw) in list.iter().enumerate() {
        let index = i + 1;
        let started = Instant::now();
        let written = steps::substitute(raw, today);
        let mut at = At { index, kind: "?", step: raw.clone(), started, hint: steps::hint_of(raw), ran: false };
        let step = match steps::parse(&written) {
            Ok(s) => s,
            Err(bad) => {
                at.kind = bad.kind.unwrap_or("?");
                return Err(b.failed(at, bad.fail, calls));
            }
        };
        at.kind = step.kind;
        if let Some(w) = &step.when
            && !steps::when_holds(w)
        {
            b.records.push(json!({"index": index, "kind": step.kind, "ok": true, "skipped": true, "when": w}));
            continue;
        }
        let sends = step.rules.sends_input() && crate::registry::command_sends_input(step.kind, &step.body);
        if (sends || b.inputs_sent > 0)
            && let Err(f) = calls.check_pause()
        {
            return Err(b.failed(at, f, calls));
        }
        if step.rules.front {
            let checked = b.front_check(calls).await;
            if (sends || b.inputs_sent > 0)
                && let Err(f) = calls.check_pause()
            {
                return Err(b.failed(at, f, calls));
            }
            if let Err(f) = checked {
                return Err(b.fail_checking_pause(at, f, calls));
            }
        }
        at.ran = true;
        let inputs_before = calls.session_inputs();
        match steps::run(&step, calls).await {
            Ok(done) => {
                let sent = inputs_before.zip(calls.session_inputs()).map(|(a, b)| b > a).unwrap_or_else(|| {
                    step.rules.sends_input() && done.fields.get("scrolls").and_then(Value::as_u64) != Some(0)
                });
                if sent {
                    b.inputs_sent += 1;
                    calls.note_run_inputs(b.inputs_sent);
                }
                if let Some(pid) = done.launched_pid {
                    b.launched_pid = Some(pid);
                }
                if let Some((name, value)) = done.output {
                    b.outputs.insert(name, value);
                }
                b.records.push(record(index, step.kind, started, done.fields));
                if b.inputs_sent > 0
                    && let Err(f) = calls.check_pause()
                {
                    return Err(b.failed(at, f, calls));
                }
            }
            Err(f) => {
                let sent = inputs_before
                    .zip(calls.session_inputs())
                    .map(|(a, b)| b > a)
                    .unwrap_or(f.outcome != Outcome::NotSent);
                if sent {
                    b.inputs_sent += 1;
                    calls.note_run_inputs(b.inputs_sent);
                }
                return Err(b.fail_checking_pause(at, f, calls));
            }
        }
    }
    let end_check = b.front_check(calls).await;
    if let Err(f) = end_check {
        let at =
            At { index: list.len(), kind: "end", step: Value::Null, started: Instant::now(), hint: None, ran: false };
        return Err(b.fail_checking_pause(at, f, calls));
    }
    if b.inputs_sent > 0
        && let Err(f) = calls.check_pause()
    {
        let at =
            At { index: list.len(), kind: "end", step: Value::Null, started: Instant::now(), hint: None, ran: false };
        return Err(b.failed(at, f, calls));
    }
    let mut out = Fields::new();
    out.insert("steps".into(), Value::Array(b.records));
    out.insert("outputs".into(), Value::Object(b.outputs));
    if calls.clipboard_unrestored() {
        out.insert("clipboard_restored".into(), json!(false));
    }
    Ok(out)
}

/// `{index, kind, ok: true, elapsed_ms, ...fields}`; nulls dropped except for `type`.
fn record(index: usize, kind: &str, started: Instant, fields: Fields) -> Value {
    let mut r = Map::new();
    r.insert("index".into(), json!(index));
    r.insert("kind".into(), json!(kind));
    r.insert("ok".into(), json!(true));
    r.insert("elapsed_ms".into(), json!(started.elapsed().as_millis() as u64));
    for (k, v) in fields {
        if (kind == "type" || !v.is_null()) && !r.contains_key(&k) {
            r.insert(k, v);
        }
    }
    Value::Object(r)
}

impl Batch {
    /// The launched app must still be in front (scripting.md §1.4).
    async fn front_check(&self, calls: &mut dyn Calls) -> Res<()> {
        let Some(pid) = self.launched_pid else { return Ok(()) };
        match calls.front_apps().await {
            Err(envelope) => Err(Fail::from_json(&envelope)
                .unwrap_or_else(|| Fail::not_sent(crate::codes::READ_FAILED, "the screen could not be read"))),
            Ok((pids, _, _)) if pids.contains(&pid) => Ok(()),
            Ok((_, names, summary)) => Err(crate::script::unexpected_app(&names, summary)),
        }
    }

    fn fail_checking_pause(self, at: At<'_>, mut inner: Fail, calls: &dyn Calls) -> Fail {
        if self.inputs_sent > 0
            && inner.code != crate::codes::PAUSED_FOR_HUMAN
            && let Err(mut pf) = calls.check_pause()
        {
            if let Some(cr) = inner.extra.get("clipboard_restored") {
                pf = pf.with("clipboard_restored", cr.clone());
            }
            inner = pf;
        }
        self.failed(at, inner, calls)
    }

    fn failed(self, at: At<'_>, inner: Fail, calls: &dyn Calls) -> Fail {
        let code = if inner.code == crate::codes::PAUSED_FOR_HUMAN {
            crate::codes::PAUSED_FOR_HUMAN
        } else {
            crate::codes::STEP_FAILED
        };
        let mut f =
            Fail::new(inner.outcome, code, format!("step {} ({}) failed: {}", at.index, at.kind, inner.message));
        f.hint = at.hint.or(inner.hint);
        if self.inputs_sent > 0 {
            // A step's `done` says how that step ended, not the batch.
            f.outcome = Outcome::Unknown;
            let warning = crate::reply::may_have_gone_out();
            f.hint = Some(match f.hint {
                Some(hint) if hint.contains(&warning) => hint,
                Some(hint) if !hint.is_empty() => format!("{hint} {warning}"),
                _ => warning,
            });
        }
        f.extra.insert(
            "failed_step".into(),
            json!({"index": at.index, "kind": at.kind, "step": at.step,
                   "elapsed_ms": at.started.elapsed().as_millis() as u64}),
        );
        f.extra.insert("reason".into(), json!({"code": inner.code, "message": inner.message}));
        f.extra.insert("screen_summary".into(), inner.extra.get("screen_summary").cloned().unwrap_or(Value::Null));
        f.extra.insert("steps".into(), Value::Array(self.records));
        f.extra.insert("outputs".into(), Value::Object(self.outputs));
        if at.ran || self.inputs_sent > 0 || inner.code == crate::codes::PAUSED_FOR_HUMAN {
            f.extra.insert("inputs_sent".into(), json!(self.inputs_sent));
        }
        for (k, v) in inner.extra {
            f.extra.entry(k).or_insert(v);
        }
        if calls.clipboard_unrestored() {
            f.extra.insert("clipboard_restored".into(), json!(false));
        }
        f
    }
}
