//! Screen elements as an agent reads them: one line of text each instead of
//! the full element object (mcp.md "Element rows"). The model pays for every
//! character of a tool result, and a screen is most of it.

use std::fmt::Write;

use serde_json::{Value, json};

/// Turn a result's `elements` objects into rows, in the same order.
pub fn compact(result: &mut Value) {
    let front = result.pointer("/apps/0/pid").and_then(Value::as_i64);
    let Some(elements) = result.get_mut("elements").and_then(Value::as_array_mut) else { return };
    for e in elements {
        *e = json!(row(e, front));
    }
}

/// JSON quoting leaves Unicode line breaks literal.
fn quoted(text: &str) -> String {
    serde_json::to_string(text)
        .expect("a string is valid JSON data")
        .replace('\u{85}', "\\u0085")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// `[id] role "label" value="…" #identifier hint="…" x,y wxh flags`.
fn row(e: &Value, front: Option<i64>) -> String {
    let text = |k: &str| e.get(k).and_then(Value::as_str);
    let role = text("role").unwrap_or_default();
    let mut s = format!("[{}] {role}", text("id").unwrap_or_default());
    // Writing to a String cannot fail.
    if let Some(l) = text("label") {
        let _ = write!(s, " {}", quoted(l));
    }
    if let Some(v) = text("value") {
        let _ = write!(s, " value={}", quoted(v));
    }
    if let Some(i) = text("identifier") {
        s.push_str(" #");
        if i.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\')) {
            s.push_str(&quoted(i));
        } else {
            s.push_str(i);
        }
    }
    if let Some(h) = text("hint") {
        let _ = write!(s, " hint={}", quoted(h));
    }
    if let Some(f) = e.get("frame") {
        let n = |k: &str| (f.get(k).and_then(Value::as_f64).unwrap_or_default() * 10.0).round() / 10.0;
        let _ = write!(s, " {},{} {}x{}", n("x"), n("y"), n("w"), n("h"));
    }
    let is = |k: &str, b: bool| e.get(k) == Some(&Value::Bool(b));
    for t in e.get("traits").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        // Said by the role, `selected`, `focused` and `disabled` already.
        if t != role && !matches!(t, "selected" | "editing" | "not_enabled") {
            let _ = write!(s, " {t}");
        }
    }
    for (flag, shown) in [
        ("selected", is("selected", true)),
        ("focused", is("focused", true)),
        ("disabled", is("enabled", false)),
        ("offscreen", is("on_screen", false)),
    ] {
        if shown {
            let _ = write!(s, " {flag}");
        }
    }
    let pid = e.get("pid").and_then(Value::as_i64);
    if let Some(pid) = pid.filter(|_| pid != front) {
        let _ = write!(s, " pid={pid}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tree::{Element, Rect};

    #[test]
    fn a_row_keeps_what_an_agent_acts_on() {
        let plain = Element {
            id: "e3".into(),
            role: "button".into(),
            label: Some("Wi-Fi".into()),
            identifier: Some("wifi".into()),
            frame: Some(Rect { x: 0.0, y: 568.3333, w: 393.0, h: 66.0 }),
            traits: vec!["button".into()],
            pid: 7,
            ..Default::default()
        };
        let odd = Element {
            id: "e4".into(),
            role: "text_field".into(),
            value: Some(String::new()),
            hint: Some("Search".into()),
            traits: vec!["editing".into(), "updates_frequently".into()],
            enabled: false,
            focused: true,
            on_screen: false,
            pid: 9,
            ..Default::default()
        };
        let mut v = json!({"ok": true, "apps": [{"pid": 7}, {"pid": 9}], "count": 2, "elements": [plain, odd]});
        compact(&mut v);
        assert_eq!(
            v,
            json!({"ok": true, "apps": [{"pid": 7}, {"pid": 9}], "count": 2, "elements": [
                "[e3] button \"Wi-Fi\" #wifi 0,568.3 393x66",
                "[e4] text_field value=\"\" hint=\"Search\" updates_frequently focused disabled offscreen pid=9",
            ]})
        );
    }

    #[test]
    fn identifiers_with_delimiters_are_one_quoted_field() {
        for (id, expected) in [
            ("App A", r#"#"App A""#),
            ("App\tA", r#"#"App\tA""#),
            ("App\"A", r#"#"App\"A""#),
            ("App\\A", r#"#"App\\A""#),
            ("App\0A", r#"#"App\u0000A""#),
            ("App\u{85}A", r#"#"App\u0085A""#),
            ("App\u{2028}A", r#"#"App\u2028A""#),
        ] {
            let element = json!({"id": "e1", "role": "button", "identifier": id});
            assert_eq!(row(&element, None), format!("[e1] button {expected}"));
        }
    }

    #[test]
    fn a_result_without_elements_is_untouched() {
        for v in [json!({"ok": true, "count": 3}), json!({"ok": false, "candidates": [{"id": "e1"}]})] {
            let mut same = v.clone();
            compact(&mut same);
            assert_eq!(same, v);
        }
    }

    /// The recorded Calculator screen costs an agent well under half as much.
    #[test]
    fn a_real_screen_shrinks() {
        use crate::ax::build::build;
        use crate::ax::dump::{Payload, fixtures::calculator, parse_payload};
        use crate::model::tree::BuildOptions;
        let Payload::Dump(dump) = parse_payload(&calculator("calculator-initial.bin")).unwrap() else { panic!() };
        let screen = build(&dump, BuildOptions::default());
        let mut v = json!({"apps": screen.apps, "elements": screen.elements});
        let before = v.to_string().len();
        compact(&mut v);
        let after = v.to_string().len();
        println!("{} elements: {before} -> {after} bytes", screen.elements.len());
        assert!(after * 2 < before, "{before} -> {after}");
    }
}
