//! The real phone over idevice: one `Phone` per UDID implements `Link`.
//! It connects lazily on first need and checks the tunnel before every use
//! (device-protocol.md §5, §15). Its parts live in `phone/`.

mod apps;
mod axwire;
mod cdx;
mod clip;
mod host;
pub mod input;
mod logs;
mod streams;
pub mod tunnel;
mod util;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::ax::conn::AxConn;
use crate::ax::stall::{RestartGate, Stall, ax_timeout, classify};
use crate::codes;
use crate::config::Config;
use crate::i18n::t;
use crate::log::line as log_line;
use crate::model::display::ActiveDisplay;
use crate::model::gesture::{Gesture, KeyCombo};
use crate::model::link::{
    AppEntry, Battery, Clip, Fresh, LaunchRequest, Link, Look, Reading, Reset, SyslogFeed, VideoFeed,
};
use crate::model::tree::BuildOptions;
use crate::reply::{Fail, Res};
use crate::route::Route;

use self::cdx::Slot;
use self::streams::{Abandoned, InputSession};
use self::tunnel::{ServiceError, Tunnel};
use self::util::{is_transport_error, within};
use super::apps_cache::AppCache;

/// Accessibility open: limit per attempt.
const AX_OPEN: Duration = Duration::from_secs(12);
/// A screenshot's whole limit.
const SHOT_LIMIT: Duration = Duration::from_secs(20);
/// After a failed leftover stop, none is tried for this long.
const LEFTOVER_BACKOFF: Duration = Duration::from_secs(30);

pub(crate) fn tunnel_failed(e: &str) -> Fail {
    Fail::not_sent(codes::TUNNEL_FAILED, e).hint(t(
        "폰이 같은 Wi-Fi에 연결되어 있거나 USB로 꽂혀 있는지, 그리고 잠금이 해제되어 있는지 확인하세요. 점검하려면 `ifa doctor`를 실행하세요.",
        "Make sure the phone is either on the same Wi-Fi or connected by USB, and that it is unlocked. Run `ifa doctor` to check.",
    ))
}

fn ax_unavailable(e: &str) -> Fail {
    Fail::not_sent(codes::AX_UNAVAILABLE, e).hint(t(
        "개발자 모드를 켜고 개발자 디스크 이미지를 마운트해야 합니다. `ifa doctor`로 상태를 확인하세요.",
        "Developer Mode needs to be on, and the developer disk image needs to be mounted. Check both with `ifa doctor`.",
    ))
}

fn input_unavailable(e: &str) -> Fail {
    let fail = Fail::not_sent(codes::INPUT_UNAVAILABLE, e);
    // The phone refuses remote control below the iOS version it names (code 9021).
    if e.contains("requires iOS") {
        return fail.hint(t(
            "이 폰의 iOS에서는 원격 터치 입력이 막혀 있습니다. 메시지에 적힌 iOS 버전으로 업데이트하세요.",
            "This phone's iOS refuses remote touch input. Update it to the iOS version the message names.",
        ));
    }
    fail.hint(t(
        "터치 입력을 사용하려면 개발자 디스크 이미지에 포함된 display service가 필요합니다. `ifa doctor`로 확인하세요.",
        "Touch input requires the display service provided by the developer disk image. Check it with `ifa doctor`.",
    ))
}

fn service_unavailable(e: String) -> Fail {
    Fail::not_sent(codes::SERVICE_UNAVAILABLE, e)
}

/// lockdown `PasswordProtected` over a route; any failure is "not known".
pub async fn lock_state(route: &Route) -> Option<bool> {
    use idevice::IdeviceService;
    use idevice::lockdown::LockdownClient;
    let limit = Duration::from_secs(8);
    let mut lockdown = within(limit, LockdownClient::connect(&*route.provider)).await.ok()?;
    if let Ok(pairing) = within(limit, route.provider.get_pairing_file()).await {
        let _ = within(limit, lockdown.start_session(&pairing)).await;
    }
    let v = within(limit, lockdown.get_value(Some("PasswordProtected"), None)).await.ok()?;
    v.as_boolean()
}

/// lockdown answers a plain value question over a route.
pub async fn lockdown_answers(route: &Route) -> Result<(), String> {
    use idevice::IdeviceService;
    use idevice::lockdown::LockdownClient;
    let limit = Duration::from_secs(8);
    let mut lockdown = within(limit, LockdownClient::connect(&*route.provider)).await?;
    within(limit, lockdown.get_value(Some("ProductVersion"), None)).await.map(|_| ())
}

/// The battery from lockdown's battery domain; any failure is "not known".
pub async fn battery_state(route: &Route) -> Option<Battery> {
    use idevice::IdeviceService;
    use idevice::lockdown::LockdownClient;
    const DOMAIN: Option<&str> = Some("com.apple.mobile.battery");
    let limit = Duration::from_secs(8);
    let mut lockdown = within(limit, LockdownClient::connect(&*route.provider)).await.ok()?;
    if let Ok(pairing) = within(limit, route.provider.get_pairing_file()).await {
        let _ = within(limit, lockdown.start_session(&pairing)).await;
    }
    let level = within(limit, lockdown.get_value(Some("BatteryCurrentCapacity"), DOMAIN)).await.ok()?;
    let level = level.as_unsigned_integer().or_else(|| level.as_signed_integer().map(|i| i.max(0) as u64))?;
    let charging = match within(limit, lockdown.get_value(Some("BatteryIsCharging"), DOMAIN)).await {
        Ok(v) => v.as_boolean(),
        Err(_) => None,
    };
    Some(Battery { level: level.min(100) as u8, charging })
}

fn read_count(udid: &str) -> usize {
    std::fs::read_to_string(crate::paths::state_file(udid, ".touchscreens"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn save_count(udid: &str, n: usize) {
    if crate::paths::ensure_state_dir().is_ok() {
        let _ = std::fs::write(crate::paths::state_file(udid, ".touchscreens"), n.to_string());
    }
}

/// One phone, raw.
pub struct Phone {
    udid: String,
    config: Arc<Config>,
    tunnel: Option<Tunnel>,
    ax: Option<AxConn>,
    gate: RestartGate,
    ax_restarts: u64,
    /// The last complete reading showed the home screen or a system panel.
    system_ui: bool,
    input_session: Option<InputSession>,
    input_closed_at: Option<Instant>,
    abandoned: Vec<Abandoned>,
    info: Slot,
    media: Slot,
    touchscreens: usize,
    apps: AppCache,
    reset_reason: Option<String>,
    /// The newest tunnel dropped since the last `take_reset`.
    reset_tunnel: u64,
    /// Tunnels opened so far; the current one's number.
    connects: u64,
    /// Client session ids of running recordings' video streams.
    recordings: Arc<Mutex<HashSet<String>>>,
    leftover_rest: Option<Instant>,
}

impl Phone {
    pub fn new(udid: impl Into<String>, config: Arc<Config>) -> Phone {
        let udid = udid.into();
        let touchscreens = read_count(&udid);
        Phone {
            udid,
            config,
            tunnel: None,
            ax: None,
            gate: RestartGate::default(),
            ax_restarts: 0,
            system_ui: false,
            input_session: None,
            input_closed_at: None,
            abandoned: Vec::new(),
            info: Slot::default(),
            media: Slot::default(),
            touchscreens,
            apps: AppCache::default(),
            reset_reason: None,
            reset_tunnel: 0,
            connects: 0,
            recordings: Arc::default(),
            leftover_rest: None,
        }
    }

    /// A phone already holding a tunnel (tests).
    #[cfg(test)]
    fn with_tunnel(udid: &str, tunnel: Tunnel) -> Phone {
        let mut p = Phone::new(udid, Arc::new(Config::default()));
        p.tunnel = Some(tunnel);
        p
    }

    /// Drop everything on the connection; the next use rebuilds it.
    async fn drop_all(&mut self, reason: &str) {
        self.ax = None;
        if let Some(mut s) = self.input_session.take() {
            if let Some(t) = &self.tunnel {
                s.lift(t).await;
            }
            self.input_closed_at = Some(Instant::now());
        }
        // Streams of given-up sessions stay in the marker for housekeeping.
        self.abandoned.clear();
        self.info.clear();
        self.media.clear();
        if let Some(t) = self.tunnel.take() {
            tokio::spawn(t.close());
        }
        if self.reset_reason.is_none() {
            self.reset_reason = Some(reason.to_string());
        }
        self.reset_tunnel = self.connects;
    }

    /// The tunnel check before every use (device-protocol.md §15.1).
    async fn check(&mut self) {
        let Some(t) = &self.tunnel else { return };
        if let Some(reason) = t.dead_reason().await {
            crate::events::record("connection", "closed", 0, json!({"udid": self.udid, "reason": reason}));
            self.drop_all(reason).await;
        }
    }

    async fn ensure_tunnel(&mut self) -> Res<()> {
        self.check().await;
        if self.tunnel.is_some() {
            return Ok(());
        }
        let t = Tunnel::open(&self.udid).await.map_err(|e| tunnel_failed(&e))?;
        if let Some(route) = &t.route {
            crate::route::confirm(&self.udid, route);
        }
        self.connects += 1;
        self.tunnel = Some(t);
        Ok(())
    }

    fn tunnel(&self) -> &Tunnel {
        self.tunnel.as_ref().expect("tunnel ensured")
    }

    /// A client of an RSD service: two attempts, a transport error on the
    /// first rebuilds the tunnel.
    async fn connect<T: idevice::RsdService + Send>(&mut self, name: &str) -> Res<T> {
        let mut attempt = 0;
        loop {
            self.ensure_tunnel().await?;
            match tunnel::client::<T>(self.tunnel(), name).await {
                Ok(c) => return Ok(c),
                Err(ServiceError::Missing(n)) => return Err(service_unavailable(format!("{n} is not on offer"))),
                Err(ServiceError::Connect(e)) if attempt == 0 && is_transport_error(&e) => {
                    self.drop_all(&format!("{name}: {e}")).await;
                    attempt += 1;
                }
                Err(ServiceError::Connect(e)) => return Err(service_unavailable(format!("{name}: {e}"))),
            }
        }
    }

    // ---- accessibility ----

    async fn ensure_ax(&mut self) -> Res<()> {
        if self.ax.as_ref().is_some_and(|a| !a.is_closed()) {
            return Ok(());
        }
        self.ax = None;
        let mut last = String::from("accessibility service unavailable");
        for attempt in 0..2 {
            self.ensure_tunnel().await?;
            match within(AX_OPEN, axwire::DtxWire::connect(self.tunnel())).await {
                Ok(wire) => {
                    self.ax = Some(AxConn::new(Box::new(wire)));
                    return Ok(());
                }
                Err(e) => {
                    last = e;
                    if attempt == 0 {
                        self.drop_all(&format!("accessibility: {last}")).await;
                    }
                }
            }
        }
        Err(ax_unavailable(&last))
    }

    /// End axauditd after a stall; logs the outcome.
    async fn restart_ax(&mut self, how: &str, waited_ms: u64) -> bool {
        let secs = waited_ms as f64 / 1000.0;
        let result = match &self.tunnel {
            Some(t) => axwire::end_axauditd(t).await,
            None => Err("no connection to the phone".into()),
        };
        match result {
            Ok(pid) => {
                log_line(&format!(
                    "the phone's accessibility daemon {how} for {secs:.1} s; ended it (pid {pid}) so the phone starts a new one"
                ));
                self.ax_restarts += 1;
                self.gate.last = Some(Instant::now());
                self.gate.unhelpful = true;
                self.ax = None;
                tokio::time::sleep(Duration::from_millis(500)).await;
                true
            }
            Err(e) => {
                log_line(&format!(
                    "the phone's accessibility daemon {how} for {secs:.1} s and could not be restarted: {e}"
                ));
                false
            }
        }
    }

    fn note_reading(&mut self, r: &Reading) {
        let system = r.screen.system_front();
        self.system_ui = system;
        if let Some(s) = &mut self.input_session
            && system
            && s.front_named
            && s.last_gesture.is_some_and(|g| r.at > g)
        {
            s.panel_seen = true;
        }
    }
}

#[async_trait]
impl Link for Phone {
    async fn read(&mut self, fresh: Fresh, full: bool, opts: BuildOptions) -> Res<Reading> {
        let mut closed_retries = 0;
        let mut restarted = false;
        loop {
            self.check().await;
            self.ensure_ax().await?;
            let conn = self.ax.as_ref().expect("accessibility open");
            let failure = match conn.read(fresh, full, opts).await {
                Ok(r) => {
                    self.gate.unhelpful = false;
                    self.note_reading(&r);
                    return Ok(r);
                }
                Err(f) => f,
            };
            if failure.closed && closed_retries < 2 {
                closed_retries += 1;
                self.ax = None;
                continue;
            }
            let stall = classify(failure.empty, failure.unparsed);
            let locked = if stall == Stall::EmptyOnly { self.password_protected().await } else { None };
            let mut skipped = None;
            if stall != Stall::None && locked != Some(true) {
                match self.gate.skip_reason(restarted, self.system_ui, self.config.daemon.restart_accessibility) {
                    None => {
                        let how = match stall {
                            Stall::Silent => "gave no answer".to_string(),
                            _ => format!("sent only empty answers ({})", failure.empty),
                        };
                        if self.restart_ax(&how, failure.waited_ms).await {
                            restarted = true;
                            continue;
                        }
                        skipped = Some("ending it failed");
                    }
                    Some(reason) => skipped = Some(reason),
                }
            }
            return Err(ax_timeout(&failure, locked, stall, self.system_ui, self.gate.unhelpful, skipped));
        }
    }

    fn latest(&self) -> Option<Reading> {
        self.ax.as_ref().and_then(|a| a.latest())
    }

    fn mark_changed(&mut self) {
        if let Some(a) = &self.ax {
            a.mark_changed();
        }
    }

    fn unasked_within(&self, within: Duration) -> bool {
        self.ax.as_ref().is_some_and(|a| a.unasked_within(within))
    }

    async fn attribute(&mut self, key: (i64, u64), attribute: u32, limit: Duration) -> Res<Option<Value>> {
        self.check().await;
        self.ensure_ax().await?;
        let conn = self.ax.as_ref().expect("accessibility open");
        conn.attribute(key, attribute, limit).await.map_err(|e| Fail::not_sent(codes::AX_TIMEOUT, e))
    }

    async fn password_protected(&mut self) -> Option<bool> {
        if let Some(route) = self.tunnel.as_ref().and_then(|t| t.route.as_ref()) {
            return lock_state(route).await;
        }
        let route = within(Duration::from_secs(8), crate::route::open(&self.udid)).await.ok()?;
        lock_state(&route).await
    }

    async fn reachable(&mut self) -> Result<(), String> {
        if let Some(route) = self.tunnel.as_ref().and_then(|t| t.route.as_ref()) {
            return lockdown_answers(route).await;
        }
        let route = within(Duration::from_secs(8), crate::route::open(&self.udid)).await?;
        lockdown_answers(&route).await
    }

    async fn battery(&mut self) -> Option<Battery> {
        if let Some(route) = self.tunnel.as_ref().and_then(|t| t.route.as_ref()) {
            return battery_state(route).await;
        }
        let route = within(Duration::from_secs(8), crate::route::open(&self.udid)).await.ok()?;
        battery_state(&route).await
    }

    /// Like `read`, but a stall is reported, never answered with a restart
    /// of the phone's accessibility daemon.
    async fn look(&mut self) -> Look {
        self.check().await;
        if let Err(f) = self.ensure_ax().await {
            return Look::Failed(f.message);
        }
        let conn = self.ax.as_ref().expect("accessibility open");
        match conn.read(Fresh::Force, false, BuildOptions::default()).await {
            Ok(r) => {
                self.note_reading(&r);
                Look::Seen(r.screen)
            }
            Err(f) if f.closed => {
                self.ax = None;
                Look::Failed("the screen-reading connection closed".into())
            }
            Err(f) => match classify(f.empty, f.unparsed) {
                Stall::Silent => Look::Silent,
                Stall::EmptyOnly => Look::Failed(format!("only empty answers ({})", f.empty)),
                Stall::None => Look::Failed("answers that could not be understood".into()),
            },
        }
    }

    async fn ensure_input(&mut self) -> Res<Duration> {
        self.prepare_input().await
    }

    fn input_open(&self) -> bool {
        self.input_session.is_some()
    }

    async fn close_input(&mut self) {
        self.close_session().await;
    }

    async fn send_gesture(&mut self, gesture: &Gesture) -> Res<()> {
        let r = input::send(self, gesture).await;
        self.mark_changed();
        r
    }

    async fn keyboard_attach(&mut self) -> Res<()> {
        self.prepare_input().await?;
        let (Some(t), Some(s)) = (self.tunnel.as_ref(), self.input_session.as_mut()) else {
            return Err(Fail::not_sent(codes::KEYBOARD_FAILED, "no input session"));
        };
        s.attach_keyboard(t).await.map_err(|e| Fail::not_sent(codes::KEYBOARD_FAILED, e))
    }

    async fn keyboard_press(&mut self, combos: &[KeyCombo]) -> Res<()> {
        let steps = input::key_steps(combos).map_err(|e| Fail::not_sent(codes::INPUT_FAILED, e))?;
        let Some(s) = self.input_session.as_mut() else {
            return Err(Fail::not_sent(codes::INPUT_FAILED, "no keyboard attached"));
        };
        let r = s.press(&steps).await;
        self.mark_changed();
        r
    }

    async fn keyboard_detach(&mut self) -> Res<()> {
        let Some(s) = self.input_session.as_mut() else { return Ok(()) };
        let r = s.detach_keyboard().await.map_err(|e| Fail::not_sent(codes::KEYBOARD_FAILED, e));
        self.mark_changed();
        r
    }

    fn touchscreens(&self) -> usize {
        self.input_session.as_ref().and_then(|s| s.listed).filter(|n| *n > 0).unwrap_or(self.touchscreens)
    }

    async fn active_display(&mut self) -> Res<ActiveDisplay> {
        self.ensure_tunnel().await?;
        let t = self.tunnel.as_ref().expect("tunnel");
        cdx::display_info(&mut self.info, t).await.map_err(|why| input::display_unknown(&why))
    }

    async fn clipboard_peek(&mut self) -> Clip {
        if self.ensure_tunnel().await.is_err() {
            return Clip::Unknown;
        }
        clip::peek(self.tunnel()).await
    }

    async fn clipboard_set(&mut self, clip: &Clip) -> Res<()> {
        self.ensure_tunnel().await?;
        clip::set(self.tunnel(), clip).await.map_err(|e| Fail::not_sent(codes::CLIPBOARD_FAILED, e))
    }

    async fn list_apps(&mut self, refresh: bool) -> Res<Vec<AppEntry>> {
        if let Some(a) = self.apps.hit(refresh) {
            return Ok(a);
        }
        self.ensure_tunnel().await?;
        let list = apps::list(self.tunnel()).await.map_err(|e| Fail::not_sent(codes::APPS_FAILED, e))?;
        Ok(self.apps.keep(list))
    }

    fn caches_apps(&self) -> bool {
        true
    }

    async fn launch(&mut self, req: &LaunchRequest) -> Res<i64> {
        self.ensure_tunnel().await?;
        let r = apps::launch(self.tunnel(), req).await;
        self.mark_changed();
        r
    }

    async fn screenshot(&mut self, display_unique_id: Option<&str>) -> Res<Vec<u8>> {
        use idevice::core_device::{ImageFormat, ScreenCaptureServiceClient};
        let started = Instant::now();
        let shot_failed = |m: String| Fail::not_sent(codes::SCREENSHOT_FAILED, m);
        let mut client: ScreenCaptureServiceClient<Box<dyn idevice::ReadWrite>> = self
            .connect("com.apple.coredevice.screencaptureservice")
            .await
            .map_err(|f| shot_failed(format!("screenshot: {}", f.message)))?;
        let left = SHOT_LIMIT.saturating_sub(started.elapsed());
        match tokio::time::timeout(left, client.take_screenshot(display_unique_id, ImageFormat::Png)).await {
            Ok(Ok(png)) => Ok(png),
            Ok(Err(e)) => Err(shot_failed(format!("screenshot: {e}"))),
            Err(_) => Err(shot_failed("screenshot: no answer within 20 s".into())),
        }
    }

    async fn video_start(&mut self, display: i64, session_id: &str) -> Res<VideoFeed> {
        let id = uuid::Uuid::parse_str(session_id)
            .map_err(|_| Fail::invalid(format!("`{session_id}` is not a session id")))?;
        self.ensure_tunnel().await?;
        crate::video::marker::mark(&self.udid, session_id);
        let feed = streams::start_video(self.tunnel(), display, id)
            .await
            .map_err(|e| Fail::not_sent(codes::RECORD_FAILED, format!("video stream: {e}")).with("display", display))?;
        let live = self.recordings.clone();
        live.lock().expect("recordings").insert(session_id.to_string());
        let owned = session_id.to_string();
        let (tx, rx) = tokio::sync::mpsc::channel(1024);
        tokio::spawn(async move {
            feed.pump(tx).await;
            live.lock().expect("recordings").remove(&owned);
        });
        Ok(VideoFeed { rx, session_id: session_id.to_string() })
    }

    async fn media_status(&mut self) -> Res<plist::Value> {
        self.ensure_tunnel().await?;
        let t = self.tunnel.as_ref().expect("tunnel");
        let five = Duration::from_secs(5);
        self.media
            .call(t, cdx::DISPLAY_SERVICE, cdx::STREAM_STATUS, Default::default(), None, cdx::CallLimits::both(five))
            .await
            .map_err(|e| Fail::not_sent(codes::MEDIA_FAILED, e))
    }

    async fn media_stop(&mut self, ids: Option<&[u64]>) -> Res<()> {
        self.ensure_tunnel().await?;
        let t = self.tunnel.as_ref().expect("tunnel");
        let five = Duration::from_secs(5);
        self.media
            .call(
                t,
                cdx::DISPLAY_SERVICE,
                cdx::STOP_STREAM,
                cdx::stop_input(ids),
                Some(cdx::STOP_ACTION),
                cdx::CallLimits::both(five),
            )
            .await
            .map(|_| ())
            .map_err(|e| Fail::not_sent(codes::MEDIA_FAILED, e))
    }

    async fn syslog_start(&mut self, pid: Option<u32>) -> Res<SyslogFeed> {
        let client: idevice::os_trace_relay::OsTraceRelayClient = self.connect(logs::RELAY).await.map_err(|f| {
            service_unavailable(if f.message.starts_with(logs::RELAY) {
                f.message
            } else {
                format!("{}: {}", logs::RELAY, f.message)
            })
        })?;
        logs::start(client, pid).await.map_err(|e| service_unavailable(format!("{}: {e}", logs::RELAY)))
    }

    fn status(&self) -> Value {
        json!({
            "udid": self.udid,
            "connection": self.connection(),
            "tunnel": self.tunnel.is_some(),
            "accessibility": self.ax.as_ref().is_some_and(|a| !a.is_closed()),
            "input_session": self.input_session.is_some(),
            "connects": self.connects,
            "ax_restarts": self.ax_restarts,
        })
    }

    fn connection(&self) -> Option<String> {
        self.tunnel.as_ref().map(|t| t.connection.clone())
    }

    async fn reset(&mut self, reason: &str) {
        self.drop_all(reason).await;
    }

    fn take_reset(&mut self) -> Option<Reset> {
        self.reset_reason.take().map(|reason| Reset { reason, tunnel: self.reset_tunnel })
    }

    fn tunnel(&self) -> u64 {
        self.connects
    }

    async fn tick(&mut self) {
        self.check().await;
        self.stop_abandoned().await;
        let idle = self.config.daemon.input_idle_secs;
        if idle > 0 && self.input_session.as_ref().is_some_and(|s| s.last_input.elapsed() > Duration::from_secs(idle)) {
            self.close_session().await;
        }
        self.leftovers().await;
    }

    async fn after_command(&mut self) {
        if self.config.daemon.input_idle_secs == 0 {
            self.close_session().await;
        }
        self.stop_abandoned().await;
    }

    async fn debug_drop_tunnel(&mut self) -> bool {
        match &self.tunnel {
            Some(t) => {
                t.sever().await;
                true
            }
            None => false,
        }
    }

    async fn debug_media_status(&mut self) -> Res<String> {
        self.ensure_tunnel().await?;
        let mut slot = Slot::default();
        let five = Duration::from_secs(5);
        let v = slot
            .call(
                self.tunnel(),
                cdx::DISPLAY_SERVICE,
                cdx::STREAM_STATUS,
                Default::default(),
                None,
                cdx::CallLimits::both(five),
            )
            .await
            .map_err(|e| Fail::not_sent(codes::MEDIA_FAILED, e))?;
        let mut out = Vec::new();
        plist::to_writer_xml(&mut out, &v).map_err(|e| Fail::not_sent(codes::MEDIA_FAILED, e.to_string()))?;
        Ok(String::from_utf8_lossy(&out).to_string())
    }

    async fn shutdown(&mut self) {
        self.close_session().await;
        self.stop_abandoned().await;
        if !crate::video::marker::ids(&self.udid).is_empty() {
            let udid = self.udid.clone();
            let _ = tokio::time::timeout(Duration::from_secs(20), async {
                if self.ensure_tunnel().await.is_ok() {
                    for id in crate::video::marker::ids(&udid) {
                        streams::stop_leftover(self.tunnel(), &udid, &id).await.ok();
                    }
                }
            })
            .await;
        }
        self.ax = None;
        if let Some(t) = self.tunnel.take() {
            t.close().await;
        }
    }
}

impl Phone {
    /// Stop one stream left in the marker that nothing live owns.
    async fn leftovers(&mut self) {
        let Some(t) = &self.tunnel else { return };
        if self.leftover_rest.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let mut live: Vec<String> = self.recordings.lock().expect("recordings").iter().cloned().collect();
        if let Some(s) = &self.input_session {
            live.push(s.id.clone());
        }
        let Some(id) = crate::video::marker::next_leftover(&self.udid, &live) else { return };
        if streams::stop_leftover(t, &self.udid, &id).await.is_err() {
            self.leftover_rest = Some(Instant::now() + LEFTOVER_BACKOFF);
        }
    }
}
