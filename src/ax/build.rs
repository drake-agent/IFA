//! Dump → element list (accessibility.md §5).

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::ax::dump::{Dump, ElementData, element_key_json};
use crate::model::tree::{AppInfo, BuildOptions, Element, Rect, Screen};

pub const ATTR_LABEL: u32 = 3;
pub const ATTR_ALL_CHILDREN: u32 = 8;
pub const ATTR_VISIBLE_CHILDREN: u32 = 9;
pub const ATTR_FRAME: u32 = 21;
pub const ATTR_HINT: u32 = 23;
pub const ATTR_IDENTIFIER: u32 = 25;
pub const ATTR_LABEL_PLAIN: u32 = 33;
pub const ATTR_ROLE: u32 = 45;
pub const ATTR_VALUE: u32 = 53;
pub const ATTR_TRAITS: u32 = 77;

/// Trait bits and their names, in output order (§5.3).
pub const TRAITS: [(u32, &str); 23] = [
    (0, "button"),
    (1, "link"),
    (2, "image"),
    (3, "selected"),
    (4, "plays_sound"),
    (5, "keyboard_key"),
    (6, "static_text"),
    (7, "summary"),
    (8, "not_enabled"),
    (9, "updates_frequently"),
    (10, "search_field"),
    (11, "starts_media"),
    (12, "adjustable"),
    (13, "direct_interaction"),
    (14, "causes_page_turn"),
    (15, "tab_bar"),
    (16, "header"),
    (18, "text_entry"),
    (21, "editing"),
    (24, "secure_text"),
    (27, "back_button"),
    (28, "tab_button"),
    (53, "toggle"),
];

/// Names of the set bits, in table order; unknown bits dropped.
pub fn trait_names(bits: u64) -> Vec<String> {
    TRAITS.iter().filter(|(bit, _)| bits >> bit & 1 == 1).map(|(_, name)| (*name).to_string()).collect()
}

/// The text of a string or attributed string in the raw JSON form.
fn raw_text(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Object(m) if m.get("$class").and_then(Value::as_str).is_some_and(|c| c.contains("AttributedString")) => {
            m.get("NSString").and_then(raw_text)
        }
        _ => None,
    }
}

/// Label, identifier, hint: trimmed text, absent when empty.
pub fn label_text(v: Option<&Value>) -> Option<String> {
    let t = raw_text(v?)?.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Value: strings exactly, numbers as decimal text, the rest absent.
pub fn value_text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i.to_string())
            } else if let Some(u) = n.as_u64() {
                Some(u.to_string())
            } else {
                n.as_f64().map(|f| f.to_string())
            }
        }
        other => raw_text(other).map(str::to_string),
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// `{{x, y}, {w, h}}` → a rect, each number rounded to one decimal.
pub fn parse_rect(s: &str) -> Option<Rect> {
    let nums: Vec<f64> = s
        .split(|c: char| c == '{' || c == '}' || c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() != 4 || nums.iter().any(|n| !n.is_finite()) {
        return None;
    }
    Some(Rect { x: round1(nums[0]), y: round1(nums[1]), w: round1(nums[2]), h: round1(nums[3]) })
}

/// The frame attribute: an `NSValue` with `NS.rectval`, or a bare rect string.
pub fn frame_of(v: Option<&Value>) -> Option<Rect> {
    match v? {
        Value::String(s) => parse_rect(s),
        Value::Object(m) => parse_rect(m.get("NS.rectval")?.as_str()?),
        _ => None,
    }
}

fn traits_bits(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_i64().map(|i| i as u64)).unwrap_or(0),
        _ => 0,
    }
}

/// The role by the first matching rule (§5.4).
pub fn role(application: bool, role_number: Option<i64>, traits: &[String], has_text: bool) -> &'static str {
    let has = |n: &str| traits.iter().any(|t| t == n);
    if application || role_number == Some(1) {
        "application"
    } else if has("secure_text") {
        "secure_text_field"
    } else if has("search_field") {
        "search_field"
    } else if has("text_entry") {
        "text_field"
    } else if has("toggle") || role_number == Some(3) {
        "switch"
    } else if has("keyboard_key") {
        "key"
    } else if has("tab_button") {
        "tab"
    } else if has("adjustable") {
        "adjustable"
    } else if has("link") {
        "link"
    } else if has("button") || role_number == Some(2) {
        "button"
    } else if has("header") {
        "header"
    } else if has("image") {
        "image"
    } else if has("static_text") {
        "text"
    } else if has("tab_bar") {
        "tab_bar"
    } else if has_text {
        "text"
    } else {
        "other"
    }
}

/// The 8-hex-digit handle of an element key (§5.5).
pub fn handle((pid, object_id): (i64, u64)) -> String {
    let mut h = object_id ^ (object_id >> 32) ^ (pid as u64).wrapping_shl(17);
    h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    format!("{:08x}", h >> 32)
}

fn children(el: &ElementData, all: bool) -> Vec<(i64, u64)> {
    let list = |n: u32| -> Vec<(i64, u64)> {
        el.batch
            .get(&n)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(element_key_json).collect())
            .unwrap_or_default()
    };
    let (first, second) =
        if all { (ATTR_ALL_CHILDREN, ATTR_VISIBLE_CHILDREN) } else { (ATTR_VISIBLE_CHILDREN, ATTR_ALL_CHILDREN) };
    let kids = list(first);
    if kids.is_empty() { list(second) } else { kids }
}

fn raw_of(el: &ElementData) -> Value {
    let mut m = Map::new();
    for (n, v) in &el.batch {
        m.insert(n.to_string(), v.clone());
    }
    for (n, v) in &el.single {
        m.insert(format!("single_{n}"), v.clone());
    }
    Value::Object(m)
}

/// One element's printed form, without tree position.
fn element_of(el: &ElementData, opts: BuildOptions) -> Element {
    let b = &el.batch;
    let label = label_text(b.get(&ATTR_LABEL)).or_else(|| label_text(b.get(&ATTR_LABEL_PLAIN)));
    let value = value_text(b.get(&ATTR_VALUE));
    let bits = traits_bits(b.get(&ATTR_TRAITS));
    let traits = trait_names(bits);
    let has = |n: &str| traits.iter().any(|t| t == n);
    let has_text = label.is_some() || value.as_deref().is_some_and(|v| !v.trim().is_empty());
    let role_number = b.get(&ATTR_ROLE).and_then(Value::as_i64);
    Element {
        id: String::new(),
        role: role(el.application, role_number, &traits, has_text).to_string(),
        identifier: label_text(b.get(&ATTR_IDENTIFIER)),
        hint: label_text(b.get(&ATTR_HINT)),
        frame: frame_of(b.get(&ATTR_FRAME)),
        enabled: !has("not_enabled"),
        selected: has("selected"),
        focused: has("editing"),
        pid: el.key.0,
        raw: opts.raw.then(|| raw_of(el)),
        key: Some(el.key),
        label,
        value,
        traits,
        ..Element::default()
    }
}

fn on_screen(el: &Element, application: bool, size: (f64, f64)) -> bool {
    if application {
        return true;
    }
    let Some(f) = el.frame else { return false };
    if size.0 > 0.0 && size.1 > 0.0 {
        f.x < size.0 && f.x + f.w > 0.0 && f.y < size.1 && f.y + f.h > 0.0
    } else {
        f.w > 0.0 && f.h > 0.0
    }
}

/// Build the screen (size from the applications' frames).
pub fn build(dump: &Dump, opts: BuildOptions) -> Screen {
    let mut index: HashMap<(i64, u64), usize> = HashMap::with_capacity(dump.elements.len());
    for (i, e) in dump.elements.iter().enumerate() {
        index.entry(e.key).or_insert(i);
    }
    let built: Vec<Element> = dump.elements.iter().map(|e| element_of(e, opts)).collect();

    // Handles, unique within this reading.
    let mut ids: Vec<String> = Vec::with_capacity(built.len());
    let mut taken = HashSet::new();
    for e in &dump.elements {
        let mut id = handle(e.key);
        while !taken.insert(id.clone()) {
            id.push('x');
        }
        ids.push(id);
    }

    let mut width: f64 = 0.0;
    let mut height: f64 = 0.0;
    let mut apps = Vec::new();
    for key in &dump.apps {
        let Some(&i) = index.get(key) else { continue };
        if let Some(f) = built[i].frame {
            width = width.max(f.x + f.w);
            height = height.max(f.y + f.h);
        }
        apps.push(AppInfo { pid: key.0, name: built[i].label.clone(), bundle_id: None });
    }

    // Depth-first walk: (index, depth, parent index).
    let mut order: Vec<(usize, u32, Option<usize>)> = Vec::with_capacity(built.len());
    let mut seen = vec![false; built.len()];
    for key in &dump.apps {
        let Some(&root) = index.get(key) else { continue };
        if seen[root] {
            continue;
        }
        seen[root] = true;
        let mut stack = vec![(root, 0u32, None)];
        while let Some((i, depth, parent)) = stack.pop() {
            order.push((i, depth, parent));
            let kids: Vec<usize> = children(&dump.elements[i], opts.all)
                .into_iter()
                .filter_map(|k| index.get(&k).copied())
                .filter(|&k| !seen[k])
                .collect();
            for &k in &kids {
                seen[k] = true;
            }
            for &k in kids.iter().rev() {
                stack.push((k, depth + 1, Some(i)));
            }
        }
    }
    for (i, was) in seen.iter().enumerate() {
        if !was {
            order.push((i, 1, None));
        }
    }

    let size = (width, height);
    let mut elements = Vec::with_capacity(order.len());
    for (i, depth, parent) in order {
        let application = dump.elements[i].application;
        let mut el = built[i].clone();
        el.id = ids[i].clone();
        el.depth = if application { 0 } else { depth };
        el.parent = if application { None } else { parent.map(|p| ids[p].clone()) };
        el.on_screen = on_screen(&el, application, size);
        if el.on_screen || opts.all {
            elements.push(el);
        }
    }
    Screen { width, height, apps, elements, display: None, display_unknown: None }
}

#[cfg(test)]
mod tests;
