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
        Some(d) => new_after_move(prev, now, d),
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
/// same place (2 pt) as one with its identity: a fixed control. Returns
/// which rows of each are paired (`.0`, `.1`) and which are fixed (`.2`, `.3`).
fn pair_rows(prev: &[Row], now: &[Row], d: f64) -> (Vec<bool>, Vec<bool>, Vec<bool>, Vec<bool>) {
    let (mut paired_p, mut paired_n) = (vec![false; prev.len()], vec![false; now.len()]);
    let (mut fixed_p, mut fixed_n) = (vec![false; prev.len()], vec![false; now.len()]);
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

fn new_after_move(prev: &[Row], now: &[Row], d: f64) -> Vec<usize> {
    let (_, paired, _, _) = pair_rows(prev, now, d);
    let mut new: Vec<usize> = (0..now.len()).filter(|&j| !paired[j]).collect();
    // Rows pushed by loading content: a previous row missing from where it
    // should be cancels the nearest "new" row with its identity.
    let lo = now.iter().map(|r| r.y).fold(f64::INFINITY, f64::min) - 3.0;
    let hi = now.iter().map(|r| r.y).fold(f64::NEG_INFINITY, f64::max) + 3.0;
    for p in prev {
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
    /// Cannot be lined up and shows rows never seen.
    Uncertain,
}

/// Only rows beyond the far edge of `before` (+3 pt) count as new. Fixed
/// controls (rows left over once the block move has paired rows one to one,
/// at the same place as a leftover row with their identity) are neither part
/// of the far edge nor displaced by the move.
pub fn end_check(before: &[Row], after: &[Row], down: bool) -> EndCheck {
    let lu = line_up(before, after);
    let d = lu.moved.or(lu.still.then_some(0.0));
    match d {
        Some(d) => {
            // With no block move (still) there is nothing to tell fixed from moving.
            let (fixed_b, fixed_a) = match lu.moved {
                Some(d) => {
                    let (_, _, b, a) = pair_rows(before, after, d);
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

    #[test]
    fn scripting_t42_block_move() {
        let prev = rows(&[("a", 100.0), ("b", 180.0), ("c", 260.0), ("d", 340.0)]);
        let now = rows(&[("c", 100.0), ("d", 180.0), ("e", 260.0), ("f", 340.0)]);
        let lu = line_up(&prev, &now);
        assert_eq!(lu.moved, Some(160.0));
        assert_eq!(new_of(&now, &lu), [("e", 260.0), ("f", 340.0)]);
    }

    #[test]
    fn scripting_t43_pinned_rows() {
        let prev = rows(&[("합계", 60.0), ("a", 100.0), ("b", 180.0), ("받아쓰기", 860.0)]);
        let now = rows(&[("합계", 60.0), ("b", 100.0), ("c", 180.0), ("받아쓰기", 860.0)]);
        let lu = line_up(&prev, &now);
        assert_eq!(new_of(&now, &lu), [("c", 180.0)]);
    }

    #[test]
    fn scripting_t44_identical_rows() {
        let prev = rows(&[("커피", 100.0), ("커피", 180.0), ("빵", 260.0)]);
        let now = rows(&[("커피", 100.0), ("빵", 180.0), ("커피", 260.0), ("우유", 340.0)]);
        let lu = line_up(&prev, &now);
        assert_eq!(new_of(&now, &lu), [("커피", 260.0), ("우유", 340.0)]);
    }

    #[test]
    fn scripting_t45_pushed_by_loading() {
        let prev = rows(&[("a", 400.0), ("b", 465.0), ("c", 530.0), ("d", 595.0), ("L", 660.0)]);
        let now = rows(&[("a", 130.0), ("b", 195.0), ("c", 260.0), ("d", 325.0), ("L", 430.0), ("next", 495.0)]);
        let lu = line_up(&prev, &now);
        assert_eq!(lu.moved, Some(270.0));
        assert_eq!(new_of(&now, &lu), [("next", 495.0)]);
    }

    #[test]
    fn scripting_t46_not_a_block() {
        let prev = rows(&[("a", 94.0), ("b", 143.0), ("c", 193.0), ("d", 242.0), ("e", 326.0)]);
        let now = rows(&[("a", 114.0), ("b", 173.0), ("c", 238.0), ("d", 302.0), ("e", 406.0)]);
        let lu = line_up(&prev, &now);
        assert_eq!(lu.moved, None);
        assert!(lu.new.is_empty());
        let now2 = rows(&[("b", 173.0), ("c", 238.0), ("d", 302.0), ("e", 406.0), ("f", 470.0)]);
        let lu2 = line_up(&prev, &now2);
        assert_eq!(lu2.moved, None);
        assert_eq!(new_of(&now2, &lu2), [("f", 470.0)]);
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
        // Same label scrolls in one step short of the pinned button: one P is new
        // (the moved P pairs first, so the one left at 730 is the new row).
        let before = rows(&[("B", 570.0), ("C", 650.0), ("P", 730.0)]);
        let after = rows(&[("C", 570.0), ("P", 650.0), ("P", 730.0)]);
        assert_eq!(end_check(&before, &after, true), EndCheck::New(vec![2]));
        // Equal labels that both genuinely move are not pinned.
        let before = rows(&[("B", 570.0), ("P", 650.0), ("P", 730.0)]);
        let after = rows(&[("B", 490.0), ("P", 570.0), ("P", 650.0), ("Q", 730.0)]);
        assert_eq!(end_check(&before, &after, true), EndCheck::New(vec![3]));
    }

    // Real case: a list whose last rows share a label with the row above them, ending
    // where a fixed control used to sit: the old row moved up and a new row with its
    // label took its place.
    #[test]
    fn end_check_pairs_moved_rows_before_fixed_controls() {
        let before = rows(&[("A", 100.0), ("B", 200.0), ("R", 300.0)]);
        let after = rows(&[("B", 100.0), ("R", 200.0), ("R", 300.0)]);
        assert_eq!(end_check(&before, &after, true), EndCheck::New(vec![2]));
        let lu = line_up(&before, &after);
        assert_eq!(new_of(&after, &lu), [("R", 300.0)]);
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
