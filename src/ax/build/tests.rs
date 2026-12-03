use serde_json::json;

use super::*;
use crate::ax::dump::fixtures::calculator;
use crate::ax::dump::{Pass, Payload, parse_payload};

fn dump_of(name: &str) -> Dump {
    match parse_payload(&calculator(name)).unwrap() {
        Payload::Dump(d) => d,
        other => panic!("not a dump: {other:?}"),
    }
}

fn merged() -> Dump {
    let mut d = dump_of("calculator-initial.bin");
    assert!(d.merge_second(&dump_of("calculator-additional.bin")));
    d
}

/// (id, role, label, identifier, frame, traits)
type Row = (&'static str, &'static str, Option<&'static str>, Option<&'static str>, [f64; 4], &'static [&'static str]);

const KEY: &[&str] = &["keyboard_key"];
const BUTTON: &[&str] = &["button"];

const EXPECTED: [Row; 25] = [
    ("b005ab59", "application", Some("계산기"), None, [0.0, 0.0, 430.0, 932.0], &[]),
    ("808012d5", "button", Some("기록"), Some("SidebarButton"), [24.0, 63.0, 36.0, 36.0], BUTTON),
    (
        "8e205a7e",
        "button",
        Some("모드 변경"),
        Some("Mode: basic; unitConversion: false"),
        [370.0, 63.0, 36.0, 36.0],
        BUTTON,
    ),
    ("f523cd12", "other", None, Some("StandardResultView"), [16.0, 251.3, 398.0, 42.0], &[]),
    ("7380a6d4", "other", None, Some("StandardInputView;value:408"), [16.0, 289.0, 398.0, 97.0], &[]),
    ("935beddd", "key", Some("삭제"), Some("Delete"), [16.0, 388.0, 93.7, 90.0], KEY),
    ("e12d794e", "key", Some("모두 지우기"), Some("AllClear"), [117.7, 388.0, 93.7, 90.0], KEY),
    ("0fed5f6c", "key", Some("퍼센트"), Some("Percent"), [219.0, 388.0, 93.7, 90.0], KEY),
    ("68e24886", "key", Some("나누기"), Some("Divide"), [320.7, 388.0, 93.7, 90.0], KEY),
    ("d4947228", "key", Some("7"), Some("Seven"), [16.0, 486.0, 93.7, 90.0], KEY),
    ("64cdf285", "key", Some("8"), Some("Eight"), [117.7, 486.0, 93.7, 90.0], KEY),
    ("d4c9f4ab", "key", Some("9"), Some("Nine"), [219.0, 486.0, 93.7, 90.0], KEY),
    ("7c7dd816", "key", Some("곱하기"), Some("Multiply"), [320.7, 486.0, 93.7, 90.0], KEY),
    ("0da33e56", "key", Some("4"), Some("Four"), [16.0, 584.0, 93.7, 90.0], KEY),
    ("5100ca0b", "key", Some("5"), Some("Five"), [117.7, 584.0, 93.7, 90.0], KEY),
    ("a040794c", "key", Some("6"), Some("Six"), [219.0, 584.0, 93.7, 90.0], KEY),
    ("a5072594", "key", Some("빼기"), Some("Subtract"), [320.7, 584.0, 93.7, 90.0], KEY),
    ("620b91b4", "key", Some("1"), Some("One"), [16.0, 682.0, 93.7, 90.0], KEY),
    ("5ce0272b", "key", Some("2"), Some("Two"), [117.7, 682.0, 93.7, 90.0], KEY),
    ("ccfb884d", "key", Some("3"), Some("Three"), [219.0, 682.0, 93.7, 90.0], KEY),
    ("79530a8c", "key", Some("더하기"), Some("Add"), [320.7, 682.0, 93.7, 90.0], KEY),
    ("1fd05a3b", "key", Some("부호 변경"), Some("Negate"), [16.0, 780.0, 93.7, 90.0], KEY),
    ("b0d6bdd9", "key", Some("0"), Some("Zero"), [117.7, 780.0, 93.7, 90.0], KEY),
    ("71520f29", "key", Some("점"), Some("Decimal"), [219.0, 780.0, 93.7, 90.0], KEY),
    ("6d274eaa", "key", Some("등호"), Some("Equals"), [320.7, 780.0, 93.7, 90.0], KEY),
];

const DELETE_HINT: &str = "마지막 자리 또는 마지막에 입력된 연산을 삭제합니다(또는 길게 눌러서 모두 삭제합니다).";
const NEGATE_HINT: &str = "특정 값의 부호를 변경합니다.";

fn by_label<'a>(s: &'a Screen, label: &str) -> Vec<&'a Element> {
    s.elements.iter().filter(|e| e.label.as_deref() == Some(label)).collect()
}

#[test]
fn accessibility_t2_initial_build() {
    let s = build(&dump_of("calculator-initial.bin"), BuildOptions::default());
    assert_eq!((s.width, s.height), (430.0, 932.0));
    assert_eq!(s.apps[0].name.as_deref(), Some("계산기"));
    assert_eq!(s.apps[0].bundle_id, None);
    assert_eq!(s.elements.len(), 25);
    assert_eq!(s.elements[0].role, "application");
    assert!(s.elements.iter().all(|e| e.identifier.is_none()));
    assert!(s.display.is_none());
}

#[test]
fn accessibility_t3_full_list() {
    let s = build(&merged(), BuildOptions::default());
    assert_eq!(s.elements.len(), EXPECTED.len());
    for (el, (id, role, label, identifier, f, traits)) in s.elements.iter().zip(EXPECTED.iter()) {
        assert_eq!(el.id, *id, "{el:?}");
        assert_eq!(el.role, *role, "{id}");
        assert_eq!(el.label.as_deref(), *label, "{id}");
        assert_eq!(el.identifier.as_deref(), *identifier, "{id}");
        assert_eq!(el.frame, Some(Rect { x: f[0], y: f[1], w: f[2], h: f[3] }), "{id}");
        assert_eq!(el.traits, traits.iter().map(|t| t.to_string()).collect::<Vec<_>>(), "{id}");
        assert!(el.enabled && el.on_screen, "{id}");
        assert!(!el.selected && !el.focused, "{id}");
        assert_eq!(el.pid, 37894);
        assert_eq!(el.value, None, "{id}");
        let hint = match el.label.as_deref() {
            Some("삭제") => Some(DELETE_HINT),
            Some("부호 변경") => Some(NEGATE_HINT),
            _ => None,
        };
        assert_eq!(el.hint.as_deref(), hint, "{id}");
        if el.role == "application" {
            assert_eq!((el.depth, el.parent.as_deref()), (0, None));
        } else {
            assert_eq!((el.depth, el.parent.as_deref()), (1, Some("b005ab59")), "{id}");
        }
    }
    // Hints are already in the first pass; identifiers are not.
    let first = build(&dump_of("calculator-initial.bin"), BuildOptions::default());
    assert_eq!(by_label(&first, "부호 변경")[0].hint.as_deref(), Some(NEGATE_HINT));
    // Role numbers as the spec states them.
    let d = merged();
    for e in &d.elements {
        let n = e.batch.get(&ATTR_ROLE).and_then(Value::as_i64);
        let want = if e.application {
            1
        } else if label_text(e.batch.get(&ATTR_LABEL)).is_none() {
            4
        } else {
            2
        };
        assert_eq!(n, Some(want));
    }
}

#[test]
fn accessibility_t4_lookup_on_initial_pass() {
    let s = build(&dump_of("calculator-initial.bin"), BuildOptions::default());
    let seven = by_label(&s, "7");
    assert_eq!(seven.len(), 1);
    let e = seven[0];
    assert_eq!(e.role, "key");
    assert_eq!(e.frame, Some(Rect { x: 16.0, y: 486.0, w: 93.7, h: 90.0 }));
    assert!(e.enabled);
    assert_eq!(e.parent.as_deref(), Some(s.elements[0].id.as_str()));
    assert_eq!(e.depth, 1);
    assert_eq!(by_label(&s, "부호 변경")[0].hint.as_deref(), Some(NEGATE_HINT));
}

#[test]
fn accessibility_t5_lookup_on_merged() {
    let s = build(&merged(), BuildOptions::default());
    let eq: Vec<_> = s.elements.iter().filter(|e| e.identifier.as_deref() == Some("Equals")).collect();
    assert_eq!(eq.len(), 1);
    assert_eq!(eq[0].label.as_deref(), Some("등호"));
    let input: Vec<_> = s
        .elements
        .iter()
        .filter(|e| e.identifier.as_deref().is_some_and(|i| i.starts_with("StandardInputView")))
        .collect();
    assert_eq!(input.len(), 1);
    assert_eq!(input[0].identifier.as_deref(), Some("StandardInputView;value:408"));
    assert_eq!(input[0].label, None);
}

#[test]
fn accessibility_t6_handles_are_stable() {
    let a = build(&dump_of("calculator-initial.bin"), BuildOptions::default());
    let b = build(&merged(), BuildOptions::default());
    let ids_a: Vec<_> = a.elements.iter().map(|e| e.id.clone()).collect();
    let ids_b: Vec<_> = b.elements.iter().map(|e| e.id.clone()).collect();
    assert_eq!(ids_a, ids_b);
    let unique: std::collections::HashSet<_> = ids_a.iter().collect();
    assert_eq!(unique.len(), ids_a.len());
    let fifth = &a.elements[5];
    let found: Vec<_> = b.elements.iter().filter(|e| e.id == fifth.id).collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, fifth.label);
    assert_eq!(handle((37894, 11947042753945729747)), "b005ab59");
}

#[test]
fn handle_collisions_get_suffixes() {
    let el = |oid| ElementData { key: (1, oid), ..Default::default() };
    let mut app = el(7);
    app.application = true;
    let d = Dump { pass: Pass::Initial, apps: vec![(1, 7)], elements: vec![app, el(7), el(7)] };
    let s = build(&d, BuildOptions { all: true, raw: false });
    let ids: Vec<_> = s.elements.iter().map(|e| e.id.clone()).collect();
    let base = handle((1, 7));
    assert_eq!(ids, vec![base.clone(), format!("{base}x"), format!("{base}xx")]);
}

#[test]
fn accessibility_t7_raw_keys() {
    let s = build(&dump_of("calculator-initial.bin"), BuildOptions { all: false, raw: true });
    let raw = s.elements[1].raw.as_ref().unwrap();
    assert!(raw.get("21").is_some() && raw.get("77").is_some());
    let plain = build(&dump_of("calculator-initial.bin"), BuildOptions::default());
    assert!(plain.elements[1].raw.is_none());
}

#[test]
fn accessibility_t8_point_lookup() {
    let s = build(&merged(), BuildOptions::default());
    assert_eq!(s.element_at((367.0, 825.0)).and_then(|e| e.label.as_deref()), Some("등호"));
    assert!(s.element_at((215.0, 20.0)).is_none());
}

#[test]
fn accessibility_t11_value_text() {
    assert_eq!(value_text(Some(&json!(""))), Some(String::new()));
    assert_eq!(value_text(Some(&json!(" \n "))), Some(" \n ".into()));
    assert_eq!(value_text(Some(&json!("  hello  "))), Some("  hello  ".into()));
    assert_eq!(value_text(Some(&json!(0))), Some("0".into()));
    assert_eq!(value_text(Some(&json!(0.5))), Some("0.5".into()));
    assert_eq!(value_text(Some(&Value::Null)), None);
    assert_eq!(value_text(Some(&json!(false))), None);
    assert_eq!(value_text(Some(&json!({"$class": "Thing"}))), None);
    assert_eq!(value_text(None), None);
    assert_eq!(label_text(Some(&json!("  hello  "))), Some("hello".into()));
    assert_eq!(label_text(Some(&json!("   "))), None);
    assert_eq!(label_text(Some(&json!({"$class": "NSAttributedString", "NSString": " x "}))), Some("x".into()));

    let app = |value: Option<Value>| {
        let mut e = ElementData { key: (1, 2), application: true, ..Default::default() };
        e.batch.insert(ATTR_FRAME, json!("{{0, 0}, {10, 10}}"));
        if let Some(v) = value {
            e.batch.insert(ATTR_VALUE, v);
        }
        build(&Dump { pass: Pass::Initial, apps: vec![(1, 2)], elements: vec![e] }, BuildOptions::default())
    };
    let with = app(Some(json!("")));
    let without = app(None);
    let printed = serde_json::to_value(&with.elements[0]).unwrap();
    assert_eq!(printed["value"], json!(""));
    assert!(serde_json::to_value(&without.elements[0]).unwrap().get("value").is_none());
    assert_ne!(with.signature(), without.signature());
}

#[test]
fn accessibility_t12_rects_and_on_screen() {
    assert_eq!(parse_rect("{{20, 59}, {44, 44}}"), Some(Rect { x: 20.0, y: 59.0, w: 44.0, h: 44.0 }));
    let r = parse_rect("{{168.66666666666669, 70.666666666666657}, {92.3, 20.67}}").unwrap();
    assert_eq!(r.x, 168.7);
    assert_eq!(r.y, 70.7);
    assert_eq!(parse_rect("{{nan, 0}, {1, 1}}"), None);
    assert_eq!(parse_rect("{1, 2}"), None);

    let screen = (430.0, 932.0);
    let el = |f: Rect| Element { frame: Some(f), ..Element::default() };
    assert!(!on_screen(&el(Rect { x: 0.0, y: 1000.0, w: 10.0, h: 10.0 }), false, screen));
    assert!(on_screen(&el(Rect { x: 0.0, y: 900.0, w: 10.0, h: 50.0 }), false, screen));
    assert!(!on_screen(&el(Rect { x: 0.0, y: 932.0, w: 10.0, h: 10.0 }), false, screen), "edge touching");
    assert!(on_screen(&el(Rect { x: 5.0, y: 5.0, w: 1.0, h: 1.0 }), false, (0.0, 0.0)));
    assert!(!on_screen(&el(Rect { x: 5.0, y: 5.0, w: 0.0, h: 1.0 }), false, (0.0, 0.0)));
    assert!(!on_screen(&Element::default(), false, screen));
    assert!(on_screen(&Element::default(), true, screen));
}

#[test]
fn traits_and_roles_from_the_spec() {
    assert_eq!(trait_names(8724152321), vec!["button", "back_button"]);
    assert_eq!(trait_names(9007207844675649), vec!["button", "static_text", "toggle"]);
    let r = |app: bool, n: Option<i64>, bits: u64, text: bool| role(app, n, &trait_names(bits), text);
    assert_eq!(r(true, Some(1), 0, false), "application");
    assert_eq!(r(false, Some(3), 9007207844675649, false), "switch");
    assert_eq!(r(false, Some(15), 146029151232, false), "search_field");
    assert_eq!(r(false, Some(2), 8589934657, false), "button");
    assert_eq!(r(false, Some(6), 8590000192, false), "header");
    assert_eq!(r(false, Some(14), 146028888064, true), "text");
    assert_eq!(r(false, None, 0, false), "other");
}

#[test]
fn off_screen_and_orphans() {
    let mut app = ElementData { key: (1, 1), application: true, ..Default::default() };
    app.batch.insert(ATTR_FRAME, json!("{{0, 0}, {100, 100}}"));
    app.batch.insert(ATTR_VISIBLE_CHILDREN, json!([{"$class": "AXPTranslationObject", "pid": 1, "objectID": 2}]));
    app.batch.insert(
        ATTR_ALL_CHILDREN,
        json!([{"$class": "AXPTranslationObject", "pid": 1, "objectID": 2}, {"$class": "AXPTranslationObject", "pid": 1, "objectID": 3}]),
    );
    let mut on = ElementData { key: (1, 2), ..Default::default() };
    on.batch.insert(ATTR_FRAME, json!("{{0, 0}, {10, 10}}"));
    let mut off = ElementData { key: (1, 3), ..Default::default() };
    off.batch.insert(ATTR_FRAME, json!("{{0, 500}, {10, 10}}"));
    let d = Dump { pass: Pass::Initial, apps: vec![(1, 1)], elements: vec![app, on, off] };
    let s = build(&d, BuildOptions::default());
    assert_eq!(s.elements.len(), 2);
    let all = build(&d, BuildOptions { all: true, raw: false });
    assert_eq!(all.elements.len(), 3);
    // With --all the off-screen one is reached through attribute 8.
    assert_eq!(all.elements[2].parent.as_deref(), Some(all.elements[0].id.as_str()));
    assert!(!all.elements[2].on_screen);
    // Without --all it is an orphan: depth 1, no parent (and left out as off screen).
    let mut d2 = d.clone();
    d2.elements[2].batch.insert(ATTR_FRAME, json!("{{0, 50}, {10, 10}}"));
    let s2 = build(&d2, BuildOptions::default());
    assert_eq!(s2.elements[2].parent, None);
    assert_eq!(s2.elements[2].depth, 1);
}
