//! Saved scripts (scripting.md §1.6): personal files in
//! `<config dir>/scripts/<name>.js`, then the built-in examples.
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::ctx::Ctx;
use crate::i18n::t;
use crate::reply::{Fail, Fields, Res};

pub struct Saved {
    pub name: String,
    pub description: String,
    pub source: String,
    pub code: String,
}

/// The built-in examples: (name, code).
pub const BUILTINS: &[(&str, &str)] = &[
    ("settings-version", include_str!("script/examples/settings-version.js")),
    ("calculator-multiply", include_str!("script/examples/calculator-multiply.js")),
    ("clock-world-list", include_str!("script/examples/clock-world-list.js")),
    ("settings-list", include_str!("script/examples/settings-list.js")),
];

/// The folder personal scripts live in.
pub fn personal_dir() -> PathBuf {
    crate::paths::config_dir().join("scripts")
}

pub fn list() -> Vec<Saved> {
    list_in(&personal_dir())
}

/// By name: `invalid_argument` for a file-like name, `script_not_found` when missing.
pub fn load(name: &str) -> Res<Saved> {
    load_in(&personal_dir(), name)
}

/// The daemon request for running a saved script: `("script", {code, args, script, source})`.
pub(crate) fn run_request(name: &str, args: Map<String, Value>) -> Res<(String, Value)> {
    let saved = load(name)?;
    Ok(("script".to_string(), json!({"code": saved.code, "args": args, "script": saved.name, "source": saved.source})))
}

/// `{count, scripts: [{name, description, source}]}` for `ifa scripts` / `ifa_scripts`.
pub fn listing() -> Fields {
    listing_of(&list())
}

pub fn listing_of(saved: &[Saved]) -> Fields {
    let scripts: Vec<Value> =
        saved.iter().map(|s| json!({"name": s.name, "description": s.description, "source": s.source})).collect();
    let mut f = Fields::new();
    f.insert("count".into(), json!(scripts.len()));
    f.insert("scripts".into(), Value::Array(scripts));
    f
}

/// The first non-blank line, if it is a `//` comment, without the slashes.
pub fn description(code: &str) -> String {
    match code.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) if line.starts_with("//") => line.trim_start_matches('/').trim().to_string(),
        _ => String::new(),
    }
}

pub(crate) fn file_like(name: &str) -> bool {
    name.is_empty() || name.ends_with(".js") || name.starts_with('.') || name.contains(['/', '\\', ':', '\0'])
}

fn builtin(name: &str, code: &str) -> Saved {
    Saved {
        name: name.to_string(),
        description: description(code),
        source: format!("builtin:{name}"),
        code: code.to_string(),
    }
}

pub fn list_in(dir: &Path) -> Vec<Saved> {
    let mut files: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "js"))
                .filter_map(|p| Some((p.file_name()?.to_string_lossy().to_string(), p)))
                .collect()
        })
        .unwrap_or_default();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out: Vec<Saved> = files
        .into_iter()
        .map(|(_, path)| {
            let code = std::fs::read_to_string(&path).unwrap_or_default();
            Saved {
                name: path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                description: description(&code),
                source: path.to_string_lossy().to_string(),
                code,
            }
        })
        .collect();
    for (name, code) in BUILTINS {
        if !out.iter().any(|s| s.name == *name) {
            out.push(builtin(name, code));
        }
    }
    out
}

pub fn load_in(dir: &Path, name: &str) -> Res<Saved> {
    if file_like(name) {
        return Err(Fail::invalid(format!("\"{name}\" is a file, not the name of a saved script")).hint(
            crate::i18n::t(
                "파일을 실행하려면 `ifa script <파일>` 을 쓰세요.",
                "To run a file, use `ifa script <file>`.",
            ),
        ));
    }
    let path = dir.join(format!("{name}.js"));
    if path.is_file() {
        return match std::fs::read_to_string(&path) {
            Ok(code) => Ok(Saved {
                name: name.to_string(),
                description: description(&code),
                source: path.to_string_lossy().to_string(),
                code,
            }),
            Err(e) => Err(Fail::not_sent(crate::codes::SCRIPT_UNREADABLE, format!("{}: {e}", path.display()))),
        };
    }
    if let Some((n, code)) = BUILTINS.iter().find(|(n, _)| *n == name) {
        return Ok(builtin(n, code));
    }
    let folder = dir.join("<name>.js");
    Err(Fail::not_sent(crate::codes::SCRIPT_NOT_FOUND, format!("no script named \"{name}\"")).hint(crate::i18n::t(
        &format!("저장된 스크립트는 `ifa scripts` 로 볼 수 있습니다. 개인 스크립트는 {} 에 둡니다.", folder.display()),
        &format!("List saved scripts with `ifa scripts`. Personal scripts live in {}.", folder.display()),
    )))
}

// ---- `record_script`: a person's flow saved as a script (§1.7) ----

/// The keys `record_script` takes.
pub const RECORD_ARGS: &[&str] = &["action", "name"];

enum RecordReq {
    Start(Option<String>),
    Stop(Option<String>),
}

fn record_parse(args: &Value) -> Res<RecordReq> {
    let m = crate::actions::strict("record_script", args, RECORD_ARGS)?;
    let action = match m.get("action").filter(|v| !v.is_null()) {
        None => return Err(Fail::invalid("record_script needs an action: start or stop")),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    let name = match m.get("name").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(s)) => Some(new_name(s)?),
        Some(_) => return Err(Fail::invalid("`name` takes the name of a saved script")),
    };
    match action.as_str() {
        "start" => Ok(RecordReq::Start(name)),
        "stop" => Ok(RecordReq::Stop(name)),
        _ => Err(Fail::invalid(format!("unknown record_script action `{action}` (start, stop)"))),
    }
}

/// A name `ifa run` loads as a personal script, and not a built-in's.
fn new_name(name: &str) -> Res<String> {
    if file_like(name) || name.trim() != name || name.chars().any(char::is_control) {
        return Err(Fail::invalid(format!("\"{name}\" cannot be the name of a saved script")).hint(t(
            "슬래시, `.js`, 앞의 점, 앞뒤 공백 없이 이름만 주세요.",
            "Give a plain name: no slashes, no `.js`, no leading dot, no surrounding spaces.",
        )));
    }
    if BUILTINS.iter().any(|(n, _)| *n == name) {
        return Err(Fail::invalid(format!("\"{name}\" is the name of a built-in script"))
            .hint(t("다른 이름을 주세요.", "Give another name.")));
    }
    Ok(name.to_string())
}

fn script_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.js"))
}

fn taken(dir: &Path, name: &str) -> Fail {
    let path = script_path(dir, name);
    Fail::not_sent(
        crate::codes::WRITE_FAILED,
        format!("{}: a saved script of this name already exists", path.display()),
    )
    .hint(t(
        "기존 파일은 그대로 둡니다. `--name`으로 다른 이름을 주세요.",
        "The existing file is left as it is. Give another name with `--name`.",
    ))
    .with("path", path.to_string_lossy().to_string())
}

fn exists(dir: &Path, name: &str) -> bool {
    std::fs::symlink_metadata(script_path(dir, name)).is_ok()
}

/// `recorded-<UTC stamp>`, with `-2`, `-3`… when that is taken.
fn free_name(dir: &Path) -> String {
    let base = format!("recorded-{}", crate::clock::stamp_utc_ms(crate::clock::unix_now()));
    let mut name = base.clone();
    let mut n = 1;
    while exists(dir, &name) {
        n += 1;
        name = format!("{base}-{n}");
    }
    name
}

/// Write `<dir>/<name>.js` as a new private file; never over an existing one.
fn save_new(dir: &Path, name: &str, text: &str) -> Res<PathBuf> {
    use std::io::Write;
    let path = script_path(dir, name);
    let fail = |e: std::io::Error| Fail::not_sent(crate::codes::WRITE_FAILED, format!("{}: {e}", path.display()));
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut file = match crate::paths::create_private_new(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(taken(dir, name)),
        Err(e) => return Err(fail(e)),
    };
    if let Err(e) = file.write_all(text.as_bytes()).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(fail(e));
    }
    Ok(path)
}

/// The `record_script` command: its script goes to the personal folder.
pub async fn record(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    record_in(ctx, args, &personal_dir()).await
}

pub(crate) async fn record_in(ctx: &mut Ctx, args: Value, dir: &Path) -> Res<Fields> {
    let rec = &mut ctx.script_recorder;
    match record_parse(&args)? {
        RecordReq::Start(name) => {
            rec.check_free()?;
            if let Some(n) = &name
                && exists(dir, n)
            {
                return Err(taken(dir, n));
            }
            let shown = rec.start(&mut ctx.session, name.clone()).await?;
            let mut f = Fields::new();
            f.insert("state".into(), json!("recording"));
            if let Some(n) = name {
                f.insert("name".into(), json!(n));
            }
            f.insert("screen".into(), json!(shown));
            Ok(f)
        }
        RecordReq::Stop(name) => {
            // A taken name is refused before anything is written; the
            // recording keeps running so `stop --name` can save it.
            let name = match name.or(rec.asked_name()?) {
                Some(n) if exists(dir, &n) => return Err(taken(dir, &n)),
                Some(n) => n,
                None => free_name(dir),
            };
            let done = rec.script(&mut ctx.session).await?;
            let path = save_new(dir, &name, &done.text)?;
            rec.clear();
            let mut f = Fields::new();
            f.insert("path".into(), json!(path.to_string_lossy()));
            f.insert("name".into(), json!(name));
            f.insert("known_steps".into(), json!(done.known));
            f.insert("unknown_steps".into(), json!(done.unknown));
            f.insert("skipped_steps".into(), json!(done.skipped));
            Ok(f)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripting_t19_saved_script_names_and_descriptions() {
        let library = tempfile::tempdir().unwrap();
        let path_like_names: [&[&str]; 4] = [
            // Separators and traversal.
            &["../x", "..\\x", "a/b", "a\\b", ".."],
            // Drive prefixes.
            &["C:x"],
            // Hidden or empty names.
            &[".hidden", ""],
            // Explicit file extensions.
            &["x.js"],
        ];
        for name in path_like_names.into_iter().flatten().copied() {
            let error = load_in(library.path(), name).err().unwrap_or_else(|| panic!("{name:?} accepted"));
            assert_eq!(error.code, "invalid_argument", "{name:?}");
            assert_eq!(error.message, format!("\"{name}\" is a file, not the name of a saved script"));
        }

        let source = "// 배터리 잔량 확인\nreturn 100";
        std::fs::write(library.path().join("배터리-확인.js"), source).unwrap();
        let saved = load_in(library.path(), "배터리-확인").ok().unwrap();
        assert_eq!(saved.description, "배터리 잔량 확인");

        for (source, expected) in [
            ("// Wi-Fi 설정에서 iOS 정보 보기\nlaunch('settings')", "Wi-Fi 설정에서 iOS 정보 보기"),
            ("\n\n   // Open the inbox   \nreturn true", "Open the inbox"),
            ("return 'no heading'", ""),
        ] {
            assert_eq!(description(source), expected, "{source:?}");
        }
    }

    #[test]
    fn cli_t11_run_name_errors() {
        let dir = tempfile::tempdir().unwrap();
        let e = load_in(dir.path(), "foo.js").err().unwrap();
        assert_eq!(
            (e.code.as_str(), e.message.as_str()),
            ("invalid_argument", "\"foo.js\" is a file, not the name of a saved script")
        );
        assert!(e.hint.is_some());
        assert_eq!(load_in(dir.path(), "../x").err().unwrap().code, "invalid_argument");
        let e = load_in(dir.path(), "nosuch").err().unwrap();
        assert_eq!((e.code.as_str(), e.message.as_str()), ("script_not_found", "no script named \"nosuch\""));
        assert_eq!(e.outcome, crate::reply::Outcome::NotSent);
        assert!(e.hint.unwrap().contains("ifa scripts"));
    }

    #[test]
    fn mcp_t13_run_builtin_settings_version() {
        let dir = tempfile::tempdir().unwrap();
        let s = load_in(dir.path(), "settings-version").ok().unwrap();
        assert_eq!(s.name, "settings-version");
        assert_eq!(s.source, "builtin:settings-version");
        assert!(s.code.contains("launch("));
        assert_eq!(load_in(dir.path(), "nope").err().unwrap().code, "script_not_found");
    }

    #[test]
    fn mcp_t14_scripts_listing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.js"), "// 둘째\n").unwrap();
        std::fs::write(dir.path().join("a.js"), "return 1").unwrap();
        std::fs::write(dir.path().join("settings-list.js"), "// 내 것\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        let saved = list_in(dir.path());
        let names: Vec<&str> = saved.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "settings-list", "settings-version", "calculator-multiply", "clock-world-list"]);
        assert_eq!(saved[2].description, "내 것");
        assert!(saved[2].source.ends_with("settings-list.js"));
        // A personal file shadows the built-in of the same name.
        assert_eq!(load_in(dir.path(), "settings-list").ok().unwrap().description, "내 것");

        let empty = tempfile::tempdir().unwrap();
        let f = listing_of(&list_in(&empty.path().join("missing")));
        assert!(f["count"].as_u64().unwrap() >= 4);
        for (name, _) in BUILTINS {
            let s = f["scripts"].as_array().unwrap().iter().find(|s| s["name"] == *name).unwrap();
            assert!(!s["description"].as_str().unwrap().is_empty());
            assert_eq!(s["source"], format!("builtin:{name}"));
        }
    }
}
