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

    const ROOT: &str = "/var/containers/Bundle/Application/F00D-7";
    const LEAF: &str = "Lantern Reader ✦.app";
    const ENCODED_LEAF: &str = "Lantern%20Reader%20%E2%9C%A6.app";
    const DAEMON: &str = "/usr/libexec/lampd";

    fn bundle() -> String {
        format!("{ROOT}/{LEAF}")
    }

    fn executable() -> String {
        format!("{}/LanternReader", bundle())
    }

    fn encoded_url() -> String {
        format!("file:///private{ROOT}/{ENCODED_LEAF}/")
    }

    fn reader() -> ResolvedApp {
        ResolvedApp { bundle_id: "org.example.lantern".into(), path: bundle() }
    }

    #[test]
    fn syslog_t3_process_and_level() {
        assert!(Filter::default().matches(&log(DAEMON, "debug")));
        let mut filter = Filter {
            processes: vec!["lampd".into(), "LanternReader".into()],
            level: Some(Level::Notice),
            ..Default::default()
        };
        for (path, level, expected) in [
            (DAEMON, "notice", true),
            ("/demo/LanternReader", "fault", true),
            (DAEMON, "info", false),
            ("/demo/clockd", "error", false),
            ("/usr/libexec/lampdHelper", "error", false),
            (DAEMON, "mystery", true),
        ] {
            assert_eq!(filter.matches(&log(path, level)), expected, "{path}: {level}");
        }
        let mut other_pid = log(DAEMON, "notice");
        other_pid.pid = 4242;
        assert!(filter.matches(&other_pid));
        filter.level = Level::parse("error");
        assert!(!filter.matches(&log(DAEMON, "mystery")));
    }

    #[test]
    fn syslog_t4_app_paths() {
        let root = bundle();
        let exe = executable();
        assert_eq!(normalize_path(&encoded_url()), root);
        let filter = Filter { apps: vec![reader()], ..Default::default() };
        for path in [
            exe.clone(),
            format!("/private{exe}"),
            format!("{}LanternReader", encoded_url()),
            format!("{root}/PlugIns/Clip.appex/Clip"),
        ] {
            assert!(filter.matches(&log(&path, "info")), "{path}");
        }
        for path in [
            format!("{ROOT}-other/{LEAF}/LanternReader"),
            format!("{root}ex/LanternReader"),
            format!("{root}-preview/LanternReader"),
            root.clone(),
            format!("{root}/"),
            DAEMON.to_string(),
            String::new(),
        ] {
            assert!(!filter.matches(&log(&path, "info")), "{path}");
        }
        for spelling in [
            format!("/private{root}"),
            format!("file://{root}"),
            format!("{}/{ENCODED_LEAF}//", ROOT.replace('-', "%2D")),
        ] {
            assert_eq!(normalize_path(&spelling), root, "{spelling}");
        }
        let mut other_pid = log(&exe, "info");
        other_pid.pid = 27182;
        assert!(filter.matches(&other_pid));
        assert_eq!(normalize_path("/"), "/");
        for unchanged in ["/m%qq%7", "/m%+b", "/privateer/shelf"] {
            assert_eq!(normalize_path(unchanged), unchanged);
        }
        assert_eq!(normalize_path("/m%FF/n"), "/m\u{FFFD}/n");
        let process = normalize_path("file:///private/usr/%qq%+b%7/libexec/lampd/");
        assert!(process.ends_with("/lampd"));
    }

    #[test]
    fn syslog_t5_process_or_app() {
        let filter = Filter { processes: vec!["lampd".into()], apps: vec![reader()], level: Some(Level::Notice) };
        let exe = executable();
        for (path, level, expected) in [
            (DAEMON, "notice", true),
            (exe.as_str(), "error", true),
            (exe.as_str(), "info", false),
            (DAEMON, "debug", false),
            ("/usr/libexec/clockd", "fault", false),
        ] {
            assert_eq!(filter.matches(&log(path, level)), expected, "{path}: {level}");
        }
        let elsewhere = log("/elsewhere/LanternReader", "info");
        let by_name = Filter { processes: vec!["LanternReader".into()], ..Default::default() };
        assert!(by_name.matches(&elsewhere));
        let by_app = Filter { apps: vec![reader()], ..Default::default() };
        assert!(!by_app.matches(&elsewhere));
    }

    #[test]
    fn syslog_t6_app_lookup() {
        let url = encoded_url();
        let atlas_path = format!("{ROOT}/Star Atlas.app");
        let first_path = format!("{ROOT}/Kite One.app");
        let second_path = format!("{ROOT}/Kite Two.app");
        let apps = vec![
            app("org.example.lantern", "Lantern Reader", Some(&url)),
            app("org.example.atlas", "Étoile Atlas", Some(&atlas_path)),
            app("org.example.blank", "Blank Demo", Some("")),
            app("org.example.absent", "Absent Demo", None),
            app("org.example.relative", "Relative Demo", Some("relative/Demo.app")),
            app("org.example.root", "Root Demo", Some("/")),
            app("org.example.zulu-kite", "Kite", Some(&first_path)),
            app("org.example.alpha-kite", "kite", Some(&second_path)),
        ];
        let path_of = |id: &str| bundle_path(find_app(id, &apps).unwrap());
        assert_eq!(path_of("org.example.lantern"), Some(bundle()));
        assert_eq!(path_of("org.example.atlas"), Some(atlas_path.clone()));
        for id in ["org.example.blank", "org.example.absent", "org.example.relative", "org.example.root"] {
            assert_eq!(path_of(id), None, "{id}");
        }
        let names = ["Lantern Reader".into(), "org.example.lantern".into(), "Étoile Atlas".into()];
        let selected = resolve(&names, &apps).unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0], reader());
        assert_eq!(selected[1], ResolvedApp { bundle_id: "org.example.atlas".into(), path: atlas_path });
        for missing in ["Unknown Demo", "org.example.missing", "org.example.blank"] {
            let error = resolve(&[missing.into()], &apps).unwrap_err();
            assert_eq!(error.code, "app_not_found", "{missing}");
            assert_eq!(error.outcome, crate::reply::Outcome::NotSent);
        }
        for id in ["org.example.missing", "org.example.blank"] {
            assert_eq!(
                resolve(&[id.into()], &apps).unwrap_err().message,
                format!("no installed app has the bundle id {id}, or the phone gave no path for it")
            );
        }
        assert_eq!(
            resolve(&["Unknown Demo".into()], &apps).unwrap_err().message,
            "no installed app is named \"Unknown Demo\""
        );
        let ambiguous = resolve(&["KITE".into()], &apps).unwrap_err();
        assert_eq!(ambiguous.code, "ambiguous_app");
        assert_eq!(ambiguous.outcome, crate::reply::Outcome::NotSent);
        assert_eq!(ambiguous.message, "2 apps are named \"KITE\"");
        assert_eq!(ambiguous.extra["candidates"], json!(["org.example.zulu-kite", "org.example.alpha-kite"]));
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
