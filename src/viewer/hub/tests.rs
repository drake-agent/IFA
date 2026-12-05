use super::*;
use crate::view::frame_record;

fn state() -> State {
    State::new(Opener::Test(Vec::new()))
}

fn opened(s: &State) -> Vec<u64> {
    match &s.opener {
        Opener::Test(v) => v.clone(),
        Opener::Daemon { .. } => unreachable!(),
    }
}

/// Every record a tab got so far: (kind, payload).
fn drain(rx: &mut mpsc::Receiver<Bytes>) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    while let Ok(b) = rx.try_recv() {
        let mut at = 0;
        while at + 5 <= b.len() {
            let len = u32::from_be_bytes([b[at + 1], b[at + 2], b[at + 3], b[at + 4]]) as usize;
            out.push((b[at], b[at + 5..at + 5 + len].to_vec()));
            at += 5 + len;
        }
    }
    out
}

fn kinds(recs: &[(u8, Vec<u8>)]) -> Vec<u8> {
    recs.iter().map(|r| r.0).collect()
}

fn state_of(recs: &[(u8, Vec<u8>)]) -> Vec<String> {
    recs.iter()
        .filter(|r| r.0 == STATUS)
        .map(|r| serde_json::from_slice::<Value>(&r.1).unwrap()["state"].as_str().unwrap().to_string())
        .collect()
}

fn frame(damaged: bool) -> Up {
    let bytes = frame_record(false, damaged, 1, b"x");
    Up::Record { kind: FRAME, payload_first: bytes[5], bytes: Arc::new(bytes) }
}

fn tab(s: &mut State) -> mpsc::Receiver<Bytes> {
    let (tx, rx) = mpsc::channel(TAB_QUEUE);
    s.join(tx);
    rx
}

#[tokio::test]
async fn view_t10_tabs_share_one_stream_and_a_join_restarts_it() {
    let now = Instant::now();
    let mut s = state();
    let mut a = tab(&mut s);
    assert_eq!(opened(&s), vec![1]);
    s.up(1, Up::Ready(json!({"width": 1})), now);
    s.up(1, frame(false), now);
    let got = drain(&mut a);
    assert_eq!(kinds(&got), vec![STATUS, STATUS, CONFIG, STATUS, FRAME]);
    assert_eq!(state_of(&got), vec!["connecting", "connecting", "live"]);

    // A second tab: a pending stream; frames of stream 1 reach only tab a.
    let mut b = tab(&mut s);
    assert_eq!(opened(&s), vec![1, 2]);
    s.up(1, frame(false), now);
    assert_eq!(kinds(&drain(&mut a)), vec![FRAME]);
    assert!(!kinds(&drain(&mut b)).contains(&FRAME));
    // Stream 2 ready: both tabs restart on it; stream 1 is dropped.
    s.up(2, Up::Ready(json!({"width": 2})), now);
    s.up(1, frame(false), now);
    s.up(2, frame(false), now);
    for rx in [&mut a, &mut b] {
        let got = drain(rx);
        assert_eq!(kinds(&got), vec![CONFIG, STATUS, FRAME]);
        assert_eq!(serde_json::from_slice::<Value>(&got[0].1).unwrap()["width"], 2);
    }
    assert_eq!(s.current.as_ref().map(|c| c.generation), Some(2));
}

#[tokio::test]
async fn view_t10_damage_opens_a_fresh_stream_at_most_every_5_s() {
    let now = Instant::now();
    let mut s = state();
    let _a = tab(&mut s);
    s.up(1, Up::Ready(json!({})), now);
    s.up(1, frame(true), now);
    assert_eq!(opened(&s), vec![1, 2]);
    s.up(2, Up::Ready(json!({})), now);
    s.up(2, frame(true), now + Duration::from_secs(1));
    assert_eq!(opened(&s), vec![1, 2]);
    s.tick(now + Duration::from_millis(4900));
    assert_eq!(opened(&s), vec![1, 2]);
    s.tick(now + Duration::from_secs(5));
    assert_eq!(opened(&s), vec![1, 2, 3]);
}

#[tokio::test]
async fn view_t10_a_failed_fresh_stream_is_tried_again() {
    let now = Instant::now();
    let mut s = state();
    let _a = tab(&mut s);
    s.up(1, Up::Ready(json!({})), now);
    s.up(1, frame(true), now);
    assert_eq!(opened(&s), vec![1, 2]);
    // The fresh stream fails while the damaged one goes on: it is tried again.
    s.up(2, Up::Ended("display 1 sent no video".into()), now);
    s.tick(now + Duration::from_secs(5));
    assert_eq!(opened(&s), vec![1, 2, 3]);
}

#[tokio::test]
async fn view_t10_a_new_setup_mid_stream_opens_a_fresh_stream() {
    let now = Instant::now();
    let mut s = state();
    let mut a = tab(&mut s);
    s.up(1, Up::Ready(json!({"width": 1})), now);
    let cfg = crate::view::json_record(CONFIG, &json!({"width": 2}));
    s.up(1, Up::Record { kind: CONFIG, payload_first: cfg[5], bytes: Arc::new(cfg) }, now);
    assert_eq!(opened(&s), vec![1, 2]);
    assert_eq!(kinds(&drain(&mut a)).last(), Some(&CONFIG));
}

#[tokio::test]
async fn view_t10_a_lost_stream_is_retried_with_a_growing_wait() {
    let now = Instant::now();
    let mut s = state();
    let mut a = tab(&mut s);
    s.up(1, Up::Ready(json!({})), now);
    s.up(1, Up::Ended("the phone stopped sending the video".into()), now);
    let got = drain(&mut a);
    let last = got.last().unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&last.1).unwrap()["message"], "the phone stopped sending the video");
    s.tick(now + Duration::from_millis(900));
    assert_eq!(opened(&s), vec![1]);
    s.tick(now + Duration::from_secs(1));
    assert_eq!(opened(&s), vec![1, 2]);
    // It fails again: the next try waits 2 s.
    let t = now + Duration::from_secs(1);
    s.up(2, Up::Ended("no iPhone is connected".into()), t);
    s.tick(t + Duration::from_millis(1900));
    assert_eq!(opened(&s), vec![1, 2]);
    s.tick(t + Duration::from_secs(2));
    assert_eq!(opened(&s), vec![1, 2, 3]);
    // A ready stream resets the wait.
    s.up(3, Up::Ready(json!({})), t);
    assert_eq!(s.backoff, Duration::from_secs(1));
}

#[tokio::test]
async fn view_t10_no_tab_no_stream() {
    let now = Instant::now();
    let mut s = state();
    let a = tab(&mut s);
    s.up(1, Up::Ready(json!({})), now);
    let b = tab(&mut s);
    drop(a);
    drop(b);
    s.tick(now);
    assert!(s.tabs.is_empty() && s.current.is_none() && s.pending.is_none() && s.retry_at.is_none());
    // A tab later starts a stream again.
    let _c = tab(&mut s);
    assert_eq!(opened(&s), vec![1, 2, 3]);
}
