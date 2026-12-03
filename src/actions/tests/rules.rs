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
