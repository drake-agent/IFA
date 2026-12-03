use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::device::session::Session;

fn notes() -> AppEntry {
    AppEntry { bundle_identifier: "com.example.notes".into(), name: "Notes".into(), ..Default::default() }
}

/// A phone with no tunnel whose app list is already kept.
fn seeded_phone(list: Vec<AppEntry>) -> Phone {
    let mut phone = Phone::new("TEST-PHONE", Arc::new(Config::default()));
    phone.apps.keep(list);
    phone
}

#[tokio::test]
async fn a_phone_answers_from_its_kept_app_list_without_the_network() {
    let mut phone = seeded_phone(vec![notes()]);
    assert!(phone.caches_apps());
    let got =
        tokio::time::timeout(Duration::from_secs(2), phone.list_apps(false)).await.expect("answered from the cache");
    assert_eq!(got.unwrap(), vec![notes()]);
    assert!(phone.tunnel.is_none(), "a cache hit opened a tunnel");

    let mut empty = seeded_phone(Vec::new());
    let got =
        tokio::time::timeout(Duration::from_secs(2), empty.list_apps(false)).await.expect("answered from the cache");
    assert_eq!(got.unwrap(), Vec::<AppEntry>::new());
    assert!(empty.tunnel.is_none(), "a cached empty list opened a tunnel");
}

#[tokio::test]
async fn a_session_over_a_phone_keeps_no_second_app_list() {
    let mut session = Session::new(Box::new(seeded_phone(vec![notes()])), Arc::new(Config::default()));
    for _ in 0..2 {
        let got = tokio::time::timeout(Duration::from_secs(2), session.list_apps(false))
            .await
            .expect("answered from the cache");
        assert_eq!(got.unwrap(), vec![notes()]);
        assert!(!session.kept_apps(), "the session kept its own copy");
    }
}

// device-protocol.md acceptance 13: a heartbeat that ended (SleepyTime
// or EOF) makes the tunnel report `heartbeat ended` within 1 s, and the
// next check drops it.
#[tokio::test]
async fn an_ended_heartbeat_ends_the_tunnel() {
    let flag = Arc::new(AtomicBool::new(false));
    let (tunnel, _peer) = tunnel::testing::fake(Some(flag.clone()));
    let mut phone = Phone::with_tunnel("TEST-PHONE", tunnel);
    phone.check().await;
    assert_eq!(phone.connection().as_deref(), Some("wifi"));
    assert_eq!(phone.take_reset(), None);

    // The fake heartbeat peer says SleepyTime; the route's loop marks it.
    let marker = flag.clone();
    tokio::spawn(async move { marker.store(true, Ordering::SeqCst) });
    let started = Instant::now();
    loop {
        if phone.tunnel.as_ref().unwrap().dead_reason().await == Some("heartbeat ended") {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        tokio::task::yield_now().await;
    }
    phone.check().await;
    assert_eq!(phone.connection(), None);
    assert_eq!(phone.take_reset().map(|r| r.reason).as_deref(), Some("heartbeat ended"));
    assert_eq!(phone.status()["tunnel"], false);
}

#[tokio::test]
async fn a_live_heartbeat_keeps_the_tunnel_and_a_dead_stack_ends_it() {
    let flag = Arc::new(AtomicBool::new(false));
    let (tunnel, peer) = tunnel::testing::fake(Some(flag));
    let mut phone = Phone::with_tunnel("TEST-PHONE", tunnel);
    for _ in 0..3 {
        phone.check().await;
    }
    assert!(phone.connection().is_some());
    drop(peer);
    let started = Instant::now();
    while phone.connection().is_some() {
        assert!(started.elapsed() < Duration::from_secs(2), "tunnel task end not seen");
        tokio::time::sleep(Duration::from_millis(20)).await;
        phone.check().await;
    }
    assert_eq!(phone.take_reset().map(|r| r.reason).as_deref(), Some("tunnel task ended"));
}

#[tokio::test]
async fn debug_drop_closes_the_stack_under_it() {
    let (tunnel, _peer) = tunnel::testing::fake(None);
    let mut phone = Phone::with_tunnel("TEST-PHONE", tunnel);
    assert!(phone.debug_drop_tunnel().await);
    tokio::time::sleep(Duration::from_millis(50)).await;
    phone.check().await;
    assert_eq!(phone.connection(), None);
    assert!(!phone.debug_drop_tunnel().await);
}

// Real case: a phone on Wi-Fi stops acknowledging for tens of seconds (an ACK
// stall of about 12.6 s ends a connection with the default retransmit limit).
// device-protocol.md acceptance 26, as a lossy-link fake: the peer gets our data,
// ACKs nothing for 60 s of paused time, then ACKs and answers; the connection is
// still open and carries the answer.
#[tokio::test(start_paused = true)]
async fn device_protocol_t26_survives_60s_stall() {
    use idevice::tcp::packets::{Ipv6Packet, ProtocolNumber, TcpFlags, TcpPacket};
    use std::net::{IpAddr, Ipv6Addr};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

    const HOST: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);
    const PEER: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 2);
    const PORT: u16 = 62078;
    const PEER_ISN: u32 = 9000;

    async fn read_seg(rx: &mut (impl AsyncRead + Unpin)) -> TcpPacket {
        let mut hdr = [0u8; 40];
        rx.read_exact(&mut hdr).await.unwrap();
        let mut body = vec![0u8; u16::from_be_bytes([hdr[4], hdr[5]]) as usize];
        rx.read_exact(&mut body).await.unwrap();
        TcpPacket::parse(&body).unwrap()
    }
    fn peer_pkt(to: u16, seq: u32, ack: u32, flags: TcpFlags, data: &[u8]) -> Vec<u8> {
        let tcp =
            TcpPacket::create(IpAddr::V6(PEER), IpAddr::V6(HOST), PORT, to, seq, ack, flags, u16::MAX - 1, &[], data);
        Ipv6Packet::create(PEER, HOST, ProtocolNumber::Tcp, 255, &tcp)
    }

    let (ours, theirs) = tokio::io::duplex(1 << 16);
    let mut stack =
        idevice::tcp::adapter::Adapter::new(Box::new(ours), IpAddr::V6(HOST), IpAddr::V6(PEER)).to_async_handle();
    let (mut rx, mut tx) = tokio::io::split(theirs);
    let phone = tokio::spawn(async move {
        let syn = read_seg(&mut rx).await;
        assert!(syn.flags.syn);
        let flags = TcpFlags { syn: true, ack: true, ..Default::default() };
        tx.write_all(&peer_pkt(syn.source_port, PEER_ISN, syn.sequence_number.wrapping_add(1), flags, &[]))
            .await
            .unwrap();
        read_seg(&mut rx).await; // the handshake's ACK
        let first = read_seg(&mut rx).await;
        assert_eq!(first.payload, b"ping");

        // The stall: for 60 s every segment is lost; our data keeps being retransmitted.
        let stall_end = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut retransmits = 0;
        while let Ok(seg) = tokio::time::timeout_at(stall_end, read_seg(&mut rx)).await {
            assert_eq!((seg.sequence_number, seg.payload.as_slice()), (first.sequence_number, &b"ping"[..]));
            retransmits += 1;
        }
        assert!(retransmits >= 6, "retransmissions during the stall: {retransmits}");
        // The link is back: the peer answers only a ping it actually receives after 60 s.
        let late = tokio::time::timeout(Duration::from_secs(8), read_seg(&mut rx))
            .await
            .expect("no retransmission after the link came back");
        assert_eq!((late.sequence_number, late.payload.as_slice()), (first.sequence_number, &b"ping"[..]));

        let ours_next = first.sequence_number.wrapping_add(4);
        let reply = TcpFlags { psh: true, ack: true, ..Default::default() };
        tx.write_all(&peer_pkt(first.source_port, PEER_ISN + 1, ours_next, reply, b"pong")).await.unwrap();
        (rx, tx)
    });

    let mut conn = stack.connect(PORT).await.unwrap();
    conn.write_all(b"ping").await.unwrap();
    let mut answer = [0u8; 4];
    conn.read_exact(&mut answer).await.expect("connection closed during the stall");
    assert_eq!(&answer, b"pong");
    let (_rx, mut tx) = phone.await.unwrap();
    tx.shutdown().await.unwrap();
}

// Real case: an iPhone on iOS 26.6 refuses remote control with
// "Remote control requires iOS 27.0 or later on this device. (code 9021)".
#[test]
fn input_refused_by_ios_version_says_update() {
    let refused = super::input_unavailable(
        "start audio stream: Remote control requires iOS 27.0 or later on this device. (code 9021)",
    );
    let other = super::input_unavailable("start audio stream: the service closed");
    assert_eq!(refused.code, "input_unavailable");
    assert_ne!(refused.hint, other.hint);
    assert!(!refused.hint.unwrap_or_default().contains("doctor"));
}
