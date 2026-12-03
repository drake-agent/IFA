//! read_list (scripting.md §6.3): read every row of a list that is longer
//! than the screen, dragging it a stride at a time and lining up each new
//! reading with the one before.

pub mod lineup;

use std::collections::{HashMap, HashSet};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::ctx::Ctx;
use crate::geometry::{SCROLL_STEP_MS, check_screen, scroll_step};
use crate::i18n::t;
use crate::model::link::{Fresh, Reading};
use crate::model::tree::{Element, Screen};
use crate::reply::Fields;
use crate::reply::{Fail, Outcome, Res};
use crate::selector::{Selector, inside, take_regex, take_text};
use lineup::{
    EndCheck, FIRST_LAG, LineUp, Row, Stride, end_check_with_readings, heading_above, heading_number, line_up,
    line_up_pinned, next_lag, same_view, settle, stride, stride_drag,
};

/// The exact message when the end check cannot line up.
pub const UNCERTAIN: &str =
    "at the end of the list, the screen could not be lined up with what was read; rows may be missing or repeated";

/// The message when no reading tells a fixed control from a scrolling row
/// with its identity.
pub const FIXED_OR_MOVED: &str = "a row could be a fixed control or a scrolling row with the same identity, and no reading told which; rows may be missing or repeated";

/// How many recent readings are kept as evidence of what stays in place.
const RECENT: usize = 6;

fn uncertain(message: &'static str) -> Fail {
    Fail::unknown(crate::codes::LIST_UNCERTAIN, message)
        .hint(t("목록을 한 번 더 읽어 보세요.", "Run it again; the list may read cleanly the next time."))
}

/// How one column is read.
#[derive(Debug, Clone)]
pub enum Column {
    /// The same value on every row.
    Const(Value),
    /// Text taken from the row (or the first element in it matching `selector`).
    Take { take: String, regex: Option<Regex>, selector: Option<Selector> },
}

/// Headings between rows.
#[derive(Debug, Clone)]
pub struct Group {
    pub selector: Selector,
    pub take: String,
    pub regex: Option<Regex>,
    pub as_name: String,
}

/// The arguments of read_list.
#[derive(Debug, Clone)]
pub struct Args {
    pub row: Selector,
    pub columns: Option<Vec<(String, Column)>>,
    pub key: Option<Vec<String>>,
    pub group: Option<Group>,
    pub stop_below: Option<i64>,
    pub until: Option<Selector>,
    pub max_scrolls: u64,
    pub limit: usize,
    pub down: bool,
    pub name: String,
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn opt_regex(m: &Map<String, Value>) -> Res<Option<Regex>> {
    match m.get("regex").filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => Ok(Some(take_regex(&text_of(v).ok_or_else(|| Fail::invalid("bad regex: not text"))?)?)),
    }
}

fn column(name: &str, spec: &Value) -> Res<Column> {
    match spec {
        Value::String(take) => Ok(Column::Take { take: take.clone(), regex: None, selector: None }),
        Value::Object(m) if m.contains_key("value") => Ok(Column::Const(m["value"].clone())),
        Value::Object(m) => Ok(Column::Take {
            take: m.get("take").and_then(text_of).unwrap_or_else(|| "value".into()),
            regex: opt_regex(m)?,
            selector: match m.get("selector").filter(|v| !v.is_null()) {
                Some(s) => Some(Selector::from_value(s)?),
                None => None,
            },
        }),
        _ => Err(Fail::invalid(format!("column `{name}` takes {{value}}, {{take, regex, selector}} or a take name"))),
    }
}

fn count_arg(v: Option<&Value>, default: u64, what: &str) -> Res<u64> {
    match v.filter(|v| !v.is_null()) {
        None => Ok(default),
        Some(Value::Number(n)) if n.as_u64().is_some() => Ok(n.as_u64().unwrap_or(default)),
        Some(Value::String(s)) if s.trim().parse::<u64>().is_ok() => Ok(s.trim().parse().unwrap_or(default)),
        Some(_) => Err(Fail::invalid(format!("{what} must be a whole number"))),
    }
}

impl Args {
    /// Read and check the arguments (§6.3 table).
    pub fn parse(v: &Value) -> Res<Args> {
        let empty = Map::new();
        let m = v.as_object().unwrap_or(&empty);
        let get = |k: &str| m.get(k).filter(|v| !v.is_null());
        let row = Selector::from_value(get("row").ok_or_else(|| Fail::invalid("read_list needs `row`"))?)?;
        let columns = match get("columns") {
            None => None,
            Some(Value::Object(cols)) => {
                Some(cols.iter().map(|(n, s)| Ok((n.clone(), column(n, s)?))).collect::<Res<Vec<_>>>()?)
            }
            Some(_) => return Err(Fail::invalid("columns must be a map: {name: spec}")),
        };
        let names: Vec<String> = match &columns {
            Some(c) => c.iter().map(|(n, _)| n.clone()).collect(),
            None => vec!["label".into(), "value".into()],
        };
        let key = match get("key") {
            None => None,
            Some(Value::String(s)) => Some(vec![s.clone()]),
            Some(Value::Array(a)) => Some(
                a.iter()
                    .map(|x| x.as_str().map(str::to_string).ok_or_else(|| Fail::invalid("key takes column names")))
                    .collect::<Res<Vec<_>>>()?,
            ),
            Some(_) => return Err(Fail::invalid("key takes a column name or a list of them")),
        };
        if let Some(k) = &key
            && let Some(bad) = k.iter().find(|k| !names.contains(k))
        {
            return Err(Fail::invalid(format!("key names `{bad}`, which is not one of the columns")));
        }
        let group = match get("group") {
            None => None,
            Some(Value::Object(g)) => Some(Group {
                selector: Selector::from_value(
                    g.get("selector")
                        .filter(|v| !v.is_null())
                        .ok_or_else(|| Fail::invalid("group needs `selector`"))?,
                )?,
                take: g.get("take").and_then(text_of).unwrap_or_else(|| "label".into()),
                regex: opt_regex(g)?,
                as_name: g.get("as").and_then(text_of).unwrap_or_else(|| "group".into()),
            }),
            Some(_) => return Err(Fail::invalid("group must be a map: {selector, take, regex, as}")),
        };
        let stop_below = match get("stop_below") {
            None => None,
            Some(Value::Number(n)) if n.as_i64().is_some() => n.as_i64(),
            Some(Value::String(s)) if s.trim().parse::<i64>().is_ok() => s.trim().parse().ok(),
            Some(_) => return Err(Fail::invalid("stop_below must be a whole number")),
        };
        if stop_below.is_some() && group.is_none() {
            return Err(Fail::invalid("stop_below needs `group`"));
        }
        let until = match get("until") {
            None => None,
            Some(u) => Some(Selector::from_value(u)?),
        };
        let down = match get("direction").map(|d| d.as_str().map(|s| s.trim().to_lowercase())) {
            None => true,
            Some(Some(d)) if d == "down" => true,
            Some(Some(d)) if d == "up" => false,
            Some(_) => return Err(Fail::invalid("direction must be up or down")),
        };
        Ok(Args {
            row,
            columns,
            key,
            group,
            stop_below,
            until,
            max_scrolls: count_arg(get("max_scrolls"), 15, "max_scrolls")?.min(200),
            limit: count_arg(get("limit"), 500, "limit")? as usize,
            down,
            name: get("name").and_then(text_of).unwrap_or_else(|| "rows".into()),
        })
    }

    /// Whether any selector needs identifiers (a full reading).
    pub fn needs_ids(&self) -> bool {
        let cols = self
            .columns
            .iter()
            .flatten()
            .any(|(_, c)| matches!(c, Column::Take { selector: Some(s), .. } if s.needs_ids()));
        self.row.needs_ids()
            || cols
            || self.group.as_ref().is_some_and(|g| g.selector.needs_ids())
            || self.until.as_ref().is_some_and(|u| u.needs_ids())
    }

    /// One row's record: `{label?, value?}`, or the columns.
    pub fn record(&self, screen: &Screen, el: &Element) -> Map<String, Value> {
        let mut rec = Map::new();
        let Some(cols) = &self.columns else {
            if let Some(l) = &el.label {
                rec.insert("label".into(), json!(l));
            }
            if let Some(v) = &el.value {
                rec.insert("value".into(), json!(v));
            }
            return rec;
        };
        for (name, col) in cols {
            let v = match col {
                Column::Const(v) => v.clone(),
                Column::Take { take, regex, selector } => {
                    let source = match selector {
                        None => Some(el),
                        Some(s) => s.find(screen).into_iter().find(|e| inside(screen, e, el)),
                    };
                    source.and_then(|e| take_text(e, take, regex.as_ref())).map(Value::String).unwrap_or(Value::Null)
                }
            };
            rec.insert(name.clone(), v);
        }
        rec
    }

    /// Row identity: label + value; with columns and no key also the
    /// record; with a key only those columns.
    pub fn identity(&self, el: &Element, rec: &Map<String, Value>) -> String {
        let pick = |k: &String| match (&self.columns, k.as_str()) {
            (None, "label") => json!(el.label),
            (None, "value") => json!(el.value),
            _ => rec.get(k).cloned().unwrap_or(Value::Null),
        };
        let v = match (&self.key, &self.columns) {
            (Some(k), _) => json!(k.iter().map(pick).collect::<Vec<_>>()),
            (None, Some(_)) => json!([el.label, el.value, rec]),
            (None, None) => json!([el.label, el.value]),
        };
        v.to_string()
    }
}

/// One row seen on a reading.
#[derive(Debug, Clone)]
pub struct Seen {
    pub row: Row,
    pub record: Map<String, Value>,
    /// The heading above it on this reading (`None` = no heading above).
    pub heading: Option<String>,
}

/// The rows (and headings) on one reading, top to bottom.
pub fn rows_on(a: &Args, screen: &Screen) -> (Vec<Seen>, Vec<(f64, Option<String>)>) {
    let mut headings: Vec<(f64, Option<String>)> = Vec::new();
    let mut heading_ids: Vec<&str> = Vec::new();
    if let Some(g) = &a.group {
        for h in g.selector.targets(screen) {
            if let Some(f) = h.frame {
                headings.push((f.y, take_text(h, &g.take, g.regex.as_ref())));
                heading_ids.push(h.id.as_str());
            }
        }
    }
    let mut seen: Vec<Seen> = a
        .row
        .targets(screen)
        .into_iter()
        .filter(|e| !heading_ids.contains(&e.id.as_str()))
        .filter_map(|e| {
            let f = e.frame?;
            let record = a.record(screen, e);
            let ident = a.identity(e, &record);
            let heading = heading_above(&headings, f.y).flatten();
            Some(Seen { row: Row { ident, y: f.y }, record, heading })
        })
        .collect();
    seen.sort_by(|x, y| x.row.y.total_cmp(&y.row.y));
    (seen, headings)
}

/// Collected rows and what decides when to stop.
#[derive(Debug, Default)]
pub struct Collect {
    pub rows: Vec<(Map<String, Value>, Option<String>)>,
    /// The first heading each identity was seen under.
    pub remembered: HashMap<String, String>,
    pub low_heading: bool,
    /// Every identity collected so far.
    pub collected: HashSet<String>,
}

impl Collect {
    /// Note the headings of a reading's rows (a row collected later keeps
    /// the heading it was first seen under).
    pub fn remember(&mut self, a: &Args, seen: &[Seen], headings: &[(f64, Option<String>)]) {
        for s in seen {
            if let Some(h) = &s.heading {
                self.remembered.entry(s.row.ident.clone()).or_insert_with(|| h.clone());
            }
        }
        if let Some(n) = a.stop_below
            && headings.iter().any(|(_, h)| h.as_deref().and_then(heading_number).is_some_and(|v| v < n))
        {
            self.low_heading = true;
        }
    }

    pub fn add(&mut self, seen: &[Seen], which: &[usize]) -> usize {
        for &j in which {
            let s = &seen[j];
            let heading = self.remembered.get(&s.row.ident).cloned().or_else(|| s.heading.clone());
            self.rows.push((s.record.clone(), heading));
            self.collected.insert(s.row.ident.clone());
        }
        which.len()
    }

    /// Rows of a reading whose identity was never collected, in reading
    /// order (top to bottom going down, bottom to top going up).
    pub fn never_collected(&self, seen: &[Seen], down: bool) -> Vec<usize> {
        let mut which: Vec<usize> = (0..seen.len()).filter(|&j| !self.collected.contains(&seen[j].row.ident)).collect();
        if !down {
            which.reverse();
        }
        which
    }

    /// The result rows (§6.3 last bullet).
    pub fn finish(&self, a: &Args) -> Vec<Value> {
        let mut out = Vec::new();
        for (rec, heading) in self.rows.iter().take(a.limit) {
            let mut rec = rec.clone();
            if let Some(g) = &a.group {
                if let (Some(n), Some(h)) = (a.stop_below, heading.as_deref().and_then(heading_number))
                    && h < n
                {
                    continue;
                }
                rec.insert(g.as_name.clone(), heading.clone().map(Value::String).unwrap_or(Value::Null));
            }
            out.push(Value::Object(rec));
        }
        out
    }

    /// Why to stop now, if at all (before the end check and max_scrolls).
    pub fn stop(&self, a: &Args, screen: &Screen) -> Option<&'static str> {
        if self.low_heading {
            return Some("stop_below");
        }
        if self.rows.len() >= a.limit {
            return Some("limit");
        }
        if a.until.as_ref().is_some_and(|u| !u.find(screen).is_empty()) {
            return Some("until");
        }
        None
    }
}

fn idents(seen: &[Seen]) -> Vec<Row> {
    seen.iter().map(|s| s.row.clone()).collect()
}

/// The flow, holding the state between drags.
struct Walk<'a> {
    a: &'a Args,
    full: bool,
    got: Collect,
    scrolls: u64,
    lag: f64,
    /// The highest (down) or lowest (up) y any row was seen at.
    edge: Option<f64>,
    /// The rows (identity and place only) of the last reading collected
    /// from, held while readings that show the list moved backwards are
    /// discarded.
    held: Option<Vec<Row>>,
    /// The rows of the latest readings, oldest first (at most `RECENT`).
    recent: Vec<Vec<Row>>,
}

impl Walk<'_> {
    /// Keep a reading as evidence. A reread replaces its earlier copy, so
    /// rereading never pushes other evidence out.
    fn note(&mut self, rows: Vec<Row>) {
        if let Some(k) = self.recent.iter().position(|r| same_view(r, &rows)) {
            self.recent.remove(k);
        } else if self.recent.len() >= RECENT {
            self.recent.remove(0);
        }
        self.recent.push(rows);
    }

    /// `line_up`, a row that could be a fixed control or a moved row placed
    /// by the recent readings; none telling which is a failure, not a guess.
    fn line(&self, prev: &[Row], now: &[Row]) -> Res<LineUp> {
        // A backwards reading is discarded: its rows need no placing.
        let plain = line_up(prev, now);
        if plain.moved.is_some_and(|d| self.behind(d)) {
            return Ok(plain);
        }
        let pinned = settle(prev, now, &self.recent).ok_or_else(|| uncertain(FIXED_OR_MOVED))?;
        Ok(line_up_pinned(prev, now, &pinned))
    }

    async fn read(&self, ctx: &mut Ctx, force: bool) -> Res<Reading> {
        let fresh = if force { Fresh::Force } else { Fresh::MaxAge(crate::env::reuse()) };
        ctx.session.reading(fresh, self.full, Default::default()).await
    }

    fn see(&mut self, screen: &Screen) -> Vec<Seen> {
        let (seen, headings) = rows_on(self.a, screen);
        for s in &seen {
            let y = s.row.y;
            self.edge = Some(match self.edge {
                None => y,
                Some(e) if self.a.down => e.min(y),
                Some(e) => e.max(y),
            });
        }
        self.got.remember(self.a, &seen, &headings);
        self.note(idents(&seen));
        seen
    }

    /// A fresh reading once the list has stopped bouncing; one taken
    /// mid-bounce can show the list moving back.
    async fn settled(&mut self, ctx: &mut Ctx) -> Res<(Vec<Seen>, Screen)> {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let r = self.read(ctx, true).await?;
        Ok((self.see(&r.screen), r.screen))
    }

    /// One ease-to-stop drag on the screen as turned, through the gate.
    async fn drag(&mut self, ctx: &mut Ctx, screen: &Screen, from: (f64, f64), to: (f64, f64), ms: u64) -> Res<()> {
        crate::actions::scroll_drag(ctx, screen, from, to, ms).await?;
        self.scrolls += 1;
        Ok(())
    }

    async fn step(&mut self, ctx: &mut Ctx, screen: &Screen, down: bool) -> Res<()> {
        let (from, to) = scroll_step(down, screen.width, screen.height);
        self.drag(ctx, screen, from, to, SCROLL_STEP_MS).await
    }

    /// A failure partway: drags went out, so the outcome is unknown.
    fn partway(&self, f: Fail) -> Fail {
        let f = if self.scrolls > 0 && f.outcome == Outcome::NotSent { f.outcome(Outcome::Unknown) } else { f };
        f.with("rows_so_far", json!(self.got.finish(self.a))).with("scrolls", self.scrolls)
    }

    /// Whether a block move `d` is the list going backwards.
    fn behind(&self, d: f64) -> bool {
        if self.a.down { d < 0.0 } else { d > 0.0 }
    }

    /// Take a reading after a drag, `lu` being how it lines up with `prev`.
    /// `None`: the list moved backwards; nothing is collected and the last
    /// reading collected from stays the baseline. Else the rows collected,
    /// lined up against that baseline.
    fn take(&mut self, prev: &[Seen], seen: &[Seen], lu: LineUp) -> Res<Option<usize>> {
        if lu.moved.is_some_and(|d| self.behind(d)) {
            self.held.get_or_insert_with(|| idents(prev));
            return Ok(None);
        }
        let new = match self.held.take() {
            None => lu.new,
            Some(base) => {
                let lb = self.line(&base, &idents(seen))?;
                if lb.moved.is_some_and(|d| self.behind(d)) {
                    // Forward again, but not yet past the baseline.
                    self.held = Some(base);
                    return Ok(Some(0));
                }
                if lb.shared {
                    lb.new
                } else {
                    // Nothing in common with the baseline: rows lined up only
                    // against the discarded rebound frame were never collected.
                    let mut new = lu.new;
                    for j in self.got.never_collected(seen, self.a.down) {
                        if !new.contains(&j) {
                            new.push(j);
                        }
                    }
                    new.sort_unstable();
                    if !self.a.down {
                        new.reverse();
                    }
                    new
                }
            }
        };
        Ok(Some(self.got.add(seen, &new)))
    }

    /// The end check. `None` = the end of the list; else the reading to go on from.
    async fn end_check(&mut self, ctx: &mut Ctx, last: &[Row], screen: &Screen) -> Res<Option<(Vec<Seen>, Screen)>> {
        let down = self.a.down;
        self.step(ctx, screen, !down).await?;
        let mut back = self.read(ctx, false).await?;
        if back.screen.signature() == screen.signature() {
            ctx.session.close_input().await;
            self.step(ctx, screen, !down).await?;
            back = self.read(ctx, false).await?;
            if back.screen.signature() == screen.signature() {
                return Ok(None);
            }
        }
        // The reverse step moved the list a different way from the forward
        // one: where it left each row tells fixed controls from moved rows.
        self.note(idents(&rows_on(self.a, &back.screen).0));
        // Witnesses: earlier readings and the reverse one, no forward one judged below.
        let witnesses = self.recent.clone();
        self.step(ctx, &back.screen, down).await?;
        let mut r = self.read(ctx, false).await?;
        for attempt in 0..3 {
            let seen = self.see(&r.screen);
            match end_check_with_readings(last, &idents(&seen), down, &witnesses) {
                EndCheck::New(idx) if idx.is_empty() => return Ok(None),
                EndCheck::New(idx) => {
                    self.got.add(&seen, &idx);
                    return Ok(Some((seen, r.screen)));
                }
                EndCheck::Uncertain if attempt < 2 => r = self.read(ctx, true).await?,
                EndCheck::Uncertain => break,
            }
        }
        Err(uncertain(UNCERTAIN))
    }

    async fn walk(&mut self, ctx: &mut Ctx) -> Res<&'static str> {
        let a = self.a;
        let first = self.read(ctx, false).await?;
        check_screen(&first.screen)?;
        let mut screen = first.screen;
        let mut prev = self.see(&screen);
        self.got.add(&prev, &(0..prev.len()).collect::<Vec<_>>());
        let (mut barren, mut checked, mut fixed_next) = (0, false, false);
        // `short`: the reverse end check was skipped for max_scrolls, so a
        // barren forward probe proves nothing. `ended`: a probe did prove it.
        let (mut short, mut ended) = (false, false);
        loop {
            if let Some(why) = self.got.stop(a, &screen) {
                return Ok(why);
            }
            if ended {
                return Ok("end_of_list");
            }
            if self.scrolls >= a.max_scrolls {
                return Ok("max_scrolls");
            }
            if barren >= 2 {
                barren = 0;
                if !checked {
                    checked = true;
                    // Back, retry and forward take up to three drags; with
                    // fewer left, keep the last ones for forward probes.
                    if a.max_scrolls - self.scrolls >= 3 {
                        let base = self.held.clone().unwrap_or_else(|| idents(&prev));
                        if let Some((seen, s)) = self.end_check(ctx, &base, &screen).await? {
                            self.held = None;
                            prev = seen;
                            screen = s;
                            continue;
                        }
                    } else {
                        short = true;
                    }
                }
                // The viewport as it came to rest, before moving on: rows a
                // reading mid-bounce dropped.
                let (rest, here) = self.settled(ctx).await?;
                let which = self.got.never_collected(&rest, a.down);
                self.got.add(&rest, &which);
                // A viewport still behind the last reading collected from
                // keeps that reading as the baseline.
                let base = self.held.take().unwrap_or_else(|| idents(&prev));
                if line_up(&base, &idents(&rest)).moved.is_some_and(|d| self.behind(d)) {
                    self.held = Some(base);
                }
                prev = rest;
                screen = here;
                if self.got.stop(a, &screen).is_some() || self.scrolls >= a.max_scrolls {
                    // The loop top reports it; never a proven end unprobed.
                    continue;
                }
                // One step on: a list that bounced at its end can rest short
                // of its last rows (Settings on an iPhone with iOS 27).
                self.step(ctx, &screen, a.down).await?;
                let (seen, s) = self.settled(ctx).await?;
                let lu = self.line(&idents(&prev), &idents(&seen))?;
                // Progress is a never-collected identity on a forward or still
                // reading, or any row added past the baseline (so repeated
                // labels in real scrolling content can advance).
                // A backwards reading proves nothing: `take` keeps the held
                // baseline and the loop carries on within max_scrolls.
                let back = lu.moved.is_some_and(|d| self.behind(d));
                let fresh = !back && !self.got.never_collected(&seen, a.down).is_empty();
                let added = self.take(&prev, &seen, lu)?.is_some_and(|n| n > 0);
                ended = !back && !fresh && !added && !short;
                prev = seen;
                screen = s;
                continue;
            }
            let ys: Vec<f64> = prev.iter().map(|s| s.row.y).collect();
            let plan = if fixed_next {
                Stride::Fixed
            } else {
                stride(&ys, self.edge.unwrap_or(0.0), self.lag, screen.height, a.down)
            };
            fixed_next = false;
            match plan {
                Stride::Fixed => self.step(ctx, &screen, a.down).await?,
                Stride::Travel(tr) => {
                    let (from, to, ms) = stride_drag(tr, screen.width, screen.height, a.down);
                    self.drag(ctx, &screen, from, to, ms).await?;
                }
            }
            let mut r = self.read(ctx, false).await?;
            let mut seen = self.see(&r.screen);
            let mut lu = self.line(&idents(&prev), &idents(&seen))?;
            if let Stride::Travel(tr) = plan
                && !lu.shared
                && !prev.is_empty()
                && self.scrolls < a.max_scrolls
            {
                // Went too far: half the stride back, more lag, read again.
                let (from, to, ms) = stride_drag(tr / 2.0, r.screen.width, r.screen.height, !a.down);
                self.drag(ctx, &r.screen, from, to, ms).await?;
                self.lag += 40.0;
                r = self.read(ctx, false).await?;
                seen = self.see(&r.screen);
                lu = self.line(&idents(&prev), &idents(&seen))?;
            }
            if let (Stride::Travel(tr), Some(d)) = (plan, lu.moved)
                && !self.behind(d)
            {
                self.lag = next_lag(tr, d, a.down);
            }
            match self.take(&prev, &seen, lu)? {
                None => {
                    barren += 1;
                    fixed_next = true;
                }
                Some(0) => barren += 1,
                Some(_) => barren = 0,
            }
            prev = seen;
            screen = r.screen;
        }
    }
}

/// Run read_list: `{rows, count, scrolls, ended}`.
pub async fn run(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let a = Args::parse(&args)?;
    let mut w = Walk {
        a: &a,
        full: a.needs_ids(),
        got: Collect::default(),
        scrolls: 0,
        lag: FIRST_LAG,
        edge: None,
        held: None,
        recent: Vec::new(),
    };
    let ended = match w.walk(ctx).await {
        Ok(e) => e,
        Err(f) if f.code == crate::codes::LIST_UNCERTAIN => {
            return Err(f.with("rows_so_far", json!(w.got.finish(&a))).with("scrolls", w.scrolls));
        }
        Err(f) => return Err(w.partway(f)),
    };
    let rows = w.got.finish(&a);
    let count = rows.len();
    let mut out = Fields::new();
    out.insert("rows".into(), Value::Array(rows));
    out.insert("count".into(), json!(count));
    out.insert("scrolls".into(), json!(w.scrolls));
    out.insert("ended".into(), json!(ended));
    Ok(out)
}

#[cfg(test)]
mod tests;
