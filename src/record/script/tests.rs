//! scripting.md §1.7 against the fake phone: a person's flow becomes a
//! saved script, and that script replays to the same screen.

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

async fn command(ctx: &mut Ctx, dir: &std::path::Path, args: Value) -> Res<Fields> {
    crate::scripts::record_in(ctx, args, dir).await
}

/// Start, poll until the queue is used up, stop.
async fn record(fake: &Fake, dir: &std::path::Path, name: &str) -> Fields {
    let mut c = ctx(fake);
    let r = command(&mut c, dir, json!({"action": "start", "name": name})).await.unwrap();
    assert_eq!(r["state"], "recording");
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    command(&mut c, dir, json!({"action": "stop"})).await.unwrap()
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
    let mut c = ctx(&fake);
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
    let fake = phone(settings_home(), &[]);
    let mut c = ctx(&fake);
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.message.as_str()), ("no_recording", "no script recording to stop"));
    assert!(!dir.path().join("x.js").exists());

    let old = dir.path().join("mine.js");
    std::fs::write(&old, "// mine\nreturn 1").unwrap();
    let e = command(&mut c, dir.path(), json!({"action": "start", "name": "mine"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert!(!c.script_recorder.live());

    // Taken between start and stop: refused, nothing written, still recording.
    command(&mut c, dir.path(), json!({"action": "start", "name": "later"})).await.unwrap();
    let e = command(&mut c, dir.path(), json!({"action": "start"})).await.unwrap_err();
    assert_eq!(e.code, "recording_running");
    std::fs::write(dir.path().join("later.js"), "// someone else's").unwrap();
    let e = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap_err();
    assert_eq!(e.code, "write_failed");
    assert_eq!(std::fs::read_to_string(dir.path().join("later.js")).unwrap(), "// someone else's");
    assert!(c.script_recorder.live());
    // Another name at stop saves it.
    let r = command(&mut c, dir.path(), json!({"action": "stop", "name": "later-2"})).await.unwrap();
    assert_eq!(r["name"], "later-2");
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "// mine\nreturn 1");

    // A generated name is one `ifa run` loads.
    command(&mut c, dir.path(), json!({"action": "start"})).await.unwrap();
    let r = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap();
    let name = r["name"].as_str().unwrap();
    assert!(name.starts_with("recorded-"), "{name}");
    assert!(crate::scripts::load_in(dir.path(), name).is_ok());
}

#[tokio::test]
async fn bad_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[]);
    let mut c = ctx(&fake);
    for args in [
        json!({}),
        json!({"action": "status"}),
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

#[tokio::test(start_paused = true)]
async fn a_recording_left_running_is_saved_when_the_daemon_stops() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = ctx(&fake);
    command(&mut c, dir.path(), json!({"action": "start", "name": "left"})).await.unwrap();
    while fake.with(|s| !s.reads.is_empty()) {
        c.script_recorder.poll(&mut c.session, Duration::from_secs(60)).await;
    }
    // Past its reading time it no longer holds the daemon, which then stops.
    assert!(!c.script_recorder.holds_daemon(Duration::ZERO));
    let reads = fake.with(|s| s.phone_reads);
    c.script_recorder.save_on_exit(&mut c.session, dir.path()).await;
    assert_eq!(fake.with(|s| s.phone_reads), reads, "the phone is not asked on exit");
    let text = std::fs::read_to_string(dir.path().join("left.js")).unwrap();
    assert!(text.contains("tap({\"label\":\"일반\""), "{text}");
    assert!(!c.script_recorder.live());

    // Its name taken meanwhile: saved under a generated one, the old file kept.
    command(&mut c, dir.path(), json!({"action": "start", "name": "again"})).await.unwrap();
    std::fs::write(dir.path().join("again.js"), "// theirs").unwrap();
    c.script_recorder.save_on_exit(&mut c.session, dir.path()).await;
    assert_eq!(std::fs::read_to_string(dir.path().join("again.js")).unwrap(), "// theirs");
    assert!(crate::scripts::list_in(dir.path()).iter().any(|s| s.name.starts_with("recorded-")));
}

#[tokio::test(start_paused = true)]
async fn a_failed_save_on_exit_keeps_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = ctx(&fake);
    command(&mut c, dir.path(), json!({"action": "start", "name": "kept"})).await.unwrap();
    // The scripts folder cannot be made: a file stands where it should be.
    let blocked = dir.path().join("not-a-folder");
    std::fs::write(&blocked, "").unwrap();
    c.script_recorder.save_on_exit(&mut c.session, &blocked).await;
    assert!(c.script_recorder.live(), "the only copy was dropped");
    let r = command(&mut c, dir.path(), json!({"action": "stop"})).await.unwrap();
    assert_eq!(r["name"], "kept");
}

#[tokio::test(start_paused = true)]
async fn a_failed_save_on_ifa_stop_keeps_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let fake = phone(settings_home(), &[general()]);
    let mut c = ctx(&fake);
    command(&mut c, dir.path(), json!({"action": "start", "name": "kept"})).await.unwrap();
    let blocked = dir.path().join("not-a-folder");
    std::fs::write(&blocked, "").unwrap();
    // `ifa stop`, a newer build or a signal: refused, nothing ended.
    let e = c.stop_in("stopped", &blocked).await.unwrap_err();
    assert_eq!(e.code, "recording_running");
    assert!(!e.message.contains("설정") && !e.message.contains("일반"), "{}", e.message);
    assert!(c.script_recorder.live(), "the only copy was dropped");
    // With a writable folder the next stop saves it and goes ahead.
    c.stop_in("stopped", dir.path()).await.unwrap();
    assert!(!c.script_recorder.live());
    assert!(dir.path().join("kept.js").exists());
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
