//! scripting.md §1.7, one draft file per recording: each `start` makes its
//! own draft, only that file is ever made unpublishable, and recovery
//! handles every draft of the phone in start order.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::paths::fake as disk;
use crate::record::script as rs;

/// A new draft of the fake phone in `st` holding `content`.
fn put(st: &Path, content: &str) -> PathBuf {
    let p = rs::new_draft(st, "fake").unwrap();
    std::fs::write(&p, content).unwrap();
    p
}

/// The general screen with `v` typed into a search field.
pub(super) fn typed(v: &str) -> crate::model::tree::Screen {
    let mut s = general();
    let mut f = el("f", "search_field", Some("검색"), (0.0, 150.0, 400.0, 44.0));
    f.value = Some(v.into());
    s.elements.push(f);
    s
}

/// Poll the recording until the fake phone's queue is used up.
async fn poll_all(fake: &Fake, c: &mut Ctx) {
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
}

#[test]
fn recovery_cases() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (d, st) = (dir.path(), state.path());

    // The same text under its start name, never published by this recording: a free name.
    std::fs::write(d.join("done.js"), "// x\ntap(1);\n").unwrap();
    put(st, "done\n// x\ntap(1);\n");
    let rec = rs::recover("FAKE", st, d);
    let name = rec[0].path.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.starts_with("recorded-"), "{name}");
    assert_eq!(std::fs::read_to_string(&rec[0].path).unwrap(), "// x\ntap(1);\n");
    assert_eq!(names(d).len(), 2);

    // Its start name taken by another file: a free name.
    put(st, "done\n// y\n");
    let rec = rs::recover("FAKE", st, d);
    assert!(rec[0].path.file_name().unwrap().to_string_lossy().starts_with("recorded-"));
    assert_eq!(std::fs::read_to_string(d.join("done.js")).unwrap(), "// x\ntap(1);\n");
    assert_eq!(std::fs::read_to_string(&rec[0].path).unwrap(), "// y\n");
    crate::paths::assert_private(&rec[0].path);

    // No name given at start: a free name.
    put(st, "\n// z\n");
    let rec = rs::recover("FAKE", st, d);
    assert!(rec[0].path.file_name().unwrap().to_string_lossy().starts_with("recorded-"));
    assert_eq!(names(d).len(), 4);

    // Empty, or with a `.hidden` file: removed, never published, and reported.
    let empty = put(st, "empty\n");
    let marked = put(st, "marked\n// geheim-Wx42\n");
    std::fs::write(marked.with_extension("hidden"), "").unwrap();
    assert_eq!(rs::recover("FAKE", st, d), [rs::Recovered::removed(empty), rs::Recovered::removed(marked)]);
    assert!(names(st).is_empty());
    assert_eq!(names(d).len(), 4);

    // Another phone's draft (even one whose UDID starts with this one's) is left alone.
    rs::new_draft(st, "fake-2").map(|p| std::fs::write(p, "other\n// o\n")).unwrap().unwrap();
    assert!(rs::recover("FAKE", st, d).is_empty());
    assert_eq!(names(st).len(), 1);
    assert_eq!(rs::recover("FAKE-2", st, d), [rs::Recovered::published(d.join("other.js"))]);

    // Older names, other files, a folder and a link named like a draft: untouched.
    let hex = crate::paths::hex32();
    let left = [
        "FAKE.draft".to_string(),
        "FAKE.hidden".into(),
        format!("FAKE-{hex}.claim"),
        format!("fake.{:020}-{hex}.draft.tmp", 1),
        format!("fake.{:020}-{hex}.js", 1),
    ];
    for f in &left {
        std::fs::write(st.join(f), "left\n// l\n").unwrap();
    }
    std::fs::create_dir(st.join(format!("fake.{:020}-{hex}.draft", 2))).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(st.join("FAKE.draft"), st.join(format!("fake.{:020}-{hex}.draft", 3))).unwrap();
    let before = names(st);
    assert!(rs::recover("FAKE", st, d).is_empty());
    assert_eq!(names(st), before);
    for f in &left {
        assert_eq!(std::fs::read_to_string(st.join(f)).unwrap(), "left\n// l\n");
    }
    let state = tempfile::tempdir().unwrap();
    let st = state.path();

    // A scripts folder it cannot use: the draft stays (claimed) and is reported.
    let blocked = d.join("blocked");
    std::fs::write(&blocked, "").unwrap();
    put(st, "kept\n// k\n");
    let rec = rs::recover("FAKE", st, &blocked);
    assert_eq!(rec.len(), 1);
    assert!(rec[0].error.is_some());
    assert!(rec[0].path.starts_with(st));
    assert_eq!(std::fs::read_to_string(&rec[0].path).unwrap(), "kept\n// k\n");
    // Once it can, the next recovery publishes it.
    assert_eq!(rs::recover("FAKE", st, d), [rs::Recovered::published(d.join("kept.js"))]);
    assert!(names(st).is_empty());
}

/// R7: a recovery cut short after its publish (under its start name or a
/// free one) finds that publish: it never publishes a second copy.
#[test]
fn a_recovery_cut_short_never_publishes_twice() {
    // Real case: the daemon is killed right after recovery published a recording, before it removed the claim.
    for content in ["named\n// q\n", "\n// q\n"] {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let draft = put(state.path(), content);
        let claim = draft.with_extension("claim");
        std::fs::rename(&draft, &claim).unwrap();
        let first = rs::publish_claim(&claim, dir.path()).unwrap().unwrap();
        // The daemon dies before the claim is removed; the next start retries.
        let rec = rs::recover("FAKE", state.path(), dir.path());
        assert_eq!(rec, [rs::Recovered::published(first.path.clone())], "{content:?}");
        assert_eq!(names(dir.path()), [first.path.file_name().unwrap().to_string_lossy()], "{content:?}");
        assert!(names(state.path()).is_empty());
    }
}

/// A publish whose folder cannot sync keeps the claim and the recording's
/// link; the next recovery finds that publish, removes both, and makes no
/// second copy.
#[test]
fn an_already_published_draft_stays_until_its_folder_syncs() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (d, st) = (dir.path(), state.path());
    put(st, "same\n// t\n");
    disk::fail_sync(d, true);
    let rec = rs::recover("FAKE", st, d);
    disk::fail_sync(d, false);
    assert_eq!(rec, [rs::Recovered::published(d.join("same.js"))]);
    assert_eq!(names(st).len(), 1, "the claim stays");
    assert_eq!(names(d).len(), 2, "the script and the recording's link: {:?}", names(d));
    assert_eq!(rs::recover("FAKE", st, d), [rs::Recovered::published(d.join("same.js"))]);
    assert!(names(st).is_empty(), "removed once the folder synced");
    assert_eq!(names(d), ["same.js"]);
}

/// R4: a new draft sorts after every pending one of its phone, even when
/// the clock went back since that one started.
#[test]
fn a_clock_set_back_keeps_start_order() {
    // Real case: `first` is left unpublished at 12:00, the Mac's clock is set back to 11:00, `second` is left unpublished too, then the daemon starts.
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (d, st) = (dir.path(), state.path());
    let ahead = crate::clock::unix_now().as_nanos() as u64 + 3_600_000_000_000;
    let first = st.join(format!("fake.{ahead:020}-{}.draft", crate::paths::hex32()));
    std::fs::write(&first, "first\n// 1\n").unwrap();
    put(st, "second\n// 2\n");
    assert_eq!(
        rs::recover("FAKE", st, d),
        [rs::Recovered::published(d.join("first.js")), rs::Recovered::published(d.join("second.js"))]
    );
}

/// Making a draft unpublishable counts only once its folder synced: the
/// slot retries until then, at exit too, and touches no other draft.
#[test]
fn an_unpublish_is_retried_until_its_folder_syncs() {
    let state = tempfile::tempdir().unwrap();
    let st = state.path();
    let dropped = put(st, "x\n// geheim-Wx42\n");
    let other = put(st, "y\n// other recording\n");
    let mut slot = rs::Slot::new("FAKE", st.to_path_buf());
    slot.unpublish.push(dropped.clone());
    disk::fail_sync(st, true);
    slot.tick();
    assert!(!dropped.exists(), "the draft is deleted");
    assert_eq!(slot.unpublish, std::slice::from_ref(&dropped), "not done before the folder synced");
    // The daemon stops while the folder still cannot sync: it logs and ends.
    slot.end();
    assert_eq!(slot.unpublish, std::slice::from_ref(&dropped));
    disk::fail_sync(st, false);
    slot.tick();
    assert!(slot.unpublish.is_empty());
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "y\n// other recording\n");
    assert_eq!(drafts_in(st), [other]);
}

/// R1: `start` makes the draft folder's own entry and its parents' durable
/// before the first draft write, and refuses when one of them cannot sync.
#[tokio::test]
async fn start_syncs_the_folder_chain_before_the_first_draft_write() {
    // Real case: the first `ifa record-script start` on a new Mac, with no state folder yet; a power cut right after must not lose the folders holding the draft.
    let dir = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let drafts = state.join("record-script");
    let fake = phone(settings_home(), &[]);
    let mut c = rec_ctx(&fake, &drafts);
    disk::record();
    command(&mut c, dir.path(), json!({"action": "start", "name": "r1"})).await.unwrap();
    let log = disk::log();
    let first_write = log.iter().position(|l| l.starts_with("write ")).expect("a draft write");
    assert_eq!(log[first_write], format!("write {}", draft(&drafts).display()));
    for d in [&drafts, &state, &root.path().to_path_buf()] {
        let synced = log.iter().position(|l| *l == format!("sync {}", d.display()));
        assert!(synced.is_some_and(|at| at < first_write), "{} not synced before the draft: {log:?}", d.display());
    }

    // The state folder cannot be synced: refused, nothing recorded.
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let drafts = state.join("record-script");
    let fake = phone(settings_home(), &[]);
    let mut c = rec_ctx(&fake, &drafts);
    disk::fail_sync(&state, true);
    let e = command(&mut c, dir.path(), json!({"action": "start", "name": "r1"})).await.unwrap_err();
    disk::fail_sync(&state, false);
    assert_eq!(e.code, "write_failed");
    assert!(!c.script_recorder.live());
    assert!(drafts_in(&drafts).is_empty());
}

/// R12: a value that only the generator text of the draft shows hides
/// nothing; a failed write then keeps the last good draft for recovery.
#[tokio::test]
async fn a_value_only_generator_text_shows_keeps_the_last_good_draft() {
    // Real case: someone types "launch" into a search field right before `ifa record-script stop` while the disk is full; the steps saved before must still reach the scripts folder.
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let st = state.path();
    let fake = phone(settings_home(), &[general()]);
    let mut c = rec_ctx(&fake, st);
    command(&mut c, dir.path(), json!({"action": "start", "name": "kept12"})).await.unwrap();
    poll_all(&fake, &mut c).await;
    let good = draft_text(st);
    assert!(good.contains("launch(") && good.contains("일반"), "{good}");
    // First seen in stop's last reading; that draft write fails.
    fake.with(|s| s.reads.push_back(Ok(typed("launch"))));
    disk::disk_full(true);
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    disk::disk_full(false);
    assert_eq!(e.code, "write_failed");
    assert!(!c.script_recorder.live());
    assert_eq!(draft_text(st), good, "the last good draft stays");
    c.shutdown("stopped").await;
    let rec = rs::recover("FAKE", st, dir.path());
    assert_eq!(rec, [rs::Recovered::published(dir.path().join("kept12.js"))]);
    assert_eq!(std::fs::read_to_string(&rec[0].path).unwrap(), rs::draft_text(&good));
}

/// R2: the `?` a comment shows for a screen with no title is generator
/// text: a typed `?` hides nothing, and a failed write keeps the last good
/// draft for recovery.
#[tokio::test]
async fn a_typed_placeholder_keeps_the_last_good_draft() {
    // Real case: someone records Settings → Home → Settings, types "?" into search right before `ifa record-script stop` while the disk is full.
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let st = state.path();
    let fake = phone(general(), &[home_screen(), general()]);
    let mut c = rec_ctx(&fake, st);
    command(&mut c, dir.path(), json!({"action": "start", "name": "untitled"})).await.unwrap();
    poll_all(&fake, &mut c).await;
    let good = draft_text(st);
    assert!(good.contains("일반 › ? › 일반"), "{good}");
    fake.with(|s| s.reads.push_back(Ok(typed("?"))));
    disk::disk_full(true);
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    disk::disk_full(false);
    assert_eq!(e.code, "write_failed");
    assert_eq!(draft_text(st), good, "the last good draft stays");
    assert_eq!(rs::recover("FAKE", st, dir.path()), [rs::Recovered::published(dir.path().join("untitled.js"))]);
}

/// R3: a relative state folder is made and synced as an absolute path, so
/// the working directory holding its new entry is synced too.
#[test]
fn a_relative_folder_syncs_the_working_directory() {
    // Real case: the first `IFA_STATE_DIR=state ifa record-script start`, then a power cut.
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let top = Gone(PathBuf::from(format!(".r3-{}", crate::paths::hex32())));
    let rel = top.0.join("record-script");
    disk::record();
    crate::paths::create_dir_synced(&rel).unwrap();
    crate::paths::sync_chain(&rel).unwrap();
    let synced: Vec<PathBuf> = disk::log()
        .iter()
        .filter_map(|l| l.strip_prefix("sync "))
        .map(|p| Path::new(p).canonicalize().unwrap())
        .collect();
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert!(synced.contains(&cwd), "the folder holding the new entry: {synced:?}");
    assert!(synced.contains(&cwd.join(&top.0)), "{synced:?}");
}

/// Two recordings in a row whose stop could not publish leave two drafts;
/// the next daemon start publishes both in start order and lists both.
#[tokio::test]
async fn two_unpublished_recordings_are_both_recovered_in_start_order() {
    // Real case: the scripts folder is unusable for a while; the person records twice, both stops fail, and the folder is fixed before the daemon starts again.
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let st = state.path();
    let blocked = dir.path().join("file");
    std::fs::write(&blocked, "").unwrap();
    let scripts = blocked.join("scripts");
    for name in ["one", "two"] {
        let fake = phone(settings_home(), &[general()]);
        let mut c = rec_ctx(&fake, st);
        command(&mut c, &scripts, json!({"action": "start", "name": name})).await.unwrap();
        poll_all(&fake, &mut c).await;
        let e = command(&mut c, &scripts, json!({"action": "stop"})).await.unwrap_err();
        assert_eq!(e.code, "write_failed");
        assert!(c.script_recorder.live());
        c.shutdown("stopped").await;
    }
    assert_eq!(drafts_in(st).len(), 2);
    let good = dir.path().join("good");
    let rec = rs::recover("FAKE", st, &good);
    assert_eq!(rec, [rs::Recovered::published(good.join("one.js")), rs::Recovered::published(good.join("two.js"))]);
    assert!(names(st).is_empty());
    // Both are told by the next `record_script` call.
    let fake = phone(settings_home(), &[]);
    let mut c = rec_ctx(&fake, st);
    c.script_recorder.add_recovered(rec);
    let r = command(&mut c, &good, json!({"action": "status"})).await.unwrap();
    assert_eq!(
        r["recovered"],
        json!([{"path": good.join("one.js").to_string_lossy()}, {"path": good.join("two.js").to_string_lossy()}])
    );
}
