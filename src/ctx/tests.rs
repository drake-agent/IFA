//! The daemon's phone context against the fake phone: what a tunnel reset
//! ends (syslog.md end reasons, daemon.md "before every command").

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::Ctx;
use crate::config::Config;
use crate::device::fake::{Fake, keyframe, screen};
use crate::device::session::Session;
use crate::model::link::{LogItem, RESET_PREFIX, SyslogFeed};

/// A feed for the fake to hand out, and the phone's ends of it.
fn feed() -> (SyslogFeed, mpsc::Sender<LogItem>, oneshot::Receiver<()>) {
    let (tx, rx) = mpsc::channel(16);
    let (reset, reset_rx) = oneshot::channel();
    let (_done, reset_done) = oneshot::channel();
    (SyslogFeed { rx, reset, reset_done }, tx, reset_rx)
}

/// One daemon command: the command, then what `serve` does after it.
async fn command(ctx: &mut Ctx, args: Value) -> Value {
    let r = ctx.syslog(args).await;
    ctx.session.after_command().await;
    ctx.after_reset().await;
    Value::Object(r.unwrap())
}

#[tokio::test]
async fn syslog_start_on_new_tunnel_survives_old_tunnel_reset() {
    // Real case: the phone's Wi-Fi dropped; `ifa syslog start` found the old tunnel dead, reconnected and opened the
    // log on the new tunnel, then the daemon handled the old tunnel's reset after the command and ended the capture.
    let fake = Fake::new();
    let (f, _tx, mut reset_rx) = feed();
    fake.with(|s| {
        s.dead_tunnel = Some("heartbeat ended".into());
        s.syslog_feeds.push_back(f);
    });
    let config = Arc::new(Config::default());
    let mut ctx = Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config));

    let r = command(&mut ctx, json!({"action": "start"})).await;
    assert_eq!(r["state"], "running");
    let s = command(&mut ctx, json!({"action": "status"})).await;
    assert_eq!(s["state"], "running", "{s}");
    assert!(reset_rx.try_recv().is_err(), "the new feed was reset");

    // A reset of the tunnel the capture uses still ends it.
    fake.with(|s| s.reset = Some("heartbeat ended".into()));
    ctx.tick().await;
    let s = command(&mut ctx, json!({"action": "status"})).await;
    assert_eq!(s["state"], "ended");
    assert_eq!(s["ended_reason"], format!("{RESET_PREFIX}: heartbeat ended"));
    assert!(reset_rx.try_recv().is_ok());
}

#[tokio::test]
async fn script_recording_on_new_tunnel_survives_old_tunnel_reset() {
    // Real case: the phone's Wi-Fi dropped; a script ran `record("start"); syslog("start"); record("status")`, the
    // record start reconnected and recorded on the new tunnel, then the old tunnel's reset ended the recording.
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::showing(screen("App", 402.0, 874.0, vec![]));
    let (f, _tx, mut reset_rx) = feed();
    fake.with(|s| {
        s.read_cost = std::time::Duration::ZERO;
        s.feeds.insert(1, vec![keyframe(1, 1000, 1206, 2622)]);
        s.dead_tunnel = Some("heartbeat ended".into());
        s.syslog_feeds.push_back(f);
    });
    let config = Arc::new(Config::default());
    let mut ctx = Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config));

    // One script: three calls, then what `serve` does after the command.
    let path = dir.path().join("r.mp4");
    let r = ctx.record(json!({"action": "start", "path": path.to_string_lossy()})).await.unwrap();
    assert_eq!(r["state"], "recording", "{r:?}");
    ctx.syslog(json!({"action": "start"})).await.unwrap();
    let s = ctx.record(json!({"action": "status"})).await.unwrap();
    assert_eq!(s["state"], "recording", "{s:?}");
    ctx.session.after_command().await;
    ctx.after_reset().await;
    let s = ctx.record(json!({"action": "status"})).await.unwrap();
    assert_eq!(s["state"], "recording", "{s:?}");
    let s = command(&mut ctx, json!({"action": "status"})).await;
    assert_eq!(s["state"], "running", "{s}");
    assert!(reset_rx.try_recv().is_err(), "the new feed was reset");

    // A reset of the tunnel both use ends both.
    fake.with(|s| s.reset = Some("heartbeat ended".into()));
    ctx.tick().await;
    let s = ctx.record(json!({"action": "status"})).await.unwrap();
    assert_eq!(s["state"], "stopped", "{s:?}");
    let s = command(&mut ctx, json!({"action": "status"})).await;
    assert_eq!(s["state"], "ended");
}

#[tokio::test]
async fn script_recording_on_old_tunnel_ends_when_a_later_call_reconnects() {
    // Real case: a script ran `record("start"); sleep(30000); syslog("start"); record("status")` and the Wi-Fi
    // dropped during the sleep; the syslog start reconnected, yet the status still said `recording` and the
    // recording later ended with `the script ended` instead of the reset.
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::showing(screen("App", 402.0, 874.0, vec![]));
    let (f, _tx, mut reset_rx) = feed();
    fake.with(|s| {
        s.read_cost = std::time::Duration::ZERO;
        s.feeds.insert(1, vec![keyframe(1, 1000, 1206, 2622)]);
        s.syslog_feeds.push_back(f);
    });
    let config = Arc::new(Config::default());
    let mut ctx = Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config));
    let call = crate::registry::script_call;

    let path = dir.path().join("r.mp4");
    let r = call(&mut ctx, "record", json!({"action": "start", "path": path.to_string_lossy()})).await.unwrap();
    assert_eq!(r["state"], "recording", "{r:?}");
    fake.with(|s| s.dead_tunnel = Some("heartbeat ended".into()));
    call(&mut ctx, "syslog", json!({"action": "start"})).await.unwrap();
    let s = call(&mut ctx, "record", json!({"action": "status"})).await.unwrap();
    assert_eq!(s["state"], "stopped", "{s:?}");
    assert_eq!(s["ended_reason"], format!("{RESET_PREFIX}: heartbeat ended"));
    let s = call(&mut ctx, "syslog", json!({"action": "status"})).await.unwrap();
    assert_eq!(s["state"], "running", "{s:?}");
    assert!(reset_rx.try_recv().is_err(), "the new feed was reset");
}
