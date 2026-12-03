//! The pure parts of reading a list (scripting.md §6.3): lining up two
//! readings, the stride, the end check and the heading numbers.

use std::collections::HashMap;

/// One row on a reading: who it is and where its top is.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub ident: String,
    pub y: f64,
}

impl Row {
    pub fn new(ident: impl Into<String>, y: f64) -> Row {
        Row { ident: ident.into(), y }
    }
}

/// How a reading lines up with the one before it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LineUp {
    /// The distance the list moved as one block (previous y − new y).
    pub moved: Option<f64>,
    /// Rows found once in both readings, and none of them moved more than 2 pt.
    pub still: bool,
    /// Some identity is on both readings.
    pub shared: bool,
    /// Indexes (into the new reading) of rows not seen before.
    pub new: Vec<usize>,
}

fn counts(rows: &[Row]) -> HashMap<&str, usize> {
    let mut m = HashMap::new();
    for r in rows {
        *m.entry(r.ident.as_str()).or_insert(0) += 1;
    }
    m
}

/// The block distance among movements: the one with the most others within
/// 3 pt, accepted when at least two thirds are within 3 pt of it.
fn block(movements: &[f64]) -> Option<f64> {
    let near = |d: f64| movements.iter().filter(|m| (*m - d).abs() <= 3.0).count();
    let mut best: Option<(f64, usize)> = None;
    for &m in movements {
        let n = near(m);
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((m, n));
        }
    }
    let (d, n) = best?;
    (n * 3 >= movements.len() * 2).then_some(d)
}

/// Line up `now` against `prev`.
pub fn line_up(prev: &[Row], now: &[Row]) -> LineUp {
    line_up_pinned(prev, now, &[])
}

/// `line_up`, the rows of `prev` at `pinned` being known fixed controls
/// (see `settle`).
pub(super) fn line_up_pinned(prev: &[Row], now: &[Row], pinned: &[usize]) -> LineUp {
    let (cp, cn) = (counts(prev), counts(now));
    let mut unique = Vec::new();
    for r in now {
        if cn.get(r.ident.as_str()) == Some(&1) && cp.get(r.ident.as_str()) == Some(&1) {
            let p = prev.iter().find(|p| p.ident == r.ident).expect("counted");
            unique.push(p.y - r.y);
        }
    }
    let big: Vec<f64> = unique.iter().copied().filter(|m| m.abs() > 2.0).collect();
    let moved = block(&big);
    let still = !unique.is_empty() && big.is_empty();
    let shared = now.iter().any(|r| cp.contains_key(r.ident.as_str()));
    let new = match moved {
        Some(d) => new_after_move(prev, now, d, pinned),
        None => {
            let mut new = Vec::new();
            let mut seen: HashMap<&str, usize> = HashMap::new();
            for (j, r) in now.iter().enumerate() {
                let k = seen.entry(r.ident.as_str()).or_insert(0);
                *k += 1;
                let before = cp.get(r.ident.as_str()).copied().unwrap_or(0);
                let total = cn[r.ident.as_str()];
                // The last (total − before) rows with this identity are new.
                if total > before && *k > before {
                    new.push(j);
                }
            }
            new
        }
    };
    LineUp { moved, still, shared, new }
}

/// Rows of `prev` and `now` paired one to one, the list having moved by `d`:
/// first rows the move explains (3 pt), then, among the rest, a row at the
/// same place (2 pt) as one with its identity: a fixed control. Rows of
/// `prev` at `pinned`, known to be fixed controls, pair at their place before
/// anything else. Returns which rows of each are paired (`.0`, `.1`) and
/// which are fixed (`.2`, `.3`).
fn pair_rows(prev: &[Row], now: &[Row], d: f64, pinned: &[usize]) -> (Vec<bool>, Vec<bool>, Vec<bool>, Vec<bool>) {
    let (mut paired_p, mut paired_n) = (vec![false; prev.len()], vec![false; now.len()]);
    let (mut fixed_p, mut fixed_n) = (vec![false; prev.len()], vec![false; now.len()]);
    for &i in pinned {
        let hit = (0..now.len())
            .find(|&j| !paired_n[j] && now[j].ident == prev[i].ident && (prev[i].y - now[j].y).abs() <= 2.0);
        if let Some(j) = hit {
            (paired_p[i], paired_n[j]) = (true, true);
            (fixed_p[i], fixed_n[j]) = (true, true);
        }
    }
    for (shift, tol, fixed) in [(d, 3.0, false), (0.0, 2.0, true)] {
        for (j, r) in now.iter().enumerate() {
            if paired_n[j] {
                continue;
            }
            let hit = (0..prev.len())
                .find(|&i| !paired_p[i] && prev[i].ident == r.ident && (prev[i].y - (r.y + shift)).abs() <= tol);
            if let Some(i) = hit {
                (paired_p[i], paired_n[j]) = (true, true);
                (fixed_p[i], fixed_n[j]) = (fixed, fixed);
            }
        }
    }
    (paired_p, paired_n, fixed_p, fixed_n)
}

fn new_after_move(prev: &[Row], now: &[Row], d: f64, pinned: &[usize]) -> Vec<usize> {
    let (_, paired, _, _) = pair_rows(prev, now, d, pinned);
    let mut new: Vec<usize> = (0..now.len()).filter(|&j| !paired[j]).collect();
    // Rows pushed by loading content: a previous row missing from where it
    // should be cancels the nearest "new" row with its identity. A known
    // fixed control was never going to move.
    let lo = now.iter().map(|r| r.y).fold(f64::INFINITY, f64::min) - 3.0;
    let hi = now.iter().map(|r| r.y).fold(f64::NEG_INFINITY, f64::max) + 3.0;
    for (i, p) in prev.iter().enumerate() {
        if pinned.contains(&i) {
            continue;
        }
        let expected = p.y - d;
        if expected < lo || expected > hi {
            continue;
        }
        if now.iter().any(|r| r.ident == p.ident && (r.y - expected).abs() <= 3.0) {
            continue;
        }
        let nearest = new
            .iter()
            .enumerate()
            .filter(|(_, j)| now[**j].ident == p.ident)
            .min_by(|a, b| (now[*a.1].y - expected).abs().total_cmp(&(now[*b.1].y - expected).abs()))
            .map(|(i, _)| i);
        if let Some(i) = nearest {
            new.remove(i);
        }
    }
    new
}

/// Rows of `prev` that `prev` and `now` alone cannot place: the block move
/// pairs each with a moved row of its identity, yet a leftover row with that
/// identity sits where it was, as a fixed control would. Either the row moved
/// and the leftover is new, or the row is fixed and the moved one is new.
fn clashes(prev: &[Row], now: &[Row]) -> Vec<usize> {
    // A clash takes two rows of `now` with one identity.
    if counts(now).values().all(|&n| n < 2) {
        return Vec::new();
    }
    let Some(d) = line_up(prev, now).moved else {
        return Vec::new();
    };
    let (paired_p, paired_n, fixed_p, _) = pair_rows(prev, now, d, &[]);
    (0..prev.len())
        .filter(|&i| paired_p[i] && !fixed_p[i])
        .filter(|&i| {
            now.iter()
                .enumerate()
                .any(|(j, r)| !paired_n[j] && r.ident == prev[i].ident && (r.y - prev[i].y).abs() <= 2.0)
        })
        .collect()
}

/// What `other`, a reading taken across a different movement, says of
/// `before[i]`: `Some(true)` it stayed in place while the other rows moved
/// as a block, `Some(false)` it moved with them, `None` it cannot tell (no
/// block move of the other rows, one too small to tell staying from moving,
/// a row with its identity at both places or at neither).
fn pinned_by(before: &[Row], other: &[Row], i: usize) -> Option<bool> {
    let (id, y) = (before[i].ident.as_str(), before[i].y);
    let rest = |rows: &[Row]| rows.iter().filter(|r| r.ident != id).cloned().collect::<Vec<_>>();
    let d = line_up(&rest(before), &rest(other)).moved?;
    // Staying is within 2 pt, moving within 3 pt: the two must not overlap.
    if d.abs() <= 5.0 {
        return None;
    }
    let at = |rows: &[Row], skip: Option<usize>, place: f64, tol: f64| {
        rows.iter().enumerate().any(|(k, r)| Some(k) != skip && r.ident == id && (r.y - place).abs() <= tol)
    };
    // Another row with this identity could account for what is seen.
    let stayed = at(other, None, y, 2.0) && !at(before, Some(i), y + d, 3.0);
    let shifted = at(other, None, y - d, 3.0) && !at(before, Some(i), y - d, 2.0);
    match (stayed, shifted) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// The clashing rows of `prev` (see `clashes`) that the independent readings
/// `others` show to be fixed controls. `None` when some clash is decided by
/// none of them, or they disagree.
pub(super) fn settle(prev: &[Row], now: &[Row], others: &[Vec<Row>]) -> Option<Vec<usize>> {
    let mut pinned = Vec::new();
    for i in clashes(prev, now) {
        let mut verdict = None;
        for o in others {
            match (verdict, pinned_by(prev, o, i)) {
                (Some(a), Some(b)) if a != b => return None,
                (None, v) => verdict = v,
                _ => {}
            }
        }
        if verdict? {
            pinned.push(i);
        }
    }
    Some(pinned)
}

/// What the next drag is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stride {
    /// A stride drag of this many points.
    Travel(f64),
    /// One fixed scroll step (§4.6).
    Fixed,
}

/// The next stride: the second-to-last row (going down) lands at the
/// highest y any row was seen at + 8 pt; going up, the second row lands at
/// the lowest − 8 pt. `edge` is that highest (down) or lowest (up) y.
pub fn stride(ys: &[f64], edge: f64, lag: f64, height: f64, down: bool) -> Stride {
    if ys.len() < 3 {
        return Stride::Fixed;
    }
    let mut sorted = ys.to_vec();
    sorted.sort_by(f64::total_cmp);
    let travel = if down { sorted[sorted.len() - 2] - (edge + 8.0) + lag } else { (edge - 8.0) - sorted[1] + lag };
    let travel = travel.min(0.72 * height);
    if travel < 120.0 { Stride::Fixed } else { Stride::Travel(travel) }
}

/// Lag after a stride: finger travel − list movement, clamped 0..200.
pub fn next_lag(travel: f64, moved: f64, down: bool) -> f64 {
    let list = if down { moved } else { -moved };
    (travel - list).clamp(0.0, 200.0)
}

/// The first lag.
pub const FIRST_LAG: f64 = 40.0;

/// Where a stride drag starts, as a share of the screen height. Lower starts
/// (0.88 on an iPhone with iOS 27) land in the band above Settings' bottom
/// search field, where a drag does not move the list.
const STRIDE_START: f64 = 0.82;

/// A stride drag on a `w`×`h` screen: from, to, duration.
pub fn stride_drag(travel: f64, w: f64, h: f64, down: bool) -> ((f64, f64), (f64, f64), u64) {
    let (a, b) = ((w / 2.0, STRIDE_START * h), (w / 2.0, STRIDE_START * h - travel));
    let ms = (350.0 + 0.6 * travel).round() as u64;
    if down { (a, b, ms) } else { (b, a, ms) }
}

/// The end check's verdict on the reading after one step back and forth.
#[derive(Debug, Clone, PartialEq)]
pub enum EndCheck {
    /// Indexes of rows past the far edge of the last reading before the check.
    New(Vec<usize>),
    /// Cannot be lined up and shows rows never seen, or a row could be a
    /// fixed control or a moved row and `others` do not tell which.
    Uncertain,
}

/// The end check with no other readings to witness which rows are fixed:
/// conservatively, a row that could be a fixed control or a moved row (see
/// `clashes`) makes the verdict `Uncertain`. Otherwise only rows beyond the
/// far edge of `before` (+3 pt) count as new.
pub fn end_check(before: &[Row], after: &[Row], down: bool) -> EndCheck {
    end_check_with_readings(before, after, down, &[])
}

/// Only rows beyond the far edge of `before` (+3 pt) count as new. Fixed
/// controls (rows left over once the block move has paired rows one to one,
/// at the same place as a leftover row with their identity) are neither part
/// of the far edge nor displaced by the move. A row of `before` that could be
/// either (see `clashes`) is placed by `others`, readings across a different
/// movement (the reverse step's).
pub(super) fn end_check_with_readings(before: &[Row], after: &[Row], down: bool, others: &[Vec<Row>]) -> EndCheck {
    let Some(pinned) = settle(before, after, others) else {
        return EndCheck::Uncertain;
    };
    let lu = line_up_pinned(before, after, &pinned);
    let d = lu.moved.or(lu.still.then_some(0.0));
    match d {
        Some(d) => {
            // With no block move (still) there is nothing to tell fixed from moving.
            let (fixed_b, fixed_a) = match lu.moved {
                Some(d) => {
                    let (_, _, b, a) = pair_rows(before, after, d, &pinned);
                    (b, a)
                }
                None => (vec![false; before.len()], vec![false; after.len()]),
            };
            let ys = before.iter().enumerate().filter(|(i, _)| !fixed_b[*i]).map(|(_, p)| p.y);
            let new = if down {
                let far = ys.fold(f64::NEG_INFINITY, f64::max);
                after.iter().enumerate().filter(|(j, r)| !fixed_a[*j] && r.y + d > far + 3.0).map(|(j, _)| j).collect()
            } else {
                let far = ys.fold(f64::INFINITY, f64::min);
                after.iter().enumerate().filter(|(j, r)| !fixed_a[*j] && r.y + d < far - 3.0).map(|(j, _)| j).collect()
            };
            EndCheck::New(new)
        }
        None => {
            let known = counts(before);
            if after.iter().any(|r| !known.contains_key(r.ident.as_str())) {
                EndCheck::Uncertain
            } else {
                EndCheck::New(Vec::new())
            }
        }
    }
}

/// A heading's number: its trimmed text as a whole number.
pub fn heading_number(text: &str) -> Option<i64> {
    text.trim().parse().ok()
}

/// The heading above `y` among `(y, text)` headings: the lowest one above it.
pub fn heading_above(headings: &[(f64, Option<String>)], y: f64) -> Option<Option<String>> {
    headings.iter().filter(|(hy, _)| *hy < y).max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, t)| t.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(spec: &[(&str, f64)]) -> Vec<Row> {
        spec.iter().map(|(i, y)| Row::new(*i, *y)).collect()
    }

    fn new_of<'a>(now: &'a [Row], lu: &LineUp) -> Vec<(&'a str, f64)> {
        lu.new.iter().map(|j| (now[*j].ident.as_str(), now[*j].y)).collect()
    }

    /// A model list: content row `k` ("song k") has its top at
    /// `40 + 64k − offset`; the viewport shows tops within `lo..=hi`.
    fn viewport(offset: f64, lo: f64, hi: f64) -> Vec<Row> {
        (0..60)
            .map(|k| Row::new(format!("song {k}"), 40.0 + 64.0 * k as f64 - offset))
            .filter(|r| (lo..=hi).contains(&r.y))
            .collect()
    }

    fn idents_not_in(now: &[Row], prev: &[Row]) -> Vec<usize> {
        (0..now.len()).filter(|&j| !prev.iter().any(|p| p.ident == now[j].ident)).collect()
    }

    #[test]
    fn scripting_t42_block_move() {
        // Every pairing of a start position and a translation, either way:
        // the block move is the translation and exactly the rows entering
        // the viewport are new.
        for start in [960.0, 1210.0, 1500.0] {
            for d in [130.0, 257.0, 411.0, 598.0, -130.0, -257.0, -411.0, -598.0] {
                let prev = viewport(start, 0.0, 780.0);
                let now = viewport(start + d, 0.0, 780.0);
                let lu = line_up(&prev, &now);
                assert_eq!(lu.moved, Some(d), "start {start} d {d}");
                assert!(lu.shared && !lu.still);
                let entering = idents_not_in(&now, &prev);
                assert!(!entering.is_empty());
                assert_eq!(lu.new, entering, "start {start} d {d}");
                // Rows entering sit on the side the list moved from.
                for j in &lu.new {
                    let y = now[*j].y;
                    assert!(prev.iter().all(|p| if d > 0.0 { y > p.y - d - 3.0 } else { y < p.y - d + 3.0 }));
                }
            }
        }
    }

    #[test]
    fn scripting_t43_pinned_rows() {
        // A navigation title above and a tab-bar toolbar below never move;
        // the content between them translates.
        let chrome = |mut rows: Vec<Row>| {
            rows.insert(0, Row::new("Library", 12.0));
            rows.push(Row::new("Edit", 808.0));
            rows
        };
        for start in [700.0, 1111.0] {
            for d in [192.0, 333.0, -192.0, -333.0] {
                let prev = chrome(viewport(start, 70.0, 760.0));
                let now = chrome(viewport(start + d, 70.0, 760.0));
                let lu = line_up(&prev, &now);
                assert_eq!(lu.moved, Some(d), "start {start} d {d}");
                let names: Vec<&str> = lu.new.iter().map(|j| now[*j].ident.as_str()).collect();
                assert!(!names.is_empty());
                assert!(names.iter().all(|n| n.starts_with("song ")), "{names:?}");
                assert_eq!(lu.new, idents_not_in(&now, &prev));
                // Nothing to settle: the chrome has one copy of each label.
                assert!(clashes(&prev, &now).is_empty());
            }
        }
    }

    #[test]
    fn scripting_t44_identical_rows() {
        // Real case: a departures board lists the same route and destination several times;
        // scrolling must report later departures without re-reporting those already seen.
        let departures = [
            ("Bus 4 Harbour", 40u32),
            ("Tram 2 Museum", 56),
            ("Bus 4 Harbour", 40),
            ("Ferry Quay", 48),
            ("Night 9 Depot", 64),
            ("Tram 2 Museum", 56),
            ("Bus 4 Harbour", 40),
            ("Rail Airport", 52),
            ("Tram 2 Museum", 56),
            ("Bus 4 Harbour", 40),
        ];
        let window = |scroll: u32| {
            let mut top = 0;
            let mut ids = Vec::new();
            let mut rows = Vec::new();
            for (id, &(label, height)) in departures.iter().enumerate() {
                if top >= scroll && top < scroll + 360 {
                    ids.push(id);
                    rows.push(Row::new(label, f64::from(top - scroll)));
                }
                top += height;
            }
            (ids, rows)
        };
        let (old_ids, before) = window(0);
        let (now_ids, now) = window(96);

        let lu = line_up(&before, &now);

        let expected: Vec<usize> = (0..now_ids.len()).filter(|&i| !old_ids.contains(&now_ids[i])).collect();
        assert_eq!(lu.moved, Some(96.0));
        assert_eq!(lu.new, expected);
        let unseen: Vec<usize> = lu.new.iter().map(|&i| now_ids[i]).collect();
        assert_eq!(unseen, vec![8, 9]);
    }

    #[test]
    fn scripting_t45_pushed_by_loading() {
        // Real case: a delivery timeline scrolls while a proof-of-delivery photo finishes
        // loading, pushing the following receipt farther than the rows above the photo.
        let events = [
            ("Order placed", 50i32),
            ("Payment cleared", 50),
            ("Parcel packed", 50),
            ("Left warehouse", 50),
            ("Delivery photo", 60),
            ("Signed receipt", 40),
            ("Courier rating", 50),
        ];
        let window = |scroll: i32, photo_growth: i32| {
            let mut top = 0;
            let mut rows = Vec::new();
            for &(label, height) in &events {
                let y = top - scroll;
                if (0..300).contains(&y) {
                    rows.push(Row::new(label, f64::from(y)));
                }
                top += height;
                if label == "Delivery photo" {
                    top += photo_growth;
                }
            }
            rows
        };
        let before = window(0, 0);
        let now = window(80, 30);

        let lu = line_up(&before, &now);

        assert_eq!(lu.moved, Some(80.0));
        assert_eq!(new_of(&now, &lu), vec![("Courier rating", 250.0)]);
    }

    #[test]
    fn scripting_t46_not_a_block() {
        // Rows each shifted their own way (a reading mid-animation): with no
        // two thirds of the movements within 3 pt of one another there is no
        // block move, yet a row with an identity never seen is still new.
        let spreads: [&[f64]; 4] = [
            &[35.0, 72.0, 118.0, 160.0],
            &[-28.0, 22.0, 61.0, 95.0, 140.0],
            &[90.0, 90.0, 90.0, 15.0, 150.0, 210.0],
            &[50.0, 51.0, 120.0, 175.0],
        ];
        for spread in spreads {
            let prev: Vec<Row> = spread
                .iter()
                .enumerate()
                .map(|(k, _)| Row::new(format!("mail {k}"), 150.0 + 90.0 * k as f64))
                .collect();
            let mut now: Vec<Row> = prev.iter().zip(spread).map(|(p, m)| Row::new(p.ident.clone(), p.y - m)).collect();
            now.push(Row::new("mail new", 760.0));
            now.sort_by(|a, b| a.y.total_cmp(&b.y));
            let lu = line_up(&prev, &now);
            assert_eq!(lu.moved, None, "{spread:?}");
            assert!(!lu.still && lu.shared);
            let names: Vec<&str> = lu.new.iter().map(|j| now[*j].ident.as_str()).collect();
            assert_eq!(names, ["mail new"], "{spread:?}");
            assert!(clashes(&prev, &now).is_empty());
        }
    }

    #[test]
    fn scripting_t47_nothing_in_common() {
        let prev = rows(&[("a", 100.0), ("b", 200.0)]);
        let now = rows(&[("x", 100.0), ("y", 200.0), ("z", 300.0)]);
        let lu = line_up(&prev, &now);
        assert!(!lu.shared);
        assert_eq!(lu.new, [0, 1, 2]);
    }

    #[test]
    fn scripting_t48_stride() {
        let first = [500.0, 565.0, 630.0, 695.0, 760.0, 825.0];
        assert_eq!(stride(&first, 500.0, FIRST_LAG, 932.0, true), Stride::Travel(292.0));
        let prev: Vec<Row> = first.iter().enumerate().map(|(i, y)| Row::new(format!("r{i}"), *y)).collect();
        let next: Vec<Row> = (0..6).map(|i| Row::new(format!("r{}", i + 4), 528.0 + 65.0 * i as f64)).collect();
        // r4 and r5 moved 232.
        let lu = line_up(&prev, &next);
        assert_eq!(lu.moved, Some(232.0));
        let lag = next_lag(292.0, 232.0, true);
        assert_eq!(lag, 60.0);
        let ys: Vec<f64> = next.iter().map(|r| r.y).collect();
        assert_eq!(stride(&ys, 500.0, lag, 932.0, true), Stride::Travel(788.0 - 508.0 + 60.0));
        assert_eq!(stride(&[100.0, 800.0, 900.0], 100.0, FIRST_LAG, 932.0, true), Stride::Travel(0.72 * 932.0));
        assert_eq!(stride(&[800.0, 900.0], 100.0, FIRST_LAG, 932.0, true), Stride::Fixed);
        assert_eq!(stride(&[100.0, 150.0, 200.0], 100.0, FIRST_LAG, 932.0, true), Stride::Fixed);
        assert_eq!(next_lag(100.0, -300.0, true), 200.0);
        assert_eq!(next_lag(100.0, 300.0, true), 0.0);
        let (a, b, ms) = stride_drag(292.0, 430.0, 932.0, true);
        assert_eq!((a.0, a.1, b.1, ms), (215.0, 0.82 * 932.0, 0.82 * 932.0 - 292.0, 525));
    }

    #[test]
    fn scripting_t52_end_check() {
        let before: Vec<Row> = (0..8).map(|i| Row::new(format!("g{i}"), 100.0 + 100.0 * i as f64)).collect();
        // Settings › General at the end: the forward reading lands 104 pt back.
        let back: Vec<Row> = before.iter().map(|r| Row::new(r.ident.clone(), r.y + 104.0)).collect();
        assert_eq!(end_check(&before, &back, true), EndCheck::New(vec![]));
        // A list that moves on: exactly the four rows past the old last row.
        let mut on: Vec<Row> = (4..8).map(|i| Row::new(format!("g{i}"), 100.0 + 100.0 * (i - 4) as f64)).collect();
        on.extend((0..4).map(|i| Row::new(format!("n{i}"), 500.0 + 100.0 * i as f64)));
        match end_check(&before, &on, true) {
            EndCheck::New(idx) => assert_eq!(idx, [4, 5, 6, 7]),
            other => panic!("{other:?}"),
        }
        // A smeared reading: no block, and rows never seen.
        let smeared = rows(&[("g1", 90.0), ("g2", 230.0), ("g3", 260.0), ("x", 500.0)]);
        assert_eq!(end_check(&before, &smeared, true), EndCheck::Uncertain);
        // Back where it was, nothing new.
        assert_eq!(end_check(&before, &before, true), EndCheck::New(vec![]));
    }

    #[test]
    fn end_check_ignores_pinned_bottom_row_down() {
        // P is a toolbar button pinned at 730; B, C and X are scrolling rows.
        let before = rows(&[("B", 160.0), ("C", 240.0), ("P", 730.0)]);
        let after = rows(&[("C", 160.0), ("X", 240.0), ("P", 730.0)]);
        assert_eq!(end_check(&before, &after, true), EndCheck::New(vec![1]));
    }

    #[test]
    fn end_check_ignores_pinned_top_row_up() {
        let before = rows(&[("H", 60.0), ("B", 160.0), ("C", 240.0)]);
        let after = rows(&[("H", 60.0), ("Z", 160.0), ("B", 240.0)]);
        assert_eq!(end_check(&before, &after, false), EndCheck::New(vec![1]));
        // A pinned bottom row does not disturb the upward check either.
        let before = rows(&[("B", 400.0), ("C", 480.0), ("P", 730.0)]);
        let after = rows(&[("Z", 400.0), ("B", 480.0), ("P", 730.0)]);
        assert_eq!(end_check(&before, &after, false), EndCheck::New(vec![0]));
    }

    #[test]
    fn end_check_keeps_repeated_label_of_a_scrolling_row() {
        // A scrolling row labelled like the pinned button is still new.
        let before = rows(&[("B", 160.0), ("C", 240.0), ("P", 730.0)]);
        let after = rows(&[("C", 160.0), ("P", 240.0), ("P", 730.0)]);
        assert_eq!(end_check(&before, &after, true), EndCheck::New(vec![1]));
        // Same label scrolls in one step short of P: two readings alone cannot
        // place P. The reverse step showed P moving with the list, so the
        // moved P pairs and the one left at 730 is the new row.
        let before = rows(&[("B", 570.0), ("C", 650.0), ("P", 730.0)]);
        let after = rows(&[("C", 570.0), ("P", 650.0), ("P", 730.0)]);
        assert_eq!(clashes(&before, &after), [2]);
        let reverse = rows(&[("B", 610.0), ("C", 690.0), ("P", 770.0)]);
        assert_eq!(end_check_with_readings(&before, &after, true, &[reverse]), EndCheck::New(vec![2]));
        // Equal labels that both genuinely move are not pinned.
        let before = rows(&[("B", 570.0), ("P", 650.0), ("P", 730.0)]);
        let after = rows(&[("B", 490.0), ("P", 570.0), ("P", 650.0), ("Q", 730.0)]);
        assert!(clashes(&before, &after).is_empty());
        assert_eq!(end_check(&before, &after, true), EndCheck::New(vec![3]));
    }

    // Real case: a list whose last rows share a label with the row above them, ending
    // where a fixed control used to sit: the old row moved up and a new row with its
    // label took its place.
    #[test]
    fn end_check_pairs_moved_rows_before_fixed_controls() {
        let before = rows(&[("A", 100.0), ("B", 200.0), ("R", 300.0)]);
        let after = rows(&[("B", 100.0), ("R", 200.0), ("R", 300.0)]);
        // The reverse step moved every row, R included, 30 pt down.
        let reverse = rows(&[("A", 130.0), ("B", 230.0), ("R", 330.0)]);
        assert_eq!(end_check_with_readings(&before, &after, true, &[reverse]), EndCheck::New(vec![2]));
        let lu = line_up(&before, &after);
        assert_eq!(new_of(&after, &lu), [("R", 300.0)]);
    }

    // Real case: B, C and P at the bottom; the end check's forward reading shows
    // P both where it was and one block move up, with Q between. The reverse
    // step's reading, across a different movement, decides which P is new.
    #[test]
    fn end_check_settles_a_clash_by_the_reverse_reading() {
        let before = rows(&[("B", 570.0), ("C", 650.0), ("P", 730.0)]);
        let after = rows(&[("B", 490.0), ("C", 570.0), ("P", 650.0), ("Q", 690.0), ("P", 730.0)]);
        assert_eq!(clashes(&before, &after), [2]);
        // Pinned: the others shifted +25, P stayed, no P where it would have moved.
        let stayed = rows(&[("B", 595.0), ("C", 675.0), ("P", 730.0)]);
        assert_eq!(pinned_by(&before, &stayed, 2), Some(true));
        assert_eq!(
            end_check_with_readings(&before, &after, true, std::slice::from_ref(&stayed)),
            EndCheck::New(vec![2, 3])
        );
        assert_eq!(new_of(&after, &line_up_pinned(&before, &after, &[2])), [("P", 650.0), ("Q", 690.0)]);
        // Moving: P shifted with the others.
        let shifted = rows(&[("B", 595.0), ("C", 675.0), ("P", 755.0)]);
        assert_eq!(pinned_by(&before, &shifted, 2), Some(false));
        assert_eq!(
            end_check_with_readings(&before, &after, true, std::slice::from_ref(&shifted)),
            EndCheck::New(vec![3, 4])
        );
        // Nothing decides: no reading, a static reread, the same ambiguity
        // again, P at neither place, or readings that disagree.
        let both = rows(&[("B", 595.0), ("C", 675.0), ("P", 730.0), ("P", 755.0)]);
        let gone = rows(&[("B", 595.0), ("C", 675.0)]);
        let tiny = rows(&[("B", 574.0), ("C", 654.0), ("P", 730.0)]);
        assert_eq!(end_check(&before, &after, true), EndCheck::Uncertain);
        for others in [vec![before.clone()], vec![after.clone()], vec![both], vec![gone], vec![tiny]] {
            assert_eq!(end_check_with_readings(&before, &after, true, &others), EndCheck::Uncertain, "{others:?}");
        }
        assert_eq!(end_check_with_readings(&before, &after, true, &[stayed.clone(), shifted]), EndCheck::Uncertain);
        // An undecided reading does not outvote a deciding one.
        assert_eq!(
            end_check_with_readings(&before, &after, true, &[before.clone(), stayed]),
            EndCheck::New(vec![2, 3])
        );
    }

    #[test]
    fn end_check_settles_a_clash_going_up() {
        // The mirror: P at the top, the list moving down 80 going up.
        let before = rows(&[("P", 100.0), ("C", 180.0), ("B", 260.0)]);
        let after = rows(&[("P", 100.0), ("Q", 140.0), ("P", 180.0), ("C", 260.0), ("B", 340.0)]);
        assert_eq!(clashes(&before, &after), [0]);
        let stayed = rows(&[("P", 100.0), ("C", 155.0), ("B", 235.0)]);
        assert_eq!(end_check_with_readings(&before, &after, false, &[stayed]), EndCheck::New(vec![1, 2]));
        let shifted = rows(&[("P", 75.0), ("C", 155.0), ("B", 235.0)]);
        assert_eq!(end_check_with_readings(&before, &after, false, &[shifted]), EndCheck::New(vec![0, 1]));
        assert_eq!(end_check(&before, &after, false), EndCheck::Uncertain);
    }

    #[test]
    fn end_check_pinned_tolerance_and_degenerate_frames() {
        // Pinned row drifting 2 pt is still pinned.
        let before = rows(&[("B", 160.0), ("C", 240.0), ("P", 730.0)]);
        let after = rows(&[("C", 160.0), ("X", 240.0), ("P", 732.0)]);
        assert_eq!(end_check(&before, &after, true), EndCheck::New(vec![1]));
        // Still: nothing new.
        assert_eq!(end_check(&before, &before, true), EndCheck::New(vec![]));
        assert_eq!(end_check(&before, &before, false), EndCheck::New(vec![]));
        // Empty frames.
        assert_eq!(end_check(&[], &[], true), EndCheck::New(vec![]));
        assert_eq!(end_check(&before, &[], false), EndCheck::New(vec![]));
        assert_eq!(end_check(&[], &before, true), EndCheck::Uncertain);
    }

    #[test]
    fn scripting_t49_headings() {
        let hs = vec![(100.0, Some("11".to_string())), (300.0, Some("9".to_string()))];
        assert_eq!(heading_above(&hs, 50.0), None);
        assert_eq!(heading_above(&hs, 150.0), Some(Some("11".into())));
        assert_eq!(heading_above(&hs, 350.0), Some(Some("9".into())));
        assert_eq!(heading_number(" 4 "), Some(4));
        assert_eq!(heading_number("4일"), None);
    }
}
