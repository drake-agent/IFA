//! App rules (`[[rules]]` in config.toml, guard.md §4): per-app limits the
//! person writes for agents. `deny` names controls that must not be pressed
//! or typed into, `allow` the only controls that may be pressed, and
//! `mode = "read-only"` forbids every touch, key and text while the app is in
//! front. The input gate (`gate`) judges them after the money guard, on the
//! same reading, also when `[guard] enabled = false`. A rule only refuses:
//! nothing in one lets through what the money guard refuses.
//!
//! Where the rules cannot be judged (the app in front is unknown, the screen
//! cannot be read, no field has the keyboard) the input is refused.

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use crate::config::{AppRule, RuleEntry, RuleMode};
use crate::guard::{around, hits, holds, is_control, is_submit_key, names, squash};
use crate::i18n::t;
use crate::model::tree::{Element, Screen, brief};
use crate::reply::Fail;
use crate::selector::Selector;

impl<'de> Deserialize<'de> for RuleEntry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        entry(&text).map_err(serde::de::Error::custom)
    }
}

/// One `deny` or `allow` entry: a selector when all of it is in selector
/// syntax, else a word. A selector that does not parse, or that needs
/// identifiers (the check reads none), is refused here so loading fails.
pub fn entry(text: &str) -> Result<RuleEntry, String> {
    match Selector::parse_terms(text) {
        None => Ok(RuleEntry { text: text.to_string(), selector: false }),
        Some(Err(f)) => Err(format!("rule selector `{text}`: {}", f.message)),
        Some(Ok(sel)) if sel.needs_ids() => {
            Err(format!("rule selector `{text}`: `id` is not supported in a rule; use label, value or role"))
        }
        Some(Ok(_)) => Ok(RuleEntry { text: text.to_string(), selector: true }),
    }
}

/// Whether a rule names one app (not `*`): then the gate must know which app
/// is in front.
pub fn names_an_app(rules: &[AppRule]) -> bool {
    rules.iter().any(|r| !r.every_app())
}

/// Why a rule can never refuse anything (`ifa doctor` warns), if it cannot.
pub fn never_matches(rule: &AppRule) -> Option<String> {
    if rule.deny.is_empty() && rule.allow.is_empty() && rule.mode.is_none() {
        return Some("it has no `deny`, `allow` or `mode`".into());
    }
    let empty = |e: &RuleEntry| !e.selector && squash(&e.text).is_empty();
    if rule.deny.iter().any(empty) {
        return Some("an empty word in `deny` never matches".into());
    }
    if rule.allow.iter().any(empty) {
        return Some("an empty word in `allow` never matches".into());
    }
    None
}

/// One line for a rule, as `ifa doctor` lists it.
pub fn describe(index: usize, rule: &AppRule) -> String {
    let list = |l: &[RuleEntry]| l.iter().map(|e| format!("\"{}\"", e.text)).collect::<Vec<_>>().join(", ");
    let mut parts = vec![format!("rules[{index}] app={}", rule.app)];
    if !rule.deny.is_empty() {
        parts.push(format!("deny=[{}]", list(&rule.deny)));
    }
    if !rule.allow.is_empty() {
        parts.push(format!("allow=[{}]", list(&rule.allow)));
    }
    if rule.mode == Some(RuleMode::ReadOnly) {
        parts.push("mode=read-only".into());
    }
    parts.join(" ")
}

/// The app in front as the rules see it.
#[derive(Debug, Clone, Default)]
pub struct Front {
    /// What a refusal names: a bundle id when one is known, else the shown name.
    pub shown: Option<String>,
    /// The bundle ids the app in front may have (installed apps of the shown
    /// name); `None` when it cannot be told.
    pub bundles: Option<Vec<String>>,
}

/// The rules that hold for the app in front, ready to judge an input.
pub struct Judge<'a> {
    app: Value,
    rules: Vec<(usize, &'a AppRule)>,
}

impl<'a> Judge<'a> {
    /// The rules for `front`; refused when a rule names an app and the app in
    /// front cannot be told.
    pub fn new(rules: &'a [AppRule], front: &Front) -> Result<Judge<'a>, Fail> {
        let mut holding = Vec::new();
        for (i, rule) in rules.iter().enumerate() {
            if rule.every_app() {
                holding.push((i, rule));
                continue;
            }
            let Some(bundles) = &front.bundles else {
                return Err(blind_at(rules, i, "ifa cannot tell which app is in front"));
            };
            if bundles.iter().any(|b| b.eq_ignore_ascii_case(rule.app.trim())) {
                holding.push((i, rule));
            }
        }
        let app = match front.bundles.as_deref() {
            Some([one]) => json!(one),
            _ => json!(front.shown),
        };
        Ok(Judge { app, rules: holding })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// A rule's refusal of an input with this hit (`deny`, `allow` or `mode`).
    fn refuse(
        &self,
        (i, rule): (usize, &AppRule),
        hit: Option<(&str, Value)>,
        why: &str,
        el: Option<&Element>,
    ) -> Fail {
        let mut fail = refusal(i, rule, hit, why).with("app", self.app.clone());
        if let Some(el) = el {
            if let Some(label) = label_of(el) {
                fail = fail.with("label", label);
            }
            // Never the value: a field may hold a secret the refusal must not repeat.
            let mut shown = brief(el);
            if let Value::Object(m) = &mut shown {
                m.remove("value");
            }
            fail = fail.with("element", shown);
        }
        fail
    }

    /// Something about the input keeps the first rule from judging it.
    pub fn cannot(&self, why: &str) -> Result<(), Fail> {
        match self.rules.first() {
            Some(&r) => Err(self.refuse(r, None, &format!("{why}, so the app rule cannot check it"), None)),
            None => Ok(()),
        }
    }

    /// Any touch, key or text: refused while a read-only rule holds.
    pub fn read_only(&self) -> Result<(), Fail> {
        match self.rules.iter().find(|(_, r)| r.mode == Some(RuleMode::ReadOnly)) {
            Some(&r) => Err(self.refuse(
                r,
                Some(("mode", json!("read-only"))),
                "the app is read-only, so no touch or typing",
                None,
            )),
            None => Ok(()),
        }
    }

    /// A double tap's second touch lands on whatever the first opened.
    pub fn double(&self) -> Result<(), Fail> {
        self.cannot("a double tap (its second touch cannot be checked)")
    }

    /// Whether `el` is denied: the first rule and entry that hit.
    fn denied(&self, screen: &Screen, el: &Element) -> Result<(), Fail> {
        for &(i, rule) in &self.rules {
            if let Some(e) = rule.deny.iter().find(|e| matches(e, screen, el).unwrap_or(true)) {
                let why = format!("`{}` is denied in this app", e.text);
                return Err(self.refuse((i, rule), Some(("deny", json!(e.text))), &why, Some(el)));
            }
        }
        Ok(())
    }

    /// Whether `target` (the control pressed; `None` when there is none) is
    /// on every allow list that holds.
    fn allowed(&self, screen: &Screen, target: Option<&Element>) -> Result<(), Fail> {
        for &(i, rule) in self.rules.iter().filter(|(_, r)| !r.allow.is_empty()) {
            let fits = target.is_some_and(|el| rule.allow.iter().any(|e| matches(e, screen, el).unwrap_or(false)));
            if !fits {
                let list: Vec<&str> = rule.allow.iter().map(|e| e.text.as_str()).collect();
                let why = match target.and_then(label_of) {
                    Some(name) => format!("`{name}` is not on this app's allow list"),
                    None => "a control that is not on this app's allow list".into(),
                };
                return Err(self.refuse((i, rule), Some(("allow", json!(list))), &why, target));
            }
        }
        Ok(())
    }

    /// A touch at the panel point (x, y), judged at each point the touch
    /// report's rounding could move it to: every element it presses against
    /// `deny`, the control it presses against `allow`.
    pub fn point(&self, screen: &Screen, at: (f64, f64)) -> Result<(), Fail> {
        for (x, y) in around(screen, at) {
            let hits = hits(screen, x, y);
            let pressed: Vec<&Element> =
                hits.iter().enumerate().filter(|(i, e)| *i == 0 || is_control(e)).map(|(_, e)| *e).collect();
            for el in &pressed {
                self.denied(screen, el)?;
            }
            let target = pressed.iter().find(|e| is_control(e)).or(pressed.first()).copied();
            self.allowed(screen, target)?;
        }
        Ok(())
    }

    /// A drag between panel points. One that stays in a control is a tap
    /// there. One that starts on a denied element is refused; one that starts
    /// on a slider must have the slider allowed. A scroll elsewhere is fine.
    pub fn drag(&self, screen: &Screen, from: (f64, f64), to: (f64, f64)) -> Result<(), Fail> {
        let starts: Vec<Vec<&Element>> = around(screen, from).into_iter().map(|(x, y)| hits(screen, x, y)).collect();
        let stays_in = |e: &&Element| around(screen, to).into_iter().any(|p| holds(screen, e, p));
        let (dx, dy) = ((to.0 - from.0).abs(), (to.1 - from.1).abs());
        if dx.hypot(dy) < 10.0 || starts.iter().flatten().filter(|e| is_control(e)).any(stays_in) {
            self.point(screen, from)?;
        }
        for start in &starts {
            for (n, el) in start.iter().enumerate() {
                if n == 0 || is_control(el) {
                    self.denied(screen, el)?;
                }
                if el.role == "adjustable" {
                    self.allowed(screen, Some(el))?;
                }
            }
        }
        Ok(())
    }

    /// Text or keys go to the one focused field: it must be neither denied
    /// nor off an allow list. Without one field the rule cannot tell.
    pub fn typing(&self, screen: &Screen) -> Result<(), Fail> {
        self.read_only()?;
        if self.rules.iter().all(|(_, r)| r.deny.is_empty() && r.allow.is_empty()) {
            return Ok(());
        }
        let focused: Vec<&Element> = screen.elements.iter().filter(|e| e.focused).collect();
        let [field] = focused.as_slice() else {
            return self.cannot("no single field has the keyboard");
        };
        self.denied(screen, field)?;
        self.allowed(screen, Some(field))
    }

    /// Return, Enter or Space submit the focused field: judged as typing into
    /// it, and the keyboard's Go or Send key showing must not be denied.
    pub fn submit(&self, screen: &Screen) -> Result<(), Fail> {
        self.typing(screen)?;
        for key in screen.elements.iter().filter(|e| e.on_screen && is_submit_key(e)) {
            self.denied(screen, key)?;
        }
        Ok(())
    }
}

/// The element's accessibility label, never its value.
fn label_of(el: &Element) -> Option<&str> {
    el.label.as_deref().filter(|l| !l.trim().is_empty())
}

/// Whether an entry names `el`: a selector that finds it, or a word inside
/// one of its names (label, value, hint), whitespace-squashed and lowercased.
/// `None` for a selector that does not parse (loading refuses those).
fn matches(entry: &RuleEntry, screen: &Screen, el: &Element) -> Option<bool> {
    if entry.selector {
        let sel = Selector::parse_terms(&entry.text)?.ok()?;
        return Some(sel.find(screen).into_iter().any(|m| std::ptr::eq(m, el)));
    }
    let word = squash(&entry.text);
    Some(!word.is_empty() && names(el).any(|n| squash(n).contains(&word)))
}

/// A refusal naming rule `i` when the input cannot be judged at all (the
/// screen cannot be read, or the app in front is unknown); `None` when there
/// are no rules.
pub fn blind(rules: &[AppRule], why: &str) -> Result<(), Fail> {
    match rules.iter().position(|r| !r.every_app()).or((!rules.is_empty()).then_some(0)) {
        Some(i) => Err(blind_at(rules, i, why)),
        None => Ok(()),
    }
}

fn blind_at(rules: &[AppRule], i: usize, why: &str) -> Fail {
    refusal(i, &rules[i], None, &format!("{why}, so the app rule cannot check it")).with("app", Value::Null)
}

fn refusal(i: usize, rule: &AppRule, hit: Option<(&str, Value)>, why: &str) -> Fail {
    let mut named = Map::new();
    named.insert("index".into(), json!(i));
    named.insert("app".into(), json!(rule.app));
    if let Some((k, v)) = hit {
        named.insert(k.into(), v);
    }
    Fail::not_sent(crate::codes::APP_RULE_REFUSED, format!("ifa does not press this: {why} (rules[{i}], app {})", rule.app))
        .hint(t(
            "config.toml의 [[rules]] 앱 규칙이 막는 입력입니다. 다른 방법을 찾거나 사용자에게 넘기세요. 규칙은 사용자만 config.toml에서 바꿀 수 있습니다.",
            "An app rule ([[rules]] in config.toml) refuses this input. Find another way or hand over to the user. Only the user can change the rules, in config.toml.",
        ))
        .with("rule", Value::Object(named))
}

#[cfg(test)]
mod tests;
