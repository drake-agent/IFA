//! guard.md §4 on built screens: entries, which rules hold, and the checks.

use serde_json::json;

use super::*;
use crate::config::Config;
use crate::device::fake::{el, screen};

fn rules(text: &str) -> Vec<AppRule> {
    Config::parse(text).unwrap().rules
}

fn front(bundle: &str) -> Front {
    Front { shown: Some(bundle.into()), bundles: Some(vec![bundle.into()]) }
}

fn trash_screen() -> Screen {
    let mut b = el("t", "button", Some("Move to Trash"), (0.0, 0.0, 200.0, 60.0));
    b.hint = Some("Removes the note".into());
    screen("Jotter", 400.0, 800.0, vec![b, el("k", "button", Some("Keep"), (200.0, 0.0, 200.0, 60.0))])
}

#[test]
fn entries_are_words_or_selectors() {
    assert_eq!(entry("Delete").unwrap(), RuleEntry { text: "Delete".into(), selector: false });
    assert!(entry("label=\"Delete\" role=button").unwrap().selector);
    assert!(entry("label~=trash").unwrap().selector);
    assert!(entry("label/[/").unwrap_err().contains("bad regex"), "a selector that does not parse");
    assert!(entry("role~=button").unwrap_err().contains("does not support"));
    assert!(entry("id=del").unwrap_err().contains("`id` is not supported"));
    assert!(entry("within=\"id=x\"").is_err());
}

#[test]
fn a_word_matches_label_value_or_hint_squashed() {
    let s = trash_screen();
    let t = &s.elements[1];
    for word in ["trash", "MoveTo", "move  to", "removes the"] {
        let e = entry(word).unwrap();
        assert_eq!(matches(&e, &s, t), Some(true), "{word}");
    }
    assert_eq!(matches(&entry("").unwrap(), &s, t), Some(false), "an empty word matches nothing");
    assert_eq!(matches(&entry("label=Keep").unwrap(), &s, t), Some(false));
    assert_eq!(matches(&entry("label=Keep").unwrap(), &s, &s.elements[2]), Some(true));
    let broken = RuleEntry { text: "label/[/".into(), selector: true };
    assert_eq!(matches(&broken, &s, t), None);
}

#[test]
fn which_rules_hold() {
    let r = rules("[[rules]]\napp = \"org.example.jotter\"\ndeny = [\"x\"]\n[[rules]]\napp = \"*\"\ndeny = [\"y\"]\n");
    assert_eq!(Judge::new(&r, &front("ORG.example.Jotter")).unwrap().rules.len(), 2, "bundle ids fold case");
    assert_eq!(Judge::new(&r, &front("org.example.sketch")).unwrap().rules.len(), 1, "`*` holds everywhere");
    let none = Front { shown: Some("Jotter".into()), bundles: Some(vec![]) };
    assert_eq!(Judge::new(&r, &none).unwrap().rules.len(), 1);
    let unknown = Front { shown: None, bundles: None };
    let e = Judge::new(&r, &unknown).err().unwrap();
    assert_eq!(e.code, "app_rule_refused");
    assert_eq!(
        e.message,
        "ifa does not press this: ifa cannot tell which app is in front, so the app rule cannot check it (rules[0], app org.example.jotter)"
    );
    let star = rules("[[rules]]\napp = \"*\"\nmode = \"read-only\"\n");
    assert_eq!(Judge::new(&star, &unknown).unwrap().rules.len(), 1, "`*` needs no app");
}

#[test]
fn deny_beats_allow_and_allow_needs_the_control() {
    let s = trash_screen();
    let r = rules("[[rules]]\napp = \"*\"\nallow = [\"Move to Trash\", \"Keep\"]\ndeny = [\"trash\"]\n");
    let j = Judge::new(&r, &front("a.b")).unwrap();
    let e = j.point(&s, (100.0, 30.0)).unwrap_err();
    assert_eq!(e.extra["rule"], json!({"index": 0, "app": "*", "deny": "trash"}));
    assert_eq!(e.extra["label"], "Move to Trash");
    j.point(&s, (300.0, 30.0)).unwrap();
    let e = j.point(&s, (300.0, 500.0)).unwrap_err();
    assert_eq!(e.extra["rule"]["allow"], json!(["Move to Trash", "Keep"]));
    assert_eq!(e.message, "ifa does not press this: a control that is not on this app's allow list (rules[0], app *)");
}

#[test]
fn typing_needs_one_focused_field() {
    let mut f = el("f", "text_field", Some("Title"), (0.0, 100.0, 400.0, 40.0));
    f.focused = true;
    let s = screen("Jotter", 400.0, 800.0, vec![f.clone(), el("go", "key", Some("Send"), (300.0, 750.0, 100.0, 50.0))]);
    let r = rules("[[rules]]\napp = \"*\"\ndeny = [\"send\"]\n");
    let j = Judge::new(&r, &front("a.b")).unwrap();
    j.typing(&s).unwrap();
    assert_eq!(j.submit(&s).unwrap_err().extra["label"], "Send");
    let blank = screen("Jotter", 400.0, 800.0, vec![]);
    let e = j.typing(&blank).unwrap_err();
    assert!(e.message.contains("no single field has the keyboard"), "{}", e.message);
    let r = rules("[[rules]]\napp = \"*\"\nallow = [\"Body\"]\n");
    let j = Judge::new(&r, &front("a.b")).unwrap();
    assert!(j.typing(&s).unwrap_err().message.contains("`Title` is not on this app's allow list"));
}

#[test]
fn never_matching_rules_and_their_lines() {
    let r = rules(
        "[[rules]]\napp = \"a.b\"\n[[rules]]\napp = \"c.d\"\ndeny = [\" \"]\n[[rules]]\napp = \"*\"\nallow = [\"label=Ok\"]\nmode = \"read-only\"\n",
    );
    assert_eq!(never_matches(&r[0]).unwrap(), "it has no `deny`, `allow` or `mode`");
    assert_eq!(never_matches(&r[1]).unwrap(), "an empty word in `deny` never matches");
    assert_eq!(never_matches(&r[2]), None);
    assert_eq!(describe(2, &r[2]), "rules[2] app=* allow=[\"label=Ok\"] mode=read-only");
    assert_eq!(describe(1, &r[1]), "rules[1] app=c.d deny=[\" \"]");
}
