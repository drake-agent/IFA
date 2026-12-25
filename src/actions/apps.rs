//! `launch` and `apps` (mcp.md `ifa_launch`, `ifa_apps`).

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::{LAUNCH_ARGS, flag, fresh, get, strict, text};
use crate::ctx::Ctx;
use crate::i18n::t;
use crate::model::link::{DisplayName, LaunchRequest, apps_named, looks_like_bundle_id};
use crate::reply::{Fail, Fields, Outcome, Res};

/// What `launch` was asked, checked before anything is sent.
struct Ask {
    app: String,
    restart: bool,
    arguments: Vec<String>,
    environment: Vec<(String, String)>,
    url: Option<String>,
}

fn parse(args: &Value) -> Res<Ask> {
    let m = strict("launch", args, LAUNCH_ARGS)?;
    let Some(app) = text(&m, "app")?.map(str::trim).filter(|a| !a.is_empty()) else {
        return Err(Fail::invalid("launch needs `app`"));
    };
    let restart = flag(&m, "restart")?;
    let arguments = match get(&m, "arguments") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Fail::invalid("`arguments` takes a list of text"))?,
        Some(_) => return Err(Fail::invalid("`arguments` takes a list of text")),
    };
    let environment = match get(&m, "environment") {
        None => Vec::new(),
        Some(Value::Object(env)) => environment(env)?,
        Some(_) => return Err(Fail::invalid("`environment` takes a map of names to text")),
    };
    let url = text(&m, "url")?.map(link).transpose()?;
    Ok(Ask { app: app.to_string(), restart, arguments, environment, url })
}

/// `url` as a link an app can open: a scheme, `:` and the rest, no spaces.
fn link(url: &str) -> Res<String> {
    let scheme = url.split_once(':').filter(|(_, rest)| !rest.is_empty()).map(|(s, _)| s);
    let named = scheme.is_some_and(|s| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    // The phone parses it as a URL, which holds ASCII only.
    if !named || !url.chars().all(|c| c.is_ascii_graphic()) {
        return Err(Fail::invalid("`url` takes a full link such as https://example.com, percent-encoded"));
    }
    Ok(url.to_string())
}

fn environment(env: &Map<String, Value>) -> Res<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (name, value) in env {
        if name.is_empty() || name.contains('=') {
            return Err(Fail::invalid(format!("environment names must be non-empty and contain no `=`: \"{name}\"")));
        }
        let Some(value) = value.as_str() else {
            return Err(Fail::invalid(format!("environment values must be text: \"{name}\"")));
        };
        out.push((name.clone(), value.to_string()));
    }
    Ok(out)
}

/// The bundle id `app` names: itself when it looks like one, else the one
/// installed app with that name (NFC, trimmed, lowercase on both sides).
async fn bundle_of(ctx: &mut Ctx, app: &str) -> Res<String> {
    if looks_like_bundle_id(app) {
        return Ok(app.to_string());
    }
    let installed = ctx.session.list_apps(false).await?;
    let found = apps_named(app, &installed, DisplayName::Trimmed);
    match found.as_slice() {
        [one] => Ok(one.bundle_identifier.clone()),
        [] => Err(Fail::not_sent(crate::codes::APP_NOT_FOUND, format!("no installed app is named \"{app}\"")).hint(t(
            "`ifa apps`로 설치된 앱 이름과 번들 ID를 확인하세요.",
            "List the installed apps and their bundle ids with `ifa apps`.",
        ))),
        many => {
            let ids: Vec<&str> = many.iter().map(|a| a.bundle_identifier.as_str()).collect();
            Err(Fail::not_sent(crate::codes::AMBIGUOUS_APP, format!("{} apps are named \"{app}\"", many.len()))
                .hint(t("번들 ID로 지정하세요.", "Name it by its bundle id."))
                .with("candidates", json!(ids)))
        }
    }
}

fn launch_failed(message: String) -> Fail {
    let hint = if message.to_lowercase().contains("lock") {
        t("폰이 잠겨 있습니다. 잠금을 풀고 다시 시도하세요.", "The phone is locked. Unlock it and try again.")
    } else {
        t("번들 ID가 맞는지 `ifa apps`로 확인하세요.", "Check the bundle id with `ifa apps`.")
    };
    Fail::unknown(crate::codes::LAUNCH_FAILED, message).hint(hint)
}

pub async fn launch(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let ask = parse(&args)?;
    let options = !ask.arguments.is_empty() || !ask.environment.is_empty();
    let bundle_id = bundle_of(ctx, &ask.app).await?;
    let req = LaunchRequest {
        bundle_id: bundle_id.clone(),
        restart: ask.restart || options,
        arguments: ask.arguments.clone(),
        environment: ask.environment.clone(),
        url: ask.url.clone(),
    };
    let began = Instant::now();
    let pid = match tokio::time::timeout(Duration::from_secs(30), ctx.session.launch_app(&req)).await {
        Err(_) => return Err(launch_failed("no answer within 30 s".into())),
        Ok(Err(f)) if f.code == crate::codes::PAUSED_FOR_HUMAN => return Err(f),
        // Refused by the gate: nothing was sent.
        Ok(Err(f)) if f.outcome == Outcome::NotSent && ask.url.is_some() => return Err(f),
        Ok(Err(f)) => return Err(launch_failed(f.message)),
        Ok(Ok(pid)) => pid,
    };
    ctx.session.invalidate_readings();
    tokio::time::sleep_until(began + Duration::from_millis(600)).await;
    if let Err(f) = ctx.session.check_pause() {
        return Err(f.after_input());
    }
    let mut foreground = false;
    for i in 0..4 {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            if let Err(f) = ctx.session.check_pause() {
                return Err(f.after_input());
            }
        }
        let reading = fresh(ctx, false).await;
        if let Err(f) = ctx.session.check_pause() {
            return Err(f.after_input());
        }
        if let Ok(r) = reading
            && r.screen.apps.iter().any(|a| a.pid == pid)
        {
            foreground = true;
            break;
        }
    }
    let mut f = Fields::new();
    f.insert("sent".into(), json!(true));
    f.insert("verified".into(), json!(foreground));
    f.insert("foreground".into(), json!(foreground));
    f.insert("bundle_id".into(), json!(bundle_id));
    f.insert("pid".into(), json!(pid));
    f.insert("restart".into(), json!(req.restart));
    if let Some(url) = &ask.url {
        f.insert("url".into(), json!(url));
    }
    if options {
        f.insert("restart_implied".into(), json!(!ask.restart));
        f.insert("arguments".into(), json!(ask.arguments));
        let keys: Vec<&str> = ask.environment.iter().map(|(k, _)| k.as_str()).collect();
        f.insert("environment_keys".into(), json!(keys));
    }
    Ok(f)
}

pub async fn apps(ctx: &mut Ctx, _args: Value) -> Res<Fields> {
    let list = ctx.session.list_apps(true).await?;
    let mut apps: Vec<Value> = Vec::new();
    for app in list.iter() {
        apps.push(json!({
            "bundle_id": app.bundle_identifier,
            "name": app.name,
            "version": app.version,
            "first_party": app.first_party,
            "removable": app.removable,
        }));
    }
    let mut f = Fields::new();
    f.insert("count".into(), json!(apps.len()));
    f.insert("apps".into(), Value::Array(apps));
    Ok(f)
}
