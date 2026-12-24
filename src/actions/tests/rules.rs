//! guard.md §3 (app rules), through actions, the gate, batches and scripts.
//! Bundle ids here are made up.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{ctx_with, drag, field_screen, guarded, system, tap_at};
use crate::actions;
use crate::config::Config;
use crate::ctx::Ctx;
use crate::device::fake::{Fake, el, screen};
use crate::model::gesture::Gesture;
use crate::model::link::{AppEntry, Fresh};
use crate::model::tree::Screen;
use crate::registry::script_call;
use crate::reply::{Fail, Fields, Outcome, Res};

const NOTES: &str = "test.fixture.notes";
const OTHER: &str = "test.fixture.other";

/// A screen of the app `bundle`: Edit at the top, Delete at the bottom.
fn notes(bundle: Option<&str>) -> Screen {
    let mut s = screen(
        "Notes",
        400.0,
        800.0,
        vec![
            el("e", "button", Some("Edit"), (0.0, 0.0, 400.0, 60.0)),
            el("s", "button", Some("Share"), (0.0, 300.0, 400.0, 60.0)),
            el("d", "button", Some("Delete"), (0.0, 700.0, 400.0, 60.0)),
        ],
    );
    s.apps[0].bundle_id = bundle.map(String::from);
    s
}

fn rules(text: &str) -> Config {
    Config::parse(text).unwrap()
}

fn deny_delete(app: &str) -> Config {
    rules(&format!("[[rules]]\napp = \"{app}\"\ndeny = [\"Delete\"]\n"))
}

fn refused(r: Res<Fields>) -> Fail {
    let e = r.unwrap_err();
    assert_eq!(e.code, "app_rule_refused", "{e:?}");
    assert_eq!(e.outcome, Outcome::NotSent, "{e:?}");
    e
}

fn ok(r: Res<()>) -> Res<Fields> {
    r.map(|_| Fields::new())
}

async fn switched_to_notes(config: Config) -> (Fake, Ctx) {
    let fake = Fake::showing(screen("Other", 400.0, 800.0, vec![]));
    fake.with(|s| {
        s.apps = vec![
            AppEntry { bundle_identifier: OTHER.into(), name: "Other".into(), ..Default::default() },
            AppEntry { bundle_identifier: NOTES.into(), name: "Notes".into(), ..Default::default() },
        ];
        s.input_open = true;
    });
    let mut c = ctx_with(&fake, config);
    actions::read(&mut c, json!({})).await.unwrap();
    fake.with(|s| s.reads.push_back(Ok(notes(None))));
    (fake, c)
}

#[tokio::test(start_paused = true)]
async fn rules_coordinate_tap_checks_the_app_in_front_after_a_switch() {
    let (fake, mut c) = switched_to_notes(deny_delete(NOTES)).await;
    let e = refused(actions::tap(&mut c, json!({"target": "200,730"})).await);
    assert_eq!(e.extra["app"], NOTES);
    assert_eq!(e.extra["label"], "Delete");
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn rules_key_checks_the_app_in_front_after_a_switch() {
    let config = rules(&format!("[[rules]]\napp = \"{NOTES}\"\nmode = \"read-only\"\n"));
    let (fake, mut c) = switched_to_notes(config).await;
    let e = refused(actions::key(&mut c, json!({"key": "a"})).await);
    assert_eq!(e.extra["app"], NOTES);
    assert!(e.message.contains("the app is read-only"));
    assert_eq!(fake.with(|s| (s.key_presses.len(), s.gestures.len())), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn rules_deny_word_refuses_delete_in_that_app_only() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    let e = refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
    assert_eq!(crate::reply::exit_code(&e.to_json(0)), 1);
    assert_eq!(e.extra["app"], NOTES);
    assert_eq!(e.extra["rule"]["index"], 0);
    assert_eq!(e.extra["rule"]["app"], NOTES);
    assert_eq!(e.extra["label"], "Delete");
    assert_eq!(e.extra["element"]["id"], "d");
    assert!(e.message.contains("app rule 0") && e.message.contains("deny \"Delete\""), "{}", e.message);
    // By point too.
    refused(actions::tap(&mut c, json!({"target": "200,730"})).await);
    assert!(fake.gestures().is_empty());
    // Other controls in the app, and Delete in another app, go out.
    actions::tap(&mut c, json!({"target": "Edit", "no_wait": true})).await.unwrap();
    let fake = Fake::showing(notes(Some(OTHER)));
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    actions::tap(&mut c, json!({"target": "Delete", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_deny_by_selector() {
    let mut s = notes(Some(NOTES));
    s.elements.push(el("t", "text", Some("Trash"), (0.0, 500.0, 400.0, 60.0)));
    s.elements.push(el("tb", "button", Some("Trash"), (0.0, 600.0, 400.0, 60.0)));
    let fake = Fake::showing(s);
    let config = rules(&format!("[[rules]]\napp = \"{NOTES}\"\ndeny = [{{ label = \"Trash\", role = \"button\" }}]\n"));
    let mut c = ctx_with(&fake, config);
    let e = refused(actions::tap(&mut c, json!({"target": "200,630"})).await);
    assert_eq!(e.extra["element"]["id"], "tb");
    assert!(e.message.contains("{label=\"Trash\" role=button}"), "{}", e.message);
    // The text with the same label is not a button: sent.
    actions::tap(&mut c, json!({"target": "200,530", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_allow_list() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let mut c = ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\nallow = [\"edit\"]\n")));
    actions::tap(&mut c, json!({"target": "Edit", "no_wait": true})).await.unwrap();
    let e = refused(actions::tap(&mut c, json!({"target": "Share"})).await);
    assert!(e.message.contains("not in its allow list"), "{}", e.message);
    assert_eq!(e.extra["label"], "Share");
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_read_only_app() {
    let mut s = field_screen(Some(""));
    s.apps[0].bundle_id = Some(NOTES.into());
    s.apps[0].pid = 100;
    s.elements.push(el("b", "button", Some("Edit"), (0.0, 700.0, 400.0, 60.0)));
    let fake = Fake::showing(s);
    let mut c = ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\nmode = \"read-only\"\n")));
    let e = refused(actions::tap(&mut c, json!({"target": "Edit"})).await);
    assert!(e.message.contains("the app is read-only"), "{}", e.message);
    refused(crate::typing::run(&mut c, json!({"text": "hi"})).await);
    refused(actions::key(&mut c, json!({"key": "Return"})).await);
    refused(actions::scroll(&mut c, json!({"direction": "down"})).await);
    assert_eq!(fake.with(|s| (s.gestures.len(), s.key_presses.len(), s.clip_sets.len())), (0, 0, 0));
    // Reading, a launch and a hardware button go out.
    actions::read(&mut c, json!({})).await.unwrap();
    actions::launch(&mut c, json!({"app": NOTES})).await.unwrap();
    actions::button(&mut c, json!({"button": "home"})).await.unwrap();
    assert_eq!(fake.with(|s| s.launches.len()), 1);
    assert!(matches!(fake.gestures()[..], [Gesture::Button { .. }]));
}

#[tokio::test(start_paused = true)]
async fn rules_star_applies_to_every_app() {
    for bundle in [NOTES, OTHER] {
        let fake = Fake::showing(notes(Some(bundle)));
        let mut c = ctx_with(&fake, deny_delete("*"));
        let e = refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
        assert_eq!((e.extra["app"].as_str(), e.extra["rule"]["app"].as_str()), (Some(bundle), Some("*")));
        actions::tap(&mut c, json!({"target": "Edit", "no_wait": true})).await.unwrap();
        assert_eq!(fake.gestures().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn rules_hold_with_the_guard_off() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let config = rules(&format!("[guard]\nenabled = false\n[[rules]]\napp = \"{NOTES}\"\ndeny = [\"Delete\"]\n"));
    let mut c = ctx_with(&fake, config);
    refused(actions::tap(&mut c, json!({"target": "200,730"})).await);
    refused(actions::tap(&mut c, json!({"target": "Edit", "double": true})).await);
    refused(ok(c.session.press(tap_at(f64::NAN, 10.0)).await));
    assert!(fake.gestures().is_empty());
    actions::tap(&mut c, json!({"target": "Edit", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_resolve_the_app_by_installed_name() {
    let entry =
        |bundle: &str| AppEntry { bundle_identifier: bundle.into(), name: "Notes".into(), ..Default::default() };
    let fake = Fake::showing(notes(None));
    fake.with(|s| s.apps = vec![entry(NOTES)]);
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    let e = refused(actions::tap(&mut c, json!({"target": "Delete"})).await);
    assert_eq!(e.extra["app"], NOTES);
    // An app installed since with the same name: the list is asked anew, so the name no longer tells.
    fake.with(|s| s.apps.push(entry(OTHER)));
    let e = refused(actions::tap(&mut c, json!({"target": "Edit"})).await);
    assert!(e.message.contains("cannot tell which app is in front"), "{}", e.message);
    // A list that cannot be had does not tell either.
    fake.with(|s| {
        s.apps = vec![entry(OTHER)];
        s.fail_app_list = Some(Fail::not_sent(crate::codes::APPS_FAILED, "gone"));
    });
    let e = refused(actions::tap(&mut c, json!({"target": "Edit"})).await);
    assert!(e.message.contains("cannot tell which app is in front"), "{}", e.message);
    assert!(fake.gestures().is_empty());
    // A name two apps share, or one no app has, does not tell the app.
    for apps in [vec![entry(NOTES), entry(OTHER)], vec![]] {
        let fake = Fake::showing(notes(None));
        fake.with(|s| s.apps = apps);
        let mut c = ctx_with(&fake, deny_delete(NOTES));
        let e = refused(actions::tap(&mut c, json!({"target": "Edit"})).await);
        assert!(e.message.contains("cannot tell which app is in front"), "{}", e.message);
        assert!(fake.gestures().is_empty());
    }
    // The other app by name: sent.
    let fake = Fake::showing(notes(None));
    fake.with(|s| s.apps = vec![entry(OTHER)]);
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    actions::tap(&mut c, json!({"target": "Delete", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_drag_starting_on_a_denied_control() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    let e = refused(ok(c.session.press(drag((200.0, 730.0), (200.0, 200.0))).await));
    assert_eq!(e.extra["label"], "Delete");
    c.session.press(drag((200.0, 200.0), (200.0, 600.0))).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_refuse_on_an_unreadable_screen() {
    // The guard lets one blind touch close a system panel; a rule cannot
    // judge it.
    let fake = Fake::showing(system(screen("x", 400.0, 800.0, vec![])));
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    c.session.reading(Fresh::Force, false, Default::default()).await.unwrap();
    fake.with(|s| {
        s.current = None;
        s.changed = true;
    });
    let e = refused(ok(c.session.press(tap_at(10.0, 10.0)).await));
    assert!(e.message.contains("cannot read"), "{}", e.message);
    // With the guard off the rule reads for itself.
    let fake = Fake::new();
    let config = rules(&format!("[guard]\nenabled = false\n[[rules]]\napp = \"{NOTES}\"\ndeny = [\"Delete\"]\n"));
    let mut c = ctx_with(&fake, config);
    refused(ok(c.session.press(tap_at(10.0, 10.0)).await));
    assert!(fake.gestures().is_empty());
    // Without rules nothing changes: the guard-off touch goes out unread.
    let fake = Fake::new();
    let mut c = ctx_with(&fake, rules("[guard]\nenabled = false\nrules = []\n"));
    c.session.press(tap_at(10.0, 10.0)).await.unwrap();
    assert_eq!((fake.gestures().len(), fake.with(|s| s.phone_reads)), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn rules_never_let_through_what_the_guard_refuses() {
    let mut s = notes(Some(NOTES));
    s.elements.push(el("m", "button", Some("송금"), (0.0, 400.0, 400.0, 60.0)));
    let fake = Fake::showing(s);
    let mut c = ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\nallow = [\"송금\"]\n")));
    guarded(actions::tap(&mut c, json!({"target": "송금"})).await);
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn rules_typing_and_return_judge_the_focused_field() {
    let mut s = field_screen(Some(""));
    s.apps[0].bundle_id = Some(NOTES.into());
    s.elements.push(el("d", "button", Some("Delete"), (0.0, 700.0, 400.0, 60.0)));
    let fake = Fake::showing(s.clone());
    // Typing into an allowed field goes out; Return beside Delete does not.
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    actions::key(&mut c, json!({"key": "a"})).await.unwrap();
    let e = refused(actions::key(&mut c, json!({"key": "Return"})).await);
    assert!(e.message.contains("submitting while denied \"Delete\""), "{}", e.message);
    // A field that is not allowed takes no text.
    let fake = Fake::showing(s.clone());
    let mut c = ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\nallow = [\"Title\"]\n")));
    let e = refused(actions::key(&mut c, json!({"key": "a"})).await);
    assert_eq!(e.extra["label"], "검색");
    assert_eq!(fake.with(|s| s.key_presses.len()), 0);
    // A key tapped on the on-screen keyboard types into the focused field too.
    s.elements.push(el("k", "key", Some("a"), (0.0, 600.0, 40.0, 40.0)));
    s.elements.push(el("r", "key", Some("return"), (300.0, 600.0, 100.0, 40.0)));
    let fake = Fake::showing(s.clone());
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    actions::tap(&mut c, json!({"target": "label=a role=key", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
    for rule in ["deny = [{ role = \"text_field\" }]", "allow = [\"Title\"]"] {
        let fake = Fake::showing(s.clone());
        let mut c = ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\n{rule}\n")));
        let e = refused(actions::tap(&mut c, json!({"target": "label=a role=key"})).await);
        assert_eq!(e.extra["label"], "검색", "{rule}");
        assert!(fake.gestures().is_empty(), "{rule}");
    }
}

/// A calculator's keypad: `key` elements, no system keyboard.
fn calculator() -> Screen {
    let mut one = el("1", "key", Some("1"), (0.0, 400.0, 100.0, 90.0));
    one.identifier = Some("One".into());
    let mut two = el("2", "key", Some("2"), (100.0, 400.0, 100.0, 90.0));
    two.identifier = Some("Two".into());
    let mut s = screen("Calculator", 400.0, 800.0, vec![one, two]);
    s.apps[0].bundle_id = Some(NOTES.into());
    s
}

#[tokio::test(start_paused = true)]
async fn rules_app_keys_are_judged_as_controls_and_system_keys_as_typing() {
    // Real case: Calculator's digit buttons carry the keyboard-key trait, so
    // the phone reports them as `key` with no text field focused.
    let allow_one = || rules(&format!("[[rules]]\napp = \"{NOTES}\"\nallow = [{{ identifier = \"One\" }}]\n"));
    let fake = Fake::showing(calculator());
    let mut c = ctx_with(&fake, allow_one());
    actions::tap(&mut c, json!({"target": "id=One", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
    let e = refused(actions::tap(&mut c, json!({"target": "id=Two"})).await);
    assert!(e.message.contains("not in its allow list"), "{}", e.message);
    assert_eq!(fake.gestures().len(), 1);
    // A deny-only rule leaves the keypad alone.
    let fake = Fake::showing(calculator());
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    actions::tap(&mut c, json!({"target": "id=Two", "no_wait": true})).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
    // The system keyboard (its Return key shows) with no focused field: what
    // a key types into is unknown, so it is refused.
    let mut s = calculator();
    s.elements.push(el("r", "key", Some("return"), (300.0, 700.0, 100.0, 90.0)));
    let fake = Fake::showing(s);
    let mut c = ctx_with(&fake, allow_one());
    let e = refused(actions::tap(&mut c, json!({"target": "id=One"})).await);
    assert!(e.message.contains("no focused field"), "{}", e.message);
    assert!(fake.gestures().is_empty());
}

/// A form whose focused field "Amount" shows the iOS number pad: digit keys
/// and no Return key.
fn number_pad() -> Screen {
    let mut amount = el("a", "text_field", Some("Amount"), (0.0, 100.0, 400.0, 44.0));
    amount.identifier = Some("Amount".into());
    amount.focused = true;
    let mut els = vec![amount];
    for (i, d) in ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"].iter().enumerate() {
        let (x, y) = ((i % 3) as f64 * 130.0, 450.0 + (i / 3) as f64 * 80.0);
        els.push(el(&format!("k{d}"), "key", Some(d), (x, y, 130.0, 80.0)));
    }
    let mut s = screen("Notes", 400.0, 800.0, els);
    s.apps[0].bundle_id = Some(NOTES.into());
    s
}

fn title_field() -> Screen {
    let mut field = el("title", "text_field", Some("Title"), (0.0, 100.0, 400.0, 44.0));
    field.focused = true;
    field.identifier = Some("Title".into());
    field.value = Some(String::new());
    field.key = Some((1, 42));
    let mut s = screen("Notes", 400.0, 800.0, vec![field]);
    s.apps[0].bundle_id = Some(NOTES.into());
    s
}

fn deny_amount() -> Config {
    rules(&format!("[[rules]]\napp = \"{NOTES}\"\ndeny = [{{ id = \"Amount\" }}]\n"))
}

#[tokio::test(start_paused = true)]
async fn rules_key_checks_the_field_on_one_fresh_full_reading() {
    let fake = Fake::showing(title_field());
    let mut c = ctx_with(&fake, deny_amount());
    actions::read(&mut c, json!({"full": true})).await.unwrap();
    fake.with(|s| s.reads.push_back(Ok(number_pad())));

    let e = refused(actions::key(&mut c, json!({"key": "a"})).await);
    assert_eq!(e.extra["element"]["id"], "a");
    assert!(c.session.latest().unwrap().full);
    assert_eq!(fake.with(|s| (s.phone_reads, s.key_presses.len())), (2, 0));
}

#[tokio::test(start_paused = true)]
async fn rules_type_checks_identifiers_once_per_input_and_withholds_return() {
    let fake = Fake::showing(title_field());
    fake.with(|s| {
        s.answer((1, 42), 53, Ok(Some(json!("a"))));
        s.on_input.push_back(Some(number_pad()));
    });
    let mut c = ctx_with(&fake, deny_amount());
    let e = refused(crate::typing::run(&mut c, json!({"text": "a", "submit": true})).await);
    assert_eq!(e.extra["element"]["id"], "a");
    assert_eq!(e.extra["return_sent"], false);
    // Before paste, before Return, and after closing the keyboard.
    assert_eq!(fake.with(|s| (s.phone_reads, s.key_presses.len())), (3, 1));
}

#[tokio::test(start_paused = true)]
async fn rules_number_pad_keys_type_into_the_focused_field() {
    // Real case: a banking app's amount field shows the number pad, which has
    // no Return key; its digits still type into the focused field.
    let digit = json!({"target": {"label": "1", "role": "key"}, "no_wait": true});
    let fake = Fake::showing(number_pad());
    let mut c =
        ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\ndeny = [{{ identifier = \"Amount\" }}]\n")));
    let e = refused(actions::tap(&mut c, digit.clone()).await);
    assert_eq!(e.extra["element"]["id"], "a", "{e:?}");
    assert!(fake.gestures().is_empty());
    let fake = Fake::showing(number_pad());
    let mut c = ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\nallow = [\"Title\"]\n")));
    refused(actions::tap(&mut c, digit.clone()).await);
    assert!(fake.gestures().is_empty());
    let fake = Fake::showing(number_pad());
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    actions::tap(&mut c, digit).await.unwrap();
    assert_eq!(fake.gestures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn rules_a_broken_selector_refuses_everything() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let mut c = ctx_with(&fake, rules("[[rules]]\napp = \"a\"\ndeny = [{ label_regex = \"(\" }]\n"));
    let e = refused(actions::tap(&mut c, json!({"target": "Edit"})).await);
    assert!(e.message.contains("failed to load: rules[0].deny[0]"), "{}", e.message);
    refused(actions::key(&mut c, json!({"key": "a"})).await);
    assert_eq!(fake.with(|s| (s.phone_reads, s.gestures.len(), s.key_presses.len())), (3, 0, 0));
}

/// Batch and script calls straight on a context, as the daemon runs them.
struct Direct<'a>(&'a mut Ctx);

#[async_trait]
impl crate::script::Calls for Direct<'_> {
    async fn call(&mut self, cmd: &str, args: Value) -> Value {
        crate::reply::envelope(script_call(self.0, cmd, args).await, 0)
    }
    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
        crate::ctx::front_apps(self.0).await.map_err(|f| f.to_json(0))
    }
    async fn end_recording(&mut self, _reason: &str) -> Value {
        Value::Null
    }
    async fn reset(&mut self, _reason: &str) {}
    async fn ready(&mut self, _deadline: tokio::time::Instant) -> crate::reply::Fields {
        unreachable!("these runs never ask for the readiness check")
    }
}

#[tokio::test(start_paused = true)]
async fn rules_batch_stops_at_the_denied_step() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    let steps = json!({"steps": [{"tap": "Delete"}, {"tap": "Edit"}]});
    let e = crate::batch::run(steps, &mut Direct(&mut c)).await.unwrap_err();
    assert_eq!(e.code, "step_failed");
    assert_eq!(e.extra["reason"]["code"], "app_rule_refused");
    assert_eq!(e.extra["failed_step"]["index"], 1);
    assert!(fake.gestures().is_empty());

    refused(script_call(&mut c, "tap", json!({"target": "Delete"})).await);
    assert!(fake.gestures().is_empty());
}

// Scripts run on a thread of their own with a real time limit, so this one
// runs on real time.
#[tokio::test]
async fn rules_script_denied_call_fails() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let mut c = ctx_with(&fake, deny_delete(NOTES));
    let limits = || crate::script::Limits { timeout_secs: 20, memory_mb: 64 };
    let code = "try { tap('Delete'); return 'sent' } catch (e) { return e.code }";
    let f = crate::script::run(json!({"code": code}), limits(), &mut Direct(&mut c)).await.unwrap();
    assert_eq!(f["outputs"]["result"], "app_rule_refused", "{f:?}");
    let e = crate::script::run(json!({"code": "tap('Delete')"}), limits(), &mut Direct(&mut c)).await.unwrap_err();
    assert_eq!((e.code.as_str(), &e.extra["reason"]["code"]), ("script_failed", &json!("app_rule_refused")));
    assert!(fake.gestures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn rules_none_or_empty_gate_as_before() {
    for config in [Config::default(), rules("rules = []")] {
        let fake = Fake::showing(notes(None));
        let mut c = ctx_with(&fake, config);
        actions::tap(&mut c, json!({"target": "Delete", "no_wait": true})).await.unwrap();
        assert_eq!(fake.gestures().len(), 1);
        assert_eq!(fake.with(|s| s.phone_reads), 2);
        actions::key(&mut c, json!({"key": "a"})).await.unwrap();
        assert_eq!(fake.with(|s| s.phone_reads), 3);
    }
}

/// What a link does cannot be judged, so an app with any rule opens none.
#[tokio::test(start_paused = true)]
async fn a_launch_link_is_refused_for_an_app_with_rules() {
    let fake = Fake::showing(notes(Some(NOTES)));
    let mut c = ctx_with(&fake, rules(&format!("[[rules]]\napp = \"{NOTES}\"\ndeny = [\"Delete\"]")));
    let e = actions::launch(&mut c, json!({"app": NOTES, "url": "notes://x"})).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.outcome), ("app_rule_refused", Outcome::NotSent));
    assert_eq!(fake.with(|s| s.launches.len()), 0);
    actions::launch(&mut c, json!({"app": NOTES})).await.unwrap();
    actions::launch(&mut c, json!({"app": OTHER, "url": "other://x"})).await.unwrap();
    assert_eq!(fake.with(|s| s.launches.len()), 2);
}
