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

const SCENE_APP: &str = "연산 연습";

const SCENE_KEYS: [&str; 20] =
    ["MC", "MR", "M+", "÷", "7", "8", "9", "×", "4", "5", "6", "−", "1", "2", "3", "+", "±", "0", ",", "="];

// Independently computed vector, in reading order (also object-id order).
const SCENE_HANDLES: [&str; 25] = [
    "59c4feef", "f7fc78a8", "9633f262", "346b6c1b", "d2a2e5d5", "70da5f8e", "0f11d948", "ad495301", "4b80ccbb",
    "e9b84674", "87efc02e", "262739e7", "c45eb3a1", "62962d5a", "00cda714", "9f0520cd", "3d3c9a87", "db741440",
    "79ab8dfa", "17e307b3", "b61a816d", "5451fb26", "f28974e0", "90c0ee99", "2ef86853",
];

fn by_label<'a>(s: &'a Screen, label: &str) -> Vec<&'a Element> {
    s.elements.iter().filter(|e| e.label.as_deref() == Some(label)).collect()
}

fn scene_label(index: usize) -> Option<&'static str> {
    match index {
        0 => Some(SCENE_APP),
        1 => Some("도움말"),
        2 => Some("색상"),
        3 | 4 => None,
        _ => Some(SCENE_KEYS[index - 5]),
    }
}

fn scene_identifier(index: usize) -> Option<String> {
    match index {
        0 => None,
        1 => Some("help".to_string()),
        2 => Some("palette".to_string()),
        3 => Some("line.result".to_string()),
        4 => Some("line.input:73".to_string()),
        _ => Some(format!("pad.{}", index - 5)),
    }
}

fn scene_frame(index: usize) -> (f64, f64, f64, f64) {
    match index {
        0 => (0.0, 0.0, 390.0, 844.0),
        1 => (18.0, 50.0, 60.0, 36.0),
        2 => (292.0, 50.0, 80.0, 36.0),
        3 => (14.0, 102.0, 362.0, 44.0),
        4 => (14.0, 154.0, 362.0, 60.0),
        _ => {
            let key = index - 5;
            let column = (key % 4) as f64;
            let row = (key / 4) as f64;
            (18.0 + 90.0 * column, 280.0 + 96.0 * row, 78.0, 70.0)
        }
    }
}

fn element_frame(element: &Element) -> Option<(f64, f64, f64, f64)> {
    element.frame.as_ref().map(|r| (r.x, r.y, r.w, r.h))
}

fn assert_scene(s: &Screen, has_identifiers: bool) {
    assert_eq!(s.width, 390.0);
    assert_eq!(s.height, 844.0);
    assert_eq!(s.apps.len(), 1);
    assert_eq!(s.apps[0].name.as_deref(), Some(SCENE_APP));
    assert_eq!(s.elements.len(), 25);

    let root = &s.elements[0];
    assert_eq!((root.depth, root.parent.as_ref()), (0, None));
    assert!(s.apps[0].bundle_id.is_none());
    assert!(s.display.is_none());

    for (i, e) in s.elements.iter().enumerate() {
        assert_eq!(e.id, SCENE_HANDLES[i], "id at {i}");
        assert_eq!(e.label.as_deref(), scene_label(i), "label at {i}");
        assert_eq!(element_frame(e), Some(scene_frame(i)), "frame at {i}");
        let identifier = if has_identifiers { scene_identifier(i) } else { None };
        assert_eq!(e.identifier, identifier, "identifier at {i}");
        let hint = match scene_label(i) {
            Some("MC") => Some("저장 공간 비우기"),
            Some("±") => Some("부호 바꾸기"),
            _ => None,
        };
        assert_eq!(e.hint.as_deref(), hint, "hint at {i}");
        assert!(e.value.is_none(), "value at {i}");
        assert!(e.on_screen, "on_screen at {i}");
        assert!(e.enabled, "enabled at {i}");
        assert!(!e.selected, "selected at {i}");
        assert!(!e.focused, "focused at {i}");
        assert_eq!(e.pid, 611, "pid at {i}");
        if i > 0 {
            assert_eq!(e.parent.as_deref(), Some(root.id.as_str()), "parent at {i}");
            assert_eq!(e.depth, root.depth + 1, "depth at {i}");
        }
    }

    for (group, role, traits) in [
        (&s.elements[..1], "application", &[][..]),
        (&s.elements[1..3], "button", &["button"][..]),
        (&s.elements[3..5], "other", &[][..]),
        (&s.elements[5..], "key", &["keyboard_key"][..]),
    ] {
        for e in group {
            assert_eq!(e.role, role);
            assert_eq!(e.traits, traits);
        }
    }
}

fn assert_role_numbers(dump: &Dump) {
    for element in &dump.elements {
        let role = match element.key.1 {
            9000 => 1,
            9003 | 9004 => 4,
            9001..=9024 => 2,
            key => panic!("unexpected element object ID {key}"),
        };
        assert_eq!(element.application, role == 1);
        assert_eq!(element.batch.get(&ATTR_ROLE).and_then(Value::as_i64), Some(role));
    }
}

#[test]
fn accessibility_t2_initial_build() {
    let dump = dump_of("calculator-initial.bin");
    assert_role_numbers(&dump);
    assert_scene(&build(&dump, BuildOptions::default()), false);
}

#[test]
fn accessibility_t3_full_list() {
    let dump = merged();
    assert_role_numbers(&dump);
    let options = BuildOptions { all: true, ..BuildOptions::default() };
    assert_scene(&build(&dump, options), true);
    assert_scene(&build(&dump, BuildOptions::default()), true);
}

#[test]
fn accessibility_t4_lookup_on_initial_pass() {
    let s = build(&dump_of("calculator-initial.bin"), BuildOptions::default());
    let seven = by_label(&s, "7");
    assert_eq!(seven.len(), 1);
    assert_eq!(seven[0].id, SCENE_HANDLES[9]);
    assert_eq!(element_frame(seven[0]), Some((18.0, 376.0, 78.0, 70.0)));
    assert!(seven[0].identifier.is_none());
    assert_eq!(by_label(&s, "도움말").len(), 1);
    assert!(by_label(&s, "없는 항목").is_empty());
}

#[test]
fn accessibility_t5_lookup_on_merged() {
    let s = build(&merged(), BuildOptions::default());
    let equals = crate::selector::Selector::parse("id=pad.19").unwrap().one(&s).unwrap();
    assert_eq!(equals.label.as_deref(), Some("="));
    assert_eq!(element_frame(equals), Some((288.0, 664.0, 78.0, 70.0)));
    let field = crate::selector::Selector::parse("id/^line[.]input/").unwrap().one(&s).unwrap();
    assert_eq!(field.identifier.as_deref(), Some("line.input:73"));
    assert!(field.label.is_none());
}

#[test]
fn accessibility_t6_handles_are_stable() {
    let before = build(&dump_of("calculator-initial.bin"), BuildOptions::default());
    let after = build(&merged(), BuildOptions::default());
    let before_ids: Vec<&str> = before.elements.iter().map(|e| e.id.as_str()).collect();
    let after_ids: Vec<&str> = after.elements.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(before_ids, SCENE_HANDLES);
    assert_eq!(after_ids, SCENE_HANDLES);
    for (object, expected) in (9000..=9024).zip(SCENE_HANDLES) {
        assert_eq!(handle((611, object)), expected);
    }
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
    let dump = merged();
    let plain = build(&dump, BuildOptions { raw: false, ..BuildOptions::default() });
    assert!(plain.elements.iter().all(|e| e.raw.is_none()));

    let detailed = build(&dump, BuildOptions { raw: true, ..BuildOptions::default() });
    assert_eq!(detailed.elements.len(), 25);
    for e in &detailed.elements {
        let raw = e.raw.as_ref().expect("raw attributes requested");
        assert!(raw.get("21").is_some());
        assert!(raw.get("77").is_some());
    }
    let equals = by_label(&detailed, "=");
    let raw = equals[0].raw.as_ref().expect("raw attributes requested");
    assert_eq!(raw.get("77").and_then(serde_json::Value::as_i64), Some(32));

    let initial = dump_of("calculator-initial.bin");
    let plain = build(&initial, BuildOptions::default());
    assert!(plain.elements.iter().all(|e| e.raw.is_none()));
    let detailed = build(&initial, BuildOptions { raw: true, ..BuildOptions::default() });
    let raw = by_label(&detailed, "=")[0].raw.as_ref().expect("raw attributes requested");
    assert_eq!(raw["77"], 32);
    assert_eq!(raw["21"]["NS.rectval"], "{{288,664},{78,70}}");
    assert_eq!(raw.get("25"), None);
}

#[test]
fn accessibility_t8_point_lookup() {
    let s = build(&merged(), BuildOptions::default());
    let key = s.element_at((327.0, 699.0)).expect("equals key");
    assert_eq!(key.label.as_deref(), Some("="));
    assert_eq!(key.id, SCENE_HANDLES[24]);
    assert!(s.element_at((195.0, 20.0)).is_none());
    assert!(s.element_at((-10.0, -10.0)).is_none());
    assert!(s.element_at((500.0, 900.0)).is_none());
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
    assert_eq!(parse_rect("{{-240, 120}, {120, 44}}"), Some(Rect { x: -240.0, y: 120.0, w: 120.0, h: 44.0 }));
    let start = parse_rect("{{-160.04, 120.06}, {120.5, 44}}").unwrap();
    assert_eq!((start.x, start.y), (-160.0, 120.1));
    let above = parse_rect("{{-0.26, -18.44}, {64, 32}}").unwrap();
    assert_eq!((above.x, above.y), (-0.3, -18.4));
    assert_eq!(parse_rect("{{12, inf}, {30, 40}}"), None);
    assert_eq!(parse_rect("{{12, 18}, {-inf, 40}}"), None);
    assert_eq!(parse_rect("{{12, 18}, {30}}"), None);
    assert_eq!(parse_rect("{{12, 18}, {30, 40, 50}}"), None);

    let screen = (390.0, 844.0);
    let (y, w, h) = (start.y, start.w, start.h);
    let mut component = Element { frame: Some(start), ..Element::default() };
    assert!(!on_screen(&component, false, screen), "starts fully left of the viewport");
    for (x, visible) in
        [(-120.5, false), (-100.25, true), (80.0, true), (350.0, true), (389.5, true), (390.0, false), (480.0, false)]
    {
        component.frame = Some(Rect { x, y, w, h });
        assert_eq!(on_screen(&component, false, screen), visible, "horizontal position {x}");
    }
    for (y, visible) in
        [(-80.0, false), (-44.0, false), (-43.5, true), (400.0, true), (820.0, true), (844.0, false), (900.0, false)]
    {
        component.frame = Some(Rect { x: 24.0, y, w, h });
        assert_eq!(on_screen(&component, false, screen), visible, "vertical position {y}");
    }

    component.frame = Some(above);
    assert!(on_screen(&component, false, screen), "partly visible at the top left");
    assert!(on_screen(&component, false, (0.0, 0.0)));
    component.frame = parse_rect("{{-500, -300}, {24, 0}}");
    assert!(!on_screen(&component, false, (0.0, 0.0)));
    component.frame = parse_rect("{{-500, -300}, {24, 16}}");
    assert!(on_screen(&component, false, (0.0, 0.0)));
    component.frame = None;
    assert!(!on_screen(&component, false, screen));
    assert!(on_screen(&component, true, screen));
}

#[test]
fn traits_and_roles_from_the_spec() {
    const BACK_BUTTON: u64 = 8_724_152_321;
    const TOGGLE: u64 = 9_007_207_844_675_649;
    for (bits, names) in
        [(BACK_BUTTON, vec!["button", "back_button"]), (TOGGLE, vec!["button", "static_text", "toggle"])]
    {
        assert_eq!(trait_names(bits), names, "trait bits {bits}");
    }

    let elements: [(bool, Option<i64>, u64, bool, &str); 7] = [
        (true, Some(1), 0, false, "application"),
        (false, Some(3), TOGGLE, false, "switch"),
        (false, Some(15), 146_029_151_232, false, "search_field"),
        (false, Some(2), 8_589_934_657, false, "button"),
        (false, Some(6), 8_590_000_192, false, "header"),
        (false, Some(14), 146_028_888_064, true, "text"),
        (false, None, 0, false, "other"),
    ];
    for (is_app, number, bits, has_text, expected) in elements {
        let actual = role(is_app, number, &trait_names(bits), has_text);
        assert_eq!(actual, expected, "app={is_app}, number={number:?}, bits={bits}, text={has_text}");
    }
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
