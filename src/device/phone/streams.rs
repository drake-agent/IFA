//! The input session (device-protocol.md §10.1, §10.2, §10.6): the media
//! stream that opens the phone's HID gate, the touch connection, and the
//! keyboard and button connections opened on first use. Also the
//! recording's video stream start (media.md §2.4) and stopping streams.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use idevice::ReadWrite;
use idevice::core_device::{
    ButtonState, CallInfoBlob, HidSurface, IndigoHidClient, KeyboardUsage, MainKeyboardService,
    UniversalHidServiceClient, build_screen_audio_offer, build_screen_video_offer, build_start_audio_parameters,
    build_start_video_parameters,
};
use idevice::tcp::handle::UdpSocketHandle;
use idevice::xpc::Dictionary;
use tokio::task::JoinHandle;

use super::aim;
use super::cdx::{self, Cdx, MediaCtl, Slot};
use super::input::{self, Attempt, Toucher, Wire};
use super::keyboard::{self, KeyStep};
use super::tunnel::{ServiceError, Tunnel, client};
use super::util::within;
use crate::config::Config;
use crate::model::gesture::Gesture;
use crate::reply::{Fail, Res};

const HID_SERVICE: &str = "com.apple.coredevice.hid.universalhidservice";
const INDIGO_SERVICE: &str = "com.apple.coredevice.hid.indigo";
const DEVICES_LIMIT: Duration = Duration::from_secs(5);
const CONNECT_LIMIT: Duration = Duration::from_secs(12);
/// A stream silent this long (or never heard) needs a new session.
const SILENCE: Duration = Duration::from_millis(2500);
const FIRST_PACKETS: Duration = Duration::from_secs(3);
const KEYBOARD_SETTLE: Duration = Duration::from_millis(700);
/// The phone's sender ports for the audio and the video stream.
const AUDIO_PORT: u16 = 50000;
const VIDEO_PORT: u16 = 50001;
/// Client supported features, as Xcode sends.
const FEATURES: u64 = 140;
/// The display a video stream of the input session asks for.
const GATE_DISPLAY: i64 = 1;

type Hid = UniversalHidServiceClient<Box<dyn ReadWrite>>;
type Indigo = IndigoHidClient<Box<dyn ReadWrite>>;

/// What Xcode's device window sends about itself.
pub fn call_info() -> CallInfoBlob {
    CallInfoBlob {
        client_version: 1,
        device_type: "Mac17,7".into(),
        framework_version: "2205.3.1".into(),
        os_version: "25F71".into(),
        ..Default::default()
    }
}

/// Arrival times of datagrams: the first per sender port, the last overall.
#[derive(Debug, Default)]
pub struct Arrivals {
    pub first: HashMap<u16, Instant>,
    pub last: Option<Instant>,
}

struct Keyboard {
    hid: Hid,
    service: Option<MainKeyboardService>,
}

/// A session given up after an error: its streams are stopped later.
pub struct Abandoned {
    pub id: String,
    pub display: Option<Cdx>,
}

pub struct InputSession {
    pub id: String,
    display: Option<Cdx>,
    udp_task: JoinHandle<()>,
    arrivals: Arc<Mutex<Arrivals>>,
    streams: usize,
    touch: Hid,
    pub screens: Vec<(String, u64)>,
    /// Touchscreens the touch connection listed.
    pub listed: Option<usize>,
    keyboard: Option<Keyboard>,
    indigo: Option<Indigo>,
    toucher: Toucher,
    pub last_input: Instant,
    pub last_gesture: Option<Instant>,
    /// A system panel came up over an app after the last gesture.
    pub panel_seen: bool,
    /// The front app had a name when the last gesture went out.
    pub front_named: bool,
}

impl Drop for InputSession {
    fn drop(&mut self) {
        self.udp_task.abort();
    }
}

fn screens_of(surfaces: &[HidSurface]) -> Vec<(String, u64)> {
    surfaces
        .iter()
        .filter_map(|s| s.product.as_deref().and_then(aim::touchscreen_of).map(|u| (u, s.service_id)))
        .collect()
}

async fn devices(hid: &mut Hid) -> Result<Vec<HidSurface>, String> {
    within(DEVICES_LIMIT, hid.list_connected_services()).await
}

async fn hid(tunnel: &Tunnel) -> Result<Hid, String> {
    client::<Hid>(tunnel, HID_SERVICE).await.map_err(|e| match e {
        ServiceError::Missing(n) => format!("{n} is not on offer"),
        ServiceError::Connect(e) => e,
    })
}

/// Start one stream on the display service; a refused start consumes the
/// connection, so a later one opens a new connection.
async fn start(tunnel: &Tunnel, conn: &mut Option<Cdx>, params: Dictionary) -> Result<(), String> {
    let c = match conn.take() {
        Some(c) => c,
        None => Cdx::open(tunnel, cdx::DISPLAY_SERVICE, CONNECT_LIMIT).await?,
    };
    let (back, result) = cdx::start_stream(c, params, CONNECT_LIMIT).await;
    *conn = back;
    result.map(|_| ())
}

fn video_params(tunnel: &Tunnel, port: u16, display: i64, id: uuid::Uuid) -> Result<Dictionary, String> {
    let call_id = uuid::Uuid::new_v4().to_string().to_uppercase();
    let offer = build_screen_video_offer(&call_id, &call_info(), rand::random::<u32>()).map_err(|e| e.to_string())?;
    let (host, peer) = (tunnel.handle.host_ip().to_string(), tunnel.handle.peer_ip().to_string());
    Ok(build_start_video_parameters(&host, port, &peer, VIDEO_PORT, offer, FEATURES, display, id))
}

fn listen(udp: UdpSocketHandle) -> (JoinHandle<()>, Arc<Mutex<Arrivals>>) {
    let arrivals: Arc<Mutex<Arrivals>> = Arc::default();
    let seen = arrivals.clone();
    let task = tokio::spawn(async move {
        while let Ok(dg) = udp.recv().await {
            let now = Instant::now();
            let mut a = seen.lock().expect("arrivals");
            a.first.entry(dg.source_port).or_insert(now);
            a.last = Some(now);
        }
    });
    (task, arrivals)
}

/// Open an input session (one attempt; the caller applies 20 s and retries).
pub async fn open(
    tunnel: &Tunnel,
    udid: &str,
    config: &Config,
    saved_screens: usize,
    info: &mut Slot,
) -> Result<InputSession, String> {
    let mut display = Some(
        Cdx::open(tunnel, cdx::DISPLAY_SERVICE, CONNECT_LIMIT).await.map_err(|e| format!("display service: {e}"))?,
    );
    let udp = tunnel.handle.bind_udp(0).await.map_err(|e| format!("bind a UDP port: {e}"))?;
    let port = udp.local_port();
    let id = uuid::Uuid::new_v4();
    crate::video::marker::mark(udid, &id.to_string());
    let (udp_task, arrivals) = listen(udp);
    let (host, peer) = (tunnel.handle.host_ip().to_string(), tunnel.handle.peer_ip().to_string());

    let call_id = uuid::Uuid::new_v4().to_string().to_uppercase();
    let offer = build_screen_audio_offer(&call_id, &call_info()).map_err(|e| format!("start audio stream: {e}"))?;
    let audio = build_start_audio_parameters(&host, port, &peer, AUDIO_PORT, offer, FEATURES, id);
    let mut streams = 0;
    let mut want_video = config.daemon.screen_video;
    match start(tunnel, &mut display, audio).await {
        Ok(()) => streams += 1,
        Err(e) if e.contains("9022") => want_video = true,
        Err(e) => return Err(format!("start audio stream: {e}")),
    }
    if want_video {
        let params = video_params(tunnel, port, GATE_DISPLAY, id)?;
        start(tunnel, &mut display, params).await.map_err(|e| format!("start video stream: {e}"))?;
        streams += 1;
    }

    let mut touch = hid(tunnel).await.map_err(|e| format!("hid service: {e}"))?;
    let surfaces = devices(&mut touch).await.map_err(|e| format!("hid service: {e}"))?;
    let screens = screens_of(&surfaces);
    let listed = Some(screens.len());
    let several = aim::several(listed, saved_screens);
    let prime = if !crate::env::input_prime() {
        None
    } else if several {
        // The primer goes to the display in use, or nowhere when it cannot be told.
        cdx::display_info(info, tunnel)
            .await
            .ok()
            .and_then(|d| screens.iter().find(|(u, _)| *u == d.unique_id).map(|(_, s)| *s))
    } else {
        Some(aim::MAIN_TOUCHSCREEN)
    };
    let mut session = InputSession {
        id: id.to_string(),
        display,
        udp_task,
        arrivals,
        streams,
        touch,
        screens,
        listed,
        keyboard: None,
        indigo: None,
        toucher: Toucher::default(),
        last_input: Instant::now(),
        last_gesture: None,
        panel_seen: false,
        front_named: true,
    };
    if let Some(service) = prime {
        session.prime(service).await?;
    } else {
        crate::log::trace(|| "input primer skipped: the display in use is not known".into());
    }
    tokio::time::sleep(crate::env::input_warmup()).await;
    let waited = Instant::now();
    while !session.all_streams_heard() && waited.elapsed() < FIRST_PACKETS {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if let Some(service) = prime {
        session.prime(service).await?;
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    Ok(session)
}

struct SessionWire<'a> {
    touch: &'a mut Hid,
    indigo: &'a mut Option<Indigo>,
}

#[async_trait]
impl Wire for SessionWire<'_> {
    async fn report(&mut self, service: u64, bytes: Vec<u8>) -> Result<(), String> {
        within(DEVICES_LIMIT, self.touch.send_report(service, bytes)).await
    }
    async fn button(&mut self, page: u16, usage: u16, down: bool) -> Result<(), String> {
        let indigo = self.indigo.as_mut().ok_or("no button connection")?;
        let state = if down { ButtonState::Down } else { ButtonState::Up };
        within(DEVICES_LIMIT, indigo.send_button(u64::from(page), u64::from(usage), state)).await
    }
}

impl InputSession {
    fn all_streams_heard(&self) -> bool {
        self.arrivals.lock().expect("arrivals").first.len() >= self.streams
    }

    /// Silent for more than 2.5 s (or never heard), or a system panel came
    /// up after the last gesture: the next gesture needs a new session.
    pub fn stale(&self) -> bool {
        let last = self.arrivals.lock().expect("arrivals").last;
        self.panel_seen || last.is_none_or(|at| at.elapsed() > SILENCE)
    }

    async fn prime(&mut self, service: u64) -> Result<(), String> {
        let mut wire = SessionWire { touch: &mut self.touch, indigo: &mut self.indigo };
        self.toucher.prime(&mut wire, service).await.map_err(|e| format!("hid primer: {e}"))
    }

    /// Send one gesture on this session, running `before_first` after any touch-gap wait.
    pub async fn run(
        &mut self,
        service: u64,
        gesture: &Gesture,
        before_first: &(dyn Fn() -> Res<()> + Sync),
    ) -> Result<(), Attempt> {
        let mut wire = SessionWire { touch: &mut self.touch, indigo: &mut self.indigo };
        let r = self.toucher.run_checked(&mut wire, service, gesture, before_first).await;
        if r.is_ok() {
            let now = Instant::now();
            self.last_input = now;
            self.last_gesture = Some(now);
        }
        r
    }

    /// The button connection, opened on first use; then the touch
    /// connection's devices again and the warm-up.
    pub async fn ensure_indigo(&mut self, tunnel: &Tunnel) -> Result<(), String> {
        if self.indigo.is_some() {
            return Ok(());
        }
        let indigo = client::<Indigo>(tunnel, INDIGO_SERVICE).await.map_err(|e| match e {
            ServiceError::Missing(n) => format!("indigo HID service unavailable: {n} is not on offer"),
            ServiceError::Connect(e) => format!("indigo HID service unavailable: {e}"),
        })?;
        self.indigo = Some(indigo);
        devices(&mut self.touch).await.map_err(|e| format!("indigo HID service unavailable: {e}"))?;
        tokio::time::sleep(crate::env::input_warmup()).await;
        Ok(())
    }

    /// The temporary keyboard on a second HID connection.
    pub async fn attach_keyboard(&mut self, tunnel: &Tunnel, check: &(dyn Fn() -> Res<()> + Sync)) -> Res<()> {
        if self.keyboard.as_ref().is_some_and(|k| k.service.is_some()) {
            return Ok(());
        }
        if self.keyboard.is_none() {
            let mut kb = hid(tunnel)
                .await
                .map_err(|e| Fail::not_sent(crate::codes::KEYBOARD_FAILED, format!("hid service (keyboard): {e}")))?;
            devices(&mut kb)
                .await
                .map_err(|e| Fail::not_sent(crate::codes::KEYBOARD_FAILED, format!("hid service (keyboard): {e}")))?;
            tokio::time::sleep(crate::env::input_warmup()).await;
            self.keyboard = Some(Keyboard { hid: kb, service: None });
        }
        check()?;
        let kb = self.keyboard.as_mut().expect("keyboard connection");
        let service = within(CONNECT_LIMIT, kb.hid.create_main_keyboard())
            .await
            .map_err(|e| Fail::not_sent(crate::codes::KEYBOARD_FAILED, format!("register keyboard: {e}")))?;
        kb.service = Some(service);
        tokio::time::sleep(KEYBOARD_SETTLE).await;
        Ok(())
    }

    /// Press combos on the attached keyboard, checking `check` before each new key press.
    pub async fn press(&mut self, steps: &[KeyStep], check: &(dyn Fn() -> Res<()> + Sync)) -> Res<()> {
        let Some(Keyboard { hid, service: Some(service) }) = self.keyboard.as_mut() else {
            return Err(Fail::not_sent(crate::codes::INPUT_FAILED, "no keyboard attached"));
        };
        struct HidKeyWire<'a> {
            hid: &'a mut Hid,
            service: &'a mut MainKeyboardService,
        }
        #[async_trait]
        impl keyboard::KeyWire for HidKeyWire<'_> {
            async fn key_down(&mut self, usage: u8) -> Result<(), String> {
                let usage = KeyboardUsage::new(u16::from(usage)).map_err(|e| e.to_string())?;
                within(DEVICES_LIMIT, self.hid.main_keyboard_key_down(self.service, usage)).await
            }
            async fn all_up(&mut self) -> Result<(), String> {
                within(DEVICES_LIMIT, self.hid.set_main_keyboard_usages(self.service, [])).await
            }
        }
        let mut wire = HidKeyWire { hid, service };
        keyboard::press_steps(&mut wire, steps, check).await?;
        self.last_input = Instant::now();
        Ok(())
    }

    /// Remove the temporary keyboard (the on-screen keyboard comes back).
    pub async fn detach_keyboard(&mut self) -> Result<(), String> {
        let Some(kb) = self.keyboard.as_mut() else { return Ok(()) };
        let Some(mut service) = kb.service.take() else { return Ok(()) };
        within(CONNECT_LIMIT, kb.hid.remove_main_keyboard(&mut service))
            .await
            .map_err(|e| format!("remove keyboard: {e}"))
    }

    /// Lift held fingers, buttons, and keys (2 s limit).
    pub async fn lift(&mut self, _tunnel: &Tunnel) {
        let mut wire = SessionWire { touch: &mut self.touch, indigo: &mut self.indigo };
        let _ = tokio::time::timeout(input::LIFT_LIMIT, self.toucher.lift(&mut wire)).await;
        if let Some(Keyboard { hid, service: Some(service) }) = self.keyboard.as_mut() {
            let _ = tokio::time::timeout(input::LIFT_LIMIT, hid.set_main_keyboard_usages(service, [])).await;
        }
    }

    pub fn give_up(mut self) -> Abandoned {
        Abandoned { id: self.id.clone(), display: self.display.take() }
    }

    /// Orderly close: lift, remove the keyboard, settle, stop own streams.
    pub async fn close(mut self, tunnel: &Tunnel, udid: &str) {
        self.lift(tunnel).await;
        let _ = self.detach_keyboard().await;
        self.toucher.settle().await;
        let abandoned = Abandoned { id: self.id.clone(), display: self.display.take() };
        drop(self);
        stop_streams(tunnel, udid, abandoned).await;
    }
}

/// Stop a session's own streams; a confirmed stop strikes it from the marker.
pub async fn stop_streams(tunnel: &Tunnel, udid: &str, a: Abandoned) {
    let mut ctl = MediaCtl::with(tunnel, a.display, Duration::from_secs(5));
    if crate::video::stop::stop_session(&mut ctl, &a.id).await.is_ok() {
        let _ = crate::video::marker::unmark(udid, &a.id);
    }
}

/// Stop a leftover session's streams: 3 s to connect, 5 s to stop.
pub async fn stop_leftover(tunnel: &Tunnel, udid: &str, id: &str) -> Result<(), String> {
    let mut ctl = MediaCtl::new(tunnel, Duration::from_secs(3));
    match tokio::time::timeout(Duration::from_secs(8), crate::video::stop::stop_session(&mut ctl, id)).await {
        Ok(Ok(())) => {
            let _ = crate::video::marker::unmark(udid, id);
            Ok(())
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err("no answer within 5 s".into()),
    }
}

/// A started video stream: its socket and the connection it was asked on.
pub struct VideoStream {
    udp: UdpSocketHandle,
    _display: Option<Cdx>,
}

impl VideoStream {
    /// Hand every datagram on, with its arrival time, until the receiver goes.
    pub async fn pump(self, tx: tokio::sync::mpsc::Sender<(Instant, Vec<u8>)>) {
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                dg = self.udp.recv() => match dg {
                    Ok(dg) => {
                        if tx.send((Instant::now(), dg.data)).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
            }
        }
    }
}

/// Ask for a display's video (media.md §2.4 steps 2–4).
pub async fn start_video(tunnel: &Tunnel, display: i64, id: uuid::Uuid) -> Result<VideoStream, String> {
    let udp = tunnel.handle.bind_udp(0).await.map_err(|e| e.to_string())?;
    let params = video_params(tunnel, udp.local_port(), display, id)?;
    let mut conn = None;
    start(tunnel, &mut conn, params).await?;
    Ok(VideoStream { udp, _display: conn })
}
