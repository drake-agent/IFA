//! scripting.md §1.7 against the fake phone: a person's flow becomes a
//! saved script, and that script replays to the same screen.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::infer::{self, Step};
use crate::config::Config;
use crate::ctx::Ctx;
use crate::device::fake::{Fake, el, screen};
use crate::device::session::Session;
use crate::model::link::AppEntry;
use crate::model::tree::{Element, Screen};
use crate::reply::{Fields, Res};

const SETTINGS: &str = "com.apple.Preferences";

fn header(label: &str) -> Element {
    let mut h = el("h", "header", Some(label), (16.0, 100.0, 200.0, 40.0));
    h.traits = vec!["header".into()];
    h
}

fn row(id: &str, label: &str, y: f64) -> Element {
    el(id, "button", Some(label), (0.0, y, 400.0, 44.0))
}

fn back(label: &str) -> Element {
    el("back", "button", Some(label), (0.0, 50.0, 80.0, 44.0))
}

fn settings_home() -> Screen {
    screen("설정", 400.0, 800.0, vec![header("설정"), row("r1", "Wi-Fi", 200.0), row("r2", "일반", 250.0)])
}

fn general() -> Screen {
    screen("설정", 400.0, 800.0, vec![back("설정"), header("일반"), row("r3", "정보", 200.0)])
}

fn about() -> Screen {
    let mut version = el("v", "text", Some("iOS 버전"), (0.0, 200.0, 400.0, 44.0));
    version.value = Some("26.1".into());
    screen("설정", 400.0, 800.0, vec![back("일반"), header("정보"), version])
}

fn home_screen() -> Screen {
    let mut s = screen("", 400.0, 800.0, vec![el("i", "button", Some("설정"), (20.0, 300.0, 60.0, 60.0))]);
    s.apps[0].name = None;
    s
}

fn settings_app() -> AppEntry {
    AppEntry {
        bundle_identifier: SETTINGS.into(),
        name: "설정".into(),
        version: None,
        first_party: true,
        removable: false,
        path: None,
    }
}

fn ctx(fake: &Fake) -> Ctx {
    let config = Arc::new(Config::default());
    Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config))
}

/// A recording context whose drafts go to `state`.
fn rec_ctx(fake: &Fake, state: &Path) -> Ctx {
    let mut c = ctx(fake);
    c.script_recorder = super::Slot::new("FAKE", state.to_path_buf());
    c
}

/// The fake phone's draft in `state`.
fn draft(state: &Path) -> PathBuf {
    state.join("FAKE.draft")
}

fn draft_text(state: &Path) -> String {
    std::fs::read_to_string(draft(state)).unwrap()
}

/// The fake phone shows `first`, then each of `later` twice (a settled screen).
fn phone(first: Screen, later: &[Screen]) -> Fake {
    let fake = Fake::new();
    fake.with(|s| {
        s.read_cost = Duration::from_millis(5);
        s.apps = vec![settings_app()];
        s.reads.push_back(Ok(first));
        for sc in later {
            s.reads.push_back(Ok(sc.clone()));
            s.reads.push_back(Ok(sc.clone()));
        }
    });
    fake
}

async fn command(ctx: &mut Ctx, dir: &Path, args: Value) -> Res<Fields> {
    crate::scripts::record_in(ctx, args, dir).await
}

/// The field values the next reading of the fake phone shows.
fn next_values(fake: &Fake, start: bool) -> Vec<String> {
    fake.with(|s| match s.reads.front() {
        Some(Ok(sc)) => infer::watched_values(sc, start),
        _ => Vec::new(),
    })
}

/// Start, poll until the queue is used up, stop. The draft is on disk from
/// the start, and after every write it holds no field value read so far;
/// the scripts folder gets nothing of it before `stop`, then one file.
async fn record(fake: &Fake, dir: &Path, name: &str) -> Fields {
    let state = tempfile::tempdir().unwrap();
    let mut c = rec_ctx(fake, state.path());
    let mut seen = next_values(fake, true);
    let before = crate::scripts::list_in(dir).len();
    let r = command(&mut c, dir, json!({"action": "start", "name": name})).await.unwrap();
    assert_eq!(r["state"], "recording");
    let check = |seen: &[String]| {
        let text = draft_text(state.path());
        none_of(&seen.iter().map(String::as_str).collect::<Vec<_>>(), &text);
        assert!(!crate::scripts::list_in(dir).iter().any(|s| s.name == name));
        assert_eq!(crate::scripts::list_in(dir).len(), before);
    };
    check(&seen);
    while fake.with(|s| !s.reads.is_empty()) {
        seen.extend(next_values(fake, false));
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
        check(&seen);
    }
    let r = command(&mut c, dir, json!({"action": "stop"})).await.unwrap();
    assert_eq!(names(state.path()), Vec::<String>::new(), "no draft after stop");
    crate::paths::assert_private(Path::new(r["path"].as_str().unwrap()));
    none_of(&seen.iter().map(String::as_str).collect::<Vec<_>>(), &saved(&r));
    r
}

fn saved(r: &Fields) -> String {
    std::fs::read_to_string(r["path"].as_str().unwrap()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn records_settings_general_about() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general(), about()]);
    let r = record(&fake, dir.path(), "정보-보기").await;
    let path = dir.path().join("정보-보기.js");
    assert_eq!(r["path"], json!(path.to_string_lossy()));
    assert_eq!((&r["known_steps"], &r["unknown_steps"], &r["skipped_steps"]), (&json!(3), &json!(0), &json!(0)));
    let text = saved(&r);
    let description = crate::i18n::t("기록한 흐름: 설정 › 일반 › 정보", "Recorded flow: 설정 › 일반 › 정보");
    let (first, rest) = text.split_once('\n').unwrap();
    assert_eq!(first, format!("// {description}"));
    assert_eq!(
        rest,
        concat!(
            "launch(\"com.apple.Preferences\", { restart: true });\n",
            "waitFor({\"label\":\"설정\",\"role\":\"header\"});\n",
            "scroll(\"down\", { until: {\"label\":\"일반\",\"role\":\"button\"} });\n",
            "tap({\"label\":\"일반\",\"role\":\"button\"});\n",
            "waitFor({\"label\":\"일반\",\"role\":\"header\"});\n",
            "tap({\"label\":\"정보\",\"role\":\"button\"});\n",
            "waitFor({\"label\":\"정보\",\"role\":\"header\"});\n",
        )
    );
    // `ifa scripts` lists it under its name, with the description line.
    let listed = crate::scripts::list_in(dir.path());
    let s = listed.iter().find(|s| s.name == "정보-보기").unwrap();
    assert_eq!(s.description, description);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

/// The script's calls run on the daemon's phone context, as in a daemon.
struct OnCtx<'a>(&'a mut Ctx);

#[async_trait]
impl crate::script::Calls for OnCtx<'_> {
    async fn call(&mut self, cmd: &str, args: Value) -> Value {
        let r = crate::registry::script_call(self.0, cmd, args).await;
        crate::reply::envelope(r, 0)
    }
    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
        crate::ctx::front_apps(self.0).await.map_err(|f| f.to_json(0))
    }
    async fn end_recording(&mut self, _reason: &str) -> Value {
        json!({})
    }
    async fn reset(&mut self, reason: &str) {
        self.0.session.reset(reason).await;
    }
}

#[tokio::test]
async fn replaying_the_recording_ends_on_about() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general(), about()]);
    let r = record(&fake, dir.path(), "settings-about").await;
    let script = crate::scripts::load_in(dir.path(), "settings-about").ok().unwrap();
    assert_eq!(script.source, r["path"].as_str().unwrap());

    // The same screens, now reached by the replay's own launch and taps.
    let replay = Fake::new();
    replay.with(|s| {
        s.read_cost = Duration::from_millis(5);
        s.apps = vec![settings_app()];
        s.launch_result = Ok(1);
        s.current = Some(about());
        s.on_input = [settings_home(), general(), about()].into_iter().map(Some).collect();
    });
    let mut c = ctx(&replay);
    let request = json!({"code": script.code, "args": {}, "script": script.name, "source": script.source});
    let out = crate::script::run_with(request, Duration::from_secs(60), 64, &mut OnCtx(&mut c)).await;
    let out = out.unwrap_or_else(|f| panic!("replay failed: {}", f.to_json(0)));
    // launch, the scroll to 일반 (found at once, still counted: §1.4) and two taps.
    assert_eq!(out["inputs_sent"], 4, "{out:?}");
    assert_eq!(
        replay.with(|s| s.launches.iter().map(|l| (l.bundle_id.clone(), l.restart)).collect::<Vec<_>>()),
        [(SETTINGS.to_string(), true)]
    );
    let now = replay.with(|s| s.current.clone()).unwrap();
    assert_eq!(infer::screen_name(&now), "정보");
}

#[tokio::test(start_paused = true)]
async fn opening_an_app_from_the_home_screen_is_a_launch() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(home_screen(), &[settings_home(), general()]);
    let text = saved(&record(&fake, dir.path(), "from-home").await);
    let lines: Vec<&str> = text.lines().skip(1).collect();
    assert_eq!(
        lines,
        [
            "launch(\"com.apple.Preferences\", { restart: true });",
            "waitFor({\"label\":\"설정\",\"role\":\"header\"});",
            "scroll(\"down\", { until: {\"label\":\"일반\",\"role\":\"button\"} });",
            "tap({\"label\":\"일반\",\"role\":\"button\"});",
            "waitFor({\"label\":\"일반\",\"role\":\"header\"});",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn an_unexplained_change_is_one_comment() {
    let dir = tempfile::tempdir().unwrap();
    // Nothing on the home screen of Settings is labelled "개인정보".
    let privacy = screen("설정", 400.0, 800.0, vec![back("설정"), header("개인정보")]);
    let fake = phone(settings_home(), &[privacy, settings_home()]);
    let r = record(&fake, dir.path(), "unknown").await;
    let text = saved(&r);
    assert_eq!(text.matches("// unknown step:").count(), 1, "{text}");
    assert!(text.contains("// unknown step: 설정 → 개인정보\n"), "{text}");
    // The way back is the back button labelled with the next title.
    assert!(text.contains("tap({\"label\":\"설정\",\"role\":\"button\"});\nwaitFor({\"label\":\"설정\""), "{text}");
    assert!(!text.contains("tap([") && !text.contains("tap(\"0"), "no coordinate tap: {text}");
    assert_eq!((&r["known_steps"], &r["unknown_steps"]), (&json!(2), &json!(1)));
}

fn login(user: &str, password: &str) -> Screen {
    let mut u = el("u", "text_field", Some("아이디"), (0.0, 200.0, 400.0, 44.0));
    u.value = Some(user.into());
    let mut p = el("p", "secure_text_field", Some("암호"), (0.0, 250.0, 400.0, 44.0));
    p.value = Some(password.into());
    screen("설정", 400.0, 800.0, vec![header("로그인"), u, p])
}

#[tokio::test(start_paused = true)]
async fn typing_is_one_comment_and_a_switch_is_a_tap() {
    let dir = tempfile::tempdir().unwrap();
    let mut on = el("s", "switch", Some("비행기 모드"), (0.0, 300.0, 400.0, 44.0));
    on.value = Some("0".into());
    let with = |user: &str, v: &str| {
        let mut sc = login(user, "");
        let mut sw = on.clone();
        sw.value = Some(v.into());
        sc.elements.push(sw);
        sc
    };
    let fake = phone(with("", "0"), &[with("dr", "0"), with("drake \"q\"", "0"), with("drake \"q\"", "1")]);
    let r = record(&fake, dir.path(), "typing").await;
    let text = saved(&r);
    none_of(&["dr", "drake \"q\"", "drake \\\"q\\\"", "type("], &text);
    counts_match(&r, &text);
    let lines: Vec<&str> = text.lines().skip(3).collect();
    assert_eq!(
        lines,
        [
            "// typed text not recorded: 아이디",
            "scroll(\"down\", { until: {\"label\":\"비행기 모드\",\"role\":\"switch\"} });",
            "tap({\"label\":\"비행기 모드\",\"role\":\"switch\"});",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_screen_seen_once_is_not_a_step() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[]);
    // A screen that flashes by between two readings of the same one.
    fake.with(|s| {
        s.reads.push_back(Ok(general()));
        s.reads.push_back(Ok(settings_home()));
        s.reads.push_back(Ok(settings_home()));
    });
    let state = tempfile::tempdir().unwrap();
    let mut c = rec_ctx(&fake, state.path());
    command(&mut c, dir.path(), json!({"action": "start", "name": "flash"})).await.unwrap();
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    let r = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap();
    assert_eq!((&r["known_steps"], &r["unknown_steps"]), (&json!(1), &json!(0)), "only the launch");
}

#[tokio::test(start_paused = true)]
async fn phone_text_stays_data() {
    let nasty = "a\"); button(\"lock\"); //\n\u{2028}x */";
    let mut home = settings_home();
    home.elements.push(row("r9", nasty, 400.0));
    let target = screen("설정", 400.0, 800.0, vec![back("설정"), header(nasty)]);
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(home, &[target]);
    let text = saved(&record(&fake, dir.path(), "nasty").await);
    // Every line is a comment or one call whose argument is JSON data.
    for line in text.lines() {
        if line.starts_with("//") {
            continue;
        }
        let (call, rest) = line.split_once('(').unwrap();
        assert!(["launch", "waitFor", "scroll", "tap"].contains(&call), "{line}");
        let arg = rest.strip_suffix(");").unwrap();
        let arg = arg.strip_prefix("\"down\", { until: ").and_then(|a| a.strip_suffix(" }")).unwrap_or(arg);
        let arg = arg.strip_suffix(", { restart: true }").unwrap_or(arg);
        let v: Value = serde_json::from_str(arg).unwrap_or_else(|e| panic!("{line}: {e}"));
        if call == "tap" {
            assert_eq!(v, json!({"label": crate::selector::clean(nasty), "role": "button"}));
        }
    }
    assert!(!text.contains('\u{2028}'));
    assert_eq!(text.lines().count(), 6, "{text}");
}

#[tokio::test(start_paused = true)]
async fn stop_without_start_and_taken_names() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[]);
    let mut c = rec_ctx(&fake, state.path());
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.message.as_str()), ("no_recording", "no script recording to stop"));
    assert!(!dir.path().join("x.js").exists());

    let old = dir.path().join("mine.js");
    std::fs::write(&old, "// mine\nreturn 1").unwrap();
    let e = command(&mut c, dir.path(), json!({"action": "start", "name": "mine"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert!(!c.script_recorder.live());
    assert_eq!(names(dir.path()), ["mine.js"]);
    assert!(names(state.path()).is_empty(), "nothing recorded");

    // Nothing goes to the scripts folder while recording; a second start is refused.
    command(&mut c, dir.path(), json!({"action": "start", "name": "later"})).await.unwrap();
    assert_eq!(names(dir.path()), ["mine.js"]);
    let e = command(&mut c, dir.path(), json!({"action": "start"})).await.unwrap_err();
    assert_eq!(e.code, "recording_running");
    let started = draft_text(state.path());
    // A taken name at stop: refused, the old file, the draft and the recording as they were.
    let e = command(&mut c, dir.path(), json!({"action": "stop", "name": "mine"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "// mine\nreturn 1");
    assert_eq!(draft_text(state.path()), started);
    assert!(c.script_recorder.live());
    assert_eq!(names(dir.path()), ["mine.js"]);
    // A free name: exactly one file, under that name, and no draft.
    let r = command(&mut c, dir.path(), json!({"action": "stop", "name": "later-2"})).await.unwrap();
    assert_eq!(r["name"], "later-2");
    assert_eq!(names(dir.path()), ["later-2.js", "mine.js"]);
    assert!(names(state.path()).is_empty());

    // Its own name at stop is a plain stop.
    command(&mut c, dir.path(), json!({"action": "start", "name": "same"})).await.unwrap();
    let r = command(&mut c, dir.path(), json!({"action": "stop", "name": "same"})).await.unwrap();
    assert_eq!(r["name"], "same");

    // A generated name is one `ifa run` loads.
    command(&mut c, dir.path(), json!({"action": "start"})).await.unwrap();
    let r = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap();
    let name = r["name"].as_str().unwrap();
    assert!(name.starts_with("recorded-"), "{name}");
    assert!(crate::scripts::load_in(dir.path(), name).is_ok());
    assert!(names(state.path()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_250_byte_name_records_and_publishes() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = rec_ctx(&fake, state.path());
    let name = "a".repeat(250);
    command(&mut c, dir.path(), json!({"action": "start", "name": name})).await.unwrap();
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    assert!(c.script_recorder.live(), "every draft write worked");
    let r = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap();
    assert_eq!(names(dir.path()), [format!("{name}.js")]);
    assert!(saved(&r).contains("tap({\"label\":\"일반\""));
}

#[tokio::test(start_paused = true)]
async fn a_script_someone_else_writes_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = rec_ctx(&fake, state.path());
    command(&mut c, dir.path(), json!({"action": "start", "name": "theirs"})).await.unwrap();
    let theirs = dir.path().join("theirs.js");
    std::fs::write(&theirs, "// theirs").unwrap();
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    assert!(c.script_recorder.live());
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "// theirs");
    assert!(c.script_recorder.live(), "the recording stays");
    assert!(draft_text(state.path()).contains("tap({\"label\":\"일반\""), "the draft stays");
    let r = command(&mut c, dir.path(), json!({"action": "stop", "name": "mine"})).await.unwrap();
    assert_eq!(r["name"], "mine");
    assert_eq!(names(dir.path()), ["mine.js", "theirs.js"]);
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "// theirs");
    assert!(names(state.path()).is_empty());
}

/// The file names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> =
        std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    out.sort();
    out
}

#[tokio::test]
async fn bad_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[]);
    let state = tempfile::tempdir().unwrap();
    let mut c = rec_ctx(&fake, state.path());
    for args in [
        json!({}),
        json!({"action": "pause"}),
        json!({"action": "start", "name": "../x"}),
        json!({"action": "start", "name": "x.js"}),
        json!({"action": "start", "name": " x"}),
        json!({"action": "start", "name": "settings-version"}),
        json!({"action": "start", "name": 3}),
        json!({"action": "start", "path": "/x"}),
    ] {
        let e = command(&mut c, dir.path(), args.clone()).await.unwrap_err();
        assert_eq!(e.code, "invalid_argument", "{args}");
    }
    assert!(!c.script_recorder.live());
}

#[test]
fn ambiguous_rows_are_unknown() {
    let mut home = settings_home();
    home.elements.push(row("r8", "일반", 300.0));
    assert!(matches!(infer::infer(&home, &general(), &[]), Step::Unknown { .. }));
    // A text and a button of that label: the button.
    let mut home = settings_home();
    home.elements.push(el("t", "text", Some("일반"), (10.0, 250.0, 100.0, 20.0)));
    assert!(matches!(infer::infer(&home, &general(), &[]), Step::Tap { .. }));
}

/// 일반 as it first comes up, 정보 below the fold; then scrolled.
fn general_top() -> Screen {
    let mut about_row = row("r3", "정보", 900.0);
    about_row.on_screen = false;
    screen("설정", 400.0, 800.0, vec![back("설정"), header("일반"), about_row])
}

#[tokio::test(start_paused = true)]
async fn a_row_below_the_fold_is_scrolled_to() {
    let dir = tempfile::tempdir().unwrap();
    // Not fresh: 일반 is opened by a tap, so it comes up at its top on replay too.
    let fake = phone(home_screen(), &[settings_home(), general_top(), general(), about()]);
    let text = saved(&record(&fake, dir.path(), "below").await);
    assert!(
        text.contains(concat!(
            "waitFor({\"label\":\"일반\",\"role\":\"header\"});\n",
            "scroll(\"down\", { until: {\"label\":\"정보\",\"role\":\"button\"} });\n",
            "tap({\"label\":\"정보\",\"role\":\"button\"});\n"
        )),
        "{text}"
    );
    // A row already on screen when its screen came up is tapped at once.
    let fake = phone(home_screen(), &[settings_home(), general(), about()]);
    let text = saved(&record(&fake, dir.path(), "visible").await);
    assert!(text.contains("일반\",\"role\":\"header\"});\ntap({\"label\":\"정보\""), "{text}");
}

#[tokio::test]
async fn replaying_a_scroll_to_a_row_below_the_fold() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(home_screen(), &[settings_home(), general_top(), general(), about()]);
    record(&fake, dir.path(), "below").await;
    // The replay scrolls on the fake phone, then taps, and ends on 정보.
    let script = crate::scripts::load_in(dir.path(), "below").ok().unwrap();
    let replay = Fake::new();
    replay.with(|s| {
        s.read_cost = Duration::from_millis(5);
        s.apps = vec![settings_app()];
        s.launch_result = Ok(1);
        s.current = Some(home_screen());
        s.on_input = [settings_home(), general_top(), general(), about()].into_iter().map(Some).collect();
    });
    let mut c = ctx(&replay);
    let out =
        crate::script::run_with(json!({"code": script.code}), Duration::from_secs(60), 64, &mut OnCtx(&mut c)).await;
    out.unwrap_or_else(|f| panic!("replay failed: {}", f.to_json(0)));
    assert_eq!(infer::screen_name(&replay.with(|s| s.current.clone()).unwrap()), "정보");
}

#[tokio::test]
async fn every_settled_step_is_in_the_draft_and_recovered_after_a_kill() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general(), about()]);
    let mut c = rec_ctx(&fake, state.path());
    command(&mut c, dir.path(), json!({"action": "start", "name": "wt"})).await.unwrap();
    let on_disk = || draft_text(state.path());
    assert!(on_disk().contains("launch(\"설정\", { restart: true });"), "{}", on_disk());
    crate::paths::assert_private(&draft(state.path()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(state.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
    let mut taps = Vec::new();
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
        taps.push(on_disk().matches("tap(").count());
        // Nothing of it in the scripts folder; one draft, never a `.js` name.
        assert!(names(dir.path()).is_empty());
        assert!(crate::scripts::list_in(dir.path()).iter().all(|s| s.source.starts_with("builtin:")));
        assert_eq!(names(state.path()), ["FAKE.draft"]);
    }
    // Each step is in the draft once its screen settled (the second look).
    assert_eq!(taps, [0, 1, 1, 2]);
    // The daemon dies: no exit hook runs, the slot just goes.
    drop(c);

    // The next daemon of this phone publishes it under its start name.
    let rec = super::recover("FAKE", state.path(), dir.path());
    let path = dir.path().join("wt.js");
    assert_eq!(rec, [super::Recovered { path: path.clone(), error: None }]);
    assert_eq!(names(dir.path()), ["wt.js"]);
    assert!(names(state.path()).is_empty(), "the draft is removed");
    crate::paths::assert_private(&path);
    // Told once by the next `record_script` call.
    let mut c = rec_ctx(&fake, state.path());
    c.script_recorder.add_recovered(rec);
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert_eq!(e.code, "no_recording");
    assert_eq!(e.extra["recovered"], json!([{"path": path.to_string_lossy()}]));
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert!(!e.extra.contains_key("recovered"));
    // A second recovery finds nothing.
    assert!(super::recover("FAKE", state.path(), dir.path()).is_empty());

    // The file replays on the fake phone to 정보 (the app by its name).
    let script = crate::scripts::load_in(dir.path(), "wt").ok().unwrap();
    let replay = Fake::new();
    replay.with(|s| {
        s.read_cost = Duration::from_millis(5);
        s.apps = vec![settings_app()];
        s.launch_result = Ok(1);
        s.current = Some(about());
        s.on_input = [settings_home(), general(), about()].into_iter().map(Some).collect();
    });
    let mut c = ctx(&replay);
    let out =
        crate::script::run_with(json!({"code": script.code}), Duration::from_secs(60), 64, &mut OnCtx(&mut c)).await;
    out.unwrap_or_else(|f| panic!("replay failed: {}", f.to_json(0)));
    assert_eq!(infer::screen_name(&replay.with(|s| s.current.clone()).unwrap()), "정보");
}

#[test]
fn recovery_cases() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (d, st) = (dir.path(), state.path());
    let put = |udid: &str, content: &str| std::fs::write(st.join(format!("{udid}.draft")), content).unwrap();

    // Published already (the draft not yet removed): only the draft goes.
    std::fs::write(d.join("done.js"), "// x\ntap(1);\n").unwrap();
    put("FAKE", "done\n// x\ntap(1);\n");
    let rec = super::recover("FAKE", st, d);
    assert_eq!(rec, [super::Recovered { path: d.join("done.js"), error: None }]);
    assert_eq!(names(d), ["done.js"]);
    assert!(names(st).is_empty());

    // Its start name taken by another file: a free name.
    put("FAKE", "done\n// y\n");
    let rec = super::recover("FAKE", st, d);
    let name = rec[0].path.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.starts_with("recorded-"), "{name}");
    assert_eq!(std::fs::read_to_string(d.join("done.js")).unwrap(), "// x\ntap(1);\n");
    assert_eq!(std::fs::read_to_string(&rec[0].path).unwrap(), "// y\n");
    crate::paths::assert_private(&rec[0].path);

    // No name given at start: a free name.
    put("FAKE", "\n// z\n");
    let rec = super::recover("FAKE", st, d);
    assert!(rec[0].path.file_name().unwrap().to_string_lossy().starts_with("recorded-"));
    assert_eq!(names(d).len(), 3);

    // Empty, or marked: removed, never published.
    put("FAKE", "empty\n");
    assert!(super::recover("FAKE", st, d).is_empty());
    put("FAKE", "marked\n// geheim-Wx42\n");
    std::fs::write(st.join("FAKE.hidden"), "").unwrap();
    assert!(super::recover("FAKE", st, d).is_empty());
    assert!(names(st).is_empty());
    assert_eq!(names(d).len(), 3);

    // Another phone's draft (even one whose UDID starts with this one's) is left alone.
    put("FAKE-2", "other\n// o\n");
    assert!(super::recover("FAKE", st, d).is_empty());
    assert_eq!(names(st), ["FAKE-2.draft"]);
    assert_eq!(super::recover("FAKE-2", st, d)[0].path, d.join("other.js"));

    // A scripts folder it cannot use: the draft stays (claimed) and is reported.
    let blocked = d.join("blocked");
    std::fs::write(&blocked, "").unwrap();
    put("FAKE", "kept\n// k\n");
    let rec = super::recover("FAKE", st, &blocked);
    assert_eq!(rec.len(), 1);
    assert!(rec[0].error.is_some());
    assert!(rec[0].path.starts_with(st));
    assert_eq!(std::fs::read_to_string(&rec[0].path).unwrap(), "kept\n// k\n");
    // Once it can, the next recovery publishes it.
    assert_eq!(super::recover("FAKE", st, d), [super::Recovered { path: d.join("kept.js"), error: None }]);
    assert!(names(st).is_empty());
}

/// Make `dir` read-only; false when this user can still write it (root).
#[cfg(unix)]
fn read_only(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let probe = dir.join("probe");
    if std::fs::write(&probe, "").is_ok() {
        let _ = std::fs::remove_file(&probe);
        writable(dir);
        return false;
    }
    true
}

#[cfg(unix)]
fn writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_failed_write_ends_the_recording_and_keeps_the_last_good_draft() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general(), about()]);
    let mut c = rec_ctx(&fake, state.path());
    command(&mut c, dir.path(), json!({"action": "start", "name": "kept"})).await.unwrap();
    for _ in 0..2 {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    let good = draft_text(state.path());
    assert!(good.contains("tap({\"label\":\"일반\""));
    if !read_only(state.path()) {
        eprintln!("skipped: this user writes read-only folders");
        return;
    }
    for _ in 0..2 {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    writable(state.path());
    assert!(!c.script_recorder.live(), "the recording ends at the failed write");
    assert_eq!(draft_text(state.path()), good, "the last good draft is kept");
    assert_eq!(names(state.path()), ["FAKE.draft"], "no temp file is left");
    assert!(names(dir.path()).is_empty());
    // The next call tells it once: the path and the I/O error only.
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert!(e.message.starts_with(&draft(state.path()).display().to_string()), "{}", e.message);
    for shown in ["설정", "일반", "정보", "26.1", "tap("] {
        assert!(!e.message.contains(shown), "{}", e.message);
    }
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert_eq!(e.code, "no_recording");
    // Nothing holds the daemon: it shuts down; the next daemon publishes the good draft.
    assert!(!c.holds_daemon());
    c.shutdown("stopped").await;
    assert_eq!(draft_text(state.path()), good);
    let rec = super::recover("FAKE", state.path(), dir.path());
    assert_eq!(rec, [super::Recovered { path: dir.path().join("kept.js"), error: None }]);
}

/// A failed write that had to hide a value typed later leaves no draft
/// recovery would publish: emptied in place, or deleted on a later try.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_failed_write_that_had_to_hide_drops_the_draft() {
    use std::os::unix::fs::PermissionsExt;
    // `일반` is in the draft (a tap and a title); then typed into a field.
    let typed = |v: &str| {
        let mut s = general();
        let mut f = el("f", "search_field", Some("검색"), (0.0, 150.0, 400.0, 44.0));
        f.value = Some(v.into());
        s.elements.push(f);
        s
    };
    for locked_file in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let fake = phone(settings_home(), &[general()]);
        let mut c = rec_ctx(&fake, state.path());
        command(&mut c, dir.path(), json!({"action": "start", "name": "hide"})).await.unwrap();
        while fake.with(|s| !s.reads.is_empty()) {
            c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
        }
        assert!(draft_text(state.path()).contains("일반"));
        fake.with(|s| s.reads.push_back(Ok(typed("일반"))));
        if locked_file {
            std::fs::set_permissions(draft(state.path()), std::fs::Permissions::from_mode(0o400)).unwrap();
        }
        if !read_only(state.path()) {
            eprintln!("skipped: this user writes read-only folders");
            return;
        }
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
        assert!(!c.script_recorder.live());
        if locked_file {
            // Nothing worked yet: retried on the next tick once it can.
            assert!(std::fs::read_to_string(draft(state.path())).unwrap().contains("일반"));
            writable(state.path());
            c.tick().await;
            assert!(names(state.path()).is_empty(), "deleted on a later tick");
        } else {
            // It cannot be deleted in a read-only folder: emptied in place.
            assert_eq!(std::fs::read_to_string(draft(state.path())).unwrap(), "");
            writable(state.path());
        }
        assert!(super::recover("FAKE", state.path(), dir.path()).is_empty());
        assert!(names(dir.path()).is_empty(), "nothing published");
        assert!(names(state.path()).is_empty());
        let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
        assert_eq!(e.code, "write_failed");
        assert!(!e.message.contains("일반"), "{}", e.message);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn start_with_a_draft_folder_it_cannot_write_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[]);
    // The draft folder does not exist yet and cannot be made.
    let mut c = rec_ctx(&fake, &state.path().join("record-script"));
    if !read_only(state.path()) {
        eprintln!("skipped: this user writes read-only folders");
        return;
    }
    let e = command(&mut c, dir.path(), json!({"action": "start", "name": "x"})).await.unwrap_err();
    writable(state.path());
    assert_eq!(e.code, "write_failed");
    assert!(!c.script_recorder.live());
    assert!(names(state.path()).is_empty(), "nothing is written");
    assert!(names(dir.path()).is_empty());
    // A file where the draft folder should be.
    let blocked = state.path().join("not-a-folder");
    std::fs::write(&blocked, "").unwrap();
    c.script_recorder = super::Slot::new("FAKE", blocked.join("drafts"));
    let e = command(&mut c, dir.path(), json!({"action": "start"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert!(!c.script_recorder.live());
}

/// No watched value is a substring of the saved file.
fn none_of(values: &[&str], text: &str) {
    for v in values {
        assert!(!text.contains(v), "{v:?} is in the file: {text}");
    }
}

/// `skipped_steps` is the number of typed-text and hidden comments,
/// `known_steps` the `launch` and `tap` calls.
fn counts_match(r: &Fields, text: &str) {
    let skipped = text.matches("// typed text not recorded: ").count()
        + text.matches("// step hidden: it showed typed text\n").count();
    let known = text.lines().filter(|l| l.starts_with("launch(") || l.starts_with("tap(")).count();
    assert_eq!(r["skipped_steps"], json!(skipped), "{text}");
    assert_eq!(r["known_steps"], json!(known), "{text}");
}

/// A screen titled `title` with one field (`label`, `identifier`) holding `value`.
fn form(title: &str, role: &str, label: Option<&str>, identifier: Option<&str>, value: &str) -> Screen {
    let mut f = el("f", role, label, (0.0, 250.0, 400.0, 44.0));
    f.identifier = identifier.map(String::from);
    f.value = Some(value.into());
    screen("메모", 400.0, 800.0, vec![header(title), f])
}

#[tokio::test(start_paused = true)]
async fn an_unnamed_field_is_one_comment_without_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let at = |v: &str| form("새 메모", "text_field", None, None, v);
    let fake = phone(at(""), &[at("Zq8"), at("Zq81-mp")]);
    let r = record(&fake, dir.path(), "unnamed").await;
    let text = saved(&r);
    assert_eq!(text.matches("// typed text not recorded: field\n").count(), 1, "{text}");
    assert!(!text.contains("type("), "{text}");
    none_of(&["Zq8", "Zq81-mp"], &text);
    counts_match(&r, &text);
    assert_eq!((&r["known_steps"], &r["skipped_steps"]), (&json!(1), &json!(1)));
}

#[tokio::test(start_paused = true)]
async fn a_password_field_no_guess_finds_keeps_its_text_out() {
    let dir = tempfile::tempdir().unwrap();
    let at = |v: &str| form("Anmelden", "text_field", Some("Kennwort"), Some("user_login"), v);
    let fake = phone(at(""), &[at("geh"), at("geheim-Wx42")]);
    let r = record(&fake, dir.path(), "kennwort").await;
    let text = saved(&r);
    none_of(&["geh", "geheim-Wx42"], &text);
    assert!(text.contains("// typed text not recorded: Kennwort\n"), "{text}");
    counts_match(&r, &text);
}

#[tokio::test(start_paused = true)]
async fn typed_text_shown_again_hides_that_step() {
    // A title that shows the typed text: an unknown step naming it.
    let dir = tempfile::tempdir().unwrap();
    let at = |v: &str| form("새 메모", "text_field", Some("제목"), None, v);
    let shown = screen("메모", 400.0, 800.0, vec![back("메모"), header("echo-Pt73")]);
    let fake = phone(at(""), &[at("echo-Pt73"), shown]);
    let r = record(&fake, dir.path(), "echo").await;
    let text = saved(&r);
    assert!(!text.contains("echo-Pt73"), "{text}");
    assert!(text.contains("// step hidden: it showed typed text\n"), "{text}");
    assert!(text.lines().next().unwrap().ends_with("새 메모 › ?"), "{text}");
    counts_match(&r, &text);

    // A row that shows the typed text, tapped to open its screen.
    let dir = tempfile::tempdir().unwrap();
    let mut listed = at("echo-Pt73");
    listed.elements.push(row("r", "echo-Pt73 메모", 400.0));
    let opened = screen("메모", 400.0, 800.0, vec![back("메모"), header("echo-Pt73 메모")]);
    let fake = phone(at(""), &[at("echo-Pt73"), listed, opened]);
    let r = record(&fake, dir.path(), "echo-row").await;
    let text = saved(&r);
    assert!(!text.contains("echo-Pt73"), "{text}");
    assert_eq!(text.matches("// step hidden: it showed typed text\n").count(), 1, "{text}");
    assert_eq!(text.lines().filter(|l| l.starts_with("tap(")).count(), 0, "{text}");
    counts_match(&r, &text);
}

#[tokio::test(start_paused = true)]
async fn a_value_already_there_at_start_is_watched() {
    let dir = tempfile::tempdir().unwrap();
    let at = |v: &str| form("받는 사람", "search_field", Some("검색"), None, v);
    let shown = screen("메모", 400.0, 800.0, vec![back("받는 사람"), header("pre-Kv55")]);
    let fake = phone(at("pre-Kv55"), &[shown]);
    let r = record(&fake, dir.path(), "pre").await;
    let text = saved(&r);
    assert!(!text.contains("pre-Kv55"), "{text}");
    assert!(text.contains("// step hidden: it showed typed text\n"), "{text}");
    counts_match(&r, &text);
    // A placeholder (the value is the field's label) is not watched.
    assert!(infer::watched_values(&form("t", "search_field", Some("검색"), None, "검색"), true).is_empty());
    assert_eq!(infer::watched_values(&form("t", "search_field", Some("검색"), None, "검색"), false), ["검색"]);
}

#[tokio::test(start_paused = true)]
async fn a_short_value_hides_every_step_it_is_in() {
    let dir = tempfile::tempdir().unwrap();
    // `일` typed in a field of the Settings home screen; 일반 then holds it.
    let with = |v: &str| {
        let mut s = settings_home();
        let mut f = el("f", "search_field", Some("검색"), (0.0, 150.0, 400.0, 44.0));
        f.value = Some(v.into());
        s.elements.push(f);
        s
    };
    let fake = phone(with(""), &[with("일"), general()]);
    let r = record(&fake, dir.path(), "short").await;
    let text = saved(&r);
    assert!(text.contains("// typed text not recorded: 검색\n"), "{text}");
    assert!(text.contains("// step hidden: it showed typed text\n"), "{text}");
    none_of(&["일"], &text);
    counts_match(&r, &text);
    assert_eq!((&r["known_steps"], &r["unknown_steps"], &r["skipped_steps"]), (&json!(1), &json!(0), &json!(2)));
}

/// A recovery cut short after its publish finds the name it chose in the
/// claim and the same text there: it never publishes a second copy.
#[test]
fn a_recovery_cut_short_never_publishes_twice() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let claim = state.path().join(format!("FAKE-{}.claim", crate::paths::hex32()));
    std::fs::write(&claim, "\n// q\n").unwrap();
    let first = super::publish_claim(&claim, dir.path()).unwrap().unwrap();
    // The daemon dies before the claim is removed; the next start retries.
    let rec = super::recover("FAKE", state.path(), dir.path());
    assert_eq!(rec, [super::Recovered { path: first.path.clone(), error: None }]);
    assert_eq!(names(dir.path()).len(), 1);
    assert!(names(state.path()).is_empty());
}

/// A publish whose folder sync fails is still the one published file: the
/// recording ends, the draft stays until recovery sees the same text.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_publish_that_cannot_sync_is_still_published_once() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let scripts = dir.path().join("scripts");
    std::fs::create_dir(&scripts).unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = rec_ctx(&fake, state.path());
    command(&mut c, &scripts, json!({"action": "start"})).await.unwrap();
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    // Files can be made in it, but it cannot be opened to sync.
    std::fs::set_permissions(&scripts, std::fs::Permissions::from_mode(0o300)).unwrap();
    if std::fs::File::open(&scripts).is_ok() {
        std::fs::set_permissions(&scripts, std::fs::Permissions::from_mode(0o700)).unwrap();
        eprintln!("skipped: this user opens unreadable folders");
        return;
    }
    let r = command(&mut c, &scripts, json!({"action": "stop", "name": "first"})).await;
    std::fs::set_permissions(&scripts, std::fs::Permissions::from_mode(0o700)).unwrap();
    let r = r.unwrap();
    assert_eq!(r["name"], "first");
    assert!(!c.script_recorder.live(), "a second stop cannot make a second file");
    assert_eq!(names(state.path()), ["FAKE.draft"], "the draft waits for a durable publish");
    let rec = super::recover("FAKE", state.path(), &scripts);
    assert_eq!(rec, [super::Recovered { path: scripts.join("first.js"), error: None }]);
    assert_eq!(names(&scripts), ["first.js"]);
    assert!(names(state.path()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn status_reports_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = rec_ctx(&fake, state.path());
    let r = command(&mut c, dir.path(), json!({"action": "status"})).await.unwrap();
    assert_eq!(r["state"], "idle");
    assert!(r.get("steps").is_none());
    command(&mut c, dir.path(), json!({"action": "start", "name": "st"})).await.unwrap();
    // The app in front at the start is the first step (its launch).
    let r = command(&mut c, dir.path(), json!({"action": "status"})).await.unwrap();
    assert_eq!(r["steps"], 1);
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    let r = command(&mut c, dir.path(), json!({"action": "status"})).await.unwrap();
    assert_eq!(
        (r["state"].as_str(), r["name"].as_str(), r["steps"].as_u64()),
        (Some("recording"), Some("st"), Some(2))
    );
    // status changes nothing: the recording still stops and publishes.
    assert!(names(dir.path()).is_empty());
    command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap();
    assert_eq!(names(dir.path()), ["st.js"]);
    let r = command(&mut c, dir.path(), json!({"action": "status"})).await.unwrap();
    assert_eq!(r["state"], "idle");
}

/// A value the last reading of `stop` shows in a field is hidden on disk
/// before `stop` waits for anything else: a daemon killed while it lists
/// the apps leaves no draft holding it.
#[tokio::test(start_paused = true)]
async fn stop_hides_a_value_from_its_last_reading_before_listing_apps() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = rec_ctx(&fake, state.path());
    command(&mut c, dir.path(), json!({"action": "start", "name": "late"})).await.unwrap();
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    assert!(draft_text(state.path()).contains("일반"));
    let mut typed = general();
    let mut f = el("f", "search_field", Some("검색"), (0.0, 150.0, 400.0, 44.0));
    f.value = Some("일반".into());
    typed.elements.push(f);
    fake.with(|s| {
        s.reads.push_back(Ok(typed));
        s.app_list_delay = Duration::from_secs(10);
    });
    let stop = command(&mut c, dir.path(), json!({"action": "stop"}));
    assert!(tokio::time::timeout(Duration::from_secs(1), stop).await.is_err(), "killed while listing apps");
    assert!(!draft_text(state.path()).contains("일반"), "{}", draft_text(state.path()));
    assert!(names(dir.path()).is_empty());
}

/// Unix mode `mode` on `dir`.
#[cfg(unix)]
fn mode(dir: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A target already holding the draft's text removes the claim only once
/// the scripts folder syncs; until then it stays, and no second copy is made.
#[cfg(unix)]
#[test]
fn an_already_published_draft_stays_until_its_folder_syncs() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (d, st) = (dir.path(), state.path());
    std::fs::write(d.join("same.js"), "// t\n").unwrap();
    std::fs::write(st.join("FAKE.draft"), "same\n// t\n").unwrap();
    // Writable and searchable, not readable: the folder cannot be synced.
    mode(d, 0o300);
    if std::fs::File::open(d).is_ok() {
        mode(d, 0o700);
        eprintln!("skipped: this user opens unreadable folders");
        return;
    }
    let rec = super::recover("FAKE", st, d);
    mode(d, 0o700);
    assert_eq!(rec, [super::Recovered { path: d.join("same.js"), error: None }]);
    assert_eq!(names(st).len(), 1, "the claim stays");
    assert_eq!(names(d), ["same.js"]);
    assert_eq!(super::recover("FAKE", st, d), [super::Recovered { path: d.join("same.js"), error: None }]);
    assert!(names(st).is_empty(), "removed once the folder synced");
    assert_eq!(names(d), ["same.js"]);
}

/// Making a draft unpublishable counts only once its folder synced: the
/// slot retries until then.
#[cfg(unix)]
#[test]
fn a_scrub_is_retried_until_its_folder_syncs() {
    let state = tempfile::tempdir().unwrap();
    let st = state.path();
    std::fs::write(st.join("FAKE.draft"), "x\n// geheim-Wx42\n").unwrap();
    let mut slot = super::Slot::new("FAKE", st.to_path_buf());
    slot.scrub = true;
    mode(st, 0o300);
    if std::fs::File::open(st).is_ok() {
        mode(st, 0o700);
        eprintln!("skipped: this user opens unreadable folders");
        return;
    }
    slot.tick();
    mode(st, 0o700);
    assert!(names(st).is_empty(), "the draft is deleted");
    assert!(slot.scrub, "not done before the folder synced");
    slot.tick();
    assert!(!slot.scrub);
    assert!(super::recover("FAKE", st, tempfile::tempdir().unwrap().path()).is_empty());
}

/// A failed write judges what it must hide against the draft on disk: a
/// bundle id written by a `stop` whose publish failed, then typed into a
/// field, leaves no draft recovery would publish.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_value_only_the_draft_on_disk_shows_is_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("file");
    std::fs::write(&blocked, "").unwrap();
    let scripts = blocked.join("scripts");
    let fake = phone(settings_home(), &[]);
    let mut c = rec_ctx(&fake, state.path());
    command(&mut c, &scripts, json!({"action": "start", "name": "b"})).await.unwrap();
    // The publish fails; the final draft names the app by bundle id.
    fake.with(|s| s.reads.push_back(Ok(settings_home())));
    let e = command(&mut c, &scripts, json!({"action": "stop"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert!(c.script_recorder.live());
    assert!(draft_text(state.path()).contains(SETTINGS));
    // The bundle id is typed into a field; that write fails.
    let mut typed = settings_home();
    let mut f = el("f", "search_field", Some("검색"), (0.0, 150.0, 400.0, 44.0));
    f.value = Some(SETTINGS.into());
    typed.elements.push(f);
    fake.with(|s| {
        s.reads.push_back(Ok(typed.clone()));
        s.reads.push_back(Ok(typed));
    });
    if !read_only(state.path()) {
        eprintln!("skipped: this user writes read-only folders");
        return;
    }
    for _ in 0..2 {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    writable(state.path());
    c.tick().await;
    assert!(!c.script_recorder.live());
    let out = tempfile::tempdir().unwrap();
    assert!(super::recover("FAKE", state.path(), out.path()).is_empty());
    assert!(names(out.path()).is_empty(), "nothing published");
}
