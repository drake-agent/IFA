//! A fake DTX peer drives the connection with tokio's paused clock.
use std::sync::{Arc, Mutex};

use super::*;
use crate::ax::dump::fixtures::{answer, calculator, empty_dump};
use crate::ax::stall::{Stall, classify};

#[derive(Clone, Default)]
struct Log {
    requests: Arc<Mutex<Vec<Instant>>>,
    questions: Arc<Mutex<Vec<Instant>>>,
}

impl Log {
    fn requests(&self) -> Vec<Instant> {
        self.requests.lock().unwrap().clone()
    }
    fn questions(&self) -> usize {
        self.questions.lock().unwrap().len()
    }
}

struct FakeWire {
    log: Log,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
}

#[async_trait]
impl AxWire for FakeWire {
    async fn send_request(&mut self) -> Result<(), String> {
        self.log.requests.lock().unwrap().push(Instant::now());
        Ok(())
    }
    async fn send_question(&mut self, _archive: Vec<u8>) -> Result<(), String> {
        self.log.questions.lock().unwrap().push(Instant::now());
        Ok(())
    }
    async fn recv(&mut self) -> Result<Vec<u8>, String> {
        self.rx.recv().await.ok_or_else(|| "peer went away".to_string())
    }
}

fn open() -> (AxConn, Log, mpsc::UnboundedSender<Vec<u8>>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let log = Log::default();
    let wire = FakeWire { log: log.clone(), rx };
    let tuning = ConnTuning { blocking_parse: false, dump_dir: None, udid: None, trace: false };
    (AxConn::with_tuning(Box::new(wire), tuning), log, tx)
}

fn send_at(tx: &mpsc::UnboundedSender<Vec<u8>>, at: Instant, bytes: Vec<u8>) {
    let tx = tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep_until(at).await;
        let _ = tx.send(bytes);
    });
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn since(start: Instant, reading: &Reading) -> Duration {
    reading.at.duration_since(start.into_std())
}

/// A peer that answers a request only once no other request came for 1.1 s;
/// with `ignore_first` the first request is lost.
fn quiet_window_peer(log: Log, tx: mpsc::UnboundedSender<Vec<u8>>, ignore_first: bool, with_second: bool) {
    tokio::spawn(async move {
        let mut answered = 0usize;
        loop {
            tokio::time::sleep(ms(50)).await;
            let reqs = log.requests();
            let Some(last) = reqs.last().copied() else { continue };
            if reqs.len() == answered || (ignore_first && reqs.len() == 1) {
                continue;
            }
            if Instant::now() >= last + ms(1100) {
                answered = reqs.len();
                if tx.send(calculator("calculator-initial.bin")).is_err() {
                    return;
                }
                if with_second {
                    tokio::time::sleep(ms(500)).await;
                    let _ = tx.send(calculator("calculator-additional.bin"));
                }
            }
        }
    });
}

#[tokio::test(start_paused = true)]
async fn accessibility_t15_early_dump_is_unasked() {
    let start = Instant::now();
    let (conn, log, tx) = open();
    send_at(&tx, start + ms(300), calculator("calculator-initial.bin"));
    send_at(&tx, start + ms(1100), calculator("calculator-initial.bin"));
    let r = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap();
    assert_eq!(since(start, &r), ms(1100));
    assert_eq!(r.seq, 2);
    assert!(!r.full);
    assert_eq!(r.screen.elements.len(), 25);
    assert!(conn.unasked_within(Duration::from_secs(5)));
    assert_eq!(log.requests().len(), 1, "the opening request was not repeated");
    assert_eq!(conn.latest().unwrap().seq, 2);
}

#[tokio::test(start_paused = true)]
async fn accessibility_t15_answer_after_1100ms_is_taken() {
    let start = Instant::now();
    let (conn, log, tx) = open();
    quiet_window_peer(log.clone(), tx.clone(), false, false);
    let r = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap();
    assert!(since(start, &r) >= ms(1100) && since(start, &r) < ms(1300));
    assert!(!conn.unasked_within(Duration::from_secs(60)));
    // Later, a forced reading asks again and is answered 1.1 s after.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let asked = Instant::now();
    let r2 = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap();
    assert_eq!(log.requests().len(), 2);
    let d = r2.at.duration_since(asked.into_std());
    assert!(d >= ms(1100) && d < ms(1300), "{d:?}");
    assert_eq!(r2.seq, 2);
}

#[tokio::test(start_paused = true)]
async fn accessibility_t15_quiet_window_peer_answers_a_patient_client() {
    let start = Instant::now();
    let (conn, log, tx) = open();
    quiet_window_peer(log.clone(), tx.clone(), true, false);
    let r = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap();
    let reqs = log.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1] - reqs[0], REASK_AFTER, "re-asked only after 6.5 s");
    let took = since(start, &r);
    assert!(took >= ms(7600) && took < ms(7800), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn silent_phone_gives_up_after_14_s() {
    let start = Instant::now();
    let (conn, log, _tx) = open();
    let f = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap_err();
    assert_eq!(f, ReadFailure { closed: false, waited_ms: 14_000, empty: 0, unparsed: 0, received: 0 });
    let reqs: Vec<Duration> = log.requests().iter().map(|r| *r - start).collect();
    assert_eq!(reqs, vec![ms(0), ms(6500), ms(13000)]);
    assert_eq!(classify(f.empty, f.unparsed), Stall::Silent);
}

#[tokio::test(start_paused = true)]
async fn empty_and_unreadable_payloads_are_counted() {
    let start = Instant::now();
    let (conn, _log, tx) = open();
    for i in 1..=3 {
        send_at(&tx, start + ms(1000 * i), empty_dump());
    }
    let f = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap_err();
    assert_eq!((f.empty, f.unparsed), (3, 0));
    assert_eq!(classify(f.empty, f.unparsed), Stall::EmptyOnly);
    assert_eq!(conn.seq(), 3);

    send_at(&tx, Instant::now() + ms(1000), b"junk".to_vec());
    let f = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap_err();
    assert_eq!((f.empty, f.unparsed), (0, 1));
    assert_eq!(classify(f.empty, f.unparsed), Stall::None);
}

#[tokio::test(start_paused = true)]
async fn a_closed_connection_wakes_the_reader() {
    let start = Instant::now();
    let (conn, _log, tx) = open();
    let dropper = tokio::spawn(async move {
        tokio::time::sleep_until(start + ms(2000)).await;
        drop(tx);
    });
    let f = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap_err();
    assert!(f.closed);
    assert_eq!(f.waited_ms, 2000);
    assert!(conn.is_closed());
    dropper.await.unwrap();
    let again = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap_err();
    assert!(again.closed);
}

#[tokio::test(start_paused = true)]
async fn full_reading_merges_the_second_pass() {
    let (conn, log, tx) = open();
    quiet_window_peer(log.clone(), tx.clone(), false, true);
    let r = conn.read(Fresh::Force, true, BuildOptions::default()).await.unwrap();
    assert!(r.full);
    assert!(r.screen.elements.iter().any(|e| e.identifier.as_deref() == Some("pad.19")));
    assert_eq!(log.requests().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn missing_second_pass_asks_once_more_then_goes_on() {
    let start = Instant::now();
    let (conn, log, tx) = open();
    quiet_window_peer(log.clone(), tx.clone(), false, false);
    let r = conn.read(Fresh::Force, true, BuildOptions::default()).await.unwrap();
    assert!(!r.full);
    assert!(r.screen.elements.iter().all(|e| e.identifier.is_none()));
    assert_eq!(log.requests().len(), 2);
    assert!(Instant::now() - start >= ms(7000));
}

#[tokio::test(start_paused = true)]
async fn max_age_reuses_until_the_screen_changes() {
    let (conn, log, tx) = open();
    quiet_window_peer(log.clone(), tx.clone(), false, false);
    let first = conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap();
    tokio::time::sleep(ms(500)).await;
    let reused = conn.read(Fresh::MaxAge(ms(1500)), false, BuildOptions::default()).await.unwrap();
    assert_eq!(reused.seq, first.seq);
    assert_eq!(log.requests().len(), 1);
    conn.mark_changed();
    let fresh = conn.read(Fresh::MaxAge(ms(1500)), false, BuildOptions::default()).await.unwrap();
    assert_eq!(log.requests().len(), 2);
    assert!(fresh.seq > first.seq);
    tokio::time::sleep(ms(2000)).await;
    let _ = conn.read(Fresh::MaxAge(ms(1500)), false, BuildOptions::default()).await.unwrap();
    assert_eq!(log.requests().len(), 3, "too old: asked again");
}

#[tokio::test(start_paused = true)]
async fn attribute_answers_are_matched() {
    let key = (2383, 13597625945791341321);
    let (conn, log, tx) = open();
    // An answer that came before the question is not taken.
    tx.send(answer(key, 21, Some("stale"))).unwrap();
    tokio::time::sleep(ms(10)).await;
    let peer_tx = tx.clone();
    let peer_log = log.clone();
    tokio::spawn(async move {
        while peer_log.questions() == 0 {
            tokio::time::sleep(ms(5)).await;
        }
        tokio::time::sleep(ms(30)).await;
        let _ = peer_tx.send(answer((1, 1), 21, Some("other element")));
        let _ = peer_tx.send(answer(key, 53, Some("other attribute")));
        let _ = peer_tx.send(answer(key, 21, Some("{{1, 2}, {3, 4}}")));
    });
    let v = conn.attribute(key, 21, ms(500)).await.unwrap();
    assert_eq!(v, Some(Value::String("{{1, 2}, {3, 4}}".into())));

    let gone_tx = tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(ms(20)).await;
        let _ = gone_tx.send(answer(key, 9, None));
    });
    assert_eq!(conn.attribute(key, 9, ms(500)).await.unwrap(), None);
    assert_eq!(conn.attribute(key, 77, ms(300)).await.unwrap_err(), "no answer");
}

#[tokio::test]
async fn dump_dir_keeps_raw_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let wire = FakeWire { log: Log::default(), rx };
    let tuning =
        ConnTuning { blocking_parse: true, dump_dir: Some(dir.path().to_path_buf()), udid: None, trace: false };
    let conn = AxConn::with_tuning(Box::new(wire), tuning);
    tx.send(b"junk".to_vec()).unwrap();
    tx.send(empty_dump()).unwrap();
    for _ in 0..200 {
        if conn.seq() == 1 {
            break;
        }
        tokio::time::sleep(ms(5)).await;
    }
    assert!(dir.path().join("payload-0.raw.bin").exists());
    assert!(dir.path().join("payload-1.raw.bin").exists());
    assert_eq!(std::fs::read(dir.path().join("failed-0.raw.bin")).unwrap(), b"junk");
}

/// Wait until `path` holds `want`; what it holds then.
async fn file_holding(path: &std::path::Path, want: &[u8]) -> Option<Vec<u8>> {
    for _ in 0..200 {
        if std::fs::read(path).ok().as_deref() == Some(want) {
            break;
        }
        tokio::time::sleep(ms(5)).await;
    }
    std::fs::read(path).ok()
}

#[tokio::test]
async fn dump_dir_keeps_each_phones_payloads_apart() {
    let dir = tempfile::tempdir().unwrap();
    let mut phones = Vec::new();
    for (udid, bytes) in [("00000000-AAAAAAAAAAAAAAAA", empty_dump()), ("00000000-BBBBBBBBBBBBBBBB", b"junk".to_vec())]
    {
        let (tx, rx) = mpsc::unbounded_channel();
        let wire = FakeWire { log: Log::default(), rx };
        let tuning = ConnTuning {
            blocking_parse: true,
            dump_dir: Some(dir.path().to_path_buf()),
            udid: Some(udid.into()),
            trace: false,
        };
        let conn = AxConn::with_tuning(Box::new(wire), tuning);
        tx.send(bytes.clone()).unwrap();
        phones.push((udid, bytes, conn, tx));
    }
    assert_ne!(phones[0].1, phones[1].1);
    for (udid, bytes, _, _) in &phones {
        let got = file_holding(&dir.path().join(format!("{udid}-payload-0.raw.bin")), bytes).await;
        assert_eq!(got.as_deref(), Some(bytes.as_slice()), "{udid}");
    }
    assert!(!dir.path().join("payload-0.raw.bin").exists());
    let failed = dir.path().join("00000000-BBBBBBBBBBBBBBBB-failed-0.raw.bin");
    assert_eq!(file_holding(&failed, b"junk").await.as_deref(), Some(&b"junk"[..]));
}

#[tokio::test]
async fn dump_dir_skips_a_phone_id_that_is_not_a_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let wire = FakeWire { log: Log::default(), rx };
    let tuning = ConnTuning {
        blocking_parse: true,
        dump_dir: Some(dir.path().to_path_buf()),
        udid: Some("../escape".into()),
        trace: false,
    };
    let conn = AxConn::with_tuning(Box::new(wire), tuning);
    tx.send(empty_dump()).unwrap();
    for _ in 0..200 {
        if conn.seq() == 1 {
            break;
        }
        tokio::time::sleep(ms(5)).await;
    }
    assert_eq!(conn.seq(), 1);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

// ---- the readiness probe (A10) ----

#[tokio::test(start_paused = true)]
async fn probe_fails_only_on_open_silence_and_skips_the_cached_tree() {
    let start = Instant::now();
    let (conn, _log, tx) = open();
    send_at(&tx, start + ms(1000), calculator("calculator-initial.bin"));
    conn.read(Fresh::Force, false, BuildOptions::default()).await.unwrap();
    // A cached tree is there, yet the probe asks afresh and gets nothing.
    let t0 = Instant::now();
    assert_eq!(conn.probe().await, AxProbe::Silent);
    assert_eq!(Instant::now() - t0, GIVE_UP);
}

#[tokio::test(start_paused = true)]
async fn probe_sorts_closure_empty_replies_junk_and_answers() {
    let start = Instant::now();
    let (conn, _log, tx) = open();
    send_at(&tx, start + ms(1000), empty_dump());
    assert_eq!(conn.probe().await, AxProbe::Answered(None), "an empty dump reply is an answer");

    send_at(&tx, Instant::now() + ms(1000), b"junk".to_vec());
    assert_eq!(conn.probe().await, AxProbe::Answered(None), "a payload not understood still came");

    send_at(&tx, Instant::now() + ms(1000), calculator("calculator-initial.bin"));
    assert!(matches!(conn.probe().await, AxProbe::Answered(Some(_))));

    let now = Instant::now();
    tokio::spawn(async move {
        tokio::time::sleep_until(now + ms(2000)).await;
        drop(tx);
    });
    assert_eq!(conn.probe().await, AxProbe::Closed);
}
