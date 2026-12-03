use super::*;
use crate::model::tree::{AppInfo, Element, Rect, Screen};
use serde_json::json;

fn el(id: &str, role: &str, label: Option<&str>, frame: Option<(f64, f64, f64, f64)>) -> Element {
    Element {
        id: id.into(),
        role: role.into(),
        label: label.map(str::to_string),
        frame: frame.map(|(x, y, w, h)| Rect { x, y, w, h }),
        pid: 1,
        ..Default::default()
    }
}

/// The selector acceptance screen of scripting.md.
fn settings() -> Screen {
    let mut wifi = el("b", "button", Some("Wi-Fi, HomeNet"), Some((0.0, 200.0, 402.0, 44.0)));
    wifi.identifier = Some("com.apple.settings.wifi".into());
    let mut switch = el("s", "switch", Some("에어플레인 모드"), Some((0.0, 150.0, 402.0, 44.0)));
    switch.value = Some("0".into());
    Screen {
        width: 402.0,
        height: 874.0,
        apps: vec![AppInfo { pid: 1, name: Some("설정".into()), bundle_id: None }],
        elements: vec![
            el("a", "application", Some("설정"), Some((0.0, 0.0, 402.0, 874.0))),
            el("h", "header", Some("설정"), Some((0.0, 60.0, 402.0, 40.0))),
            switch,
            wifi,
            el("d", "button", Some("일반"), Some((0.0, 300.0, 402.0, 44.0))),
            el("e", "button", Some("일반 정보"), Some((0.0, 350.0, 402.0, 44.0))),
        ],
        ..Default::default()
    }
}

fn ids(sel: &str, s: &Screen) -> Vec<String> {
    Selector::parse(sel).unwrap().find(s).iter().map(|e| e.id.clone()).collect()
}

#[test]
fn scripting_t26_label_and_application_skipped() {
    let s = settings();
    assert_eq!(ids("일반", &s), ["d"]);
    assert_eq!(ids("설정", &s), ["h"]);
    assert_eq!(ids("role=application", &s), ["a"]);
}

#[test]
fn scripting_t27_name_rest_rule() {
    let s = settings();
    assert_eq!(ids("Wi-Fi", &s), ["b"]);
    assert_eq!(ids("label=\"Wi-Fi\"", &s), ["b"]);
    assert!(ids("HomeNet", &s).is_empty());
}

#[test]
fn scripting_t28_operators() {
    let s = settings();
    assert_eq!(ids("label~=\"일반\"", &s), ["d", "e"]);
    assert_eq!(ids("label~=wi-fi", &s), ["b"]);
    assert_eq!(ids("label/^일반$/", &s), ["d"]);
    assert_eq!(ids("role=switch", &s), ["s"]);
    assert_eq!(ids("id=com.apple.settings.wifi", &s), ["b"]);
    assert_eq!(ids("id=e", &s), ["e"]);
    assert_eq!(ids("id~=settings.wi", &s), ["b"]);
    assert_eq!(ids(r"id/^com\.apple\.settings\./", &s), ["b"]);
    assert_eq!(ids("role=switch value=0", &s), ["s"]);
    assert_eq!(ids("label~=일반 index=1", &s), ["e"]);
    assert!(ids("label~=일반 index=5", &s).is_empty());
    assert!(Selector::parse("id=e").unwrap().needs_ids());
    assert!(Selector::parse("label=a within=\"id=x\"").unwrap().needs_ids());
    assert!(!Selector::parse("일반").unwrap().needs_ids());
}

#[test]
fn scripting_t28_nfc_and_trim() {
    let mut s = settings();
    // Decomposed Hangul (NFD) with spaces around it still matches the NFC pattern.
    let nfd: String = "  일반  ".nfd().collect();
    s.elements[4].label = Some(nfd);
    assert_eq!(ids("일반", &s), ["d"]);
}

#[test]
fn scripting_t29_within() {
    let s = Screen {
        width: 430.0,
        height: 932.0,
        elements: vec![
            el("r", "cell", Some("행"), Some((20.0, 800.0, 390.0, 60.0))),
            el("x1", "button", Some("삭제"), Some((350.0, 810.0, 40.0, 40.0))),
            el("x2", "button", Some("삭제"), Some((350.0, 870.0, 40.0, 40.0))),
        ],
        ..Default::default()
    };
    assert_eq!(ids("label=\"삭제\" within=\"행\"", &s), ["x1"]);
    // By the parent chain too, and never inside itself.
    let mut s2 = s.clone();
    s2.elements[2].parent = Some("r".into());
    assert_eq!(ids("label=\"삭제\" within=\"행\"", &s2), ["x1", "x2"]);
    assert!(ids("label=\"행\" within=\"행\"", &s).is_empty());
}

#[test]
fn scripting_t30_object_form() {
    let s = settings();
    let sel = Selector::from_value(&json!({"label_contains": "일반", "role": "button", "index": 0})).unwrap();
    assert_eq!(sel.find(&s).iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["d"]);
    let e = Selector::from_value(&json!({"nope": 1})).unwrap_err();
    assert_eq!(e.message, "unknown selector field `nope`");
    assert_eq!(Selector::from_value(&json!({})).unwrap_err().message, "empty selector");
    assert_eq!(Selector::from_value(&json!(3)).unwrap_err().message, "a selector is a string or an object");
    assert_eq!(
        Selector::from_value(&json!({"label": [1]})).unwrap_err().message,
        "selector field `label` must be text"
    );
    assert_eq!(Selector::from_value(&json!({"index": -1})).unwrap_err().message, "index must be a number");
    // Numbers and booleans become text; `identifier` is `id`; contains beats plain.
    let n = Selector::from_value(&json!({"value": 0, "role": "SWITCH"})).unwrap();
    assert_eq!(n.find(&s).len(), 1);
    let i = Selector::from_value(&json!({"identifier": "com.apple.settings.wifi"})).unwrap();
    assert_eq!(i.find(&s)[0].id, "b");
    let both = Selector::from_value(&json!({"label_contains": "일반", "label": "x"})).unwrap();
    assert_eq!(both.label, Some(Text::Contains("일반".into())));
}

#[test]
fn scripting_t31_dedupe_and_one() {
    let s = Screen {
        width: 430.0,
        height: 932.0,
        elements: vec![
            el("t", "text", Some("메인"), Some((20.0, 100.0, 390.0, 50.0))),
            el("b", "button", Some("메인"), Some((20.0, 100.0, 390.0, 50.0))),
            el("c", "button", Some("메인"), Some((20.0, 300.0, 390.0, 50.0))),
        ],
        ..Default::default()
    };
    let sel = Selector::parse("메인").unwrap();
    assert_eq!(sel.find(&s).len(), 3);
    let t = sel.targets(&s);
    assert_eq!(t.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["b", "c"]);
    let err = sel.one(&s).unwrap_err();
    assert_eq!(err.code, "ambiguous_selector");
    assert_eq!(err.message, "2 elements match label=\"메인\"");
    assert_eq!(err.hint.as_deref(), Some("Narrow it to one with role=, within= or index=."));
    assert_eq!(err.extra["candidates"].as_array().unwrap().len(), 2);
    // Two alone collapse to the button.
    let mut two = s.clone();
    two.elements.pop();
    assert_eq!(sel.one(&two).unwrap().id, "b");
    // Without frames nothing merges.
    let mut bare = two.clone();
    for e in &mut bare.elements {
        e.frame = None;
    }
    assert_eq!(sel.targets(&bare).len(), 2);
    let nf = Selector::parse("없음").unwrap().one(&s).unwrap_err();
    assert_eq!(nf.code, "not_found");
    assert_eq!(nf.message, "no element matches label=\"없음\"");
    assert_eq!(nf.extra["selector"], "label=\"없음\"");
    assert!(nf.extra.contains_key("screen_summary"));
}

#[test]
fn scripting_t32_errors() {
    let msg = |s: &str| Selector::parse(s).unwrap_err().message;
    assert_eq!(msg(""), "empty selector");
    assert_eq!(msg("   "), "empty selector");
    assert!(msg("label/[/").starts_with("bad regex /[/: "));
    assert_eq!(msg("index=x"), "index must be a number");
    assert_eq!(msg("role~=button"), "`role` does not support this operator");
    assert_eq!(msg("within/x/"), "`within` does not support this operator");
}

#[test]
fn scripting_s3_1_fallback_to_label() {
    for s in ["Wi-Fi", "100,200", "label", "label=\"open", "foo=bar", "label/x"] {
        let sel = Selector::parse(s).unwrap();
        assert_eq!(sel.label, Some(Text::Exact(s.trim().into())), "{s}");
        assert!(sel.role.is_none());
    }
    let q = Selector::parse(r#"label='it\'s' role=Button value=a role=switch"#).unwrap();
    assert_eq!(q.label, Some(Text::Exact("it's".into())));
    assert_eq!(q.role.as_deref(), Some("switch"));
    let r = Selector::parse(r"label/a\/b/").unwrap();
    assert_eq!(r.describe(), "label/a/b/");
}

#[test]
fn scripting_s3_4_description_order() {
    let s = Selector::parse(r#"index=2 within="label=\"a\"" id~=x role=cell value/v/ label~=k"#).unwrap();
    assert_eq!(s.describe(), r#"label~="k" value/v/ role=cell id~="x" within="label=\"a\"" index=2"#);
}

#[test]
fn scripting_s4_targets_and_take() {
    assert_eq!(Target::from_value(&json!("100, 200.5")).unwrap(), Target::Point(100.0, 200.5));
    assert_eq!(Target::from_value(&json!({"x": 1, "y": 2})).unwrap(), Target::Point(1.0, 2.0));
    assert!(matches!(Target::from_value(&json!("일반")).unwrap(), Target::Select(_)));
    assert!(Target::from_value(&json!(7)).is_err());
    let mut e = el("v", "cell", Some("iOS 버전, 27.0.1"), None);
    assert_eq!(take_text(&e, "value", None).as_deref(), Some("27.0.1"));
    assert_eq!(take_text(&e, "label", None).as_deref(), Some("iOS 버전, 27.0.1"));
    e.value = Some("x".into());
    assert_eq!(take_text(&e, "text", None).as_deref(), Some("x"));
    assert_eq!(take_text(&e, "identifier", None), None);
    assert!(take_regex("(").unwrap_err().message.starts_with("bad regex: "));
}
