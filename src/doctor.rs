//! `ifa doctor` (device-protocol.md §16): ordered readiness checks. Facts
//! are gathered from the phone first; turning facts into checks is pure so
//! it can be tested without a phone. The Wi-Fi check lives in `wifi`, the
//! lock, Settings, tree and touch checks in `screen`.

mod screen;
mod wifi;

#[cfg(test)]
mod tests;

use std::time::Duration;

use serde_json::{Map, Value, json};

use self::screen::{LockFacts, lock_checks, settings_facts, touch_test};
use self::wifi::{wifi_check, wifi_facts};
use crate::ctx::Ctx;
use crate::reply::{Fail, Fields, Res};

#[cfg(test)]
use self::screen::{Launched, Seen};
#[cfg(test)]
use self::wifi::WifiFacts;

/// Each device call's limit.
const LIMIT: Duration = Duration::from_secs(15);

/// Services the developer disk image brings.
const NEEDED: [&str; 4] = [
    "com.apple.accessibility.axAuditDaemon.remoteAXService",
    "com.apple.coredevice.displayservice",
    "com.apple.coredevice.hid.universalhidservice",
    "com.apple.coredevice.appservice",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Fail,
    Warn,
    Skipped,
    Info,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Fail => "fail",
            Status::Warn => "warn",
            Status::Skipped => "skipped",
            Status::Info => "info",
        }
    }
}

/// One check of the result.
#[derive(Debug, Clone, PartialEq)]
struct Check {
    check: &'static str,
    status: Status,
    required: bool,
    user_action: Option<String>,
    auto_fixed: bool,
    detail: Option<String>,
}

impl Check {
    fn new(check: &'static str, required: bool, status: Status) -> Check {
        Check { check, status, required, user_action: None, auto_fixed: false, detail: None }
    }
    fn detail(mut self, d: impl Into<String>) -> Check {
        self.detail = Some(d.into());
        self
    }
    fn action(mut self, a: String) -> Check {
        self.user_action = Some(a);
        self
    }
    fn fixed(mut self, f: bool) -> Check {
        self.auto_fixed = f;
        self
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("check".into(), json!(self.check));
        m.insert("status".into(), json!(self.status.as_str()));
        m.insert("required".into(), json!(self.required));
        if let Some(a) = &self.user_action {
            m.insert("user_action".into(), json!(a));
        }
        m.insert("auto_fixed".into(), json!(self.auto_fixed));
        if let Some(d) = &self.detail {
            m.insert("detail".into(), json!(d));
        }
        Value::Object(m)
    }
}

fn pick(ko: bool, k: &str, e: &str) -> String {
    if ko { k.to_string() } else { e.to_string() }
}

// ---- pairing, connection, Developer Mode, the disk image ----

fn pairing_check(r: &Result<(), String>, ko: bool) -> Check {
    match r {
        Ok(()) => Check::new("pairing", true, Status::Ok),
        Err(e) => Check::new("pairing", true, Status::Fail).detail(e.clone()).action(pick(
            ko,
            "폰을 USB로 연결한 뒤 화면에서 '이 컴퓨터를 신뢰'를 누르세요.",
            "Connect the phone over USB, then tap \"Trust This Computer\" on its screen.",
        )),
    }
}

fn connection_check(r: &Result<String, String>, ko: bool) -> Check {
    match r {
        Ok(c) => Check::new("connection", true, Status::Ok).detail(c.clone()),
        Err(e) => Check::new("connection", true, Status::Fail).detail(e.clone()).action(pick(
            ko,
            "폰을 USB로 연결하거나, 컴퓨터와 같은 LAN에 연결한 뒤 화면을 켜세요. USB로 신뢰한 폰이 자동으로 검색되지 않으면 `ifa --udid <UDID> connect --ip <폰 IP>` 명령으로 주소를 직접 등록하세요.",
            "Connect the phone by USB, or join it to the same LAN as the computer and wake its screen. If a USB-paired phone isn't found automatically, register its address with `ifa --udid <UDID> connect --ip <phone IP>`.",
        )),
    }
}

/// Developer Mode: on, off (and whether the switch was revealed), unknown,
/// or no route.
#[derive(Debug, Clone, PartialEq)]
enum DevMode {
    On,
    Off { revealed: bool },
    Unknown,
    NoRoute,
}

fn developer_mode_check(d: &DevMode, ko: bool) -> Check {
    let c = Check::new("developer_mode", true, Status::Ok);
    match d {
        DevMode::On => c,
        DevMode::Off { revealed } => {
            let c = Check::new("developer_mode", true, Status::Fail).action(pick(
                ko,
                "설정 → 개인정보 보호 및 보안 → 개발자 모드에서 기능을 켠 뒤, 폰을 재시동하고 비밀번호를 입력하세요.",
                "Open Settings → Privacy & Security → Developer Mode and enable it, then restart the phone and enter the passcode.",
            ));
            if *revealed { c.fixed(true).detail("the Developer Mode switch was made visible in Settings") } else { c }
        }
        DevMode::Unknown => Check::new("developer_mode", true, Status::Warn)
            .detail("could not ask the phone; judged by the services below"),
        DevMode::NoRoute => Check::new("developer_mode", true, Status::Skipped).detail("phone not reachable"),
    }
}

/// What the developer disk image check found.
#[derive(Debug, Clone, PartialEq)]
enum Ddi {
    Ready { installed: Option<String> },
    Missing { services: Vec<String>, error: Option<String> },
    TunnelFailed(String),
    Skipped(&'static str),
}

fn ddi_check(d: &Ddi, ko: bool) -> Check {
    let name = "developer_disk_image";
    match d {
        Ddi::Ready { installed: None } => Check::new(name, true, Status::Ok),
        Ddi::Ready { installed: Some(src) } => {
            Check::new(name, true, Status::Ok).fixed(true).detail(format!("installed the developer disk image ({src})"))
        }
        Ddi::Missing { services, error } => {
            let mut detail = format!("missing services: {}", services.join(", "));
            if let Some(e) = error {
                detail.push_str("; ");
                detail.push_str(e);
            }
            Check::new(name, true, Status::Fail).detail(detail).action(pick(
                ko,
                "개발자 디스크 이미지 설치에 실패했습니다. 인터넷 연결 상태와 Apple 서명 서버 및 GitHub에 접속할 수 있는지 확인한 뒤 `ifa doctor`로 다시 점검하세요. macOS에서는 Xcode → Window → Devices and Simulators에서 이 폰을 한 번 선택하는 방법도 있습니다.",
                "Installing the developer disk image failed. Check your internet connection and access to both Apple's signing service and GitHub, then check again with `ifa doctor`. On macOS, you also have the option of selecting this phone once in Xcode → Window → Devices and Simulators.",
            ))
        }
        Ddi::TunnelFailed(e) => Check::new(name, true, Status::Fail).detail(e.clone()).action(pick(
            ko,
            "폰의 잠금을 해제한 뒤 다시 시도하세요. 계속 실패하면 USB로 연결하세요.",
            "Unlock the phone, then retry. If it still fails, connect it by USB.",
        )),
        Ddi::Skipped(why) => Check::new(name, true, Status::Skipped).detail(*why),
    }
}

fn auto_lock_check(ko: bool) -> Check {
    Check::new("auto_lock", false, Status::Info).action(pick(
        ko,
        "장시간 작업할 때는 설정 → 디스플레이 및 밝기 → 자동 잠금 → 안 함을 선택하세요. 폰이 잠기면 화면 읽기와 입력이 중단됩니다.",
        "Before a long session, choose Settings → Display & Brightness → Auto-Lock → Never. A locked phone stops both reading and input.",
    ))
}

fn dnd_check(ko: bool) -> Check {
    Check::new("do_not_disturb", false, Status::Info).detail("left on by `ifa dnd on`").action(pick(
        ko,
        "`ifa dnd on`으로 켠 방해 금지 모드가 아직 켜져 있습니다. 끝나면 `ifa dnd off`로 되돌리세요.",
        "Do Not Disturb that `ifa dnd on` turned on is still on. Turn it back with `ifa dnd off` when you are done.",
    ))
}

/// The loaded `[[rules]]`: listed in the detail, with a warning for each
/// rule or word that can never match. Only a file the daemon cannot start
/// with makes it required: other rules only refuse.
fn rules_check(rules: &Result<crate::rules::Rules, String>, ko: bool) -> Check {
    let rules = match rules {
        Ok(r) => r,
        Err(e) => {
            return Check::new("app_rules", true, Status::Fail).detail(e.clone()).action(pick(
                ko,
                "config.toml의 [[rules]]를 고치세요. 이 상태로는 데몬이 시작되지 않습니다.",
                "Fix [[rules]] in config.toml. The daemon does not start with it as it is.",
            ));
        }
    };
    if rules.is_empty() {
        return Check::new("app_rules", false, Status::Info).detail("no [[rules]] loaded");
    }
    let listed: Vec<String> = rules.0.iter().map(|r| r.summary().to_string()).collect();
    let mut warnings = Vec::new();
    for r in &rules.0 {
        let words = r.deny.iter().map(|e| ("deny", e)).chain(r.allow.iter().flatten().map(|e| ("allow", e)));
        for (key, _) in words.filter(|(_, e)| e.is_empty_word()) {
            warnings.push(format!("rule {}: an empty word in {key} never matches", r.index));
        }
        if let Some(why) = r.never_matches() {
            warnings.push(format!("rule {}: {why}", r.index));
        }
    }
    let detail = format!("{} rule(s): {}", rules.0.len(), listed.join("; "));
    if warnings.is_empty() {
        return Check::new("app_rules", false, Status::Info).detail(detail);
    }
    Check::new("app_rules", false, Status::Warn).detail(detail).action(warnings.join("; "))
}

/// The `[[rules]]` of the config file, compiled; an error names the file.
pub(crate) fn config_rules() -> Result<crate::rules::Rules, String> {
    let config = crate::config::Config::load()?;
    crate::rules::Rules::compile(&config.rules).map_err(|e| format!("{}: {e}", crate::config::Config::path().display()))
}

/// `ifa doctor` before it dials the daemon: a config file the daemon cannot
/// start with, as the one failing check (no daemon would answer).
pub(crate) fn config_failure(udid: &str) -> Option<Fields> {
    let rules = config_rules();
    rules.is_err().then(|| result(udid, None, &[rules_check(&rules, crate::i18n::is_korean())]))
}

/// The result fields from the ordered checks.
fn result(udid: &str, connection: Option<&str>, checks: &[Check]) -> Fields {
    let failing: Vec<&str> = checks.iter().filter(|c| c.required && c.status != Status::Ok).map(|c| c.check).collect();
    let mut f = Fields::new();
    f.insert("ready".into(), json!(failing.is_empty()));
    f.insert("udid".into(), json!(udid));
    f.insert("connection".into(), json!(connection));
    f.insert("failing".into(), json!(failing));
    f.insert("checks".into(), Value::Array(checks.iter().map(Check::to_json).collect()));
    f
}

// ---- gathering facts ----

async fn limited<T>(fut: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::time::timeout(LIMIT, fut).await.ok()
}

async fn pair_record(udid: &str) -> Result<(), String> {
    let addr = crate::usbmux::address()?;
    let mut conn = addr.connect(0).await.map_err(|e| format!("usbmuxd.connect: {e}"))?;
    conn.get_pair_record(udid).await.map(|_| ()).map_err(|e| format!("usbmuxd.ReadPairRecord: {e}"))
}

async fn developer_mode(route: &crate::route::Route) -> Option<bool> {
    use idevice::IdeviceService;
    use idevice::lockdown::LockdownClient;
    use idevice::mobile_image_mounter::ImageMounter;
    let provider = &*route.provider;
    if let Some(Ok(mut im)) = limited(ImageMounter::connect(provider)).await
        && let Some(Ok(on)) = limited(im.query_developer_mode_status()).await
    {
        return Some(on);
    }
    let mut lockdown = limited(LockdownClient::connect(provider)).await?.ok()?;
    if let Some(Ok(pairing)) = limited(provider.get_pairing_file()).await {
        let _ = limited(lockdown.start_session(&pairing)).await;
    }
    let v =
        limited(lockdown.get_value(Some("DeveloperModeStatus"), Some("com.apple.security.mac.amfi"))).await?.ok()?;
    v.as_boolean()
}

async fn reveal_developer_mode(route: &crate::route::Route) -> bool {
    use idevice::IdeviceService;
    use idevice::amfi::AmfiClient;
    match limited(AmfiClient::connect(&*route.provider)).await {
        Some(Ok(mut amfi)) => matches!(limited(amfi.reveal_developer_mode_option_in_ui()).await, Some(Ok(()))),
        _ => false,
    }
}

fn missing(t: &crate::device::phone::tunnel::Tunnel) -> Vec<String> {
    NEEDED.iter().filter(|s| !t.offers(s)).map(|s| s.to_string()).collect()
}

/// The image check: look, install when services are missing, look again.
async fn disk_image(ctx: &mut Ctx, route: crate::route::Route) -> Ddi {
    use crate::device::phone::tunnel::Tunnel;
    let mut t = match Tunnel::over(route, &ctx.udid).await {
        Ok(t) => t,
        Err(e) => return Ddi::TunnelFailed(e),
    };
    let services = missing(&t);
    if services.is_empty() {
        t.close().await;
        return Ddi::Ready { installed: None };
    }
    let Some(route) = t.route.as_ref() else { return Ddi::Missing { services, error: None } };
    let installed = crate::ddi::install(&mut t.handle, &t.handshake, &*route.provider).await;
    t.close().await;
    let label = match installed {
        Ok(label) => label,
        Err(e) => return Ddi::Missing { services, error: Some(e) },
    };
    ctx.session.reset("the developer disk image was installed").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let again = match Tunnel::open(&ctx.udid).await {
        Ok(t) => t,
        Err(e) => return Ddi::TunnelFailed(e),
    };
    let services = missing(&again);
    again.close().await;
    if services.is_empty() { Ddi::Ready { installed: Some(label) } } else { Ddi::Missing { services, error: None } }
}

fn flag_arg(args: &Value, key: &str) -> Res<bool> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(Fail::invalid(format!("`{key}` takes true or false"))),
    }
}

pub async fn run(ctx: &mut Ctx, args: Value) -> Res<Fields> {
    let no_touch = flag_arg(&args, "no_touch_test")?;
    let fix = flag_arg(&args, "fix_wifi")?;
    let ko = crate::i18n::is_korean();
    let udid = ctx.udid.clone();

    let pairing = limited(pair_record(&udid)).await.unwrap_or_else(|| Err("no answer within 15 s".into()));
    let route = match limited(crate::route::open(&udid)).await {
        Some(r) => r,
        None => Err("no answer within 15 s".into()),
    };
    let connected: Result<String, String> = match &route {
        Ok(r) => Ok(r.connection.clone()),
        Err(e) => Err(e.clone()),
    };
    let connection = connected.as_ref().ok().cloned();
    let wifi = wifi_facts(&udid, connection.clone(), fix).await;

    let dev = match &route {
        Err(_) => DevMode::NoRoute,
        Ok(r) => match developer_mode(r).await {
            Some(true) => DevMode::On,
            Some(false) => DevMode::Off { revealed: reveal_developer_mode(r).await },
            None => DevMode::Unknown,
        },
    };
    let ddi = match (route, &dev) {
        (Err(_), _) => Ddi::Skipped("phone not reachable"),
        (Ok(_), DevMode::Off { .. }) => Ddi::Skipped("Developer Mode is off"),
        (Ok(r), _) => disk_image(ctx, r).await,
    };
    let ddi_ok = matches!(ddi, Ddi::Ready { .. });

    let mut checks = vec![
        pairing_check(&pairing, ko),
        connection_check(&connected, ko),
        developer_mode_check(&dev, ko),
        ddi_check(&ddi, ko),
        wifi_check(&wifi, ko),
    ];

    let locked = limited(ctx.session.password_protected()).await.flatten();
    let mut facts = LockFacts { locked, ddi_ok, launch: None, reading: None };
    let mut screen = None;
    if locked != Some(true) && ddi_ok {
        let seen = settings_facts(ctx).await?;
        facts.launch = seen.launch;
        facts.reading = seen.reading;
        screen = seen.screen;
    }
    let (lock, tree_ok) = lock_checks(&facts, ko);
    let locked_out = facts.locked == Some(true);
    checks.extend(lock);
    if !locked_out {
        let touch = if no_touch {
            Check::new("touch_input", true, Status::Skipped).detail("--no-touch-test")
        } else if let (true, Some(s)) = (tree_ok, &screen) {
            touch_test(ctx, s, ko).await?
        } else {
            Check::new("touch_input", true, Status::Skipped).detail("no accessibility tree")
        };
        checks.push(touch);
    }
    checks.push(rules_check(&crate::rules::Rules::compile(&ctx.config.rules), ko));
    checks.push(auto_lock_check(ko));
    if crate::paths::state_file(&udid, ".dnd.json").exists() {
        checks.push(dnd_check(ko));
    }
    Ok(result(&udid, connection.as_deref(), &checks))
}
