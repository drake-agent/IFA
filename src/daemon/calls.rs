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
}
