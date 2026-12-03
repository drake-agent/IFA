//! Selectors (scripting.md §3): the text and object forms, matching against
//! a reading, de-duplication into targets, and the errors a command gives
//! when it needs exactly one element.

use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::i18n::t;
use crate::model::tree::{Element, Rect, Screen};
use crate::reply::{Fail, Res};

/// How a text field is compared.
#[derive(Debug, Clone)]
pub enum Text {
    Exact(String),
    Contains(String),
    Pattern(Regex),
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Text::Exact(a), Text::Exact(b)) | (Text::Contains(a), Text::Contains(b)) => a == b,
            (Text::Pattern(a), Text::Pattern(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }
}

impl Text {
    fn describe(&self, key: &str) -> String {
        match self {
            Text::Exact(s) => format!("{key}=\"{s}\""),
            Text::Contains(s) => format!("{key}~=\"{s}\""),
            Text::Pattern(r) => format!("{key}/{}/", r.as_str()),
        }
    }

    /// Whether an element's text (absent never matches) fits this term.
    fn fits(&self, have: Option<&str>) -> bool {
        let Some(have) = have else { return false };
        let have = clean(have);
        match self {
            Text::Exact(p) => have == clean(p),
            Text::Contains(p) => have.to_lowercase().contains(&clean(p).to_lowercase()),
            Text::Pattern(r) => r.is_match(&have),
        }
    }
}

/// A parsed selector. All set terms must hold.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Selector {
    pub label: Option<Text>,
    pub value: Option<Text>,
    pub role: Option<String>,
    pub id: Option<Text>,
    pub within: Option<Box<Selector>>,
    pub index: Option<usize>,
}

/// NFC-normalized and trimmed.
pub fn clean(s: &str) -> String {
    s.trim().nfc().collect()
}

fn compile(pattern: &str) -> Res<Regex> {
    Regex::new(pattern).map_err(|e| Fail::invalid(format!("bad regex /{pattern}/: {e}")))
}

fn unsupported(key: &str) -> Fail {
    Fail::invalid(format!("`{key}` does not support this operator"))
}

fn index_from(s: &str) -> Res<usize> {
    s.trim().parse::<usize>().map_err(|_| Fail::invalid("index must be a number"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Eq,
    Contains,
    Regex,
}

const TEXT_KEYS: [&str; 6] = ["label", "value", "role", "id", "within", "index"];

/// Split a text selector into `(key, op, value)` terms; `None` when the
/// string is not entirely in that syntax.
fn terms(s: &str) -> Option<Vec<(String, Op, String)>> {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let n = chars.len();
    loop {
        while i < n && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start = i;
        while i < n && chars[i].is_ascii_alphabetic() {
            i += 1;
        }
        let key: String = chars[start..i].iter().collect();
        if !TEXT_KEYS.contains(&key.as_str()) || i >= n {
            return None;
        }
        let op = if chars[i] == '=' {
            i += 1;
            Op::Eq
        } else if chars[i] == '~' && i + 1 < n && chars[i + 1] == '=' {
            i += 2;
            Op::Contains
        } else if chars[i] == '/' {
            i += 1;
            Op::Regex
        } else {
            return None;
        };
        let mut value = String::new();
        if op == Op::Regex {
            let mut closed = false;
            while i < n {
                let c = chars[i];
                if c == '\\' && i + 1 < n && chars[i + 1] == '/' {
                    value.push('/');
                    i += 2;
                } else if c == '/' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    value.push(c);
                    i += 1;
                }
            }
            if !closed {
                return None;
            }
        } else if i < n && (chars[i] == '"' || chars[i] == '\'') {
            let quote = chars[i];
            i += 1;
            let mut closed = false;
            while i < n {
                let c = chars[i];
                if c == '\\' && i + 1 < n {
                    value.push(chars[i + 1]);
                    i += 2;
                } else if c == quote {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    value.push(c);
                    i += 1;
                }
            }
            if !closed {
                return None;
            }
        } else {
            while i < n && !chars[i].is_whitespace() {
                value.push(chars[i]);
                i += 1;
            }
            if value.is_empty() {
                return None;
            }
        }
        if i < n && !chars[i].is_whitespace() {
            return None;
        }
        out.push((key, op, value));
    }
    if out.is_empty() { None } else { Some(out) }
}

impl Selector {
    /// A selector string or object.
    pub fn from_value(v: &Value) -> Res<Selector> {
        match v {
            Value::String(s) => Selector::parse(s),
            Value::Object(m) => Selector::from_map(m),
            _ => Err(Fail::invalid("a selector is a string or an object")),
        }
    }

    /// The text form (§3.1).
    pub fn parse(s: &str) -> Res<Selector> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(Fail::invalid("empty selector"));
        }
        Selector::parse_terms(trimmed)
            .unwrap_or_else(|| Ok(Selector { label: Some(Text::Exact(trimmed.to_string())), ..Default::default() }))
    }

    /// The text form when all of `s` is `key op value` terms; `None` when it
    /// is not, where [`Selector::parse`] reads it as a plain label.
    pub fn parse_terms(s: &str) -> Option<Res<Selector>> {
        let terms = terms(s.trim())?;
        Some(Selector::from_terms(terms))
    }

    fn from_terms(terms: Vec<(String, Op, String)>) -> Res<Selector> {
        let mut sel = Selector::default();
        for (key, op, value) in terms {
            match key.as_str() {
                "label" | "value" | "id" => {
                    let text = match op {
                        Op::Eq => Text::Exact(value),
                        Op::Contains => Text::Contains(value),
                        Op::Regex => Text::Pattern(compile(&value)?),
                    };
                    match key.as_str() {
                        "label" => sel.label = Some(text),
                        "value" => sel.value = Some(text),
                        _ => sel.id = Some(text),
                    }
                }
                "role" if op == Op::Eq => sel.role = Some(value.to_lowercase()),
                "within" if op == Op::Eq => sel.within = Some(Box::new(Selector::parse(&value)?)),
                "index" if op == Op::Eq => sel.index = Some(index_from(&value)?),
                other => return Err(unsupported(other)),
            }
        }
        Ok(sel)
    }

    /// The object form (§3.2). The plain key, then `_contains`, then
    /// `_regex` is applied, so the more specific form wins.
    fn from_map(m: &Map<String, Value>) -> Res<Selector> {
        if m.is_empty() {
            return Err(Fail::invalid("empty selector"));
        }
        const KNOWN: [&str; 13] = [
            "label",
            "label_contains",
            "label_regex",
            "value",
            "value_contains",
            "value_regex",
            "role",
            "id",
            "identifier",
            "id_contains",
            "id_regex",
            "within",
            "index",
        ];
        for k in m.keys() {
            if !KNOWN.contains(&k.as_str()) {
                return Err(Fail::invalid(format!("unknown selector field `{k}`")));
            }
        }
        let text = |k: &str| -> Res<Option<String>> {
            match m.get(k) {
                None => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(Value::Number(n)) => Ok(Some(n.to_string())),
                Some(Value::Bool(b)) => Ok(Some(b.to_string())),
                Some(_) => Err(Fail::invalid(format!("selector field `{k}` must be text"))),
            }
        };
        let field = |plain: &[&str], contains: &str, regex: &str| -> Res<Option<Text>> {
            let mut out = None;
            for p in plain {
                if let Some(s) = text(p)? {
                    out = Some(Text::Exact(s));
                }
            }
            if let Some(s) = text(contains)? {
                out = Some(Text::Contains(s));
            }
            if let Some(s) = text(regex)? {
                out = Some(Text::Pattern(compile(&s)?));
            }
            Ok(out)
        };
        let mut sel = Selector {
            label: field(&["label"], "label_contains", "label_regex")?,
            value: field(&["value"], "value_contains", "value_regex")?,
            id: field(&["id", "identifier"], "id_contains", "id_regex")?,
            role: text("role")?.map(|r| r.to_lowercase()),
            ..Default::default()
        };
        if let Some(w) = m.get("within") {
            sel.within = Some(Box::new(Selector::from_value(w)?));
        }
        if let Some(i) = m.get("index") {
            sel.index = Some(match i {
                Value::Number(n) => {
                    n.as_u64().map(|v| v as usize).ok_or_else(|| Fail::invalid("index must be a number"))?
                }
                Value::String(s) => index_from(s)?,
                _ => return Err(Fail::invalid("index must be a number")),
            });
        }
        Ok(sel)
    }

    /// How messages name this selector.
    pub fn describe(&self) -> String {
        let terms = [
            self.label.as_ref().map(|l| l.describe("label")),
            self.value.as_ref().map(|v| v.describe("value")),
            self.role.as_ref().map(|r| format!("role={r}")),
            self.id.as_ref().map(|i| i.describe("id")),
            self.within.as_ref().map(|w| format!("within=\"{}\"", w.describe().replace('"', "\\\""))),
            self.index.map(|i| format!("index={i}")),
        ];
        terms.into_iter().flatten().collect::<Vec<_>>().join(" ")
    }

    /// Whether it needs identifiers (a full reading).
    pub fn needs_ids(&self) -> bool {
        self.id.is_some() || self.within.as_ref().is_some_and(|w| w.needs_ids())
    }

    /// Whether one element fits every term but `within` and `index`.
    fn fits(&self, el: &Element) -> bool {
        // Without a role term, application elements never match.
        let role_fits = match &self.role {
            Some(r) => el.role == *r,
            None => el.role != "application",
        };
        if !role_fits {
            return false;
        }
        if let Some(l) = &self.label {
            let ok = match l {
                Text::Exact(p) => el.label.as_deref().is_some_and(|have| {
                    let have = clean(have);
                    let p = clean(p);
                    have == p || have.split_once(", ").is_some_and(|(name, _)| name.trim() == p)
                }),
                other => other.fits(el.label.as_deref()),
            };
            if !ok {
                return false;
            }
        }
        if let Some(v) = &self.value
            && !v.fits(el.value.as_deref())
        {
            return false;
        }
        if let Some(i) = &self.id {
            let ok = match i {
                Text::Exact(p) => clean(&el.id) == clean(p) || i.fits(el.identifier.as_deref()),
                other => other.fits(el.identifier.as_deref()),
            };
            if !ok {
                return false;
            }
        }
        true
    }

    /// Every match, reading order, no de-duplication (`find`).
    pub fn find<'a>(&self, screen: &'a Screen) -> Vec<&'a Element> {
        let outer: Vec<&Element> = match &self.within {
            Some(w) => w.find(screen),
            None => Vec::new(),
        };
        let all: Vec<&Element> = screen
            .elements
            .iter()
            .filter(|e| self.fits(e))
            .filter(|e| self.within.is_none() || outer.iter().any(|o| inside(screen, e, o)))
            .collect();
        match self.index {
            Some(i) => all.get(i).map(|e| vec![*e]).unwrap_or_default(),
            None => all,
        }
    }

    /// De-duplicated matches (§3.4).
    pub fn targets<'a>(&self, screen: &'a Screen) -> Vec<&'a Element> {
        dedupe(self.find(screen))
    }

    /// Exactly one target, else `not_found` / `ambiguous_selector`.
    pub fn one<'a>(&self, screen: &'a Screen) -> Res<&'a Element> {
        let targets = self.targets(screen);
        match targets.len() {
            1 => Ok(targets[0]),
            0 => Err(self.not_found(screen)),
            n => Err(self.ambiguous(n, &targets)),
        }
    }

    /// `not_found` for this selector on this screen.
    pub fn not_found(&self, screen: &Screen) -> Fail {
        let d = self.describe();
        Fail::not_sent(crate::codes::NOT_FOUND, format!("no element matches {d}"))
            .hint(t(
                "화면의 라벨을 읽어 보고(ifa read), 아래에 있다면 --until로 스크롤하세요.",
                "Read the labels on screen (ifa read); if it is further down, scroll with --until.",
            ))
            .with("selector", d)
            .with("screen_summary", screen.summary(12))
    }

    /// `ambiguous_selector` with up to 10 brief candidates.
    pub fn ambiguous(&self, n: usize, targets: &[&Element]) -> Fail {
        let d = self.describe();
        let candidates: Vec<Value> = targets.iter().take(10).map(|e| e.brief()).collect();
        Fail::not_sent(crate::codes::AMBIGUOUS_SELECTOR, format!("{n} elements match {d}"))
            .hint("Narrow it to one with role=, within= or index=.")
            .with("selector", d)
            .with("candidates", Value::Array(candidates))
    }
}

/// Whether `el` lies in `outer`: a descendant by the parent chain, or its
/// frame inside the outer frame (0.5 pt). Never inside itself.
pub fn inside(screen: &Screen, el: &Element, outer: &Element) -> bool {
    if std::ptr::eq(el, outer) || (!el.id.is_empty() && el.id == outer.id) {
        return false;
    }
    let mut parent = el.parent.clone();
    let mut hops = 0;
    while let Some(p) = parent {
        if p == outer.id {
            return true;
        }
        hops += 1;
        if hops > screen.elements.len() {
            break;
        }
        parent = screen.elements.iter().find(|e| e.id == p).and_then(|e| e.parent.clone());
    }
    match (el.frame, outer.frame) {
        (Some(a), Some(b)) => rect_in(&a, &b, 0.5),
        _ => false,
    }
}

/// `a` within `b`, with a tolerance in points.
pub fn rect_in(a: &Rect, b: &Rect, tol: f64) -> bool {
    a.x >= b.x - tol && a.y >= b.y - tol && a.x + a.w <= b.x + b.w + tol && a.y + a.h <= b.y + b.h + tol
}

fn intersection_area(a: &Rect, b: &Rect) -> f64 {
    let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    if w <= 0.0 || h <= 0.0 { 0.0 } else { w * h }
}

const PREFERRED: [&str; 6] = ["button", "switch", "link", "tab", "text_field", "search_field"];

/// Whether two matches are the same target (§3.4).
fn same_target(a: &Element, b: &Element) -> bool {
    if a.label != b.label {
        return false;
    }
    let (Some(fa), Some(fb)) = (a.frame, b.frame) else { return false };
    let (ca, cb) = (fa.center(), fb.center());
    if ((ca.0 - cb.0).powi(2) + (ca.1 - cb.1).powi(2)).sqrt() <= 2.0 {
        return true;
    }
    let i = intersection_area(&fa, &fb);
    (i - fa.area()).abs() <= 1.0 || (i - fb.area()).abs() <= 1.0
}

/// Merge matches that are one target, keeping the first unless a later one
/// has a preferred role and the kept one does not.
pub fn dedupe<'a>(matches: Vec<&'a Element>) -> Vec<&'a Element> {
    let mut kept: Vec<&'a Element> = Vec::new();
    for m in matches {
        match kept.iter_mut().find(|k| same_target(k, m)) {
            Some(k) => {
                if PREFERRED.contains(&m.role.as_str()) && !PREFERRED.contains(&k.role.as_str()) {
                    *k = m;
                }
            }
            None => kept.push(m),
        }
    }
    kept
}

/// What a tap, a pinch `at` or a point argument names.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Point(f64, f64),
    Select(Selector),
}

fn point_text(s: &str) -> Option<(f64, f64)> {
    let (a, b) = s.trim().split_once(',')?;
    let x: f64 = a.trim().parse().ok()?;
    let y: f64 = b.trim().parse().ok()?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

impl Target {
    /// `"x,y"`, `{x, y}` (exactly those numeric keys), or a selector.
    pub fn from_value(v: &Value) -> Res<Target> {
        match v {
            Value::String(s) => match point_text(s) {
                Some((x, y)) => Ok(Target::Point(x, y)),
                None => Ok(Target::Select(Selector::parse(s)?)),
            },
            Value::Object(m) => {
                if m.len() == 2
                    && let (Some(x), Some(y)) = (m.get("x").and_then(Value::as_f64), m.get("y").and_then(Value::as_f64))
                {
                    return Ok(Target::Point(x, y));
                }
                Ok(Target::Select(Selector::from_map(m)?))
            }
            _ => Err(Fail::invalid("a selector is a string or an object")),
        }
    }
}

/// Text taken from an element (§6.2 `take`): `label`; `identifier`;
/// `text` = value else label; anything else = value, else the part of the
/// label after the first `", "`. Then the regex: the first group if it has
/// one, else the whole match; no match gives none.
pub fn take_text(el: &Element, take: &str, regex: Option<&Regex>) -> Option<String> {
    fn nonempty(s: &Option<String>) -> Option<&str> {
        s.as_deref().filter(|v| !v.is_empty())
    }
    let text = match take {
        "label" => nonempty(&el.label),
        "identifier" => nonempty(&el.identifier),
        "text" => nonempty(&el.value).or_else(|| nonempty(&el.label)),
        _ => nonempty(&el.value).or_else(|| el.label.as_deref().and_then(|l| l.split_once(", ")).map(|(_, rest)| rest)),
    }?;
    let taken = match regex {
        None => text,
        Some(r) => {
            let caps = r.captures(text)?;
            let m = if caps.len() > 1 { caps.get(1) } else { caps.get(0) };
            m?.as_str()
        }
    };
    Some(taken.to_string())
}

/// `bad regex: <reason>` for take regexes (read_field, read_list columns).
pub fn take_regex(pattern: &str) -> Res<Regex> {
    Regex::new(pattern).map_err(|e| Fail::invalid(format!("bad regex: {e}")))
}

/// Brief elements as a JSON list.
pub fn briefs(els: &[&Element]) -> Value {
    json!(els.iter().map(|e| e.brief()).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests;
