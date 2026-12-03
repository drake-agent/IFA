//! CoreDevice feature calls over RemoteXPC (device-protocol.md §6.1,
//! media.md §2.4, §3.2): one invocation dictionary out, `CoreDevice.output`
//! back. A connection that saw an error or a timeout is never reused.

use std::time::Duration;

use async_trait::async_trait;
use idevice::xpc::{Dictionary, XPCObject};
use idevice::{ReadWrite, RemoteXpcClient};
use plist::Value;

use super::tunnel::{ServiceError, Tunnel};
use super::util::within;
use crate::model::display::{ActiveDisplay, Rotation};

pub const DISPLAY_SERVICE: &str = "com.apple.coredevice.displayservice";
pub const DEVICE_INFO: &str = "com.apple.coredevice.deviceinfo";
pub const GET_DISPLAY_INFO: &str = "com.apple.coredevice.feature.getdisplayinfo";
pub const START_STREAM: &str = "com.apple.coredevice.feature.startmediastream";
pub const STREAM_STATUS: &str = "com.apple.coredevice.feature.getmediastreamserverstatus";
pub const STOP_STREAM: &str = "com.apple.coredevice.feature.stopmediastream";
pub const STOP_ACTION: &str = "com.apple.coredevice.action.mediastreamstop";

/// The invocation dictionary.
pub fn envelope(feature: &str, input: Dictionary, action: Option<&str>) -> Dictionary {
    let mut version = Dictionary::new();
    version.insert("originalComponentsCount".into(), XPCObject::Int64(2));
    version.insert("components".into(), XPCObject::Array(vec![XPCObject::UInt64(629), XPCObject::UInt64(3)]));
    version.insert("stringValue".into(), XPCObject::String("629.3".into()));
    let mut req = Dictionary::new();
    req.insert(
        "CoreDevice.CoreDeviceDDIProtocolVersion".into(),
        XPCObject::Int64(if action.is_some() { 2 } else { 0 }),
    );
    req.insert("CoreDevice.action".into(), XPCObject::Dictionary(Dictionary::new()));
    req.insert("CoreDevice.coreDeviceVersion".into(), XPCObject::Dictionary(version));
    req.insert("CoreDevice.deviceIdentifier".into(), XPCObject::String(uuid::Uuid::new_v4().to_string()));
    req.insert("CoreDevice.featureIdentifier".into(), XPCObject::String(feature.into()));
    req.insert("CoreDevice.input".into(), XPCObject::Dictionary(input));
    req.insert("CoreDevice.invocationIdentifier".into(), XPCObject::String(uuid::Uuid::new_v4().to_string()));
    if let Some(a) = action {
        req.insert("CoreDevice.actionIdentifier".into(), XPCObject::String(a.into()));
    }
    req
}

/// The result of an answer: `CoreDevice.output`, else the error's text.
pub fn output(answer: Value) -> Result<Value, String> {
    let Value::Dictionary(mut d) = answer else {
        return Err(format!("unexpected answer: {}", describe(&answer)));
    };
    if let Some(out) = d.remove("CoreDevice.output") {
        return Ok(out);
    }
    match d.get("CoreDevice.error") {
        Some(e) => Err(describe(e)),
        None => Err(describe(&Value::Dictionary(d))),
    }
}

/// A short text for an error value: its description and code when it has them.
pub fn describe(v: &Value) -> String {
    if let Some(d) = v.as_dictionary() {
        let text = ["localizedDescription", "NSLocalizedDescription", "description"]
            .iter()
            .find_map(|k| d.get(k).and_then(Value::as_string))
            .or_else(|| {
                d.get("userInfo")
                    .and_then(Value::as_dictionary)
                    .and_then(|u| u.get("NSLocalizedDescription"))
                    .and_then(Value::as_string)
            });
        let code = d.get("code").and_then(|c| c.as_signed_integer());
        match (text, code) {
            (Some(t), Some(c)) => return format!("{t} (code {c})"),
            (Some(t), None) => return t.to_string(),
            (None, Some(c)) => return format!("error code {c}"),
            _ => {}
        }
    }
    if let Some(s) = v.as_string() {
        return s.to_string();
    }
    format!("{v:?}")
}

/// One CoreDevice service connection.
pub struct Cdx {
    client: RemoteXpcClient<Box<dyn ReadWrite>>,
}

impl Cdx {
    /// Connect to `name` and do the XPC handshake, within `limit`.
    pub async fn open(tunnel: &Tunnel, name: &str, limit: Duration) -> Result<Cdx, String> {
        let stream = match tunnel.stream(name).await {
            Ok(s) => s,
            Err(ServiceError::Missing(n)) => return Err(format!("{n} is not on offer")),
            Err(ServiceError::Connect(e)) => return Err(e),
        };
        within(limit, async move {
            let mut client = RemoteXpcClient::new(stream).await?;
            client.do_handshake().await?;
            Ok::<_, idevice::IdeviceError>(Cdx { client })
        })
        .await
    }

    /// One call; any error (or timeout) consumes the connection.
    pub async fn invoke(
        mut self,
        feature: &str,
        input: Dictionary,
        action: Option<&str>,
        limit: Duration,
    ) -> (Option<Cdx>, Result<Value, String>) {
        let req = envelope(feature, input, action);
        let answer = within(limit, async {
            self.client.send_object(req, true).await?;
            self.client.recv().await
        })
        .await;
        match answer.and_then(output) {
            Ok(v) => (Some(self), Ok(v)),
            Err(e) => (None, Err(e)),
        }
    }
}

/// A connection slot that is opened on demand and emptied after an error.
/// How long a connector call may take to connect and then to answer.
#[derive(Debug, Clone, Copy)]
pub struct CallLimits {
    pub connect: Duration,
    pub answer: Duration,
}

impl CallLimits {
    pub fn both(d: Duration) -> Self {
        CallLimits { connect: d, answer: d }
    }
}

#[derive(Default)]
pub struct Slot {
    conn: Option<Cdx>,
}

impl Slot {
    pub fn clear(&mut self) {
        self.conn = None;
    }

    pub async fn call(
        &mut self,
        tunnel: &Tunnel,
        service: &str,
        feature: &str,
        input: Dictionary,
        action: Option<&str>,
        limits: CallLimits,
    ) -> Result<Value, String> {
        let conn = match self.conn.take() {
            Some(c) => c,
            None => Cdx::open(tunnel, service, limits.connect).await?,
        };
        let (back, result) = conn.invoke(feature, input, action, limits.answer).await;
        self.conn = back;
        result
    }
}

/// Ask which display is in use.
pub async fn display_info(slot: &mut Slot, tunnel: &Tunnel) -> Result<ActiveDisplay, String> {
    let limits = CallLimits::both(Duration::from_secs(5));
    let out = slot.call(tunnel, DEVICE_INFO, GET_DISPLAY_INFO, Dictionary::new(), None, limits).await?;
    parse_display_info(&out)
}

fn number(v: &Value) -> Option<f64> {
    v.as_real()
        .or_else(|| v.as_signed_integer().map(|i| i as f64))
        .or_else(|| v.as_unsigned_integer().map(|u| u as f64))
}

/// `[[x, y], [w, h]]` → `(w, h)`.
fn bounds_size(v: &Value) -> Option<(f64, f64)> {
    let outer = v.as_array()?;
    let size = outer.get(1)?.as_array()?;
    Some((number(size.first()?)?, number(size.get(1)?)?))
}

/// The active display from a getdisplayinfo `CoreDevice.output` (media.md §3.2).
pub fn parse_display_info(out: &Value) -> Result<ActiveDisplay, String> {
    let displays = out
        .as_dictionary()
        .and_then(|d| d.get("displays"))
        .and_then(Value::as_array)
        .ok_or("the answer lists no displays")?;
    let real: Vec<&plist::Dictionary> = displays
        .iter()
        .filter_map(Value::as_dictionary)
        .filter(|d| match d.get("bounds").and_then(bounds_size) {
            Some((w, h)) => w > 0.0 && h > 0.0,
            None => true,
        })
        .collect();
    let active: Vec<&&plist::Dictionary> =
        real.iter().filter(|d| d.get("active").and_then(Value::as_boolean) == Some(true)).collect();
    if active.len() != 1 {
        return Err(format!("{} displays are active, not one", active.len()));
    }
    let d = active[0];
    let unique_id = d.get("uniqueId").and_then(Value::as_string).ok_or("the active display has no uniqueId")?;
    let orientation =
        d.get("currentOrientation").and_then(Value::as_string).ok_or("the active display has no currentOrientation")?;
    let scale = d.get("pointScale").and_then(number).ok_or("the active display has no pointScale")?;
    let (w, h) = d.get("bounds").and_then(bounds_size).ok_or("the active display has no bounds")?;
    if scale <= 0.0 {
        return Err("the active display has no pointScale".into());
    }
    let rotation =
        Rotation::parse(orientation).ok_or_else(|| format!("unknown display orientation `{orientation}`"))?;
    let display_id =
        d.get("displayId").and_then(|v| v.as_signed_integer().or_else(|| v.as_unsigned_integer().map(|u| u as i64)));
    Ok(ActiveDisplay { unique_id: unique_id.to_string(), display_id, panel: (w / scale, h / scale), rotation })
}

/// Start a stream on a display-service connection (the start parameters are
/// built by the caller); consumes the connection on error.
pub async fn start_stream(conn: Cdx, params: Dictionary, limit: Duration) -> (Option<Cdx>, Result<Value, String>) {
    conn.invoke(START_STREAM, params, None, limit).await
}

/// Stopping streams through the display service, reconnecting as needed.
pub struct MediaCtl<'a> {
    pub tunnel: &'a Tunnel,
    pub slot: Slot,
    pub connect_limit: Duration,
}

impl<'a> MediaCtl<'a> {
    pub fn new(tunnel: &'a Tunnel, connect_limit: Duration) -> Self {
        MediaCtl { tunnel, slot: Slot::default(), connect_limit }
    }
    pub fn with(tunnel: &'a Tunnel, conn: Option<Cdx>, connect_limit: Duration) -> Self {
        MediaCtl { tunnel, slot: Slot { conn }, connect_limit }
    }
}

/// The `stopmediastream` input.
pub fn stop_input(ids: Option<&[u64]>) -> Dictionary {
    let mut input = Dictionary::new();
    match ids {
        Some(ids) => {
            input.insert("stopAll".into(), XPCObject::Bool(false));
            input.insert("identifiers".into(), XPCObject::Array(ids.iter().map(|i| XPCObject::UInt64(*i)).collect()));
        }
        None => {
            input.insert("stopAll".into(), XPCObject::Bool(true));
        }
    }
    input
}

impl MediaCtl<'_> {
    fn limits(&self) -> CallLimits {
        CallLimits { connect: self.connect_limit, answer: Duration::from_secs(5) }
    }
}

#[async_trait]
impl crate::video::stop::MediaControl for MediaCtl<'_> {
    async fn status(&mut self) -> Result<Value, String> {
        self.slot.call(self.tunnel, DISPLAY_SERVICE, STREAM_STATUS, Dictionary::new(), None, self.limits()).await
    }
    async fn stop(&mut self, ids: Option<&[u64]>) -> Result<(), String> {
        self.slot
            .call(self.tunnel, DISPLAY_SERVICE, STOP_STREAM, stop_input(ids), Some(STOP_ACTION), self.limits())
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: &str, did: Option<i64>, px: (f64, f64), active: bool, rot: &str) -> Value {
        let mut d = plist::Dictionary::new();
        d.insert("uniqueId".into(), id.into());
        if let Some(n) = did {
            d.insert("displayId".into(), Value::Integer(n.into()));
        }
        d.insert(
            "bounds".into(),
            Value::Array(vec![
                Value::Array(vec![Value::Integer(0.into()), Value::Integer(0.into())]),
                Value::Array(vec![Value::Real(px.0), Value::Real(px.1)]),
            ]),
        );
        d.insert("pointScale".into(), Value::Real(3.0));
        d.insert("active".into(), Value::Boolean(active));
        d.insert("currentOrientation".into(), rot.into());
        Value::Dictionary(d)
    }

    fn answer(displays: Vec<Value>) -> Value {
        let mut d = plist::Dictionary::new();
        d.insert("displays".into(), Value::Array(displays));
        Value::Dictionary(d)
    }

    // media.md acceptance 35.
    #[test]
    fn display_info_answers() {
        let folded = answer(vec![
            display("cover", Some(1), (1398.0, 2034.0), true, "rot0"),
            display("inner", Some(2), (2007.0, 2853.0), false, "rot0"),
            display("ghost", Some(3), (0.0, 0.0), false, "rot0"),
        ]);
        let d = parse_display_info(&folded).unwrap();
        assert_eq!(d.unique_id, "cover");
        assert_eq!(d.display_id, Some(1));
        assert_eq!(d.panel, (466.0, 678.0));
        assert_eq!(d.rotation, Rotation::R0);

        let unfolded = answer(vec![
            display("cover", Some(1), (1398.0, 2034.0), false, "rot0"),
            display("inner", Some(2), (2007.0, 2853.0), true, "rot270"),
            display("ghost", Some(3), (0.0, 0.0), true, "rot0"),
        ]);
        let d = parse_display_info(&unfolded).unwrap();
        assert_eq!(d.unique_id, "inner");
        assert_eq!(d.rotation, Rotation::R270);
        assert_eq!(d.panel, (669.0, 951.0));

        let none = answer(vec![display("a", Some(1), (3.0, 3.0), false, "rot0")]);
        assert_eq!(parse_display_info(&none).unwrap_err(), "0 displays are active, not one");
        let two =
            answer(vec![display("a", None, (3.0, 3.0), true, "rot0"), display("b", None, (3.0, 3.0), true, "rot0")]);
        assert_eq!(parse_display_info(&two).unwrap_err(), "2 displays are active, not one");
        let bad = answer(vec![display("a", None, (3.0, 3.0), true, "rot45")]);
        assert_eq!(parse_display_info(&bad).unwrap_err(), "unknown display orientation `rot45`");
        let mut no_id = display("a", None, (3.0, 3.0), true, "rot0");
        no_id.as_dictionary_mut().unwrap().remove("uniqueId");
        assert_eq!(parse_display_info(&answer(vec![no_id])).unwrap_err(), "the active display has no uniqueId");
        assert_eq!(
            parse_display_info(&Value::Dictionary(Default::default())).unwrap_err(),
            "the answer lists no displays"
        );

        let no_number = answer(vec![display("cover", None, (1398.0, 2034.0), true, "rot0")]);
        let d = parse_display_info(&no_number).unwrap();
        assert_eq!(d.unique_id, "cover");
        assert_eq!(d.display_id, None);
    }

    #[test]
    fn the_envelope_and_its_answer() {
        let e = envelope(GET_DISPLAY_INFO, Dictionary::new(), None);
        assert_eq!(e["CoreDevice.CoreDeviceDDIProtocolVersion"], XPCObject::Int64(0));
        assert!(!e.contains_key("CoreDevice.actionIdentifier"));
        let e = envelope(STOP_STREAM, stop_input(Some(&[2_292_078_377])), Some(STOP_ACTION));
        assert_eq!(e["CoreDevice.CoreDeviceDDIProtocolVersion"], XPCObject::Int64(2));
        let XPCObject::Dictionary(input) = &e["CoreDevice.input"] else { panic!() };
        assert_eq!(input["identifiers"], XPCObject::Array(vec![XPCObject::UInt64(2_292_078_377)]));

        let mut err = plist::Dictionary::new();
        let mut inner = plist::Dictionary::new();
        inner.insert("localizedDescription".into(), "The device microphone or camera is currently in use".into());
        inner.insert("code".into(), Value::Integer(9022.into()));
        err.insert("CoreDevice.error".into(), Value::Dictionary(inner));
        let e = output(Value::Dictionary(err)).unwrap_err();
        assert!(e.contains("9022"), "{e}");
    }
}
