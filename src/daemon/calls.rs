//! How scripts and batches reach the phone inside one daemon request: their
//! calls run here directly, not as new requests, so they never queue behind
//! other clients mid-run.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{Daemon, State, ctx_of};
use crate::reply::envelope;

pub(super) struct DaemonCalls<'a> {
    daemon: &'a Daemon,
    state: &'a mut State,
}

impl<'a> DaemonCalls<'a> {
    pub(super) fn new(daemon: &'a Daemon, state: &'a mut State) -> Self {
        DaemonCalls { daemon, state }
    }
}

#[async_trait]
impl crate::script::Calls for DaemonCalls<'_> {
    async fn call(&mut self, cmd: &str, args: Value) -> Value {
        let started = std::time::Instant::now();
        let ctx = ctx_of(self.daemon, self.state);
        let r = crate::registry::script_call(ctx, cmd, args).await;
        envelope(r, started.elapsed().as_millis() as u64)
    }

    async fn front_apps(&mut self) -> Result<(Vec<i64>, Vec<String>, Value), Value> {
        let ctx = ctx_of(self.daemon, self.state);
        crate::ctx::front_apps(ctx).await.map_err(|f| f.to_json(0))
    }

    async fn end_recording(&mut self, reason: &str) -> Value {
        let started = std::time::Instant::now();
        let ctx = ctx_of(self.daemon, self.state);
        // End it with the run's reason, then take its stop report.
        ctx.recorder.end(&mut ctx.session, reason).await;
        let r = ctx.record(json!({"action": "stop"})).await;
        envelope(r, started.elapsed().as_millis() as u64)
    }

    async fn ready(&mut self, deadline: tokio::time::Instant) -> crate::reply::Fields {
        crate::ready::check(ctx_of(self.daemon, self.state), deadline).await
    }

    async fn reset(&mut self, reason: &str) {
        if let Some(ctx) = self.state.ctx.as_mut() {
            ctx.session.reset(reason).await;
            ctx.after_reset().await;
        }
    }

    fn check_pause(&self) -> crate::reply::Res<()> {
        match &self.state.ctx {
            Some(ctx) => ctx.session.check_pause(),
            None => super::pause_watch(
                self.daemon,
                self.state.request_pause.as_ref(),
                self.state.unknown_hold.as_ref(),
                self.state.in_flight_hold.as_ref(),
                self.state.request_default_scope,
            )
            .map_or(Ok(()), |w| w.check()),
        }
    }

    fn session_inputs(&self) -> Option<u64> {
        Some(self.state.ctx.as_ref().map_or(0, |ctx| ctx.session.inputs()))
    }

    fn begin_run(&mut self) {
        if let Some(ctx) = self.state.ctx.as_mut() {
            ctx.session.clear_request_state();
        }
    }

    fn clipboard_unrestored(&self) -> bool {
        self.state.ctx.as_ref().is_some_and(|ctx| ctx.session.clipboard_unrestored())
    }

    fn note_run_inputs(&mut self, count: u64) {
        if let Some(ctx) = self.state.ctx.as_mut() {
            ctx.session.note_run_inputs(count);
        }
    }
}
