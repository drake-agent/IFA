//! What a person did between two settled readings, and the script text it
//! becomes (scripting.md §1.7). Pure: no phone, no files.
//!
//! iOS does not tell the computer where a person touched, so a step is
//! inferred from what changed: a new front app, a new header with a row of
//! that label on the screen before, a switch whose value flipped, or a text
//! field whose value changed. Anything else is written as a comment, never
//! as a guessed coordinate tap.

use serde_json::{Map, Value, json};

use crate::model::tree::{AppInfo, Element, Screen};
use crate::selector::clean;

/// Roles a person changes by typing.
const FIELD_ROLES: &[&str] = &["text_field", "search_field"];
/// A field whose value is never written anywhere.
const SECURE_ROLE: &str = "secure_text_field";
const SWITCH_ROLE: &str = "switch";
/// Roles preferred when several elements carry the new header's label.
const TAPPABLE_ROLES: &[&str] = &["button", "link", "tab", "cell", "other"];

/// An element selector the script will use: `{label|identifier, role}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Sel {
    pub label: Option<String>,
    pub identifier: Option<String>,
    pub role: String,
}

impl Sel {
    fn to_json(&self) -> Value {
        let mut m = Map::new();
        if let Some(l) = &self.label {
            m.insert("label".into(), json!(l));
        } else if let Some(i) = &self.identifier {
            m.insert("identifier".into(), json!(i));
        }
        m.insert("role".into(), json!(self.role));
        Value::Object(m)
    }
}

/// One recorded step.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Bring an app to the front (`app` is its name until resolved to a bundle id).
    Launch {
        app: String,
        restart: bool,
        wait: Option<Sel>,
    },
    /// `scroll`: scroll down until the target shows first (it was not on
    /// screen when its screen came up, or the app was launched fresh).
    Tap {
        target: Sel,
        wait: Option<Sel>,
        scroll: bool,
    },
    /// Put the field's whole value in place.
    Type {
        field: Sel,
        text: String,
        scroll: bool,
    },
    /// Something was typed into a secure field; nothing of it is kept.
    SecureSkipped {
        field: (String, Option<String>),
    },
    Unknown {
        before: String,
        after: String,
    },
}

impl Step {
    /// Whether replaying this step does what the person did.
    pub fn known(&self) -> bool {
        matches!(self, Step::Launch { .. } | Step::Tap { .. } | Step::Type { .. })
    }
}

/// The front app of a reading.
pub fn front(s: &Screen) -> Option<&AppInfo> {
    s.apps.first()
}

/// The front app's elements.
fn own(s: &Screen) -> impl Iterator<Item = &Element> {
    let pid = front(s).map(|a| a.pid);
    s.elements.iter().filter(move |e| Some(e.pid) == pid && e.role != "application")
}

fn text_of(v: Option<&str>) -> Option<String> {
    v.map(clean).filter(|t| !t.is_empty())
}

/// The screen's title: the topmost labelled header of the front app.
pub fn header(s: &Screen) -> Option<&Element> {
    own(s)
        .filter(|e| e.on_screen && (e.role == "header" || e.traits.iter().any(|t| t == "header")))
        .filter(|e| text_of(e.label.as_deref()).is_some())
        .min_by(|a, b| {
            let y = |e: &Element| e.frame.map_or(f64::MAX, |f| f.y);
            y(a).total_cmp(&y(b))
        })
}

fn header_text(s: &Screen) -> Option<String> {
    header(s).and_then(|h| text_of(h.label.as_deref()))
}

/// How a step names a screen in a comment: its title, else its app.
pub fn screen_name(s: &Screen) -> String {
    header_text(s).or_else(|| front(s).and_then(|a| text_of(a.name.as_deref()))).unwrap_or_else(|| "?".into())
}

/// Words that name a password field in a label, identifier or hint, in
/// the languages phones commonly use. `pass` also covers password,
/// passcode, Passwort and mot de passe; a word that only looks like one
/// (passport) just keeps that field's text out of the script.
const SECRET_WORDS: &[&str] = &[
    "pass",
    "pwd",
    "pin",
    "secret",
    "contraseña",
    "senha",
    "wachtwoord",
    "lösenord",
    "salasana",
    "hasło",
    "heslo",
    "parola",
    "пароль",
    "パスワード",
    "暗証",
    "密码",
    "密碼",
    "口令",
    "암호",
    "비밀번호",
    "패스워드",
];

/// Characters a masked value is made of.
fn masked(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && v.chars().all(|c| matches!(c, '•' | '●' | '*' | '∙' | '·'))
}

/// Whether a field holds a secret: a secure text field, one whose value is
/// masked, or one whose label, identifier or hint names a password (a secure
/// field the app shows in plain text).
pub fn secret_like(e: &Element) -> bool {
    e.role == SECURE_ROLE
        || e.traits.iter().any(|t| t == "secure_text")
        || e.value.as_deref().is_some_and(masked)
        || [&e.label, &e.identifier, &e.hint]
            .into_iter()
            .flatten()
            .any(|t| SECRET_WORDS.iter().any(|w| t.to_lowercase().contains(w)))
}

/// The (label, identifier) of every secret field on a screen, so the same
/// field stays secret after the app shows its text.
pub fn secret_names(s: &Screen) -> Vec<(Option<String>, Option<String>)> {
    own(s).filter(|e| secret_like(e)).map(|e| (text_of(e.label.as_deref()), text_of(e.identifier.as_deref()))).collect()
}

fn is_control(e: &Element) -> bool {
    e.role == SWITCH_ROLE || e.role == SECURE_ROLE || FIELD_ROLES.contains(&e.role.as_str())
}

/// Controls by (role, label, identifier, n-th of that key), with their value.
type ControlKey = (String, Option<String>, Option<String>, usize);

fn controls(s: &Screen) -> Vec<(ControlKey, &Element)> {
    let mut out: Vec<(ControlKey, &Element)> = Vec::new();
    for e in own(s).filter(|e| is_control(e)) {
        let base = (e.role.clone(), text_of(e.label.as_deref()), text_of(e.identifier.as_deref()));
        let n = out.iter().filter(|((r, l, i, _), _)| (r, l, i) == (&base.0, &base.1, &base.2)).count();
        out.push(((base.0, base.1, base.2, n), e));
    }
    out
}

/// The controls present on both screens whose value differs.
fn changed_controls<'a>(before: &Screen, after: &'a Screen) -> Vec<&'a Element> {
    let was = controls(before);
    controls(after)
        .into_iter()
        .filter(|(k, e)| was.iter().any(|(wk, we)| wk == k && we.value != e.value))
        .map(|(_, e)| e)
        .collect()
}

fn same_app(a: Option<&AppInfo>, b: Option<&AppInfo>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.pid == b.pid && a.name == b.name,
        (None, None) => true,
        _ => false,
    }
}

/// Whether both readings show the same app and title.
pub fn same_view(a: &Screen, b: &Screen) -> bool {
    same_app(front(a), front(b)) && header_text(a) == header_text(b)
}

/// Whether an element `sel` picks is on screen.
pub fn visible(sel: &Sel, s: &Screen) -> bool {
    s.elements.iter().any(|x| {
        x.on_screen
            && x.role == sel.role
            && match (&sel.label, &sel.identifier) {
                (Some(l), _) => text_of(x.label.as_deref()).as_ref() == Some(l),
                (None, Some(i)) => text_of(x.identifier.as_deref()).as_ref() == Some(i),
                _ => false,
            }
    })
}

/// Whether `after` is another screen than `before`: another front app,
/// another title, or a control on both whose value changed. Scrolling,
/// a clock ticking, focus and the keyboard coming up do not count.
pub fn changed(before: &Screen, after: &Screen) -> bool {
    !same_app(front(before), front(after))
        || header_text(before) != header_text(after)
        || !changed_controls(before, after).is_empty()
}

/// A selector for an element that picks it alone on `on`; `None` when it
/// has no label or identifier, or another element of `on` fits too.
fn selector(e: &Element, on: &Screen) -> Option<Sel> {
    let sel = match (text_of(e.label.as_deref()), text_of(e.identifier.as_deref())) {
        (Some(label), _) => Sel { label: Some(label), identifier: None, role: e.role.clone() },
        (None, Some(id)) => Sel { label: None, identifier: Some(id), role: e.role.clone() },
        (None, None) => return None,
    };
    let fits = |x: &Element| {
        x.role == sel.role
            && match (&sel.label, &sel.identifier) {
                (Some(l), _) => text_of(x.label.as_deref()).as_ref() == Some(l),
                (None, Some(i)) => text_of(x.identifier.as_deref()).as_ref() == Some(i),
                _ => false,
            }
    };
    (on.elements.iter().filter(|x| x.role != "application" && fits(x)).count() == 1).then_some(sel)
}

/// A wait for a screen's title, when it has one.
pub fn wait_on(s: &Screen) -> Option<Sel> {
    let h = header(s)?;
    Some(Sel { label: text_of(h.label.as_deref()), identifier: None, role: h.role.clone() })
}

/// The step that most likely took `before` to `after` (both settled and
/// different). `seen_apps`: the app names already in front during this
/// recording (a new one is launched fresh, one seen before is resumed).
/// `secret`: the (label, identifier) of fields seen secret earlier.
pub fn infer(
    before: &Screen,
    after: &Screen,
    seen_apps: &[String],
    secret: &[(Option<String>, Option<String>)],
) -> Step {
    let unknown = || Step::Unknown { before: screen_name(before), after: screen_name(after) };
    // A new front app wins over anything else that changed with it.
    if !same_app(front(before), front(after)) {
        return match front(after).and_then(|a| text_of(a.name.as_deref())) {
            Some(app) => {
                let restart = !seen_apps.contains(&app);
                Step::Launch { app, restart, wait: wait_on(after) }
            }
            // The home screen or another system surface came up.
            None => unknown(),
        };
    }
    let (was, now) = (header_text(before), header_text(after));
    if was != now {
        let Some(title) = now else { return unknown() };
        let rows: Vec<&Element> = own(before)
            .filter(|e| e.on_screen && e.role != "header" && e.role != SECURE_ROLE)
            .filter(|e| text_of(e.label.as_deref()).as_ref() == Some(&title))
            .collect();
        let pick = match rows.as_slice() {
            [one] => Some(*one),
            many => {
                let tappable: Vec<&&Element> =
                    many.iter().filter(|e| TAPPABLE_ROLES.contains(&e.role.as_str())).collect();
                match tappable.as_slice() {
                    [one] => Some(**one),
                    _ => None,
                }
            }
        };
        return match pick.and_then(|e| selector(e, before)) {
            Some(target) => Step::Tap { target, wait: wait_on(after), scroll: false },
            None => unknown(),
        };
    }
    let changed = changed_controls(before, after);
    let was_secret = |e: &Element| {
        let name = (text_of(e.label.as_deref()), text_of(e.identifier.as_deref()));
        secret.iter().any(|(l, i)| (l.is_some() && *l == name.0) || (i.is_some() && *i == name.1))
    };
    if let Some(secure) = changed.iter().find(|e| e.role != SWITCH_ROLE && (secret_like(e) || was_secret(e))) {
        return Step::SecureSkipped { field: (secure.role.clone(), text_of(secure.label.as_deref())) };
    }
    match changed.as_slice() {
        [one] if one.role == SWITCH_ROLE => match selector(one, after) {
            Some(target) => Step::Tap { target, wait: None, scroll: false },
            None => unknown(),
        },
        [one] => match selector(one, after) {
            Some(field) => Step::Type { field, text: one.value.clone().unwrap_or_default(), scroll: false },
            None => unknown(),
        },
        _ => unknown(),
    }
}

/// Add a step, folding repeats: more typing into the same field keeps only
/// the final text, and one secure field gives one comment.
pub fn push(steps: &mut Vec<Step>, step: Step) {
    match (steps.last_mut(), &step) {
        (Some(Step::Type { field: f0, text: t0, .. }), Step::Type { field, text, .. }) if f0 == field => {
            *t0 = text.clone();
        }
        (Some(Step::SecureSkipped { field: f0 }), Step::SecureSkipped { field }) if f0 == field => {}
        _ => steps.push(step),
    }
}

/// A JS string or object literal of phone-supplied data: JSON, with the two
/// line separators JSON leaves raw escaped too.
fn js(v: &Value) -> String {
    v.to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

/// Phone text for a `//` comment: one line, no control characters.
fn comment_text(s: &str) -> String {
    let one: String = s
        .chars()
        .map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{85}') { ' ' } else { c })
        .collect();
    one.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The script text: a description line, then one statement or comment per
/// line. Nothing from a secure field is in it.
pub fn script(description: &str, steps: &[Step]) -> String {
    let mut out = format!("// {}\n", comment_text(description));
    let wait = |out: &mut String, w: &Option<Sel>| {
        if let Some(w) = w {
            out.push_str(&format!("waitFor({});\n", js(&w.to_json())));
        }
    };
    for s in steps {
        match s {
            Step::Launch { app, restart, wait: w } => {
                if *restart {
                    out.push_str(&format!("launch({}, {{ restart: true }});\n", js(&json!(app))));
                } else {
                    out.push_str(&format!("launch({});\n", js(&json!(app))));
                }
                wait(&mut out, w);
            }
            Step::Tap { target, wait: w, scroll } => {
                if *scroll {
                    out.push_str(&format!("scroll(\"down\", {{ until: {} }});\n", js(&target.to_json())));
                }
                out.push_str(&format!("tap({});\n", js(&target.to_json())));
                wait(&mut out, w);
            }
            Step::Type { field, text, scroll } => {
                if *scroll {
                    out.push_str(&format!("scroll(\"down\", {{ until: {} }});\n", js(&field.to_json())));
                }
                out.push_str(&format!("tap({});\n", js(&field.to_json())));
                out.push_str(&format!("type({}, {{ clear: true }});\n", js(&json!(text))));
            }
            Step::SecureSkipped { .. } => out.push_str("// secure field skipped\n"),
            Step::Unknown { before, after } => {
                out.push_str(&format!("// unknown step: {} → {}\n", comment_text(before), comment_text(after)));
            }
        }
    }
    out
}
