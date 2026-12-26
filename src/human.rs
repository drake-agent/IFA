//! `--human`: the same result as lines of text for a person.

use serde_json::Value;

/// Render a command's result. No trailing newline.
pub fn render(cmd: &str, v: &Value) -> String {
    let mut out = Vec::new();
    if let ("run", Some(rows)) = (cmd, v.get("phones").and_then(Value::as_array)) {
        phones(v, rows, &mut out);
        return out.join("\n");
    }
    if v.get("ok") != Some(&Value::Bool(true)) {
        failure(v, &mut out);
        recovered(v, &mut out);
        return out.join("\n");
    }
    match cmd {
        "read" => read(v, &mut out),
        "find" => find(v, &mut out),
        "connect" => connect(v, &mut out),
        "devices" => devices(v, &mut out),
        "apps" => apps(v, &mut out),
        "scripts" => scripts(v, &mut out),
        "doctor" | "setup" => doctor(v, &mut out),
        "ready" => ready(v, &mut out),
        "diagnose" => diagnose(v, &mut out),
        "script" | "run" | "batch" => run_result(v, &mut out),
        "syslog" => syslog(v, &mut out),
        _ => plain(cmd, v, &mut out),
    }
    recovered(v, &mut out);
    out.join("\n")
}

/// `run --phones`: one line per phone, then the counts. A message of several
/// lines is joined so a phone keeps its one line.
fn phones(v: &Value, rows: &[Value], out: &mut Vec<String>) {
    for row in rows {
        let (udid, result) = (s(row, "udid").unwrap_or("?"), &row["result"]);
        if result["ok"] == true {
            out.push(format!("✓ {udid}"));
            continue;
        }
        let error = |k: &str| s(&result["error"], k).unwrap_or("");
        let message = error("message").split_whitespace().collect::<Vec<_>>().join(" ");
        let outcome = s(result, "outcome").unwrap_or("unknown");
        out.push(format!("✗ {udid}  {} ({outcome}): {message}", error("code")));
    }
    let mut counts = format!("{} passed, {} failed", v["passed"], v["failed"]);
    if let Some(e) = elapsed(v) {
        counts.push_str(&format!("  {e}"));
    }
    out.push(counts);
}

/// Script recordings a daemon left behind (`record_script`'s `recovered`):
/// one line each: the saved file, the draft removed unpublished, or the
/// draft kept with its error.
fn recovered(v: &Value, out: &mut Vec<String>) {
    for r in v.get("recovered").and_then(Value::as_array).into_iter().flatten() {
        let path = s(r, "path").unwrap_or("");
        match s(r, "error") {
            None if r["removed"] == true => out.push(format!("removed unpublished  {path}")),
            None => out.push(format!("recovered  {path}")),
            Some(e) => out.push(format!("not recovered  {path}: {e}")),
        }
    }
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// A value as text: strings bare, everything else as JSON.
fn bare(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn elapsed(v: &Value) -> Option<String> {
    v.get("elapsed_ms").filter(|e| !e.is_null()).map(|e| format!("{} ms", bare(e)))
}

/// One element: role, label, value, identifier, frame, flags, id.
pub fn element_line(e: &Value) -> String {
    let mut line = format!("{:<13}", s(e, "role").unwrap_or("?"));
    if let Some(l) = s(e, "label") {
        line.push_str(&format!(" \"{l}\""));
    }
    if let Some(val) = s(e, "value") {
        line.push_str(&format!(" = \"{val}\""));
    }
    if let Some(i) = s(e, "identifier") {
        line.push_str(&format!(" #{i}"));
    }
    if let Some(f) = e.get("frame").filter(|f| f.is_object()) {
        let n = |k: &str| f.get(k).map(|x| x.to_string()).unwrap_or_else(|| "?".into());
        line.push_str(&format!("  @{},{} {}x{}", n("x"), n("y"), n("w"), n("h")));
    }
    if e.get("enabled") == Some(&Value::Bool(false)) {
        line.push_str("  (disabled)");
    }
    if e.get("selected") == Some(&Value::Bool(true)) {
        line.push_str("  (selected)");
    }
    if e.get("focused") == Some(&Value::Bool(true)) {
        line.push_str("  (focused)");
    }
    if e.get("on_screen") == Some(&Value::Bool(false)) {
        line.push_str("  (off screen)");
    }
    if let Some(id) = e.get("id").filter(|i| !i.is_null()) {
        line.push_str(&format!("  [{}]", bare(id)));
    }
    line
}

fn elements(v: &Value, out: &mut Vec<String>) {
    for e in v.get("elements").and_then(Value::as_array).into_iter().flatten() {
        let depth = e.get("depth").and_then(Value::as_u64).unwrap_or(0) as usize;
        out.push(format!("{}{}", "  ".repeat(depth), element_line(e)));
    }
}

fn type_lines(v: &Value, out: &mut Vec<String>) {
    if v.get("value_changed").is_some() {
        let j = |k: &str| v.get(k).cloned().unwrap_or(Value::Null).to_string();
        out.push(format!(
            "  verified={}  value_before={}  value={}  value_changed={}  screen_changed={}  submit_sent={}",
            j("verified"),
            j("value_before"),
            j("value"),
            j("value_changed"),
            j("screen_changed"),
            j("submit_sent"),
        ));
    }
    if let Some(w) = v.get("warning").filter(|w| w.get("message").is_some()) {
        out.push(format!("  ⚠ {}: {}", s(w, "code").unwrap_or("warning"), s(w, "message").unwrap_or("")));
        if let Some(h) = s(w, "hint") {
            out.push(format!("  → {h}"));
        }
    }
}

fn failure(v: &Value, out: &mut Vec<String>) {
    let err = v.get("error").cloned().unwrap_or(Value::Null);
    out.push(format!(
        "✗ {} ({}): {}",
        s(&err, "code").unwrap_or(crate::codes::FAILED),
        s(v, "outcome").unwrap_or("unknown"),
        s(&err, "message").unwrap_or("")
    ));
    if let Some(h) = s(&err, "hint") {
        out.push(format!("  → {h}"));
    }
    for c in v.get("candidates").and_then(Value::as_array).into_iter().flatten() {
        let text = if c.is_object() { element_line(c) } else { bare(c) };
        out.push(format!("  · {text}"));
    }
    if let Some(fs) = v.get("failed_step").filter(|f| f.is_object()) {
        out.push(format!(
            "  step {} ({})",
            fs.get("index").map(bare).unwrap_or_default(),
            s(fs, "kind").unwrap_or("?")
        ));
    }
    if let Some(fc) = v.get("failed_call").filter(|f| f.is_object()) {
        let cmd = s(fc, "cmd").unwrap_or("?");
        match fc.get("line").filter(|l| !l.is_null()) {
            Some(l) => out.push(format!("  line {}: {cmd}", bare(l))),
            None => out.push(format!("  in {cmd}")),
        }
    }
    if let Some(l) = v.get("line").filter(|l| !l.is_null()) {
        out.push(format!("  line {}", bare(l)));
    }
    if let Some(n) = v.get("inputs_sent").and_then(Value::as_u64).filter(|n| *n > 0) {
        out.push(format!("  {n} calls had already sent input"));
    }
    if let Some(labels) = v.pointer("/screen_summary/labels").and_then(Value::as_array) {
        let ls: Vec<String> = labels.iter().map(bare).collect();
        out.push(format!("  on screen: {}", ls.join(" · ")));
    }
    type_lines(v, out);
    if let Some(e) = elapsed(v) {
        out.push(format!("  {e}"));
    }
}

fn app_names(v: &Value) -> String {
    let names: Vec<String> = v
        .get("apps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| match a {
            Value::String(s) => s.clone(),
            other => s(other, "name").map(str::to_string).unwrap_or_else(|| bare(other)),
        })
        .collect();
    names.join(", ")
}

fn read(v: &Value, out: &mut Vec<String>) {
    let size = |k: &str| v.pointer(&format!("/screen/{k}")).map(|x| x.to_string()).unwrap_or_else(|| "?".into());
    out.push(format!(
        "{}  {}x{}  {} elements",
        app_names(v),
        size("width"),
        size("height"),
        v.get("count").map(bare).unwrap_or_else(|| "0".into())
    ));
    elements(v, out);
}

fn find(v: &Value, out: &mut Vec<String>) {
    let n = v.get("count").and_then(Value::as_u64).unwrap_or(0);
    let word = if n == 1 { "match" } else { "matches" };
    out.push(format!("{n} {word} for {}", v.get("selector").map(bare).unwrap_or_default()));
    elements(v, out);
    if let Some(note) = s(v, "note") {
        out.push(format!("  → {note}"));
    }
}

fn connect(v: &Value, out: &mut Vec<String>) {
    out.push(format!(
        "✓ {}  wifi  {}  UDID verified, address saved",
        s(v, "udid").unwrap_or("?"),
        v.get("ip").map(bare).unwrap_or_default()
    ));
    if let Some(h) = s(v, "hint") {
        out.push(format!("  → {h}"));
    }
}

fn devices(v: &Value, out: &mut Vec<String>) {
    let list = v.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
    if list.is_empty() {
        out.push("no devices".into());
    }
    let f = |d: &Value, k: &str| d.get(k).filter(|x| !x.is_null()).map(bare).unwrap_or_else(|| "-".into());
    for d in &list {
        out.push(format!(
            "{}  {}  iOS {}  {}  {}",
            f(d, "udid"),
            f(d, "connection"),
            f(d, "ios_version"),
            f(d, "model"),
            f(d, "state")
        ));
    }
    if let Some(e) = s(v, "discovery_error") {
        out.push(format!("⚠ {e}"));
    }
}

fn apps(v: &Value, out: &mut Vec<String>) {
    for a in v.get("apps").and_then(Value::as_array).into_iter().flatten() {
        out.push(format!("{:<44} {}", s(a, "bundle_id").unwrap_or("?"), s(a, "name").unwrap_or("")));
    }
}

fn scripts(v: &Value, out: &mut Vec<String>) {
    for sc in v.get("scripts").and_then(Value::as_array).into_iter().flatten() {
        out.push(format!(
            "{:<24} {}  [{}]",
            s(sc, "name").unwrap_or("?"),
            s(sc, "description").unwrap_or(""),
            s(sc, "source").unwrap_or("")
        ));
    }
}

/// The doctor checks, also used by `setup` whatever `--human` says.
pub fn doctor_text(v: &Value) -> String {
    if v.get("ok") != Some(&Value::Bool(true)) {
        let mut out = Vec::new();
        failure(v, &mut out);
        return out.join("\n");
    }
    let mut out = Vec::new();
    doctor(v, &mut out);
    out.join("\n")
}

fn doctor(v: &Value, out: &mut Vec<String>) {
    for c in v.get("checks").and_then(Value::as_array).into_iter().flatten() {
        let status = s(c, "status").unwrap_or("");
        let mark = match status {
            "ok" => "✓",
            "fail" => "✗",
            "warn" => "!",
            "skipped" => "-",
            _ => "·",
        };
        let need = if c.get("required") == Some(&Value::Bool(true)) { "required" } else { "recommended" };
        let mut line = format!("{mark} {:<22} {need}", s(c, "check").unwrap_or("?"));
        if let Some(d) = s(c, "detail") {
            line.push_str(&format!("  ({d})"));
        }
        out.push(line);
        if let Some(a) = s(c, "user_action").filter(|_| status != "ok") {
            out.push(format!("    → {a}"));
        }
    }
    out.push(if v.get("ready") == Some(&Value::Bool(true)) { "ready".into() } else { "not ready".into() });
}

fn ready(v: &Value, out: &mut Vec<String>) {
    for r in v.get("rows").and_then(Value::as_array).into_iter().flatten() {
        let mark = match s(r, "status") {
            Some("ok") => "✓",
            Some("fail") => "✗",
            _ => "?",
        };
        out.push(format!("{mark} {:<14} {}", s(r, "id").unwrap_or("?"), s(r, "reason").unwrap_or("")));
        if let Some(h) = s(r, "hint") {
            out.push(format!("    → {h}"));
        }
    }
    out.push(if v.get("ready") == Some(&Value::Bool(true)) { "ready".into() } else { "not ready".into() });
}

fn diagnose(v: &Value, out: &mut Vec<String>) {
    out.push(v.get("report").map(bare).unwrap_or_default());
    for f in v.get("findings").and_then(Value::as_array).into_iter().flatten() {
        out.push(format!("  {}", bare(f)));
    }
    if let Some(h) = s(v, "hint") {
        out.push(h.to_string());
    }
}

fn run_result(v: &Value, out: &mut Vec<String>) {
    for l in v.get("logs").and_then(Value::as_array).into_iter().flatten() {
        out.push(format!("  {}", bare(l)));
    }
    for st in v.get("steps").and_then(Value::as_array).into_iter().flatten() {
        let index = st.get("index").map(bare).unwrap_or_default();
        let kind = s(st, "kind").unwrap_or("?");
        if st.get("skipped") == Some(&Value::Bool(true)) {
            out.push(format!("- {index:>2} {kind:<13} skipped ({})", st.get("when").map(bare).unwrap_or_default()));
            continue;
        }
        let ms = st.get("elapsed_ms").map(bare).unwrap_or_default();
        out.push(format!("✓ {index:>2} {kind:<13} {ms:>5} ms"));
        if kind == "type" {
            type_lines(st, out);
        }
    }
    if let Some(o) = v.get("outputs").and_then(Value::as_object) {
        for (k, val) in o {
            let text = match val {
                Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other).unwrap_or_default(),
            };
            out.push(format!("{k} = {text}"));
        }
    }
    if let Some(e) = elapsed(v) {
        out.push(e);
    }
}

fn kib(bytes: f64) -> String {
    format!("{}", (bytes / 1024.0).round() as u64)
}

fn syslog(v: &Value, out: &mut Vec<String>) {
    let state = s(v, "state").unwrap_or("none");
    if state == "none" {
        out.push("✓ syslog: no capture".into());
        return;
    }
    let n = |k: &str| v.get(k).map(bare).unwrap_or_else(|| "0".into());
    if v.get("seen").is_some() {
        out.push(format!("✓ syslog {state}  seen {}  kept {}  unparsed {}", n("seen"), n("kept"), n("unparsed")));
    } else {
        let more = if v.get("more") == Some(&Value::Bool(true)) { "  more" } else { "" };
        out.push(format!("✓ syslog {state}  {} entries  cursor {}{more}", n("count"), n("cursor")));
    }
    if let Some(b) = v.get("buffer").filter(|b| b.is_object()) {
        let num = |k: &str| b.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let int = |k: &str| b.get(k).map(bare).unwrap_or_else(|| "0".into());
        let mut line = format!(
            "  buffer {}/{} entries, {} KiB of {:.1} MiB",
            int("entries"),
            int("max_entries"),
            kib(num("bytes")),
            num("max_bytes") / 1_048_576.0
        );
        if let (Some(o), Some(nw)) = (b.get("oldest_seq"), b.get("newest_seq")) {
            line.push_str(&format!(", seq {} to {}", bare(o), bare(nw)));
        }
        line.push_str(&format!(", {} evicted", int("evicted")));
        out.push(line);
    }
    if let Some(p) = s(v, "path") {
        out.push(format!("  file {p}"));
    }
    if let Some(r) = s(v, "ended_reason") {
        out.push(format!("  ended: {r}"));
    }
    for e in v.get("entries").and_then(Value::as_array).into_iter().flatten() {
        out.push(format!(
            "  {} {} {}[{}] {}: {}",
            e.get("seq").map(bare).unwrap_or_default(),
            s(e, "time").unwrap_or(""),
            s(e, "process").unwrap_or("?"),
            e.get("pid").map(bare).unwrap_or_default(),
            s(e, "level").unwrap_or(""),
            s(e, "message").unwrap_or("")
        ));
    }
    if let Some(h) = s(v, "hint") {
        out.push(format!("  → {h}"));
    }
}

/// Keys printed for every other command, in this order. The flag marks the
/// keys `type` leaves off this line because its own detail line shows them.
const PLAIN_KEYS: &[(&str, bool)] = &[
    ("screen_changed", true),
    ("foreground", false),
    ("found", false),
    ("scrolls", false),
    ("value", true),
    ("clipboard_restored", false),
    ("path", false),
    ("state", false),
    ("steps", false),
    ("known_steps", false),
    ("unknown_steps", false),
    ("skipped_steps", false),
    ("duration_s", false),
    ("frames", false),
    ("lost_packets", false),
    ("stopped", false),
    ("on", false),
    ("focus", false),
    ("set_by_ifa", false),
];

fn plain(cmd: &str, v: &Value, out: &mut Vec<String>) {
    let mut line = String::from("✓");
    for &(k, shown_by_type) in PLAIN_KEYS {
        if shown_by_type && cmd == "type" {
            continue;
        }
        if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
            line.push_str(&format!("  {k}={}", bare(x)));
        }
    }
    if let Some(e) = v.get("element").filter(|e| e.is_object()) {
        let name = s(e, "label").or_else(|| s(e, "value")).or_else(|| s(e, "role")).unwrap_or("");
        line.push_str(&format!("  element=\"{name}\""));
    }
    if let Some(e) = elapsed(v) {
        line.push_str(&format!("  {e}"));
    }
    out.push(line);
    if cmd == "type" {
        type_lines(v, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn record_script_counts() {
        let v = json!({"ok": true, "path": "/c/scripts/a.js", "name": "a", "known_steps": 3, "unknown_steps": 1,
            "skipped_steps": 0, "elapsed_ms": 9});
        assert_eq!(
            render("record_script", &v),
            "✓  path=/c/scripts/a.js  known_steps=3  unknown_steps=1  skipped_steps=0  9 ms"
        );
    }

    #[test]
    fn recovered_recordings_are_shown() {
        let v = json!({"ok": true, "state": "idle", "elapsed_ms": 3,
            "recovered": [{"path": "/c/scripts/r.js"}, {"path": "/s/x.claim", "error": "denied"},
                {"path": "/s/y.draft", "removed": true}]});
        assert_eq!(
            render("record_script", &v),
            "✓  state=idle  3 ms\nrecovered  /c/scripts/r.js\nnot recovered  /s/x.claim: denied\nremoved unpublished  /s/y.draft"
        );
        let v = json!({"ok": false, "error": {"code": "no_recording", "message": "no script recording to stop"},
            "recovered": [{"path": "/c/scripts/r.js"}]});
        assert!(
            render("record_script", &v).ends_with("\nrecovered  /c/scripts/r.js"),
            "{}",
            render("record_script", &v)
        );
    }

    #[test]
    fn tap_with_element() {
        // Without a label the element is named by its value.
        let v = json!({"ok": true, "screen_changed": false,
            "element": {"role": "cell", "value": "Réglages"}, "elapsed_ms": 12});
        assert_eq!(render("tap", &v), "✓  screen_changed=false  element=\"Réglages\"  12 ms");
        // A label wins over value and role; no elapsed time adds nothing.
        let v = json!({"ok": true, "element": {"role": "button", "label": "Envoyer", "value": "x"}});
        assert_eq!(render("tap", &v), "✓  element=\"Envoyer\"");
    }

    #[test]
    fn failure_lines() {
        let v = json!({
            "ok": false, "outcome": "unknown",
            "error": {"code": "ambiguous", "message": "2 match", "hint": "be precise"},
            "candidates": [{"id": "a1", "role": "button", "label": "OK", "frame": {"x": 1, "y": 2.5, "w": 3, "h": 4}}],
            "failed_call": {"cmd": "tap", "line": 3},
            "inputs_sent": 2,
            "screen_summary": {"labels": ["A", "B"]},
            "elapsed_ms": 9
        });
        let text = render("script", &v);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "✗ ambiguous (unknown): 2 match");
        assert_eq!(lines[1], "  → be precise");
        assert_eq!(lines[2], "  · button        \"OK\"  @1,2.5 3x4  [a1]");
        assert_eq!(lines[3], "  line 3: tap");
        assert_eq!(lines[4], "  2 calls had already sent input");
        assert_eq!(lines[5], "  on screen: A · B");
        assert_eq!(lines[6], "  9 ms");
    }

    #[test]
    fn read_tree() {
        let v = json!({"ok": true, "screen": {"width": 430, "height": 932}, "apps": ["계산기"], "count": 2,
        "elements": [
            {"id": "x", "role": "application", "label": "계산기", "enabled": true, "depth": 0, "on_screen": true},
            {"id": "y", "role": "key", "label": "7", "frame": {"x": 16, "y": 486, "w": 93.7, "h": 90},
             "enabled": false, "depth": 1, "on_screen": false}
        ]});
        assert_eq!(
            render("read", &v),
            "계산기  430x932  2 elements\napplication   \"계산기\"  [x]\n  key           \"7\"  @16,486 93.7x90  (disabled)  (off screen)  [y]"
        );
    }

    #[test]
    fn doctor_and_syslog() {
        let v = json!({"ok": true, "ready": false, "checks": [
            {"check": "pairing", "status": "ok", "required": true},
            {"check": "wifi", "status": "warn", "required": false, "detail": "d", "user_action": "do it"}
        ]});
        assert_eq!(
            render("doctor", &v),
            format!("✓ {:<22} required\n! {:<22} recommended  (d)\n    → do it\nnot ready", "pairing", "wifi")
        );
        // A ring that has already dropped its oldest entries.
        let s = json!({"ok": true, "state": "running", "seen": 9000, "kept": 2055, "unparsed": 2,
            "buffer": {"entries": 2048, "bytes": 524_288, "max_entries": 50000, "max_bytes": 13_107_200,
                "evicted": 7, "oldest_seq": 8, "newest_seq": 2055}, "elapsed_ms": 1});
        let text = render("syslog", &s);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "✓ syslog running  seen 9000  kept 2055  unparsed 2");
        assert_eq!(lines[1], "  buffer 2048/50000 entries, 512 KiB of 12.5 MiB, seq 8 to 2055, 7 evicted");
        assert_eq!(render("syslog", &json!({"ok": true, "state": "none"})), "✓ syslog: no capture");
    }

    #[test]
    fn type_and_batch() {
        let v = json!({"ok": true, "value": "abc", "screen_changed": true, "clipboard_restored": true,
            "verified": true, "value_before": "", "value_changed": true, "submit_sent": null, "elapsed_ms": 4});
        assert_eq!(
            render("type", &v),
            "✓  clipboard_restored=true  4 ms\n  verified=true  value_before=\"\"  value=\"abc\"  value_changed=true  screen_changed=true  submit_sent=null"
        );
        let b = json!({"ok": true, "steps": [{"index": 1, "kind": "tap", "ok": true, "elapsed_ms": 812}],
            "outputs": {"n": 2, "s": "x"}, "elapsed_ms": 900});
        assert_eq!(render("batch", &b), "✓  1 tap             812 ms\nn = 2\ns = x\n900 ms");
    }
}
