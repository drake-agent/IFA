//! Capture-level tests: hand-built feeds over mpsc channels, no phone.

use super::entry::classify_stream_error;
use super::*;
use serde_json::json;

struct Phone {
    tx: mpsc::Sender<LogItem>,
    reset_rx: oneshot::Receiver<()>,
    reset_done: Option<oneshot::Sender<()>>,
}

fn feed() -> (SyslogFeed, Phone) {
    let (tx, rx) = mpsc::channel(1024);
    let (reset, reset_rx) = oneshot::channel();
    let (done_tx, reset_done) = oneshot::channel();
    (SyslogFeed { rx, reset, reset_done }, Phone { tx, reset_rx, reset_done: Some(done_tx) })
}

fn raw(file: &str, level: &str, msg: &str) -> RawLog {
    RawLog {
        unix_secs: 1_763_514_123,
        sub: 1,
        pid: 77,
        filename: file.into(),
        image_name: file.into(),
        level: level.into(),
        label: None,
        message: msg.into(),
    }
}

const PAPAGO_EXE: &str = "/var/containers/Bundle/Application/AAAA-1111/Papago.app/Papago";

fn papago() -> Vec<ResolvedApp> {
    vec![ResolvedApp {
        bundle_id: "com.naver.papago".into(),
        path: "/var/containers/Bundle/Application/AAAA-1111/Papago.app".into(),
    }]
}

fn start_args(v: Value) -> StartArgs {
    let mut v = v;
    v["action"] = json!("start");
    match args::parse(&v).unwrap() {
        Request::Start(a) => a,
        _ => unreachable!(),
    }
}

fn read_args(after: u64, max: usize) -> args::ReadArgs {
    args::ReadArgs { after, grep: None, max }
}

async fn send(p: &Phone, items: Vec<LogItem>) {
    for i in items {
        p.tx.send(i).await.unwrap();
    }
    // let the reading task take them
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

fn entry(file: &str, msg: &str) -> LogItem {
    LogItem::Entry(raw(file, "notice", msg))
}

fn lines(p: &Path) -> Vec<Value> {
    std::fs::read_to_string(p).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn seqs(v: &Value) -> Vec<u64> {
    v.as_array().unwrap().iter().map(|e| e["seq"].as_u64().unwrap()).collect()
}

async fn stop_with(cap: &mut Capture, query: Option<(Option<&str>, usize)>) -> Fields {
    let query = query.map(|(g, m)| (g.map(|g| regex::Regex::new(g).unwrap()), m));
    cap.stop(&args::StopArgs { query }).await.unwrap()
}

#[tokio::test]
async fn syslog_t21_stop_query() {
    let long = format!("hit 3 {}", "y".repeat(900));
    let make = || async {
        let (f, p) = feed();
        let mut cap = Capture::default();
        cap.begin(&start_args(json!({})), vec![], f, "U").unwrap();
        let msgs = ["hit 0", "hit 1", "hit 2", "miss", long.as_str()];
        send(&p, msgs.iter().map(|m| entry("/a/P", m)).collect()).await;
        (cap, p)
    };
    let (mut cap, _p) = make().await;
    let r = stop_with(&mut cap, Some((Some("^hit"), 2))).await;
    assert_eq!(r["matched"], 4);
    assert_eq!(seqs(&r["entries"]), [3, 5]);
    assert_eq!(r["entries"][0]["message"], "hit 2");
    assert_eq!(r["entries"][1]["message"].as_str().unwrap().chars().count(), 500);
    assert_eq!(r["entries"][1]["message_cut"], true);
    assert_eq!(r["state"], "ended");
    assert_eq!(r["ended_reason"], "stopped");
    assert!(!cap.exists());
    let (mut cap, _p) = make().await;
    let r = stop_with(&mut cap, Some((None, 0))).await;
    assert_eq!((r["matched"].clone(), r["entries"].as_array().unwrap().len()), (json!(5), 0));
    let (mut cap, _p) = make().await;
    assert_eq!(stop_with(&mut cap, Some((None, 1000))).await["entries"].as_array().unwrap().len(), 5);
    let (mut cap, _p) = make().await;
    let r = stop_with(&mut cap, None).await;
    assert!(r.get("matched").is_none() && r.get("entries").is_none());
    assert_eq!(r["kept"], 5);
}

#[tokio::test(start_paused = true)]
async fn syslog_t25_flusher_with_paused_time() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cap.jsonl");
    let (f, p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({"output": out.to_str().unwrap()})), vec![], f, "U").unwrap();
    send(&p, vec![entry("/a/P", "only")]).await;
    tokio::time::sleep(FLUSH_PERIOD * 4).await;
    let got = lines(&out);
    assert_eq!(got.len(), 2, "start line and the entry");
    assert_eq!(got[1]["message"], "only");
    cap.end("stopped").await;
    tokio::time::sleep(FLUSH_PERIOD * 4).await;
    assert!(cap.live.as_ref().unwrap().flusher.as_ref().unwrap().is_finished());
}

#[tokio::test]
async fn syslog_t26_first_reason_wins_in_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cap.jsonl");
    let (f, p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({"output": out.to_str().unwrap()})), papago(), f, "UDID-1").unwrap();
    send(&p, vec![entry(PAPAGO_EXE, "one"), entry("/System/SpringBoard", "other")]).await;
    cap.end("the log stream ended: socket closed").await;
    cap.end("stopped").await;
    let _ = p.tx.send(entry(PAPAGO_EXE, "late")).await;
    send(&p, vec![]).await;
    let got = lines(&out);
    assert_eq!(got.len(), 3);
    assert_eq!(got[0]["event"], "start");
    assert_eq!(got[0]["udid"], "UDID-1");
    assert_eq!(got[0]["app"], json!(["com.naver.papago"]));
    assert_eq!(got[0]["pid"], Value::Null);
    assert_eq!(got[0]["max_mb"], 64);
    assert_eq!((got[1]["seq"].clone(), got[1]["message"].clone()), (json!(1), json!("one")));
    assert_eq!(got[2]["event"], "end");
    assert_eq!(got[2]["reason"], "the log stream ended: socket closed");
    assert_eq!((got[2]["seen"].clone(), got[2]["kept"].clone()), (json!(2), json!(1)));
    assert_eq!((got[2]["unparsed"].clone(), got[2]["rotations"].clone()), (json!(0), json!(0)));
    assert_eq!(cap.status()["ended_reason"], "the log stream ended: socket closed");
}

#[tokio::test]
async fn syslog_t27_no_output_no_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (f, p) = feed();
    let mut cap = Capture::default();
    let r = cap.begin(&start_args(json!({})), vec![], f, "U").unwrap();
    assert!(r.get("rotations").is_none() && r.get("path").is_none());
    send(&p, vec![entry("/a/P", "x")]).await;
    assert_eq!(cap.read(&read_args(0, 50)).unwrap()["count"], 1);
    assert!(cap.status().get("rotations").is_none());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn syslog_t28_same_seq_in_file_and_ring() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cap.jsonl");
    let (f, p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({"output": out.to_str().unwrap(), "process": "Keep"})), vec![], f, "U").unwrap();
    let items = (0..6).map(|i| entry(if i % 2 == 0 { "/a/Keep" } else { "/a/Drop" }, &format!("m{i}"))).collect();
    send(&p, items).await;
    let ring = cap.read(&read_args(0, 50)).unwrap();
    cap.end("stopped").await;
    let file: Vec<(u64, String)> = lines(&out)[1..4]
        .iter()
        .map(|l| (l["seq"].as_u64().unwrap(), l["message"].as_str().unwrap().to_string()))
        .collect();
    let replies: Vec<(u64, String)> = ring["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["seq"].as_u64().unwrap(), l["message"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(file, replies);
    assert_eq!(replies.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 2, 3]);
}

#[tokio::test]
async fn syslog_t29_read_running_then_ended() {
    let (f, p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({})), papago(), f, "U").unwrap();
    send(&p, vec![entry(PAPAGO_EXE, "one"), entry("/System/SpringBoard", "sb"), entry(PAPAGO_EXE, "two")]).await;
    let r = cap.read(&read_args(0, 50)).unwrap();
    assert_eq!((r["state"].clone(), r["cursor"].clone(), r["dropped"].clone()), (json!("running"), json!(2), json!(0)));
    assert!(r.get("ended_reason").is_none());
    cap.end("the connection to the phone was reset").await;
    let r = cap.read(&read_args(1, 50)).unwrap();
    assert_eq!(r["state"], "ended");
    assert_eq!(r["ended_reason"], "the connection to the phone was reset");
    assert_eq!(seqs(&r["entries"]), [2]);
    assert_eq!(r["entries"][0]["message"], "two");
    let s = cap.status();
    assert_eq!((s["seen"].clone(), s["kept"].clone(), s["buffer"]["entries"].clone()), (json!(3), json!(2), json!(2)));
    assert_eq!(s["app"], json!(["com.naver.papago"]));
}

#[tokio::test]
async fn syslog_t30_status_report_limits() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cap.jsonl");
    let (f, _p) = feed();
    let mut cap = Capture::default();
    let a = start_args(json!({"process": "Preferences", "level": "default", "pid": null}));
    let r = cap.begin(&a, vec![], f, "U").unwrap();
    assert_eq!(r["process"], json!(["Preferences"]));
    assert_eq!(r["level"], "notice");
    assert!(r.get("path").is_none() && r.get("pid").is_none());
    assert_eq!(
        (r["buffer"]["max_entries"].clone(), r["buffer"]["max_bytes"].clone()),
        (json!(100_000), json!(64 * MIB))
    );
    assert_eq!(r["state"], "running");
    let (f, _p2) = feed();
    let mut cap = Capture::default();
    let a = start_args(json!({"process": ["A", "B"], "pid": 7, "output": out.to_str().unwrap(), "max_mb": 2}));
    let r = cap.begin(&a, vec![], f, "U").unwrap();
    assert_eq!((r["pid"].clone(), r["rotations"].clone()), (json!(7), json!(0)));
    assert_eq!(r["path"], out.to_str().unwrap());
    assert_eq!(
        cap.live.as_ref().map(|l| lock(&l.shared).file.as_ref().map(|f| f.max_bytes_for_test())),
        Some(Some(2 * MIB))
    );
    assert_eq!(lines(&out)[0]["max_mb"], 2);
}

#[tokio::test]
async fn syslog_t36_one_capture_at_a_time() {
    let mut cap = Capture::default();
    assert_eq!(Value::Object(cap.status()), json!({"state": "none"}));
    assert_eq!(cap.read(&read_args(0, 50)).unwrap_err().code, "no_capture");
    assert_eq!(cap.read(&read_args(0, 50)).unwrap_err().message, "no capture to read");
    let stop = cap.stop(&args::StopArgs { query: None }).await.unwrap_err();
    assert_eq!((stop.code.as_str(), stop.message.as_str()), ("no_capture", "no capture to stop"));
    let (f, p) = feed();
    cap.begin(&start_args(json!({})), vec![], f, "U").unwrap();
    let (f2, _p2) = feed();
    let again = cap.begin(&start_args(json!({})), vec![], f2, "U").unwrap_err();
    assert_eq!(again.code, "capture_running");
    assert!(again.extra.contains_key("started_at") && again.hint.is_some());
    send(&p, vec![LogItem::End("socket closed".into())]).await;
    let ended = cap.check_free().unwrap_err();
    assert_eq!(ended.code, "capture_ended");
    assert!(ended.extra.contains_key("started_at"));
    assert_eq!(cap.status()["ended_reason"], "the log stream ended: socket closed");
    stop_with(&mut cap, None).await;
    assert!(cap.check_free().is_ok());
}

#[tokio::test]
async fn syslog_t7_unparsed_counted_then_end() {
    let (f, mut p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({})), vec![], f, "U").unwrap();
    send(&p, vec![classify_stream_error(true, "unknown log level byte value 7"), entry("/a/P", "after")]).await;
    let s = cap.status();
    assert_eq!((s["unparsed"].clone(), s["kept"].clone(), s["state"].clone()), (json!(1), json!(1), json!("running")));
    send(&p, vec![classify_stream_error(true, "expected leading byte 0x02")]).await;
    assert_eq!(cap.status()["ended_reason"], "the log stream ended: expected leading byte 0x02");
    // the reset went out when the stream ended
    assert!(p.reset_rx.try_recv().is_ok());
}

#[tokio::test]
async fn reset_on_stop_and_wait() {
    let (f, mut p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({})), vec![], f, "U").unwrap();
    let done = p.reset_done.take().unwrap();
    let phone = tokio::spawn(async move {
        let _ = (&mut p.reset_rx).await;
        let _ = done.send(());
        p
    });
    let t0 = std::time::Instant::now();
    stop_with(&mut cap, None).await;
    assert!(t0.elapsed() < RESET_WAIT);
    phone.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn reset_wait_is_bounded() {
    let (f, _p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({})), vec![], f, "U").unwrap();
    let t0 = Instant::now();
    cap.end("the daemon exited after its idle time").await;
    cap.wait_reset().await;
    assert!(t0.elapsed() >= RESET_WAIT && t0.elapsed() < RESET_WAIT * 2);
    assert_eq!(cap.status()["ended_reason"], "the daemon exited after its idle time");
}

#[tokio::test]
async fn dead_reader_ends_capture() {
    let (f, _p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({})), vec![], f, "U").unwrap();
    cap.live.as_ref().unwrap().reader.abort();
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(cap.status()["ended_reason"], "the log reader stopped unexpectedly");
}

#[tokio::test(start_paused = true)]
async fn silent_hint_after_five_seconds() {
    let (f, p) = feed();
    let mut cap = Capture::default();
    assert!(cap.begin(&start_args(json!({})), vec![], f, "U").unwrap().get("hint").is_none());
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(cap.status().get("hint").is_some());
    assert!(cap.read(&read_args(0, 50)).unwrap().get("hint").is_some());
    send(&p, vec![entry("/a/P", "x")]).await;
    assert!(cap.status().get("hint").is_none());
    let (f, _p) = feed();
    let mut with_pid = Capture::default();
    with_pid.begin(&start_args(json!({"pid": 5})), vec![], f, "U").unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(with_pid.status().get("hint").is_none());
}

#[tokio::test]
async fn file_open_failure_resets_and_leaves_no_capture() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("missing-dir").join("cap.jsonl");
    let (f, mut p) = feed();
    let mut cap = Capture::default();
    let e = cap.begin(&start_args(json!({"output": out.to_str().unwrap()})), vec![], f, "U").unwrap_err();
    assert_eq!(e.code, "invalid_argument");
    assert!(e.message.starts_with(&format!("{}: ", out.display())));
    assert!(!cap.exists());
    assert!(p.reset_rx.try_recv().is_ok());
}

#[tokio::test]
async fn write_error_ends_capture() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cap.jsonl");
    let (f, p) = feed();
    let mut cap = Capture::default();
    cap.begin(&start_args(json!({"output": out.to_str().unwrap(), "max_mb": 1})), vec![], f, "U").unwrap();
    std::fs::create_dir(file::previous_part(&out)).unwrap();
    std::fs::write(file::previous_part(&out).join("x"), "x").unwrap();
    let big = "b".repeat(600 * 1024);
    send(&p, vec![entry("/a/P", &big), entry("/a/P", &big)]).await;
    let s = cap.status();
    assert!(s["ended_reason"].as_str().unwrap().starts_with("cannot write the file: "), "{s:?}");
    let got = lines(&out);
    assert_eq!(got.len(), 3);
    assert_eq!(got[2]["event"], "end");
}
