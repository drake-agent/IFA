//! guard.md §4 (app rules), through actions and the gate on the fake phone.

use serde_json::json;

use super::ctx_with;
use crate::actions;
use crate::config::Config;
use crate::device::fake::{Fake, el, screen};
use crate::model::link::AppEntry;
use crate::model::tree::Screen;
use crate::reply::{Fail, Fields, Outcome, Res};

/// Made-up apps: `Jotter` is the ruled one, `Sketch` is not.
fn installed() -> Vec<AppEntry> {
    ["org.example.jotter", "org.example.sketch"]
        .iter()
        .zip(["Jotter", "Sketch"])
        .map(|(b, n)| AppEntry { bundle_identifier: b.to_string(), name: n.into(), ..Default::default() })
        .collect()
}

/// `name` showing a "Delete" button and a "Share" button.
fn notes(name: &str) -> Screen {
    screen(
        name,
        400.0,
        800.0,
        vec![
            el("del", "button", Some("Delete"), (0.0, 700.0, 200.0, 60.0)),
            el("share", "button", Some("Share"), (200.0, 700.0, 200.0, 60.0)),
        ],
    )
}

fn phone(s: Screen) -> Fake {
    let fake = Fake::showing(s);
    fake.with(|s| s.apps = installed());
    fake
}

fn ruled(text: &str) -> Config {
    Config::parse(text).unwrap()
}

/// The refusal, checked for its code and outcome.
fn refused(r: Res<Fields>) -> Fail {
    let e = r.unwrap_err();
    assert_eq!(e.code, "app_rule_refused", "{e:?}");
    assert_eq!(e.outcome, Outcome::NotSent);
    assert_eq!(crate::reply::exit_code(&e.to_json(0)), 1);
    e
}

const DENY_DELETE: &str = "[[rules]]\napp = \"org.example.jotter\"\ndeny = [\"Delete\"]\n";

#[tokio::test(start_paused = true)]
async fn rules_t1_deny_delete_in_the_ruled_app_only() {
    let fake = phone(notes("Jotter"));
    let mut c = ctx_with(&fake, ruled(DENY_DELETE));
    let e = refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
    assert_eq!(e.extra["app"], "org.example.jotter");
    assert_eq!(e.extra["rule"], json!({"index": 0, "app": "org.example.jotter", "deny": "Delete"}));
    assert_eq!(e.extra["label"], "Delete");
    assert_eq!(e.extra["element"]["id"], "del");
    assert!(fake.gestures().is_empty(), "nothing reached the phone");
    actions::tap(&mut c, json!({"target": "Share", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);

    let fake = phone(notes("Sketch"));
    let mut c = ctx_with(&fake, ruled(DENY_DELETE));
    actions::tap(&mut c, json!({"target": "Delete", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1, "another app's Delete goes out");
}

#[tokio::test(start_paused = true)]
async fn rules_t2_deny_by_selector() {
    let fake = phone(notes("Jotter"));
    let mut c =
        ctx_with(&fake, ruled("[[rules]]\napp = \"org.example.jotter\"\ndeny = ['label~=\"del\" role=button']\n"));
    let e = refused(actions::tap(&mut c, json!({"target": "100,730"})).await);
    assert_eq!(e.extra["rule"]["deny"], "label~=\"del\" role=button");
    assert_eq!(e.extra["label"], "Delete");
    actions::tap(&mut c, json!({"target": "300,730", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_t3_allow_list() {
    let fake = phone(notes("Jotter"));
    let mut c = ctx_with(&fake, ruled("[[rules]]\napp = \"org.example.jotter\"\nallow = [\"Share\"]\n"));
    let e = refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
    assert_eq!(e.extra["rule"], json!({"index": 0, "app": "org.example.jotter", "allow": ["Share"]}));
    assert_eq!(e.extra["label"], "Delete");
    refused(actions::tap(&mut c, json!({"target": "200,300"})).await);
    assert!(fake.gestures().is_empty());
    actions::tap(&mut c, json!({"target": "Share", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_t4_read_only_app() {
    let mut s = notes("Jotter");
    let mut field = el("f", "text_field", Some("Title"), (0.0, 100.0, 400.0, 40.0));
    field.focused = true;
    s.elements.push(field);
    let fake = phone(s);
    let mut c = ctx_with(&fake, ruled("[[rules]]\napp = \"org.example.jotter\"\nmode = \"read-only\"\n"));
    let e = refused(actions::tap(&mut c, json!({"target": "Share"})).await);
    assert_eq!(e.extra["rule"], json!({"index": 0, "app": "org.example.jotter", "mode": "read-only"}));
    refused(crate::typing::run(&mut c, json!({"text": "hi"})).await);
    refused(actions::key(&mut c, json!({"key": "Return"})).await);
    refused(c.session.press(super::drag((200.0, 600.0), (200.0, 200.0))).await.map(|_| Fields::new()));
    assert_eq!(fake.with(|s| (s.clip_sets.len(), s.key_presses.len())), (0, 0));
    assert!(fake.gestures().is_empty());
    let f = actions::read(&mut c, json!({})).await.unwrap();
    assert_eq!(f["apps"][0]["name"], "Jotter");
    // Leaving or opening the app is never judged.
    actions::button(&mut c, json!({"button": "home"})).await.unwrap();
    actions::launch(&mut c, json!({"app": "org.example.jotter"})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
    assert_eq!(fake.with(|s| s.launches.len()), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_t5_every_app_rule() {
    for app in ["Jotter", "Sketch", "Unlisted"] {
        let fake = phone(notes(app));
        let mut c = ctx_with(&fake, ruled("[[rules]]\napp = \"*\"\ndeny = [\"delete\"]\n"));
        let e = refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
        assert_eq!(e.extra["rule"]["app"], "*");
        actions::tap(&mut c, json!({"target": "Share", "no_wait": true})).await.unwrap();
        assert_eq!(fake.gestures().len(), 1, "{app}");
    }
}

#[tokio::test(start_paused = true)]
async fn rules_t6_money_guard_wins_over_allow() {
    let s = screen("Jotter", 400.0, 800.0, vec![el("pay", "button", Some("Pay $5"), (0.0, 700.0, 400.0, 60.0))]);
    let fake = phone(s);
    let mut c = ctx_with(&fake, ruled("[[rules]]\napp = \"org.example.jotter\"\nallow = [\"Pay\"]\n"));
    let e = actions::tap(&mut c, json!({"target": "Pay $5"})).await.unwrap_err();
    assert_eq!(e.code, "guarded_action");
    assert!(fake.gestures().is_empty());
}

/// Batches and scripts reach the phone through the same calls a daemon runs.
struct Calls<'a>(&'a mut crate::ctx::Ctx);

#[async_trait::async_trait]
impl crate::script::Calls for Calls<'_> {
    async fn call(&mut self, cmd: &str, args: serde_json::Value) -> serde_json::Value {
        crate::reply::envelope(crate::registry::script_call(self.0, cmd, args).await, 0)
    }
    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, serde_json::Value), serde_json::Value> {
        crate::ctx::front_apps(self.0).await.map_err(|f| f.to_json(0))
    }
    async fn end_recording(&mut self, _reason: &str) -> serde_json::Value {
        serde_json::Value::Null
    }
    async fn reset(&mut self, _reason: &str) {}
}

#[tokio::test(start_paused = true)]
async fn rules_t7_batch_and_script_stop_at_the_denied_step() {
    let fake = phone(notes("Jotter"));
    let mut c = ctx_with(&fake, ruled(DENY_DELETE));
    let steps = json!({"steps": [
        {"tap": {"selector": "Share", "settle": false, "no_wait": true}},
        {"tap": {"selector": "Delete", "settle": false, "no_wait": true}},
        {"tap": {"selector": "Share", "settle": false, "no_wait": true}},
    ]});
    let e = crate::batch::run(steps, &mut Calls(&mut c)).await.unwrap_err();
    assert_eq!(e.extra["reason"]["code"], "app_rule_refused");
    assert_eq!(e.extra["failed_step"]["index"], 2, "the second step, counted from 1");
    assert_eq!(fake.gestures().len(), 1, "nothing after the denied step");

    let e = crate::registry::script_call(&mut c, "tap", json!({"target": "Delete"})).await.unwrap_err();
    assert_eq!(e.code, "app_rule_refused");
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_t8_rules_hold_with_the_money_guard_off() {
    let fake = phone(notes("Jotter"));
    let mut c = ctx_with(&fake, ruled(&format!("[guard]\nenabled = false\n{DENY_DELETE}")));
    refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
    // A double tap's second touch cannot be judged.
    refused(actions::tap(&mut c, json!({"target": "Share", "double": true})).await);
    assert!(fake.gestures().is_empty());
    actions::tap(&mut c, json!({"target": "Share", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_t9_app_found_by_installed_name_or_refused_when_unknown() {
    // The reading has no bundle id: the shown name is looked up.
    let fake = phone(notes("Jotter"));
    assert_eq!(fake.with(|s| s.current.as_ref().unwrap().apps[0].bundle_id.clone()), None);
    let mut c = ctx_with(&fake, ruled(DENY_DELETE));
    refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
    // The installed apps cannot be listed: which app is in front is unknown.
    // (The money guard is off so the rules' lookup is the one that fails.)
    let fake = phone(notes("Jotter"));
    fake.with(|s| s.fail_app_list = Some(Fail::not_sent(crate::codes::APPS_FAILED, "no list")));
    let mut c = ctx_with(&fake, ruled(&format!("[guard]\nenabled = false\n{DENY_DELETE}")));
    let e = refused(actions::tap(&mut c, json!({"target": "Share"})).await);
    assert!(e.message.contains("cannot tell which app is in front"), "{}", e.message);
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn rules_t10_drag_from_a_denied_control_and_an_unreadable_screen() {
    let fake = phone(notes("Jotter"));
    let mut c = ctx_with(&fake, ruled(&format!("[guard]\nenabled = false\n{DENY_DELETE}")));
    let drag = super::drag;
    refused(c.session.press(drag((100.0, 730.0), (100.0, 300.0))).await.map(|_| Fields::new()));
    c.session.press(drag((200.0, 500.0), (200.0, 200.0))).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
    fake.with(|s| {
        s.current = None;
        s.changed = true;
    });
    let e = refused(c.session.press(super::tap_at(300.0, 730.0)).await.map(|_| Fields::new()));
    assert!(e.message.contains("the screen cannot be read"), "{}", e.message);
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_t11_app_installed_after_the_list_was_kept() {
    let fake = phone(notes("Jotter"));
    fake.with(|s| s.apps.retain(|a| a.name != "Jotter"));
    let mut c = ctx_with(&fake, ruled(DENY_DELETE));
    c.session.list_apps(false).await.unwrap();
    fake.with(|s| s.apps = installed());
    let e = refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
    assert_eq!(e.extra["app"], "org.example.jotter");
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn rules_t12_a_refusal_never_repeats_a_field_value() {
    let mut field = el("f", "text_field", None, (0.0, 100.0, 400.0, 40.0));
    field.focused = true;
    field.value = Some("tok-not-for-replies".into());
    let fake = phone(screen("Jotter", 400.0, 800.0, vec![field]));
    let mut c = ctx_with(&fake, ruled("[[rules]]\napp = \"*\"\ndeny = [\"role=text_field\"]\n"));
    let e = refused(actions::key(&mut c, json!({"key": "a"})).await);
    let text = e.to_json(0).to_string();
    assert!(!text.contains("tok-not-for-replies"), "{text}");
    assert_eq!(e.extra["element"]["id"], "f");
    assert!(e.extra.get("label").is_none());
}
