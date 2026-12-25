//! Script recordings driven through a real daemon over its socket: the
//! phone is fake, the disk faults are below the daemon, and `ifa stop`
//! and the next daemon start are the real ones.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use serde_json::json;

use super::drafts::typed;
use super::*;
use crate::client::{Endpoint, Opts, Stop, request_at, stop_at};
use crate::daemon::{Setup, serve_phone};
use crate::paths::fake as disk;

/// A daemon for `udid` with its lock, socket and drafts in `state`, its
/// scripts in `scripts`, on `fake`.
fn setup(udid: &str, state: &Path, scripts: &Path, fake: &Fake) -> Setup {
    let fake = fake.clone();
    Setup {
        udid: udid.into(),
        state: state.to_path_buf(),
        drafts: drafts_dir(state),
        scripts: scripts.to_path_buf(),
        pause_file: None,
        config: Arc::new(Config::default()),
        link: Box::new(move |_, _| fake.link()),
    }
}

fn drafts_dir(state: &Path) -> PathBuf {
    state.join("record-script")
}

/// Run the daemon of `setup` while `body` runs; `body` stops it.
async fn with_daemon(setup: Setup, body: impl Future<Output = ()>) {
    let (served, ()) = tokio::join!(serve_phone(setup), body);
    served.unwrap();
}

/// One `record_script` request, as the CLI and MCP send it.
async fn call(ep: &Endpoint, args: Value) -> Value {
    let opts = Opts { stamp: crate::build::stamp(), spawn: false, pause_file: None, default_scope: false };
    request_at(ep, "record_script", args, &opts).await.unwrap()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Wait until the daemon has read every queued screen and written the
/// draft that shows `text`.
async fn settled(fake: &Fake, state: &Path, text: &str) {
    until("the queued screens", || fake.with(|s| s.reads.is_empty())).await;
    until(text, || drafts_in(&drafts_dir(state)).iter().any(|d| std::fs::read_to_string(d).unwrap().contains(text)))
        .await;
}

/// R5: the daemon's files are named by the ASCII-lowercased UDID, so the
/// CLI and MCP reach one daemon however the UDID is spelled.
#[tokio::test]
async fn udid_spellings_reach_one_daemon() {
    // Real case: a person runs `ifa --udid FAKE-0001 record-script start` and an agent then calls `ifa_record_script` with `udid: fake-0001`.
    let state = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let st = state.path();
    std::fs::write(st.join("Case"), "").unwrap();
    let folds_case = st.join("case").exists();
    std::fs::remove_file(st.join("Case")).unwrap();
    assert!(!(cfg!(target_os = "linux") && folds_case), "Linux runs this on a case-sensitive folder");
    let fake = phone(settings_home(), &[general()]);
    let (upper, lower) = (Endpoint::in_dir(st, "FAKE-0001"), Endpoint::in_dir(st, "fake-0001"));
    with_daemon(setup("FAKE-0001", st, scripts.path(), &fake), async {
        let r = call(&upper, json!({"action": "start", "name": "r5"})).await;
        assert_eq!(r["state"], "recording", "{r}");
        let e = serve_phone(setup("fake-0001", st, scripts.path(), &fake)).await.unwrap_err();
        assert!(e.contains("already running"), "{e}");
        let r = call(&lower, json!({"action": "status"})).await;
        assert_eq!((&r["state"], &r["name"]), (&json!("recording"), &json!("r5")), "{r}");
        let on_disk: Vec<String> = names(st).into_iter().filter(|n| n != "record-script").collect();
        let files: &[&str] = if cfg!(unix) { &["sock", "pid", "lock"] } else { &["pid"] };
        for ext in files {
            assert!(on_disk.contains(&format!("fake-0001.{ext}")), "{on_disk:?}");
        }
        assert!(on_disk.iter().all(|n| n.starts_with("fake-0001.")), "{on_disk:?}");
        assert_eq!(stop_at(&lower).await, Stop::Stopped);
    })
    .await;
}

/// R1: two recordings of one name and text whose `stop` could not publish
/// are two scripts after the next daemon start: a target is a recording's
/// own publish only through its own link.
#[tokio::test]
async fn two_recordings_of_one_name_and_text_publish_two_scripts() {
    // Real case: the scripts folder is blocked by a file; the person records the same Settings flow twice under `same`, each `stop` fails, `ifa stop` ends the daemon, then the folder is fixed.
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let st = state.path();
    let ep = Endpoint::in_dir(st, "FAKE");
    let blocked = dir.path().join("file");
    std::fs::write(&blocked, "").unwrap();
    let scripts = blocked.join("scripts");
    for _ in 0..2 {
        let fake = phone(settings_home(), &[general()]);
        // Without an app list both texts launch by name, whenever the draft is written last.
        fake.with(|s| s.apps.clear());
        with_daemon(setup("FAKE", st, &scripts, &fake), async {
            call(&ep, json!({"action": "start", "name": "same"})).await;
            settled(&fake, st, "일반").await;
            let r = call(&ep, json!({"action": "stop"})).await;
            assert_eq!(r["error"]["code"], "write_failed", "{r}");
            assert_eq!(stop_at(&ep).await, Stop::Stopped);
        })
        .await;
    }
    assert_eq!(names(&drafts_dir(st)).len(), 2, "both recordings are left: {:?}", names(&drafts_dir(st)));
    let good = dir.path().join("good");
    let fake = phone(settings_home(), &[]);
    with_daemon(setup("FAKE", st, &good, &fake), async {
        let r = call(&ep, json!({"action": "status"})).await;
        let told: Vec<&str> = r["recovered"].as_array().unwrap().iter().map(|v| v["path"].as_str().unwrap()).collect();
        assert_eq!(told.len(), 2, "{r}");
        assert_eq!(told[0], good.join("same.js").to_string_lossy());
        assert!(Path::new(told[1]).file_name().unwrap().to_string_lossy().starts_with("recorded-"), "{r}");
        let texts = told.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect::<Vec<_>>();
        assert_eq!(texts[0], texts[1]);
        assert_eq!(stop_at(&ep).await, Stop::Stopped);
    })
    .await;
    assert_eq!(names(&good).len(), 2, "two scripts and no link left: {:?}", names(&good));
    assert!(names(&drafts_dir(st)).is_empty());
}

/// R13: a dropped draft whose folder sync fails is retried by its own path:
/// the next recording's draft is never touched, and the next daemon start
/// publishes it.
#[cfg(unix)]
#[tokio::test]
async fn a_dropped_draft_never_touches_the_next_recording() {
    // Real case: the state disk fails a folder sync just as a typed value must be hidden; the person fixes the folder, records again, runs `ifa stop`, and the daemon starts again.
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let st = state.path();
    let drafts = drafts_dir(st);
    let ep = Endpoint::in_dir(st, "FAKE");
    let fake = phone(settings_home(), &[general()]);
    let mut new_text = String::new();
    with_daemon(setup("FAKE", st, dir.path(), &fake), async {
        call(&ep, json!({"action": "start", "name": "old"})).await;
        settled(&fake, st, "일반").await;
        let old = draft(&drafts);
        // `일반` is typed; the write that must hide it cannot sync its folder.
        mode(&drafts, 0o300);
        disk::fail_sync(&drafts, true);
        fake.with(|s| s.reads.push_back(Ok(typed("일반"))));
        until("the old draft's removal", || !old.exists()).await;
        mode(&drafts, 0o700);
        let r = call(&ep, json!({"action": "status"})).await;
        assert_eq!(r["error"]["code"], "write_failed", "{r}");
        disk::fail_sync(&drafts, false);

        // A new recording starts and runs, then the daemon is stopped.
        fake.with(|s| {
            s.reads.push_back(Ok(settings_home()));
            s.reads.push_back(Ok(general()));
            s.reads.push_back(Ok(general()));
        });
        let r = call(&ep, json!({"action": "start", "name": "new"})).await;
        assert_eq!(r["state"], "recording", "{r}");
        settled(&fake, st, "일반").await;
        let new = draft(&drafts);
        assert_ne!(new, old);
        new_text = std::fs::read_to_string(&new).unwrap();
        assert_eq!(stop_at(&ep).await, Stop::Stopped);
    })
    .await;
    let new = draft(&drafts);
    assert_eq!(std::fs::read_to_string(&new).unwrap(), new_text, "the new draft is intact");
    let fake = phone(settings_home(), &[]);
    with_daemon(setup("FAKE", st, dir.path(), &fake), async {
        let r = call(&ep, json!({"action": "status"})).await;
        assert_eq!(r["recovered"], json!([{"path": dir.path().join("new.js").to_string_lossy()}]), "{r}");
        assert_eq!(stop_at(&ep).await, Stop::Stopped);
    })
    .await;
    assert_eq!(names(dir.path()), ["new.js"]);
}
