//! The phone's input side: opening and closing the input session, the
//! streams of given-up sessions, and the `Host` the gesture sender drives
//! (device-protocol.md §10).

use std::time::{Duration, Instant};

use async_trait::async_trait;

use super::aim;
use super::input::{Attempt, Host};
use super::util::{is_transport_error, within};
use super::{Phone, cdx, input_unavailable, save_count, streams};
use crate::model::gesture::Gesture;
use crate::reply::Res;

impl Phone {
    pub(super) async fn stop_abandoned(&mut self) {
        let Some(t) = &self.tunnel else {
            self.abandoned.clear();
            return;
        };
        for a in std::mem::take(&mut self.abandoned) {
            streams::stop_streams(t, &self.udid, a).await;
        }
    }

    pub(super) async fn close_session(&mut self) {
        if let Some(s) = self.input_session.take() {
            match &self.tunnel {
                Some(t) => s.close(t, &self.udid).await,
                None => drop(s),
            }
            self.input_closed_at = Some(Instant::now());
        }
    }

    pub(super) async fn prepare_input(&mut self) -> Res<Duration> {
        let started = Instant::now();
        self.check().await;
        if let Some(s) = &self.input_session {
            if !s.stale() {
                return Ok(Duration::ZERO);
            }
            self.close_session().await;
        }
        self.stop_abandoned().await;
        if let Some(at) = self.input_closed_at {
            let ready = at + crate::env::reopen_gap();
            if ready > Instant::now() {
                tokio::time::sleep(ready - Instant::now()).await;
            }
        }
        let mut last = String::new();
        for attempt in 0..2 {
            self.ensure_tunnel().await?;
            let opened = within(
                Duration::from_secs(20),
                streams::open(
                    self.tunnel.as_ref().expect("tunnel"),
                    &self.udid,
                    &self.config,
                    self.touchscreens,
                    &mut self.info,
                ),
            )
            .await;
            match opened {
                Ok(s) => {
                    if let Some(n) = s.listed.filter(|n| *n > 0) {
                        self.touchscreens = n;
                        save_count(&self.udid, n);
                    }
                    self.input_session = Some(s);
                    return Ok(started.elapsed());
                }
                Err(e) => {
                    last = e;
                    if attempt == 0 && is_transport_error(&last) {
                        self.drop_all(&format!("input session: {last}")).await;
                        continue;
                    }
                    break;
                }
            }
        }
        Err(input_unavailable(&last))
    }

    fn several(&self) -> bool {
        aim::several(self.input_session.as_ref().and_then(|s| s.listed), self.touchscreens)
    }
}

#[async_trait]
impl Host for Phone {
    async fn ready(&mut self) -> Res<()> {
        self.check_pause()?;
        self.prepare_input().await?;
        self.check_pause()
    }

    async fn attempt(&mut self, gesture: &Gesture) -> Result<(), Attempt> {
        let several = self.several();
        let front_named = !self.system_ui;
        let pause_check = self.pause_check.clone();
        let (Some(t), Some(s)) = (self.tunnel.as_ref(), self.input_session.as_mut()) else {
            return Err(Attempt::Failed { sent: false, error: "no input session".into() });
        };
        let service = match gesture {
            Gesture::Button { .. } => {
                s.ensure_indigo(t).await.map_err(|e| Attempt::Refused(input_unavailable(&e)))?;
                0
            }
            Gesture::Tap { on, .. }
            | Gesture::DoubleTap { on, .. }
            | Gesture::Drag { on, .. }
            | Gesture::Pinch { on, .. } => {
                if several {
                    let active = cdx::display_info(&mut self.info, t).await;
                    aim::aim(&s.screens, active, on).map_err(Attempt::Refused)?
                } else {
                    aim::MAIN_TOUCHSCREEN
                }
            }
        };
        let check = || match &pause_check {
            Some(f) => f(),
            None => Ok(()),
        };
        check().map_err(Attempt::Refused)?;
        let r = s.run(service, gesture, &check).await;
        s.front_named = front_named;
        r
    }

    async fn abandon(&mut self) {
        if let Some(mut s) = self.input_session.take() {
            if let Some(t) = &self.tunnel {
                s.lift(t).await;
            }
            self.abandoned.push(s.give_up());
            self.input_closed_at = Some(Instant::now());
        }
    }
}
