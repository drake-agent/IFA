//! Stopping one client session's streams on the phone, never another
//! client's (media.md §2.4 "Stopping one client session's streams").

use std::time::Duration;

use async_trait::async_trait;
use plist::Value;

/// The display service, as far as stopping streams needs it.
#[async_trait]
pub trait MediaControl: Send {
    async fn status(&mut self) -> Result<plist::Value, String>;
    /// By name, or all (`None`).
    async fn stop(&mut self, ids: Option<&[u64]>) -> Result<(), String>;
}

/// The whole stop is bounded by this.
pub const STOP_LIMIT: Duration = Duration::from_secs(5);
/// How long the phone may take to drop stopped streams from its list.
const DROP_WAIT: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(100);

/// The streams of a status answer, seen from one client session.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Streams {
    /// Ours, each with its name (`RemoteSSRC`) when it has a usable one.
    pub ours: Vec<Option<u64>>,
    /// Streams of every other session.
    pub others: usize,
}

fn dig<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.as_dictionary()?.get(k))
}

/// Read a `getmediastreamserverstatus` answer. `None` when it is not a
/// dictionary with a `sessions` array.
pub fn streams(status: &Value, session_id: &str) -> Option<Streams> {
    let sessions = status.as_dictionary()?.get("sessions")?.as_array()?;
    let mut out = Streams::default();
    for s in sessions {
        let client = dig(s, &["connection", "options", "avcMediaStreamOptionClientSessionID", "uuid"])
            .and_then(Value::as_string);
        if client.is_some_and(|c| c.eq_ignore_ascii_case(session_id)) {
            let name = dig(s, &["connection", "streamConfig", "RemoteSSRC"])
                .and_then(|v| {
                    v.as_unsigned_integer().or_else(|| v.as_signed_integer().and_then(|i| u64::try_from(i).ok()))
                })
                .filter(|n| *n <= u64::from(u32::MAX));
            out.ours.push(name);
        } else {
            out.others += 1;
        }
    }
    Some(out)
}

fn kept(session_id: &str, others: usize) -> String {
    format!("the phone kept the streams of session {session_id} ({others} stream(s) of other sessions run)")
}

/// Stop one client session's streams (media.md §2.4), within 5 s.
pub async fn stop_session(ctl: &mut dyn MediaControl, session_id: &str) -> Result<(), String> {
    match tokio::time::timeout(STOP_LIMIT, stop_steps(ctl, session_id)).await {
        Ok(r) => r,
        Err(_) => Err("no answer within 5 s".into()),
    }
}

async fn stop_steps(ctl: &mut dyn MediaControl, session_id: &str) -> Result<(), String> {
    let status = ctl.status().await?;
    let Some(mut seen) = streams(&status, session_id) else {
        return ctl.stop(None).await;
    };
    if seen.ours.is_empty() {
        return Ok(());
    }
    if seen.ours.iter().all(Option::is_some) {
        let names: Vec<u64> = seen.ours.iter().flatten().copied().collect();
        ctl.stop(Some(&names)).await?;
        seen = match dropped(ctl, session_id).await? {
            None => return Ok(()),
            Some(s) => s,
        };
    }
    if seen.others > 0 {
        return Err(kept(session_id, seen.others));
    }
    ctl.stop(None).await?;
    match dropped(ctl, session_id).await? {
        None => Ok(()),
        Some(s) => Err(kept(session_id, s.others)),
    }
}

/// Wait up to 1.5 s for our streams to leave the list; `None` once they
/// did, else the last view.
async fn dropped(ctl: &mut dyn MediaControl, session_id: &str) -> Result<Option<Streams>, String> {
    let until = tokio::time::Instant::now() + DROP_WAIT;
    loop {
        let status = ctl.status().await?;
        let seen = streams(&status, session_id).unwrap_or_default();
        if seen.ours.is_empty() {
            return Ok(None);
        }
        if tokio::time::Instant::now() + POLL > until {
            return Ok(Some(seen));
        }
        tokio::time::sleep(POLL).await;
    }
}
