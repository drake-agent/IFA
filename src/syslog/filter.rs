//! Which logs a capture keeps: by executable name, by app bundle (resolved
//! like `ifa launch` against a fresh app list) and by level.

use serde_json::json;

use super::entry::{Level, last_component};
use crate::i18n::t;
use crate::model::link::{AppEntry, DisplayName, RawLog, apps_named, looks_like_bundle_id};
use crate::reply::{Fail, Res};

pub use crate::model::link::normalize_path;

/// An app the capture follows: its bundle id and normalized bundle path.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedApp {
    pub bundle_id: String,
    pub path: String,
}

/// Whether an executable path lies inside a bundle directory (both normalized).
pub fn inside(exe: &str, bundle: &str) -> bool {
    exe.len() > bundle.len() + 1 && exe.starts_with(bundle) && exe.as_bytes()[bundle.len()] == b'/'
}

fn not_found_by_id(id: &str) -> Fail {
    Fail::not_sent(
        crate::codes::APP_NOT_FOUND,
        format!("no installed app has the bundle id {id}, or the phone gave no path for it"),
    )
    .hint(t("`ifa apps`로 설치된 앱을 확인하세요", "see installed apps with `ifa apps`"))
}

/// Find one app as `ifa launch` does: a bundle id when the name has a `.`
/// and no space, else a display name (NFC, lowercase, spaces kept). Unlike
/// launch, a bundle id must be installed.
pub fn find_app<'a>(name: &str, apps: &'a [AppEntry]) -> Res<&'a AppEntry> {
    if looks_like_bundle_id(name) {
        return apps.iter().find(|a| a.bundle_identifier == name).ok_or_else(|| not_found_by_id(name));
    }
    let hits = apps_named(name, apps, DisplayName::Literal);
    match hits.len() {
        1 => Ok(hits[0]),
        0 => Err(Fail::not_sent(crate::codes::APP_NOT_FOUND, format!("no installed app is named \"{name}\""))
            .hint(t("`ifa apps`로 설치된 앱을 확인하세요", "see installed apps with `ifa apps`"))),
        n => {
            let ids: Vec<&str> = hits.iter().map(|a| a.bundle_identifier.as_str()).collect();
            Err(Fail::not_sent(crate::codes::AMBIGUOUS_APP, format!("{n} apps are named \"{name}\""))
                .hint(t("번들 id로 지정하세요", "name it by bundle id"))
                .with("candidates", json!(ids)))
        }
    }
}

/// A bundle's normalized absolute path, or `None` when it has no usable one.
pub fn bundle_path(app: &AppEntry) -> Option<String> {
    let p = normalize_path(app.path.as_deref()?);
    (p.starts_with('/') && p.len() > 1).then_some(p)
}

/// Resolve every named app; the same bundle named twice is kept once.
pub fn resolve(names: &[String], apps: &[AppEntry]) -> Res<Vec<ResolvedApp>> {
    let mut out: Vec<ResolvedApp> = Vec::new();
    for name in names {
        let app = find_app(name, apps)?;
        let path = bundle_path(app).ok_or_else(|| not_found_by_id(&app.bundle_identifier))?;
        if !out.iter().any(|r| r.bundle_id == app.bundle_identifier) {
            out.push(ResolvedApp { bundle_id: app.bundle_identifier.clone(), path });
        }
    }
    Ok(out)
}

/// A capture's selection.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub processes: Vec<String>,
    pub apps: Vec<ResolvedApp>,
    pub level: Option<Level>,
}

impl Filter {
    pub fn matches(&self, raw: &RawLog) -> bool {
        let selected = (self.processes.is_empty() && self.apps.is_empty())
            || self.processes.iter().any(|p| p == last_component(&raw.filename))
            || (!self.apps.is_empty() && {
                let exe = normalize_path(&raw.filename);
                self.apps.iter().any(|a| inside(&exe, &a.path))
            });
        if !selected {
            return false;
        }
        match self.level {
            None => true,
            // A level name the device sent that we do not know passes as notice.
            Some(min) => Level::parse(&raw.level).unwrap_or(Level::Notice) >= min,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(file: &str, level: &str) -> RawLog {
        RawLog { filename: file.into(), level: level.into(), pid: 9, ..Default::default() }
    }

    fn app(id: &str, name: &str, path: Option<&str>) -> AppEntry {
        AppEntry {
            bundle_identifier: id.into(),
            name: name.into(),
            path: path.map(str::to_string),
            ..Default::default()
        }
    }

    const PAPAGO: &str = "/var/containers/Bundle/Application/AAAA-1111/Papago.app";

    fn papago() -> ResolvedApp {
        ResolvedApp { bundle_id: "com.naver.papago".into(), path: PAPAGO.into() }
    }

    #[test]
    fn syslog_t3_process_and_level() {
        assert!(Filter::default().matches(&log("/System/Library/CoreServices/SpringBoard.app/SpringBoard", "debug")));
        let f = Filter {
            processes: vec!["Preferences".into(), "Papago".into()],
            level: Some(Level::Notice),
            ..Default::default()
        };
        assert!(f.matches(&log("/Applications/Preferences.app/Preferences", "notice")));
        assert!(f.matches(&log("/x/Papago.app/Papago", "fault")));
        assert!(!f.matches(&log("/Applications/Preferences.app/Preferences", "info")));
        assert!(!f.matches(&log("/x/SpringBoard", "error")));
        assert!(!f.matches(&log("/x/PreferencesExtension", "error")));
    }

    #[test]
    fn syslog_t4_app_paths() {
        assert_eq!(normalize_path("file:///private/var/containers/Bundle/Application/AAAA-1111/Papago.app/"), PAPAGO);
        let f = Filter { apps: vec![papago()], ..Default::default() };
        for yes in [
            "/var/containers/Bundle/Application/AAAA-1111/Papago.app/Papago",
            "/private/var/containers/Bundle/Application/AAAA-1111/Papago.app/Papago",
            "/var/containers/Bundle/Application/AAAA-1111/Papago.app/PlugIns/Share.appex/Share",
        ] {
            assert!(f.matches(&log(yes, "info")), "{yes}");
        }
        for no in [
            "/var/containers/Bundle/Application/BBBB-2222/Papago.app/Papago",
            "/var/containers/Bundle/Application/AAAA-1111/Papago.appex/Papago",
            PAPAGO,
            "/var/containers/Bundle/Application/AAAA-1111/Papago.app/",
            "/usr/libexec/backboardd",
            "",
        ] {
            assert!(!f.matches(&log(no, "info")), "{no}");
        }
        for spelling in [
            "/private/var/containers/Bundle/Application/AAAA-1111/Papago.app",
            "file:///var/containers/Bundle/Application/AAAA-1111/Papago.app",
            "/var/containers/Bundle/Application/AAAA%2D1111/Papago.app//",
        ] {
            assert_eq!(normalize_path(spelling), PAPAGO, "{spelling}");
        }
        let mut other_pid = log("/var/containers/Bundle/Application/AAAA-1111/Papago.app/Papago", "info");
        other_pid.pid = 31337;
        assert!(f.matches(&other_pid));
        let memo = normalize_path("file:///Applications/%EB%A9%94%EB%AA%A8.app/");
        assert_eq!(memo, "/Applications/메모.app");
        let f = Filter {
            apps: vec![ResolvedApp { bundle_id: "com.apple.mobilenotes".into(), path: memo }],
            ..Default::default()
        };
        assert!(f.matches(&log("/Applications/메모.app/메모", "info")));
        // edge cases of normalization
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("/a%zz%4"), "/a%zz%4");
        assert_eq!(normalize_path("/a%+a"), "/a%+a");
        assert_eq!(normalize_path("/a%FF/b"), "/a\u{FFFD}/b");
        let process = normalize_path("file:///private/usr/%zz%+a%4/libexec/axauditd/");
        assert!(process.ends_with("/axauditd"));
        assert_eq!(normalize_path("/privateer/x"), "/privateer/x");
    }

    #[test]
    fn syslog_t5_process_or_app() {
        let f = Filter { processes: vec!["SpringBoard".into()], apps: vec![papago()], level: Some(Level::Notice) };
        let exe = "/var/containers/Bundle/Application/AAAA-1111/Papago.app/Papago";
        assert!(f.matches(&log("/System/Library/CoreServices/SpringBoard.app/SpringBoard", "notice")));
        assert!(f.matches(&log(exe, "error")));
        assert!(!f.matches(&log(exe, "info")));
        assert!(!f.matches(&log("/System/Library/CoreServices/SpringBoard.app/SpringBoard", "debug")));
        assert!(!f.matches(&log("/usr/libexec/backboardd", "fault")));
        let by_name = Filter { processes: vec!["Papago".into()], ..Default::default() };
        assert!(by_name.matches(&log("/elsewhere/Papago", "info")));
        let by_app = Filter { apps: vec![papago()], ..Default::default() };
        assert!(!by_app.matches(&log("/elsewhere/Papago", "info")));
    }

    #[test]
    fn syslog_t6_app_lookup() {
        let apps = vec![
            app(
                "com.naver.papago",
                "Papago",
                Some("file:///private/var/containers/Bundle/Application/AAAA-1111/Papago.app/"),
            ),
            app("com.apple.Preferences", "설정", Some("/Applications/Preferences.app")),
            app("com.example.nopath", "NoPath", Some("")),
            app("com.example.none", "None", None),
            app("com.a.twin", "Twin", Some("/A.app")),
            app("com.b.twin", "twin", Some("/B.app")),
        ];
        assert_eq!(bundle_path(find_app("com.naver.papago", &apps).unwrap()).unwrap(), PAPAGO);
        assert_eq!(
            bundle_path(find_app("com.apple.Preferences", &apps).unwrap()).unwrap(),
            "/Applications/Preferences.app"
        );
        assert_eq!(bundle_path(find_app("com.example.nopath", &apps).unwrap()), None);
        assert_eq!(bundle_path(find_app("com.example.none", &apps).unwrap()), None);
        let both = resolve(&["Papago".into(), "com.naver.papago".into(), "설정".into()], &apps).unwrap();
        assert_eq!(both.len(), 2);
        assert_eq!(both[0], papago());
        for missing in ["Unknown", "com.missing.app", "com.example.nopath"] {
            let f = resolve(&[missing.into()], &apps).unwrap_err();
            assert_eq!(f.code, "app_not_found", "{missing}");
            assert_eq!(f.outcome, crate::reply::Outcome::NotSent);
        }
        assert_eq!(
            resolve(&["com.missing.app".into()], &apps).unwrap_err().message,
            "no installed app has the bundle id com.missing.app, or the phone gave no path for it"
        );
        assert_eq!(resolve(&["Unknown".into()], &apps).unwrap_err().message, "no installed app is named \"Unknown\"");
        let amb = resolve(&["TWIN".into()], &apps).unwrap_err();
        assert_eq!(amb.code, "ambiguous_app");
        assert_eq!(amb.message, "2 apps are named \"TWIN\"");
        assert_eq!(amb.extra["candidates"], json!(["com.a.twin", "com.b.twin"]));
    }

    #[test]
    fn syslog_app_lookup_keeps_display_name_spaces() {
        let apps = vec![
            app("com.example.notes", " Notes ", Some("/N.app")),
            app("com.example.cafe", "Caf\u{e9}", Some("/C.app")),
            app("com.z.twin", "Twin", Some("/Z.app")),
            app("com.a.twin", "TWIN", Some("/A.app")),
        ];
        let f = find_app("Notes", &apps).unwrap_err();
        assert_eq!(f.code, "app_not_found");
        assert_eq!(f.message, "no installed app is named \"Notes\"");
        assert_eq!(find_app(" notes ", &apps).unwrap().bundle_identifier, "com.example.notes");
        let f = find_app("com.example.notes ", &apps).unwrap_err();
        assert_eq!(f.message, "no installed app is named \"com.example.notes \"");
        assert_eq!(find_app("cafe\u{301}", &apps).unwrap().bundle_identifier, "com.example.cafe");
        let amb = find_app("twin", &apps).unwrap_err();
        assert_eq!(amb.code, "ambiguous_app");
        assert_eq!(amb.extra["candidates"], json!(["com.z.twin", "com.a.twin"]));
    }
}
