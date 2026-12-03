//! scripting.md §5: typing (items 36–39) and the clipboard.

use serde_json::{Value, json};

use super::{ctx, field_screen};
use crate::device::fake::{Fake, screen};
use crate::model::link::Clip;
use crate::reply::{Fields, Outcome, Res};

async fn type_case(before: Option<&str>, after: Option<&str>, args: Value) -> (Fake, Res<Fields>) {
    let fake = Fake::showing(field_screen(before));
    fake.with(|s| match after {
        Some(v) => s.answer((1, 42), 53, Ok(Some(json!(v)))),
        None => s.on_input.push_back(None),
    });
    let mut c = ctx(&fake);
    let r = crate::typing::run(&mut c, args).await;
    (fake, r)
}

#[tokio::test(start_paused = true)]
async fn scripting_t36_typing_observations_that_pass() {
    for after in ["30000", "₩ 30,000", "•••••", "corrected text", " \n "] {
        let (fake, r) = type_case(Some(""), Some(after), json!({"text": "30000", "submit": true})).await;
        let f = r.unwrap();
        assert_eq!(f["verified"], true, "{after}");
        assert_eq!(f["value_changed"], true);
        assert_eq!(f["submit_sent"], true);
        assert_eq!(f["value"], after);
        assert!(f.get("warning").is_none());
        let presses = fake.with(|s| s.key_presses.clone());
        assert_eq!(presses.len(), 2);
        assert_eq!((presses[0][0].usage, presses[0][0].mods()), (0x19, vec![0xE3]));
        assert_eq!(presses[1][0].usage, 0x28);
    }
}

#[tokio::test(start_paused = true)]
async fn scripting_t37_typing_warnings_withhold_return() {
    struct Scenario {
        story: &'static str,
        before: Option<&'static str>,
        after: Option<&'static str>,
        warning: &'static str,
    }
    let scenarios = [
        Scenario { story: "blank field stays blank", before: Some(""), after: Some(""), warning: "value_unchanged" },
        Scenario {
            story: "existing draft is not edited",
            before: Some("draft"),
            after: Some("draft"),
            warning: "value_unchanged",
        },
        Scenario { story: "result cannot be read", before: Some("draft"), after: None, warning: "value_unreadable" },
        Scenario {
            story: "there is no earlier value to compare",
            before: None,
            after: Some("hello"),
            warning: "value_change_unknown",
        },
        Scenario { story: "draft disappears", before: Some("draft"), after: Some(""), warning: "value_empty" },
    ];

    for Scenario { story, before, after, warning } in scenarios {
        let (phone, result) = type_case(before, after, json!({"text": "hello", "submit": true})).await;
        let error = result.unwrap_err();
        assert_eq!(error.code.as_str(), "type_not_verified", "{story}");
        assert_eq!(error.outcome, Outcome::Unknown, "{story}");
        assert_eq!(error.message, "the input was sent, but its effect is uncertain; Return was not sent", "{story}");
        assert_eq!(error.extra["warning"]["code"], warning, "{story}");
        assert_eq!(error.extra["sent"], true, "{story}");
        assert_eq!(error.extra["submit_sent"], false, "{story}");
        assert_eq!(error.extra["value"], json!(after), "{story}");
        assert_eq!(phone.with(|state| state.key_presses.len()), 1, "{story}: Return must be withheld");
    }
}

#[tokio::test(start_paused = true)]
async fn scripting_t38_clear_only_and_clear_with_text() {
    for before in [Some(""), Some("old"), None] {
        let (fake, r) = type_case(before, Some(""), json!({"text": "", "clear": true, "submit": true})).await;
        let f = r.unwrap();
        assert_eq!(f["submit_sent"], true, "{before:?}");
        assert_eq!(f["clipboard_restored"], true);
        assert!(f.get("warning").is_none());
        assert_eq!(fake.with(|s| (s.clip_sets.len(), s.clip_peeks)), (0, 0));
        let first = fake.with(|s| s.key_presses[0].clone());
        assert_eq!(first.iter().map(|k| k.usage).collect::<Vec<_>>(), vec![0x04, 0x2A]);
    }
    let (_, r) = type_case(Some("old"), Some("old"), json!({"text": "", "clear": true, "submit": true})).await;
    let e = r.unwrap_err();
    assert_eq!(e.extra["warning"]["code"], "clear_not_observed");
    assert_eq!(e.extra["submit_sent"], false);
    let (_, r) = type_case(Some("same"), Some("same"), json!({"text": "same", "clear": true, "submit": true})).await;
    let e = r.unwrap_err();
    assert_eq!(e.outcome, Outcome::Unknown);
    assert_eq!(e.extra["warning"]["code"], "value_unchanged");
}

#[tokio::test(start_paused = true)]
async fn scripting_t39_unreadable_value_without_submit() {
    let (_, r) = type_case(Some("old"), None, json!({"text": "hello"})).await;
    let f = r.unwrap();
    assert_eq!(f["verified"], false);
    assert_eq!(f["value"], Value::Null);
    assert_eq!(f["value_changed"], Value::Null);
    assert_eq!(f["screen_changed"], Value::Null);
    assert_eq!(f["warning"]["code"], "value_unreadable");
    assert_eq!(f["submit_sent"], false);
}

#[tokio::test(start_paused = true)]
async fn scripting_s5_1_clipboard_is_put_back_or_noted() {
    let fake = Fake::showing(field_screen(Some("")));
    fake.with(|s| {
        s.answer((1, 42), 53, Ok(Some(json!("hi"))));
        s.clipboard = Clip::Text("mine".into());
    });
    let mut c = ctx(&fake);
    let f = crate::typing::run(&mut c, json!({"text": "hi"})).await.unwrap();
    assert_eq!(f["clipboard_restored"], true);
    assert_eq!(fake.with(|s| s.clipboard.clone()), Clip::Text("mine".into()));
    let fake = Fake::showing(field_screen(Some("")));
    fake.with(|s| {
        s.answer((1, 42), 53, Ok(Some(json!("hi"))));
        s.clipboard = Clip::AppContent;
    });
    let mut c = ctx(&fake);
    let f = crate::typing::run(&mut c, json!({"text": "hi"})).await.unwrap();
    assert_eq!(f["clipboard_restored"], false);
    assert!(f["clipboard_note"].as_str().is_some_and(|n| !n.is_empty()));
    assert_eq!(fake.with(|s| s.clipboard.clone()), Clip::Text(String::new()));
    let e = {
        let fake = Fake::showing(screen("메모", 400.0, 800.0, vec![]));
        let mut c = ctx(&fake);
        crate::typing::run(&mut c, json!({"text": "hi"})).await.unwrap_err()
    };
    assert_eq!((e.code.as_str(), e.message.as_str()), ("no_focused_field", "no text field has the keyboard right now"));
}
