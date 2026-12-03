use super::*;
use crate::model::tree::{AppInfo, Element, Rect, Screen};
use serde_json::json;

fn el(id: &str, role: &str, label: &str, y: f64) -> Element {
    Element {
        id: id.into(),
        role: role.into(),
        label: Some(label.into()),
        frame: Some(Rect { x: 0.0, y, w: 402.0, h: 40.0 }),
        pid: 1,
        ..Default::default()
    }
}

fn screen(elements: Vec<Element>) -> Screen {
    Screen {
        width: 402.0,
        height: 874.0,
        apps: vec![AppInfo { pid: 1, name: Some("App".into()), bundle_id: None }],
        elements,
        ..Default::default()
    }
}

fn err(v: serde_json::Value) -> String {
    Args::parse(&v).unwrap_err().message
}

#[test]
fn scripting_s6_3_argument_errors() {
    assert_eq!(err(json!({})), "read_list needs `row`");
    assert_eq!(
        err(json!({"row": "role=cell", "columns": {"city": "label"}, "key": "time"})),
        "key names `time`, which is not one of the columns"
    );
    assert_eq!(err(json!({"row": "role=cell", "key": 3})), "key takes a column name or a list of them");
    assert_eq!(err(json!({"row": "role=cell", "key": [3]})), "key takes column names");
    assert_eq!(err(json!({"row": "role=cell", "group": {}})), "group needs `selector`");
    assert_eq!(
        err(json!({"row": "role=cell", "group": "role=header"})),
        "group must be a map: {selector, take, regex, as}"
    );
    assert_eq!(
        err(json!({"row": "role=cell", "group": {"selector": "role=header"}, "stop_below": "soon"})),
        "stop_below must be a whole number"
    );
    assert_eq!(err(json!({"row": "role=cell", "stop_below": 5})), "stop_below needs `group`");
    assert_eq!(err(json!({"row": "role=cell", "direction": "left"})), "direction must be up or down");
    assert!(err(json!({"row": "role=cell", "columns": {"n": {"regex": "("}}})).starts_with("bad regex: "));
    let a = Args::parse(&json!({"row": "role=cell"})).unwrap();
    assert_eq!((a.max_scrolls, a.limit, a.down, a.name.as_str()), (15, 500, true, "rows"));
    let b = Args::parse(&json!({"row": "role=cell", "max_scrolls": 999, "limit": "3", "direction": "up", "name": "x",
        "group": {"selector": "role=header"}, "stop_below": "5", "key": ["label"]}))
    .unwrap();
    assert_eq!((b.max_scrolls, b.limit, b.down, b.name.as_str(), b.stop_below), (200, 3, false, "x", Some(5)));
    assert_eq!(b.group.unwrap().as_name, "group");
}

#[test]
fn scripting_t49_groups_and_stop_below() {
    let s = screen(vec![
        el("r0", "cell", "r0", 50.0),
        el("h1", "header", "11", 100.0),
        el("a", "cell", "a", 150.0),
        el("b", "cell", "b", 200.0),
        el("h2", "header", "9", 250.0),
        el("c", "cell", "c", 300.0),
        el("h3", "header", "4", 350.0),
        el("d", "cell", "d", 400.0),
    ]);
    let run = |extra: serde_json::Value| {
        let mut args = json!({"row": "role=cell", "group": {"selector": "role=header", "as": "day"}});
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        let a = Args::parse(&args).unwrap();
        let (seen, headings) = rows_on(&a, &s);
        let mut got = Collect::default();
        got.remember(&a, &seen, &headings);
        got.add(&seen, &(0..seen.len()).collect::<Vec<_>>());
        (got.finish(&a), got.stop(&a, &s))
    };
    let (rows, stop) = run(json!({}));
    let days: Vec<_> = rows.iter().map(|r| r["day"].clone()).collect();
    assert_eq!(days, [json!(null), json!("11"), json!("11"), json!("9"), json!("4")]);
    assert_eq!(stop, None);
    let (rows, stop) = run(json!({"stop_below": 5}));
    let labels: Vec<_> = rows.iter().map(|r| r["label"].as_str().unwrap().to_string()).collect();
    assert_eq!(labels, ["r0", "a", "b", "c"]);
    assert_eq!(stop, Some("stop_below"));

    // A row seen under "11" on one reading but collected on a later one
    // where its heading is gone keeps "11".
    let a = Args::parse(&json!({"row": "role=cell", "group": {"selector": "role=header"}})).unwrap();
    let mut got = Collect::default();
    let first = screen(vec![el("h1", "header", "11", 700.0), el("late", "cell", "late", 800.0)]);
    let (seen1, h1) = rows_on(&a, &first);
    got.remember(&a, &seen1, &h1);
    let later = screen(vec![el("late", "cell", "late", 50.0)]);
    let (seen2, h2) = rows_on(&a, &later);
    assert_eq!(seen2[0].heading, None);
    got.remember(&a, &seen2, &h2);
    got.add(&seen2, &[0]);
    assert_eq!(got.finish(&a)[0]["group"], "11");
}

fn clock(rows: &[(&str, &str, f64)]) -> Screen {
    screen(
        rows.iter()
            .enumerate()
            .map(|(i, (city, time, y))| {
                let mut e = el(&format!("c{i}"), "cell", &format!("{city}, {time}"), *y);
                e.value = Some(time.to_string());
                e
            })
            .collect(),
    )
}

#[test]
fn scripting_t50_world_clock_key() {
    let before = clock(&[("서울", "10:01", 100.0), ("런던", "02:01", 200.0), ("파리", "03:01", 300.0)]);
    let after = clock(&[("런던", "02:02", 100.0), ("파리", "03:02", 200.0), ("뉴욕", "21:02", 300.0)]);
    let new_cities = |args: serde_json::Value| -> Vec<String> {
        let a = Args::parse(&args).unwrap();
        let (p, _) = rows_on(&a, &before);
        let (n, _) = rows_on(&a, &after);
        let lu = line_up(&idents(&p), &idents(&n));
        lu.new.iter().map(|j| n[*j].record["city"].as_str().unwrap().to_string()).collect()
    };
    let cols = json!({"city": {"take": "label", "regex": "^([^,]+)"}, "time": "value"});
    assert_eq!(new_cities(json!({"row": "role=cell", "columns": cols, "key": "city"})), ["뉴욕"]);
    assert_eq!(new_cities(json!({"row": "role=cell", "columns": cols})), ["런던", "파리", "뉴욕"]);
}

#[test]
fn scripting_t51_column_take() {
    let mut row = el("r", "cell", "iOS 버전, 27.0.1", 100.0);
    let mut total = el("t", "text", "합계 12,300원", 105.0);
    total.frame = Some(Rect { x: 10.0, y: 105.0, w: 300.0, h: 30.0 });
    let s = screen(vec![row.clone(), total]);
    let a = Args::parse(&json!({"row": "role=cell", "columns": {
        "version": {"take": "value"},
        "sum": {"take": "label", "regex": r"([\d,]+)원", "selector": "role=text"},
        "kind": {"value": "settings"},
        "missing": {"take": "identifier"},
    }}))
    .unwrap();
    let rec = a.record(&s, &s.elements[0]);
    assert_eq!(rec["version"], "27.0.1");
    assert_eq!(rec["sum"], "12,300");
    assert_eq!(rec["kind"], "settings");
    assert_eq!(rec["missing"], serde_json::Value::Null);
    // Without columns: {label, value}.
    row.value = Some("v".into());
    let plain = Args::parse(&json!({"row": "role=cell"})).unwrap();
    assert_eq!(Value::Object(plain.record(&s, &row)), json!({"label": "iOS 버전, 27.0.1", "value": "v"}));
}

#[test]
fn scripting_s6_3_rows_skip_headings_and_dedupe() {
    // A heading that also matches the row selector is not a row; duplicates collapse.
    let mut dup = el("x2", "text", "a", 100.0);
    dup.role = "text".into();
    let s = screen(vec![el("h", "cell", "11", 50.0), el("x", "cell", "a", 100.0), dup]);
    let a = Args::parse(&json!({"row": "label~=\"\"", "group": {"selector": "label=11"}})).unwrap();
    let (seen, _) = rows_on(&a, &s);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].heading.as_deref(), Some("11"));
    assert_eq!(
        UNCERTAIN,
        "at the end of the list, the screen could not be lined up with what was read; rows may be missing or repeated"
    );
}

// Real case: Settings on an iPhone with iOS 27; the list bounced at its end and the
// readings dropped the last rows ("앱", "개발자") as a backwards move. The
// settled reading at the end adds rows never collected, in reading order.
#[test]
fn scripting_s6_3_end_adds_rows_never_collected() {
    let a = Args::parse(&json!({"row": "role=cell"})).unwrap();
    let mut got = Collect::default();
    let (before, _) = rows_on(&a, &screen(vec![el("a", "cell", "a", 100.0), el("b", "cell", "b", 150.0)]));
    got.add(&before, &[0, 1]);
    let end = screen(vec![el("b", "cell", "b", 50.0), el("c", "cell", "c", 100.0), el("d", "cell", "d", 150.0)]);
    let (seen, _) = rows_on(&a, &end);
    assert_eq!(got.never_collected(&seen, true), [1, 2]);
    assert_eq!(got.never_collected(&seen, false), [2, 1]);
    let which = got.never_collected(&seen, true);
    got.add(&seen, &which);
    let labels: Vec<_> = got.finish(&a).iter().map(|r| r["label"].as_str().unwrap().to_string()).collect();
    assert_eq!(labels, ["a", "b", "c", "d"]);
    assert!(got.never_collected(&seen, true).is_empty());
}
