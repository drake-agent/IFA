use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, DuplexStream};

use super::stream::{self, Ended, Event, Viewers};
use super::*;
use crate::config::Config;
use crate::device::fake::{Fake, VPS_NAL, ap, keyframe, p_frame, rtp, screen, sps};
use crate::device::session::Session;
use crate::record::Limits;
use crate::video::rtp::Assembler;

fn limits() -> Limits {
    Limits { open: Duration::from_secs(2), keyframe: Duration::from_millis(300), start: Duration::from_secs(3) }
}

/// A one-display phone (402x874 pt) whose display 1 sends a keyframe.
fn phone() -> (Fake, Session) {
    let fake = Fake::showing(screen("App", 402.0, 874.0, vec![]));
    fake.with(|s| {
        s.read_cost = Duration::ZERO;
        s.feeds.insert(1, vec![keyframe(1, 1000, 1206, 2622)]);
    });
    let session = Session::new(fake.link(), Arc::new(Config::default()));
    (fake, session)
}

/// One record from the client side: kind and payload.
async fn next(c: &mut DuplexStream) -> (u8, Vec<u8>) {
    let mut head = [0u8; 5];
    tokio::time::timeout(Duration::from_secs(2), c.read_exact(&mut head)).await.expect("a record").unwrap();
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    let mut p = vec![0u8; len];
    c.read_exact(&mut p).await.unwrap();
    (head[0], p)
}

fn json_of(p: &[u8]) -> Value {
    serde_json::from_slice(p).unwrap()
}

#[test]
fn view_t05_records() {
    let r = frame_record(true, false, 0x0102_0304, b"ab");
    assert_eq!(r, vec![FRAME, 0, 0, 0, 7, KEY, 1, 2, 3, 4, b'a', b'b']);
    assert_eq!(frame_record(false, true, 0, b"")[5], DAMAGED);
    assert_eq!(frame_record(true, true, 0, b"")[5], KEY | DAMAGED);
    let s = status_record("lost", Some("gone"));
    assert_eq!(s[0], STATUS);
    assert_eq!(u32::from_be_bytes([s[1], s[2], s[3], s[4]]) as usize, s.len() - 5);
    assert_eq!(json_of(&s[5..]), json!({"state": "lost", "message": "gone"}));
    assert_eq!(json_of(&status_record("live", None)[5..]), json!({"state": "live"}));
}

#[test]
fn view_t06_setup_from_parameter_sets() {
    let f = Assembler::new().push(Instant::now(), &keyframe(1, 0, 1408, 2016)).remove(0);
    let p = crate::video::recorder::params(&f).unwrap();
    let c = config(&p, 2, 3.0, None).unwrap();
    assert_eq!((c["width"].as_u64(), c["height"].as_u64()), (Some(1408), Some(2016)));
    assert!(c["codec"].as_str().unwrap().starts_with("hvc1."), "{c}");
    let d = c["description"].as_str().unwrap();
    assert!(d.starts_with("01") && d.chars().all(|ch| matches!(ch, '0'..='9' | 'a'..='f')), "{d}");
    assert_eq!(c["turn"], "rot0");
    assert_eq!(c["display"], 2);
    assert_eq!(config(&p, 2, 3.0, Some(crate::model::display::Rotation::R90)).unwrap()["turn"], "rot90");
}

#[test]
fn view_t07_arguments() {
    let msg = |v: Value| stream::parse(&v).unwrap_err().message;
    assert_eq!(msg(json!({"display": 16})), "`display` takes a display number from 0 to 15");
    assert_eq!(msg(json!({"display": "1"})), "`display` takes a display number from 0 to 15");
    assert_eq!(msg(json!({"path": "/tmp/x"})), "`view` takes no `path`");
    assert_eq!(msg(json!("x")), "view takes an object of arguments");
    assert_eq!(stream::parse(&Value::Null).unwrap(), None);
    assert_eq!(stream::parse(&json!({"display": null})).unwrap(), None);
    assert_eq!(stream::parse(&json!({"display": 2})).unwrap(), Some(2));
}

#[tokio::test]
async fn view_t08_pump_frames_damage_setup_and_client_leaving() {
    let (fake, mut session) = phone();
    let mut viewers = Viewers::default();
    let open = stream::open(&mut viewers, &mut session, Value::Null, limits()).await.unwrap();
    assert_eq!(open.fields["width"], 1206);
    assert_eq!(open.fields["turn"], "rot0");
    assert!(viewers.holds());
    let tx = fake.tx();
    let (mut client, server) = tokio::io::duplex(1 << 16);
    let pump = tokio::spawn(stream::pump(server, open));

    let (kind, p) = next(&mut client).await;
    assert_eq!((kind, p[0]), (FRAME, KEY));
    tx.send((Instant::now(), p_frame(2, 1400))).await.unwrap();
    let (kind, p) = next(&mut client).await;
    assert_eq!((kind, p[0]), (FRAME, 0));
    assert_eq!(&p[1..5], &1400u32.to_be_bytes());
    // Packet 3 lost: this frame and the later ones are damaged.
    tx.send((Instant::now(), p_frame(4, 1800))).await.unwrap();
    assert_eq!(next(&mut client).await.1[0], DAMAGED);
    tx.send((Instant::now(), p_frame(5, 2200))).await.unwrap();
    assert_eq!(next(&mut client).await.1[0], DAMAGED);
    // A keyframe with another PPS: a new setup first, then a clean keyframe.
    let other_pps = [34 << 1, 1, 0xc2];
    let key = rtp(6, 2600, true, &ap(&[&VPS_NAL, &sps(1206, 2622), &other_pps, &[19 << 1, 1, 0xaf, 0x01]]));
    tx.send((Instant::now(), key)).await.unwrap();
    let (kind, p) = next(&mut client).await;
    assert_eq!(kind, CONFIG);
    assert_eq!(json_of(&p)["width"], 1206);
    assert_eq!(next(&mut client).await.1[0], KEY);
    // A frame whose middle fragment was lost leaves no picture, yet the frames
    // after it are damaged.
    tx.send((Instant::now(), rtp(7, 3000, false, &[49 << 1, 1, 0x81, 0xaa]))).await.unwrap();
    tx.send((Instant::now(), rtp(9, 3000, true, &[49 << 1, 1, 0x41, 0xcc]))).await.unwrap();
    tx.send((Instant::now(), p_frame(10, 3400))).await.unwrap();
    assert_eq!(next(&mut client).await.1[0], DAMAGED);

    // A turn is passed on as a record.
    viewers.tell(Event::Turn(crate::model::display::Rotation::R90));
    let (kind, p) = next(&mut client).await;
    assert_eq!((kind, json_of(&p)), (TURN, json!({"turn": "rot90"})));

    // The client leaves: the pump ends and asks to stop the stream.
    drop(client);
    let ended = tokio::time::timeout(Duration::from_secs(2), pump).await.unwrap().unwrap();
    assert!(ended.stop_phone);
    assert!(!viewers.holds());
}

#[tokio::test]
async fn view_t08_an_end_event_closes_without_stopping() {
    let (_fake, mut session) = phone();
    let mut viewers = Viewers::default();
    let open = stream::open(&mut viewers, &mut session, Value::Null, limits()).await.unwrap();
    let id = open.session_id().to_string();
    let (mut client, server) = tokio::io::duplex(1 << 16);
    let pump = tokio::spawn(stream::pump(server, open));
    assert_eq!(next(&mut client).await.0, FRAME);
    viewers.end_all("the daemon stopped for a test");
    let (kind, p) = next(&mut client).await;
    assert_eq!(kind, STATUS);
    assert_eq!(json_of(&p), json!({"state": "lost", "message": "the daemon stopped for a test"}));
    let ended = tokio::time::timeout(Duration::from_secs(2), pump).await.unwrap().unwrap();
    assert_eq!(ended, Ended { session_id: id, stop_phone: false });
}

#[tokio::test]
async fn view_t09_holding_and_resets() {
    let mut viewers = Viewers::default();
    let mut old = viewers.register("a", 3, None, true);
    let newer = viewers.register("b", 5, None, false);
    assert_eq!(viewers.count(), 2);
    viewers.end_dropped(4, "the connection to the phone was reset: test");
    assert_eq!(old.recv().await, Some(Event::End("the connection to the phone was reset: test".into())));
    assert_eq!(viewers.count(), 1);
    assert!(viewers.holds());
    drop(newer);
    assert!(!viewers.holds());

    let (_fake, session) = phone();
    let mut ctx = crate::ctx::Ctx::new("00008130-0000000000000001".into(), Arc::new(Config::default()), session);
    assert!(!ctx.holds_daemon());
    let ev = ctx.viewers.register("s", 0, None, false);
    assert!(ctx.holds_daemon());
    drop(ev);
    assert!(!ctx.holds_daemon());
}

#[tokio::test]
async fn view_t11_errors_name_view() {
    let fake = Fake::showing(screen("App", 402.0, 874.0, vec![]));
    fake.with(|s| s.read_cost = Duration::ZERO);
    let mut session = Session::new(fake.link(), Arc::new(Config::default()));
    let mut viewers = Viewers::default();
    let Err(f) = stream::open(&mut viewers, &mut session, Value::Null, limits()).await else {
        panic!("no display sends video")
    };
    assert_eq!(f.code, crate::codes::NO_VIDEO);
    assert!(!viewers.holds());
    let short =
        Limits { open: Duration::from_secs(2), keyframe: Duration::from_secs(5), start: Duration::from_millis(200) };
    let Err(f) = stream::open(&mut viewers, &mut session, Value::Null, short).await else {
        panic!("no display sends video")
    };
    assert_eq!(f.code, crate::codes::START_TIMEOUT);
    assert_eq!(f.message, "`view` gave up after 45 s before any display sent video");
}
