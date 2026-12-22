//! App rules: `[[rules]]` in config.toml limits what ifa may press, type or
//! submit in one app (or `*`, every app). They are judged in the input gate
//! after the money guard, also when `[guard] enabled = false`, and can only
//! refuse more. A refusal is `app_rule_refused`, nothing sent.
//!
//! A `deny` word matches a control's names (label, value, hint), whitespace
//! squashed and lowercased, as a substring; a selector matches as `find`
//! does. `allow`, when set, is the only thing that may be pressed or typed
//! into. `mode = "read-only"` refuses every touch, key and text. Hardware
//! buttons and launching without a link are never judged here.

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::config::{AppRule, RuleEntry, RuleMode};
use crate::guard::{around, hits, is_control, is_submit_key, is_system_keyboard_key, names, pressed};
use crate::i18n::t;
use crate::model::tree::{Element, Screen, brief};
use crate::reply::Fail;
use crate::selector::Selector;

/// One `deny` or `allow` entry, ready to match.
#[derive(Debug, Clone)]
pub(crate) enum Entry {
    /// The word as written and squashed (empty never matches).
    Word {
        raw: String,
        norm: String,
    },
    Selector(Selector),
}

impl Entry {
    fn describe(&self) -> String {
        match self {
            Entry::Word { raw, .. } => format!("\"{raw}\""),
            Entry::Selector(s) => format!("{{{}}}", s.describe()),
        }
    }

    /// Whether this entry names `el` on `screen`.
    fn hits(&self, screen: &Screen, el: &Element) -> bool {
        match self {
            Entry::Word { norm: w, .. } => !w.is_empty() && names(el).any(|n| norm(n).contains(w.as_str())),
            Entry::Selector(s) => s.find(screen).into_iter().any(|e| std::ptr::eq(e, el)),
        }
    }

    fn needs_ids(&self) -> bool {
        matches!(self, Entry::Selector(s) if s.needs_ids())
    }

    /// An empty word: it can never match.
    pub(crate) fn is_empty_word(&self) -> bool {
        matches!(self, Entry::Word { norm, .. } if norm.is_empty())
    }
}

/// One rule, compiled. `index` is its place among the `[[rules]]`.
#[derive(Debug, Clone)]
pub(crate) struct Rule {
    pub(crate) index: usize,
    /// The bundle id as written (trimmed), or `*`.
    pub(crate) app: String,
    pub(crate) deny: Vec<Entry>,
    pub(crate) allow: Option<Vec<Entry>>,
    pub(crate) read_only: bool,
}

impl Rule {
    fn applies_to(&self, app: &str) -> bool {
        self.app == "*" || self.app.eq_ignore_ascii_case(app)
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.deny.iter().chain(self.allow.iter().flatten())
    }

    /// Whether a selector here needs identifiers (a full reading).
    pub(crate) fn needs_ids(&self) -> bool {
        self.entries().any(Entry::needs_ids)
    }

    /// Why this rule can never refuse anything, if it cannot.
    pub(crate) fn never_matches(&self) -> Option<&'static str> {
        let deny_works = self.deny.iter().any(|e| !e.is_empty_word());
        (!deny_works && self.allow.is_none() && !self.read_only)
            .then_some("it has no deny entry that can match, no allow and no mode, so it never refuses anything")
    }

    /// How doctor and refusals show it.
    pub(crate) fn summary(&self) -> Value {
        let list = |es: &[Entry]| es.iter().map(Entry::describe).collect::<Vec<_>>();
        let mut m = serde_json::Map::new();
        m.insert("index".into(), json!(self.index));
        m.insert("app".into(), json!(self.app));
        if !self.deny.is_empty() {
            m.insert("deny".into(), json!(list(&self.deny)));
        }
        if let Some(allow) = &self.allow {
            m.insert("allow".into(), json!(list(allow)));
        }
        if self.read_only {
            m.insert("mode".into(), json!("read-only"));
        }
        Value::Object(m)
    }
}

/// The loaded rules.
#[derive(Debug, Clone, Default)]
pub(crate) struct Rules(pub(crate) Vec<Rule>);

impl Rules {
    /// Compile the config's rules; a selector that does not parse is an
    /// error naming the rule.
    pub(crate) fn compile(rules: &[AppRule]) -> Result<Rules, String> {
        let entries = |i: usize, key: &str, es: &[RuleEntry]| -> Result<Vec<Entry>, String> {
            es.iter()
                .enumerate()
                .map(|(j, e)| match e {
                    RuleEntry::Word(w) => Ok(Entry::Word { raw: w.clone(), norm: norm(w) }),
                    RuleEntry::Selector(m) => Selector::from_value(&Value::Object(m.clone()))
                        .map(Entry::Selector)
                        .map_err(|f| format!("rules[{i}].{key}[{j}]: {}", f.message)),
                })
                .collect()
        };
        let mut out = Vec::with_capacity(rules.len());
        for (i, r) in rules.iter().enumerate() {
            let app = r.app.trim();
            if app.is_empty() {
                return Err(format!("rules[{i}].app is empty: write a bundle id or \"*\""));
            }
            out.push(Rule {
                index: i,
                app: app.to_string(),
                deny: entries(i, "deny", &r.deny)?,
                allow: r.allow.as_deref().map(|a| entries(i, "allow", a)).transpose()?,
                read_only: r.mode == Some(RuleMode::ReadOnly),
            });
        }
        Ok(Rules(out))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The rules for the app in front. Not knowing which app that is
    /// refuses, while any rule is loaded.
    pub(crate) fn for_app(&self, app: Option<&str>) -> Result<Applied<'_>, Fail> {
        let Some(app) = app else {
            return Err(refusal(None, "", "it cannot tell which app is in front".into(), None));
        };
        Ok(Applied { app: app.to_string(), rules: self.0.iter().filter(|r| r.applies_to(app)).collect() })
    }
}

/// The rules that apply to one app.
pub(crate) struct Applied<'a> {
    pub(crate) app: String,
    rules: Vec<&'a Rule>,
}

impl Applied<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Whether a selector here needs identifiers (a full reading).
    pub(crate) fn needs_ids(&self) -> bool {
        self.rules.iter().any(|r| r.needs_ids())
    }

    fn refuse(&self, rule: &Rule, what: String, el: Option<&Element>) -> Fail {
        refusal(Some(rule), &self.app, what, el)
    }

    /// Any touch, key or text in a read-only app.
    fn check_read_only(&self) -> Result<(), Fail> {
        match self.rules.iter().find(|r| r.read_only) {
            Some(r) => Err(self.refuse(r, "the app is read-only".into(), None)),
            None => Ok(()),
        }
    }

    /// A double tap: its second touch cannot be judged.
    pub(crate) fn check_double(&self) -> Result<(), Fail> {
        self.check_read_only()?;
        match self.rules.first() {
            Some(r) => Err(self.refuse(r, "a double tap (its second touch cannot be checked)".into(), None)),
            None => Ok(()),
        }
    }

    /// A link: what it does in the app cannot be judged.
    pub(crate) fn check_link(&self) -> Result<(), Fail> {
        match self.rules.first() {
            Some(r) => Err(self.refuse(r, "a link (what it does cannot be checked)".into(), None)),
            None => Ok(()),
        }
    }

    /// `el` against every rule's `deny`.
    fn check_deny(&self, screen: &Screen, el: &Element) -> Result<(), Fail> {
        for r in &self.rules {
            if let Some(e) = r.deny.iter().find(|e| e.hits(screen, el)) {
                return Err(self.refuse(r, format!("deny {} matched", e.describe()), Some(el)));
            }
        }
        Ok(())
    }

    /// `target` against every rule's `allow`; no target is not allowed.
    fn check_allow(&self, screen: &Screen, target: Option<&Element>) -> Result<(), Fail> {
        for r in &self.rules {
            let Some(allow) = &r.allow else { continue };
            if !target.is_some_and(|el| allow.iter().any(|e| e.hits(screen, el))) {
                return Err(self.refuse(r, "not in its allow list".into(), target));
            }
        }
        Ok(())
    }

    /// A touch at the panel point (x, y), at each point the rounding could
    /// move it to: what it presses is checked against `deny`, the control
    /// it presses against `allow`, a key of the system keyboard as typing
    /// into the focused field, and a submit key as Return.
    pub(crate) fn check_touch(&self, screen: &Screen, x: f64, y: f64) -> Result<(), Fail> {
        self.check_read_only()?;
        for (x, y) in around(screen, (x, y)) {
            let pressed = pressed(screen, x, y);
            for el in &pressed {
                self.check_deny(screen, el)?;
                if is_submit_key(el) {
                    self.check_denied_on_screen(screen)?;
                }
            }
            if pressed.iter().any(|e| is_system_keyboard_key(screen, e)) {
                self.check_typing(screen)?;
                continue;
            }
            let target = pressed.iter().find(|e| is_control(e)).or(pressed.first()).copied();
            self.check_allow(screen, target)?;
        }
        Ok(())
    }

    /// A drag from `from` to `to` (panel points). One that presses what it
    /// starts on is a touch there; any other is refused when it starts on
    /// a denied element.
    pub(crate) fn check_drag(&self, screen: &Screen, from: (f64, f64), to: (f64, f64)) -> Result<(), Fail> {
        self.check_read_only()?;
        if crate::guard::drag_presses(screen, from, to) {
            return self.check_touch(screen, from.0, from.1);
        }
        for (x, y) in around(screen, from) {
            for (i, el) in hits(screen, x, y).into_iter().enumerate() {
                if i == 0 || is_control(el) {
                    self.check_deny(screen, el)?;
                }
            }
        }
        Ok(())
    }

    /// Keys or text go to the focused field: it must not be denied, and
    /// must be allowed where `allow` is set. With no focused field shown
    /// there is nothing to judge, so a rule with entries refuses.
    pub(crate) fn check_typing(&self, screen: &Screen) -> Result<(), Fail> {
        self.check_read_only()?;
        let focused = screen.elements.iter().find(|e| e.focused && e.on_screen);
        for r in &self.rules {
            if focused.is_none() && (!r.deny.is_empty() || r.allow.is_some()) {
                return Err(self.refuse(r, "typing where no focused field shows what it goes to".into(), None));
            }
        }
        if let Some(el) = focused {
            self.check_deny(screen, el)?;
        }
        self.check_allow(screen, focused)
    }

    /// Return, Enter or Space: as typing, and not while a denied control
    /// is on screen (Return may press it).
    pub(crate) fn check_submit(&self, screen: &Screen) -> Result<(), Fail> {
        self.check_typing(screen)?;
        self.check_denied_on_screen(screen)
    }

    fn check_denied_on_screen(&self, screen: &Screen) -> Result<(), Fail> {
        for el in screen.elements.iter().filter(|e| e.on_screen && is_control(e)) {
            for r in &self.rules {
                if let Some(e) = r.deny.iter().find(|e| e.hits(screen, el)) {
                    let what = format!("submitting while denied {} is on screen", e.describe());
                    return Err(self.refuse(r, what, Some(el)));
                }
            }
        }
        Ok(())
    }
}

/// Whitespace removed, NFC, lowercased: how words and names compare.
fn norm(s: &str) -> String {
    s.nfc().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

/// Refused because the rules cannot be judged (an unreadable screen, an
/// aim off the reading, rules that failed to load).
pub(crate) fn cannot_judge(why: &str) -> Fail {
    refusal(None, "", why.to_string(), None)
}

fn refusal(rule: Option<&Rule>, app: &str, what: String, el: Option<&Element>) -> Fail {
    let message = match rule {
        Some(r) => format!("ifa does not press this: app rule {} for `{}` in `{app}`: {what}", r.index, r.app),
        None => format!("ifa does not press this under the app rules: {what}"),
    };
    let mut fail = Fail::not_sent(crate::codes::APP_RULE_REFUSED, message).hint(t(
        "앱 규칙은 사용자가 config.toml의 [[rules]]에 직접 적은 제한입니다. 이 입력은 보내지 않았습니다. 사용자에게 넘기세요.",
        "App rules are limits the user wrote in [[rules]] in config.toml. Nothing was sent. Hand over to the user.",
    ));
    if !app.is_empty() {
        fail = fail.with("app", app);
    }
    if let Some(r) = rule {
        fail = fail.with("rule", r.summary());
    }
    if let Some(el) = el {
        fail = fail.with("element", brief(el));
        if let Some(label) = &el.label {
            fail = fail.with("label", label.as_str());
        }
    }
    fail
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn compile(text: &str) -> Result<Rules, String> {
        Rules::compile(&Config::parse(text)?.rules)
    }

    #[test]
    fn compile_names_the_bad_selector() {
        let e = compile("[[rules]]\napp = \"a.b\"\ndeny = [{ label_regex = \"(\" }]").unwrap_err();
        assert!(e.starts_with("rules[0].deny[0]: bad regex"), "{e}");
        let e = compile("[[rules]]\napp = \"a.b\"\nallow = [\"x\", { nope = 1 }]").unwrap_err();
        assert!(e.starts_with("rules[0].allow[1]: unknown selector field"), "{e}");
        let r = compile("[[rules]]\napp = \" a.b \"\ndeny = [\"Delete\", { label = \"Trash\" }]").unwrap();
        assert_eq!(r.0[0].app, "a.b");
        assert_eq!(r.0[0].summary()["deny"], json!(["\"Delete\"", "{label=\"Trash\"}"]));
    }

    #[test]
    fn never_matching_rules() {
        let r = compile(
            "[[rules]]\napp = \"a\"\n[[rules]]\napp = \"a\"\ndeny = [\" \"]\n[[rules]]\napp = \"a\"\ndeny = []\n\
             [[rules]]\napp = \"a\"\nallow = []\n[[rules]]\napp = \"a\"\nmode = \"read-only\"",
        )
        .unwrap();
        let never: Vec<bool> = r.0.iter().map(|r| r.never_matches().is_some()).collect();
        assert_eq!(never, [true, true, true, false, false]);
        assert!(r.0[1].deny[0].is_empty_word());
    }

    #[test]
    fn words_match_squashed_lowercased_substrings() {
        let s = crate::device::fake::screen(
            "N",
            400.0,
            800.0,
            vec![crate::device::fake::el("d", "button", Some("Move to  Trash"), (0.0, 0.0, 100.0, 40.0))],
        );
        let r = compile("[[rules]]\napp = \"*\"\ndeny = [\"totrash\"]").unwrap();
        let a = r.for_app(Some("x")).unwrap();
        assert!(a.check_deny(&s, &s.elements[1]).is_err());
        let r = compile("[[rules]]\napp = \"*\"\ndeny = [\"\"]").unwrap();
        assert!(r.for_app(Some("x")).unwrap().check_deny(&s, &s.elements[1]).is_ok());
        assert!(compile("[[rules]]\napp = \"A.B\"").unwrap().for_app(Some("a.b")).unwrap().rules.len() == 1);
    }
}
