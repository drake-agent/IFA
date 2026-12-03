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

#[tokio::test(start_paused = true)]
async fn rebounding_list_still_collects_x_and_reports_end_of_list() {
    // The list scrolls, then rebounds (A/B/C shift back down) before moving on.
    let next = vec![
        fake_page(&[("A", 130.0), ("B", 230.0), ("C", 330.0), ("X", 400.0)]),
        fake_page(&[("B", 80.0), ("C", 180.0), ("X", 250.0), ("Y", 350.0)]),
        fake_page(&[("Y", 80.0), ("Z", 180.0)]),
    ];
    let first = fake_page(&[("A", 100.0), ("B", 200.0), ("C", 300.0)]);
    let (labels, ended, _) = read_fake(first, next, 40).await;
    assert_eq!(labels, ["A", "B", "C", "X", "Y", "Z"]);
    assert_eq!(ended, "end_of_list");
}

// Real case: a list that rebounded and then took a step that shares no row with the
// held baseline; X lines up only with the discarded rebound frame.
#[tokio::test(start_paused = true)]
async fn rebound_then_disjoint_step_still_collects_x() {
    let next = vec![
        fake_page(&[("A", 130.0), ("B", 230.0), ("C", 330.0), ("X", 400.0)]),
        fake_page(&[("X", 45.0), ("Y", 145.0)]),
        fake_page(&[("Y", 80.0), ("Z", 180.0)]),
    ];
    let first = fake_page(&[("A", 100.0), ("B", 200.0), ("C", 300.0)]);
    let (labels, ended, _) = read_fake(first, next, 40).await;
    assert_eq!(labels, ["A", "B", "C", "X", "Y", "Z"]);
    assert_eq!(ended, "end_of_list");
}

/// read_list with `args` over `first` and then, one per input, `next`.
async fn run_fake(first: Screen, next: Vec<Screen>, args: Value) -> Res<Fields> {
    use crate::device::fake::Fake;
    use std::sync::Arc;

    let fake = Fake::showing(first);
    fake.with(|s| s.on_input.extend(next.into_iter().map(Some)));
    let config = Arc::new(crate::config::Config::default());
    let mut ctx =
        crate::ctx::Ctx::new("FAKE".into(), config.clone(), crate::device::session::Session::new(fake.link(), config));
    crate::listread::run(&mut ctx, args).await
}

fn labels_of(out: &Fields) -> Vec<String> {
    out["rows"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap().to_string()).collect()
}

/// `(labels, ended, scrolls)` of read_list over `first` and then, one per
/// input, `next`.
async fn read_fake(first: Screen, next: Vec<Screen>, max_scrolls: u64) -> (Vec<String>, Value, Value) {
    let out = run_fake(first, next, json!({ "row": "role=button", "max_scrolls": max_scrolls })).await.unwrap();
    (labels_of(&out), out["ended"].clone(), out["scrolls"].clone())
}

/// A screen of buttons. An element's id is its label; a row repeating a
/// label gets its own id.
fn fake_page(rows: &[(&str, f64)]) -> Screen {
    use crate::device::fake;
    let elements = rows
        .iter()
        .enumerate()
        .map(|(k, &(name, y))| {
            let twin = rows[..k].iter().filter(|(n, _)| *n == name).count();
            let id = if twin == 0 { name.to_string() } else { format!("{name}-{twin}") };
            fake::el(&id, "button", Some(name), (10.0, y, 40.0, 30.0))
        })
        .collect();
    fake::screen("Fixture", 400.0, 800.0, elements)
}

/// The end check's case. The last reading shows B, C and P; two barren steps
/// keep it; the reverse step shows `reverse`; the forward step shows P both
/// where it was and one block move (80 pt) up, with Q between.
fn clash_at_end(reverse: Screen) -> (Screen, Vec<Screen>) {
    let last = fake_page(&[("B", 570.0), ("C", 650.0), ("P", 730.0)]);
    let after = fake_page(&[("B", 490.0), ("C", 570.0), ("P", 650.0), ("Q", 690.0), ("P", 730.0)]);
    (last.clone(), vec![last.clone(), last, reverse, after])
}

// Real case: a list whose bottom toolbar button P stays put, ending with a
// scrolling row labelled P. In the reverse step the other rows shifted +25
// and P stayed at 730, with no P where it would have moved: P is pinned, so
// the P now at 650 is fresh content and the one at 730 is the toolbar.
#[tokio::test(start_paused = true)]
async fn end_check_reverse_reading_shows_pinned_toolbar() {
    let reverse = fake_page(&[("B", 595.0), ("C", 675.0), ("P", 730.0)]);
    // 5: just enough for the end check after two barren steps; it adds no drag.
    for max_scrolls in [40, 5] {
        let (first, next) = clash_at_end(reverse.clone());
        let out =
            run_fake(first, next, json!({"row": "role=button", "limit": 4, "max_scrolls": max_scrolls})).await.unwrap();
        assert_eq!(labels_of(&out), ["B", "C", "P", "P"]);
        assert_eq!((out["ended"].clone(), out["scrolls"].clone()), (json!("limit"), json!(4)));
    }
    // With room for more: Q is collected, the toolbar is not collected again.
    let (first, next) = clash_at_end(reverse);
    let out = run_fake(first, next, json!({"row": "role=button", "limit": 10})).await.unwrap();
    assert_eq!(labels_of(&out), ["B", "C", "P", "P", "Q"]);
    assert_eq!(out["ended"], "end_of_list");
}

type Page<'a> = &'a [(&'a str, f64)];

/// read_list over `pages` (the first, then one per input) up to `limit` rows.
async fn run_pages(pages: &[Page<'_>], limit: usize, max_scrolls: u64) -> Res<Fields> {
    let next = pages[1..].iter().map(|p| fake_page(p)).collect();
    let args = json!({"row": "role=button", "limit": limit, "max_scrolls": max_scrolls});
    run_fake(fake_page(pages[0]), next, args).await
}

/// An uncertain read, keeping `rows` after `scrolls` drags.
fn assert_uncertain(out: Res<Fields>, rows: &str, scrolls: u64) {
    let Err(f) = out else { panic!("an undecided clash must not pass") };
    assert!(f.code == crate::codes::LIST_UNCERTAIN);
    assert_eq!((f.outcome.as_str(), &f.extra["scrolls"]), ("unknown", &json!(scrolls)));
    let kept = f.extra["rows_so_far"].as_array().unwrap();
    assert_eq!(kept.iter().map(|r| r["label"].as_str().unwrap()).collect::<Vec<_>>().join(" "), rows);
}

// Real cases: the same end, but in the reverse step P shifted +25 with the other
// rows, so the P at 730 is a new row; or P showed at both places or at neither,
// or the step was too small to tell: the read fails, keeping the rows read.
#[tokio::test(start_paused = true)]
async fn end_check_reverse_reading_shows_p_scrolling_or_cannot_tell() {
    let (first, next) = clash_at_end(fake_page(&[("B", 595.0), ("C", 675.0), ("P", 755.0)]));
    let out = run_fake(first, next, json!({"row": "role=button", "limit": 5})).await.unwrap();
    assert_eq!(labels_of(&out), ["B", "C", "P", "Q", "P"]);
    assert_eq!((out["ended"].clone(), out["scrolls"].clone()), (json!("limit"), json!(4)));
    let both: Page = &[("B", 595.0), ("C", 675.0), ("P", 730.0), ("P", 755.0)];
    for reverse in [both, &[("B", 595.0), ("C", 675.0)], &[("B", 574.0), ("C", 654.0), ("P", 730.0)]] {
        let (first, next) = clash_at_end(fake_page(reverse));
        assert_uncertain(run_fake(first, next, json!({"row": "role=button", "limit": 4})).await, "B C P", 4);
    }
}

/// The mirror going up: P pinned at the top or scrolling, the list moving
/// down 80 pt on the forward (upward) step and up 25 pt on the reverse one.
fn clash_at_top(reverse: Screen) -> (Screen, Vec<Screen>) {
    let last = fake_page(&[("P", 100.0), ("C", 180.0), ("B", 260.0)]);
    let after = fake_page(&[("P", 100.0), ("Q", 140.0), ("P", 180.0), ("C", 260.0), ("B", 340.0)]);
    (last.clone(), vec![last.clone(), last, reverse, after])
}

// Real case: reading up, a pinned title button P at the top and a scrolling row
// labelled P coming in above C.
#[tokio::test(start_paused = true)]
async fn end_check_up_reverse_reading_decides() {
    let args = json!({"row": "role=button", "limit": 5, "direction": "up"});
    let (first, next) = clash_at_top(fake_page(&[("P", 100.0), ("C", 155.0), ("B", 235.0)]));
    let out = run_fake(first, next, args.clone()).await.unwrap();
    assert_eq!(labels_of(&out), ["P", "C", "B", "Q", "P"]);
    assert_eq!(out["scrolls"], 4);
    let (first, next) = clash_at_top(fake_page(&[("P", 75.0), ("C", 155.0), ("B", 235.0)]));
    let out = run_fake(first, next, args.clone()).await.unwrap();
    assert_eq!(labels_of(&out), ["P", "C", "B", "P", "Q"]);
    assert_eq!(out["scrolls"], 4);
    let (first, next) = clash_at_top(fake_page(&[("C", 155.0), ("B", 235.0)]));
    assert_uncertain(run_fake(first, next, args).await, "P C B", 4);
}

// Real cases on ordinary strides: a new P scrolling in beside the pinned one, not
// where the old P would be; a rebound showing P twice, discarded unplaced; and
// clashes that the stride before shows to be a pinned P or scrolling ones.
#[tokio::test(start_paused = true)]
async fn repeated_labels_on_ordinary_strides() {
    let last: Page = &[("B", 570.0), ("C", 650.0), ("P", 730.0)];
    let after: Page = &[("B", 490.0), ("C", 570.0), ("P", 650.0), ("Q", 690.0), ("P", 730.0)];
    let loading: [Page; 3] =
        [&[("B", 610.0), ("C", 690.0), ("P", 730.0)], last, &[("B", 490.0), ("C", 570.0), ("P", 710.0), ("P", 730.0)]];
    let rebound: [Page; 3] = [
        &[("P", 100.0), ("C", 180.0), ("B", 260.0)],
        &[("P", 100.0), ("Q", 140.0), ("P", 180.0), ("C", 260.0), ("B", 340.0)],
        &[("C", 100.0), ("B", 180.0), ("X", 260.0)],
    ];
    let moving: [Page; 3] = [
        &[("P", 605.0), ("B", 645.0), ("P", 685.0), ("C", 725.0)],
        &[("P", 570.0), ("B", 610.0), ("P", 650.0), ("C", 690.0)],
        &[("P", 490.0), ("B", 530.0), ("P", 570.0), ("C", 610.0), ("Q", 630.0), ("P", 650.0)],
    ];
    let stayed: [Page; 3] = [&[("A", 530.0), ("B", 610.0), ("C", 690.0), ("P", 730.0)], last, after];
    let shifted: [Page; 3] = [&[("A", 530.0), ("B", 610.0), ("C", 690.0), ("P", 770.0)], last, after];
    for (pages, limit, rows) in [
        (loading, 4, "B C P P"),
        (rebound, 4, "P C B X"),
        (moving, 5, "P B P C Q"),
        (stayed, 5, "A B C P P"),
        (shifted, 5, "A B C P Q"),
    ] {
        let out = run_pages(&pages, limit, 2).await.unwrap();
        assert_eq!(labels_of(&out).join(" "), rows);
        assert_eq!((&out["ended"], &out["scrolls"]), (&json!("limit"), &json!(2)));
    }
    // The two compared readings are no witnesses of themselves, and a P never
    // seen before the clash tells nothing: neither read guesses.
    assert_uncertain(run_pages(&moving[1..], 5, 2).await, "P B P C", 1);
    let unseen: [Page; 3] = [&[("A", 530.0), ("B", 610.0), ("C", 690.0)], last, after];
    assert_uncertain(run_pages(&unseen, 5, 2).await, "A B C P", 2);
}

// Real case: the reverse step moved only 4 pt, too little to tell, but the first
// stride (40 pt) had shown P staying. A reverse step contradicting it is uncertain.
#[tokio::test(start_paused = true)]
async fn end_check_uses_earlier_readings() {
    let first: Page = &[("B", 610.0), ("C", 690.0), ("P", 730.0)];
    let last: Page = &[("B", 570.0), ("C", 650.0), ("P", 730.0)];
    let after: Page = &[("B", 490.0), ("C", 570.0), ("P", 650.0), ("Q", 690.0), ("P", 730.0)];
    let pages = |reverse: Page<'static>| [first, last, last, last, reverse, after];
    let out = run_pages(&pages(&[("B", 574.0), ("C", 654.0), ("P", 730.0)]), 4, 6).await.unwrap();
    assert_eq!((labels_of(&out).join(" ").as_str(), &out["ended"]), ("B C P P", &json!("limit")));
    let contrary = pages(&[("B", 595.0), ("C", 675.0), ("P", 755.0)]);
    assert_uncertain(run_pages(&contrary, 4, 6).await, "B C P", 5);
    // Near-identical readings are distinct evidence: 2pt of drift must not erase one.
    let first: Page = &[("B", 610.0), ("C", 690.0), ("P", 768.0)];
    let near: Page = &[("B", 576.0), ("C", 656.0), ("P", 732.0)];
    let nearer: Page = &[("B", 574.0), ("C", 654.0), ("P", 730.0)];
    let result = run_pages(&[first, near, last, nearer, after], 4, 6).await;
    assert_uncertain(result, "B C P", 4);
}

// Real case: Settings on an iPhone with iOS 27. Two barren readings, the end check's
// back and forth, and a settled reread all showed the same rows; one ordinary
// step forward then showed the last rows, never seen before.
fn stuck_short_of_tail() -> (Screen, Vec<Screen>) {
    let stuck = fake_page(&[("C", 100.0), ("D", 200.0)]);
    let next = vec![
        fake_page(&[("B", 100.0), ("C", 200.0)]),
        stuck.clone(),
        // Two barren readings, then the end check's two steps back.
        stuck.clone(),
        stuck.clone(),
        stuck.clone(),
        stuck.clone(),
        // One step forward.
        fake_page(&[("D", 100.0), ("E", 200.0)]),
        fake_page(&[("E", 100.0), ("F", 200.0)]),
    ];
    (fake_page(&[("A", 100.0), ("B", 200.0)]), next)
}

#[tokio::test(start_paused = true)]
async fn end_steps_forward_and_walks_on_while_rows_appear() {
    let (first, next) = stuck_short_of_tail();
    let (labels, ended, scrolls) = read_fake(first, next, 40).await;
    assert_eq!(labels, ["A", "B", "C", "D", "E", "F"]);
    assert_eq!(ended, "end_of_list");
    // 8 inputs, two barren steps, and one step forward showing nothing new.
    assert_eq!(scrolls, 11);
}

#[tokio::test(start_paused = true)]
async fn end_step_forward_stays_within_max_scrolls() {
    let (first, next) = stuck_short_of_tail();
    let (labels, ended, scrolls) = read_fake(first.clone(), next.clone(), 7).await;
    assert_eq!(labels, ["A", "B", "C", "D", "E"]);
    assert_eq!(ended, "max_scrolls");
    assert_eq!(scrolls, 7);
    // Too little budget for the reverse check: it is skipped, the settled
    // viewport is reread, and the forward probe and step that follow show
    // nothing new, which is not proof of the end.
    let (labels, ended, scrolls) = read_fake(first, next, 6).await;
    assert_eq!(labels, ["A", "B", "C", "D"]);
    assert_eq!(ended, "max_scrolls");
    assert_eq!(scrolls, 6);
}

// Real case: a list that rebounds after a stride. The rebound shows the rows
// before the last reading collected from, and the forward probe after the end
// check returns to that reading: its rows were already collected.
#[tokio::test(start_paused = true)]
async fn rebound_then_forward_probe_does_not_collect_rows_twice() {
    let ab = fake_page(&[("A", 100.0), ("B", 200.0)]);
    let bc = fake_page(&[("B", 100.0), ("C", 200.0)]);
    // One step on, the rebound and a barren step, the end check's two steps
    // back, then the forward probe.
    let next = vec![bc.clone(), ab.clone(), ab.clone(), ab.clone(), ab.clone(), bc];
    let (labels, ended, _) = read_fake(ab, next, 40).await;
    assert_eq!(labels, ["A", "B", "C"]);
    assert_eq!(ended, "end_of_list");
}

// Real case: a list whose rows repeat a label. The forward probe adds the
// second row with that label, the movement cannot be worked out and no label
// is new, yet the next screen still holds rows.
#[tokio::test(start_paused = true)]
async fn forward_probe_that_adds_a_row_keeps_reading() {
    let ar = fake_page(&[("A", 100.0), ("R", 200.0)]);
    // Two barren steps, the end check's two steps back, the forward probe,
    // then one more step.
    let next = vec![
        ar.clone(),
        ar.clone(),
        ar.clone(),
        ar.clone(),
        fake_page(&[("R", 100.0), ("R", 200.0)]),
        fake_page(&[("R", 100.0), ("Tail", 200.0)]),
    ];
    let (labels, ended, _) = read_fake(ar, next, 40).await;
    assert_eq!(labels, ["A", "R", "R", "Tail"]);
    assert_eq!(ended, "end_of_list");
}
