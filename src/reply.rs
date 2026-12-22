//! The result envelope every command answers with, and the failure type
//! that carries a code, a message, the input outcome and extra fields.

use serde_json::{Map, Value, json};

/// What happened to the input, not whether the command succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Ran to the end.
    Done,
    /// Nothing reached the phone.
    NotSent,
    /// Input may have reached the phone.
    Unknown,
}

impl Outcome {
    /// What a caller may rely on, in the words the help and the docs use
    /// (`tests/docs_drift.rs`).
    pub const fn meaning(self) -> &'static str {
        match self {
            Self::Done => "ran to the end",
            Self::NotSent => "nothing reached the phone; safe to retry",
            Self::Unknown => "input may have reached the phone; read the screen before trying again",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Done, Self::NotSent, Self::Unknown].iter().copied().find(|o| o.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::NotSent => "not_sent",
            Self::Unknown => "unknown",
        }
    }
}

/// A failed command: `{ok: false, outcome, error: {code, message, hint?}, ...extra}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub code: String,
    pub message: String,
    pub outcome: Outcome,
    pub hint: Option<String>,
    /// Fields that sit next to `error` at the top level.
    pub extra: Map<String, Value>,
}

pub type Res<T> = Result<T, Fail>;

/// A command's success fields; the envelope adds `ok`, `outcome` and
/// `elapsed_ms`.
pub type Fields = Map<String, Value>;

impl Fail {
    pub fn new(outcome: Outcome, code: impl Into<String>, message: impl Into<String>) -> Self {
        Fail { code: code.into(), message: message.into(), outcome, hint: None, extra: Map::new() }
    }
    pub fn not_sent(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(Outcome::NotSent, code, message)
    }
    pub fn unknown(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(Outcome::Unknown, code, message)
    }
    pub fn done(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(Outcome::Done, code, message)
    }
    /// `invalid_argument`, nothing sent.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::not_sent(crate::codes::INVALID_ARGUMENT, message)
    }
    pub fn hint(self, hint: impl Into<String>) -> Self {
        Fail { hint: Some(hint.into()), ..self }
    }
    pub fn outcome(self, outcome: Outcome) -> Self {
        Fail { outcome, ..self }
    }
    /// This failure, after input already went out: `not_sent` no longer holds.
    pub fn after_input(self) -> Self {
        if self.outcome != Outcome::NotSent {
            return self;
        }
        let hint = self.hint.or_else(|| Some(may_have_gone_out()));
        Fail { outcome: Outcome::Unknown, hint, ..self }
    }
    pub fn with(self, key: &str, value: impl Into<Value>) -> Self {
        let mut extra = self.extra;
        extra.insert(key.to_string(), value.into());
        Fail { extra, ..self }
    }

    /// The envelope as JSON, with `elapsed_ms`.
    pub fn to_json(&self, elapsed_ms: u64) -> Value {
        let mut error = Map::new();
        error.insert("code".into(), json!(self.code));
        error.insert("message".into(), json!(self.message));
        if let Some(h) = &self.hint {
            error.insert("hint".into(), json!(h));
        }
        let mut out = Map::new();
        out.insert("ok".into(), json!(false));
        out.insert("outcome".into(), json!(self.outcome.as_str()));
        out.insert("error".into(), Value::Object(error));
        out.insert("elapsed_ms".into(), json!(elapsed_ms));
        for (k, v) in &self.extra {
            if !out.contains_key(k) {
                out.insert(k.clone(), v.clone());
            }
        }
        Value::Object(out)
    }

    /// Read a failure back from an envelope (`ok` not true). `None` for a success.
    pub fn from_json(v: &Value) -> Option<Fail> {
        if v.get("ok") == Some(&Value::Bool(true)) {
            return None;
        }
        let err = v.get("error");
        let s = |k: &str| err.and_then(|e| e.get(k)).and_then(Value::as_str).map(str::to_string);
        let outcome = v.get("outcome").and_then(Value::as_str).and_then(Outcome::parse).unwrap_or(Outcome::Unknown);
        let mut fail = Fail::new(
            outcome,
            s("code").unwrap_or_else(|| crate::codes::FAILED.into()),
            s("message").unwrap_or_default(),
        );
        fail.hint = s("hint");
        if let Some(obj) = v.as_object() {
            for (k, val) in obj {
                if !matches!(k.as_str(), "ok" | "outcome" | "error" | "elapsed_ms") {
                    fail.extra.insert(k.clone(), val.clone());
                }
            }
        }
        Some(fail)
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)?;
        f.write_str(": ")?;
        f.write_str(&self.message)
    }
}

/// The hint for a failure after input may have gone out.
pub(crate) fn may_have_gone_out() -> String {
    crate::i18n::t(
        "`ifa read`로 현재 화면부터 확인하고 같은 입력은 다시 보내지 마세요. 앞선 입력이 이미 전달됐을 수 있습니다.",
        "Check the screen with `ifa read` before doing anything else, and do not send the input again. It may already have gone through.",
    )
}

/// A success envelope: `{ok: true, outcome: "done", elapsed_ms, ...fields}`.
pub fn success(fields: Map<String, Value>, elapsed_ms: u64) -> Value {
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("outcome".into(), json!("done"));
    out.insert("elapsed_ms".into(), json!(elapsed_ms));
    for (k, v) in fields {
        if !out.contains_key(&k) {
            out.insert(k, v);
        }
    }
    Value::Object(out)
}

/// Either envelope from a command's result.
pub fn envelope(result: Res<Map<String, Value>>, elapsed_ms: u64) -> Value {
    match result {
        Ok(fields) => success(fields, elapsed_ms),
        Err(fail) => fail.to_json(elapsed_ms),
    }
}

/// Exit code for a printed envelope: 0 ok, 2 outcome unknown, 1 otherwise.
pub fn exit_code(v: &Value) -> i32 {
    if v.get("ok") == Some(&Value::Bool(true)) {
        0
    } else if v.get("outcome").and_then(Value::as_str) == Some("unknown") {
        2
    } else {
        1
    }
}

/// Build a JSON object from pairs: `obj([("a", json!(1))])`.
pub fn obj<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelopes_and_exit_codes() {
        let ok = success(obj([("x", json!(1))]), 5);
        assert_eq!(ok, json!({"ok": true, "outcome": "done", "elapsed_ms": 5, "x": 1}));
        assert_eq!(exit_code(&ok), 0);
        let f = Fail::unknown("timeout", "slow").hint("look").with("line", 3);
        let v = f.to_json(7);
        assert_eq!(v["error"]["hint"], "look");
        assert_eq!(v["line"], 3);
        assert_eq!(exit_code(&v), 2);
        assert_eq!(Fail::from_json(&v).unwrap(), f);
        assert_eq!(exit_code(&Fail::done("not_found", "x").to_json(0)), 1);
    }
}
