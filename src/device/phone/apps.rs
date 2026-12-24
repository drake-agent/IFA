//! The app service (device-protocol.md §12): app list, launch, processes.

use std::time::Duration;

use futures::StreamExt;
use idevice::ReadWrite;
use idevice::core_device::{AppListEntry, AppServiceClient};

use super::tunnel::{ServiceError, Tunnel, client};
use super::util::within;
use crate::i18n::t;
use crate::model::link::{AppEntry, LaunchRequest};
use crate::reply::Fail;

pub const APP_SERVICE: &str = "com.apple.coredevice.appservice";
pub const STREAM_FEATURE: &str = "com.apple.coredevice.feature.streamapplist";

pub type Apps = AppServiceClient<Box<dyn ReadWrite>>;

pub async fn connect(tunnel: &Tunnel) -> Result<Apps, String> {
    client::<Apps>(tunnel, APP_SERVICE).await.map_err(|e| match e {
        ServiceError::Missing(n) => format!("{n} is not on offer"),
        ServiceError::Connect(e) => format!("{APP_SERVICE}: {e}"),
    })
}

fn entry(a: AppListEntry) -> AppEntry {
    AppEntry {
        bundle_identifier: a.bundle_identifier,
        name: a.name,
        version: a.version.or(a.bundle_version),
        first_party: a.is_first_party,
        removable: a.is_removable,
        path: Some(a.path),
    }
}

/// The installed apps: the streaming list when offered, else the plain one.
pub async fn list(tunnel: &Tunnel) -> Result<Vec<AppEntry>, String> {
    let streaming = tunnel.features(APP_SERVICE).iter().any(|f| f == STREAM_FEATURE);
    let mut apps = connect(tunnel).await?;
    within(Duration::from_secs(30), async move {
        if streaming {
            let mut out = Vec::new();
            let stream = apps.stream_apps(false, true, false, false, true);
            let mut stream = std::pin::pin!(stream);
            while let Some(item) = stream.next().await {
                out.push(entry(item?));
            }
            Ok::<_, idevice::IdeviceError>(out)
        } else {
            Ok(apps.list_apps(false, true, false, false, true).await?.into_iter().map(entry).collect())
        }
    })
    .await
}

/// The phone's own words in a CoreDevice error, whose detail carries an
/// archived NSError as raw bytes (`Data([98, 112, ...])`): its longest
/// sentence, e.g. "The request was denied ... for reason: Locked (...)".
fn phone_reason(detail: &str) -> Option<String> {
    let start = detail.find("Data([")? + "Data([".len();
    let end = start + detail[start..].find("])")?;
    let bytes: Vec<u8> = detail[start..end].split(',').map(|b| b.trim().parse().ok()).collect::<Option<_>>()?;
    let archive = plist::Value::from_reader(std::io::Cursor::new(bytes)).ok()?;
    let objects = archive.as_dictionary()?.get("$objects")?.as_array()?;
    objects
        .iter()
        .filter_map(plist::Value::as_string)
        .filter(|s| s.contains(' '))
        .max_by_key(|s| s.len())
        .map(str::to_string)
}

fn launch_failed(message: String) -> Fail {
    let message = phone_reason(&message).unwrap_or(message);
    let hint = if message.to_lowercase().contains("lock") {
        t("폰 잠금을 풀고 다시 실행하세요.", "Unlock the phone and launch again.")
    } else {
        t("번들 ID가 맞는지 `ifa apps`로 확인하세요.", "Check the bundle id with `ifa apps`.")
    };
    Fail::unknown(crate::codes::LAUNCH_FAILED, message).hint(hint)
}

/// Launch; the pid. Any failure after `launch_application` starts may have reached the phone.
pub async fn launch(
    tunnel: &Tunnel,
    req: &LaunchRequest,
    check: &(dyn Fn() -> crate::reply::Res<()> + Sync),
) -> Result<i64, Fail> {
    let started = std::time::Instant::now();
    let mut apps = connect(tunnel).await.map_err(|e| Fail::not_sent(crate::codes::LAUNCH_FAILED, e))?;
    check()?;
    let left = Duration::from_secs(30).saturating_sub(started.elapsed());
    let args: Vec<&str> = req.arguments.iter().map(String::as_str).collect();
    let mut env = plist::Dictionary::new();
    for (k, v) in &req.environment {
        env.insert(k.clone(), plist::Value::String(v.clone()));
    }
    let restart = req.restart;
    let fut = apps.launch_application(req.bundle_id.clone(), &args, restart, false, Some(env), None, None);
    match tokio::time::timeout(left, fut).await {
        Ok(Ok(r)) => Ok(i64::from(r.pid)),
        Ok(Err(e)) => Err(launch_failed(e.to_string())),
        Err(_) => Err(launch_failed("no answer within 30 s".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real case: `ifa launch com.apple.Preferences` on an iPhone that had
    // locked itself; the detail held the archived NSError as raw bytes.
    #[test]
    fn launch_failure_gives_the_phone_reason() {
        let reason = "The request was denied by service delegate (SBMainWorkspace) for reason: Locked (\"Unable to launch com.apple.Preferences because the device was not, or could not be, unlocked\").";
        let objects = vec![
            plist::Value::String("$null".into()),
            plist::Value::String("BundleIdentifier".into()),
            plist::Value::String("com.apple.Preferences".into()),
            plist::Value::String(reason.into()),
            plist::Value::String("The application failed to launch.".into()),
        ];
        let mut archive = plist::Dictionary::new();
        archive.insert("$objects".into(), plist::Value::Array(objects));
        let mut bytes = Vec::new();
        plist::Value::Dictionary(archive).to_writer_binary(&mut bytes).unwrap();
        let list: Vec<String> = bytes.iter().map(u8::to_string).collect();
        let detail = format!(
            "device returned an error: Dictionary({{\"userInfoWithNSSecureCoding\": Data([{}])}})",
            list.join(", ")
        );
        let f = launch_failed(detail);
        assert_eq!(f.message, reason);
        assert_eq!(f.code, "launch_failed");
        // The locked hint, not the bundle id one.
        assert_ne!(f.hint, launch_failed("unknown bundle".into()).hint);
        assert_eq!(launch_failed("no answer within 30 s".into()).message, "no answer within 30 s");
    }
}
