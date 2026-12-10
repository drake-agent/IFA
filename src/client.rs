//! The client side of the daemon: find the phone's daemon or start one, send
//! one request line, read the daemon's status lines and then one reply line.
//! A request is never sent twice,
//! except after `daemon_outdated`, which the daemon answers before any work.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::i18n::t;
use crate::reply::{Fail, Res};

/// Extra time a client waits beyond the budget of the request the daemon runs
/// (it covers the reset, cleanup and reply write after the budget), and the
/// longest wait for the daemon's first line.
pub const PATIENCE_EXTRA_SECS: u64 = 100;
/// How often a starting daemon is polled, and for how long.
const POLL_EVERY: Duration = Duration::from_millis(40);
const POLL_FOR: Duration = Duration::from_secs(8);
/// Attempts when the daemon keeps answering `daemon_outdated`.
const BUILD_ATTEMPTS: usize = 3;

/// A byte stream to a daemon.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
pub type Conn = Box<dyn Stream>;

/// Where one phone's daemon lives.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub udid: String,
    pub dir: PathBuf,
    /// The Unix socket path (macOS) or the pipe name (Windows).
    pub sock: PathBuf,
    pub pid: PathBuf,
    pub log: PathBuf,
}

impl Endpoint {
    pub fn for_udid(udid: &str) -> Endpoint {
        Endpoint::in_dir(&crate::paths::state_dir(), udid)
    }

    pub fn in_dir(dir: &Path, udid: &str) -> Endpoint {
        let sock = if cfg!(windows) {
            PathBuf::from(format!(r"\\.\pipe\ifa-{udid}"))
        } else {
            dir.join(format!("{udid}.sock"))
        };
        Endpoint {
            udid: udid.to_string(),
            dir: dir.to_path_buf(),
            sock,
            pid: dir.join(format!("{udid}.pid")),
            log: dir.join(format!("{udid}.log")),
        }
    }
}

/// Connect to a running daemon, if one answers.
pub async fn connect(ep: &Endpoint) -> std::io::Result<Conn> {
    #[cfg(unix)]
    {
        let s = tokio::net::UnixStream::connect(&ep.sock).await?;
        Ok(Box::new(s))
    }
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        const ERROR_PIPE_BUSY: i32 = 231;
        for _ in 0..100 {
            match ClientOptions::new().open(&ep.sock) {
                Ok(c) => return Ok(Box::new(c)),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(20)).await
                }
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("the daemon's pipe stayed busy"))
    }
}

/// How long a `view` client waits for its reply line.
pub fn patience(cmd: &str) -> Duration {
    Duration::from_secs(crate::registry::budget_secs(cmd) + PATIENCE_EXTRA_SECS)
}

/// The request line (with its newline).
pub fn request_line(stamp: &str, cmd: &str, args: &Value) -> String {
    let mut s = json!({"build": stamp, "cmd": cmd, "args": args}).to_string();
    s.push('\n');
    s
}

fn unreachable(message: impl Into<String>) -> Fail {
    Fail::not_sent(crate::codes::DAEMON_UNREACHABLE, message)
}

fn connection_lost() -> Fail {
    Fail::unknown(crate::codes::DAEMON_CONNECTION_LOST, "the daemon closed the connection before answering").hint(t(
        "입력이 이미 폰에 닿았을 수 있습니다. 다시 보내지 말고 `ifa read`로 화면을 먼저 확인하세요.",
        "The input may have reached the phone. Do not send it again; check the screen with `ifa read` first.",
    ))
}

/// Send one request to the phone's daemon (starting it when needed) and
/// return its reply as it came (an envelope, or the raw `ping` reply).
pub async fn request(udid: &str, cmd: &str, args: Value) -> Res<Value> {
    let ep = Endpoint::for_udid(udid);
    let opts = Opts { stamp: crate::build::stamp(), extra: Duration::from_secs(PATIENCE_EXTRA_SECS), spawn: true };
    request_at(&ep, cmd, args, &opts).await
}

/// Send one request and return the reply as it came, or the client's failure,
/// noting it in the event log. `since` is when the caller's work began (its
/// failures' `elapsed_ms`). The CLI and the MCP server both send this way.
pub async fn forward(udid: &str, cmd: &str, args: Value, since: Instant) -> Value {
    let started = Instant::now();
    crate::events::record("request", "started", 0, json!({"udid": udid, "command": cmd}));
    let v = match request(udid, cmd, args).await {
        Ok(v) => v,
        Err(f) => f.to_json(since.elapsed().as_millis() as u64),
    };
    let ok = v.get("ok") == Some(&Value::Bool(true));
    crate::events::record(
        "request",
        if ok { "ok" } else { "error" },
        started.elapsed().as_millis() as u64,
        json!({
            "udid": udid,
            "command": cmd,
            "outcome": v.get("outcome").cloned().unwrap_or(Value::Null),
            "error": v.pointer("/error/code").cloned().unwrap_or(Value::Null),
        }),
    );
    v
}

/// `connect`: probe and save the address, then stop the phone's daemon so
/// the next command connects afresh.
pub async fn connect_wifi(udid: &str, ip: &str) -> Res<crate::reply::Fields> {
    let mut fields = crate::connect::run(udid, ip).await?;
    let stopped = stop(udid).await;
    fields.insert("daemon_stopped".into(), json!(stopped));
    Ok(fields)
}

/// Knobs of one request (tests shorten the extra time).
#[derive(Debug, Clone)]
pub struct Opts {
    pub stamp: String,
    /// `PATIENCE_EXTRA_SECS`, as a duration.
    pub extra: Duration,
    /// Start a daemon when none answers.
    pub spawn: bool,
}

pub async fn request_at(ep: &Endpoint, cmd: &str, args: Value, opts: &Opts) -> Res<Value> {
    let line = request_line(&opts.stamp, cmd, &args);
    for attempt in 1..=BUILD_ATTEMPTS {
        let mut conn = if opts.spawn {
            connect_or_start(ep).await?
        } else {
            connect(ep).await.map_err(|e| unreachable(format!("cannot reach the daemon: {e}")))?
        };
        conn.write_all(line.as_bytes()).await.map_err(|e| unreachable(format!("write: {e}")))?;
        let _ = conn.flush().await;
        let reply = match wait_reply(conn, opts.extra).await {
            Wait::Reply(v) => v,
            Wait::Hung { secs, pid } => {
                kill_stuck(ep, pid);
                return Err(Fail::unknown(
                    crate::codes::DAEMON_TIMEOUT,
                    format!("the daemon did not answer within {secs} s and was stopped"),
                )
                .hint(t(
                    "입력이 이미 폰에 닿았을 수 있습니다. 다시 보내지 말고 `ifa read`로 화면을 확인하세요.",
                    "The input may have gone out. Do not send it again; check the screen with `ifa read`.",
                )));
            }
            Wait::Closed { queued: true } => {
                return Err(unreachable("the daemon closed the connection before running the request"));
            }
            Wait::Closed { queued: false } => return Err(connection_lost()),
        };
        let outdated = reply.get("ok") != Some(&Value::Bool(true))
            && reply.pointer("/error/code").and_then(Value::as_str) == Some(crate::codes::DAEMON_OUTDATED);
        if !outdated {
            return Ok(reply);
        }
        if attempt < BUILD_ATTEMPTS {
            stop_at(ep).await;
        }
    }
    Err(unreachable("the daemon keeps reporting an older build"))
}

/// Open a long-lived request (`view`): send it like any other (starting the
/// daemon, replacing an outdated one), read its reply line, and hand back the
/// connection for what follows the reply.
pub async fn open_stream(udid: &str, cmd: &str, args: Value) -> Res<(Value, BufReader<Conn>)> {
    let ep = Endpoint::for_udid(udid);
    let stamp = crate::build::stamp();
    let line = request_line(&stamp, cmd, &args);
    for attempt in 1..=BUILD_ATTEMPTS {
        let mut conn = connect_or_start(&ep).await?;
        conn.write_all(line.as_bytes()).await.map_err(|e| unreachable(format!("write: {e}")))?;
        let _ = conn.flush().await;
        let mut reader = BufReader::new(conn);
        let mut buf = Vec::new();
        let read = tokio::time::timeout(patience(cmd), reader.read_until(b'\n', &mut buf)).await;
        let reply = match read {
            Err(_) => return Err(unreachable(format!("the daemon did not answer `{cmd}` in time"))),
            Ok(Ok(n)) if n > 0 => match serde_json::from_slice::<Value>(&buf) {
                Ok(v @ Value::Object(_)) => v,
                _ => return Err(connection_lost()),
            },
            Ok(_) => return Err(connection_lost()),
        };
        let outdated = reply.get("ok") != Some(&Value::Bool(true))
            && reply.pointer("/error/code").and_then(Value::as_str) == Some(crate::codes::DAEMON_OUTDATED);
        if !outdated {
            return Ok((reply, reader));
        }
        if attempt < BUILD_ATTEMPTS {
            stop_at(&ep).await;
        }
    }
    Err(unreachable("the daemon keeps reporting an older build"))
}

/// How waiting for a reply ended.
#[derive(Debug)]
enum Wait {
    Reply(Value),
    /// No reply line by the hang deadline: `secs` is that wait as counted from
    /// the running request's start, `pid` the daemon that said it runs it.
    Hung {
        secs: u64,
        pid: Option<u32>,
    },
    /// The connection ended with no reply; `queued`: the daemon said the
    /// request waits for its turn and never said it started, so it never ran.
    Closed {
        queued: bool,
    },
}

/// What one daemon line before the reply says: how long from now the client
/// waits before it counts the daemon as hung, that wait in whole seconds as
/// counted from the running request's start, the daemon's pid, and whether
/// the request is still queued. `None`: the line is the reply.
///
/// `{"started": true, "budget_ms"}`: this request now runs, for at most its
/// budget. `{"queued": true, "running": {"budget_ms", "running_ms"} | null}`:
/// it waits behind the request that has run `running_ms` of its budget (null:
/// the daemon holds the session between requests).
fn status(v: &Value, extra: Duration) -> Option<(Duration, u64, Option<u32>, bool)> {
    if v.get("ok").is_some() {
        return None;
    }
    let pid = v.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok());
    let ms = |o: &Value, k: &str| Duration::from_millis(o.get(k).and_then(Value::as_u64).unwrap_or(0));
    let (budget, ran, queued) = if v.get("started") == Some(&Value::Bool(true)) {
        (ms(v, "budget_ms"), Duration::ZERO, false)
    } else if v.get("queued") == Some(&Value::Bool(true)) {
        match v.get("running") {
            Some(r @ Value::Object(_)) => (ms(r, "budget_ms"), ms(r, "running_ms"), true),
            _ => (Duration::ZERO, Duration::ZERO, true),
        }
    } else {
        return None;
    };
    let total = budget + extra;
    Some((total.saturating_sub(ran), total.as_secs(), pid, queued))
}

/// Read the daemon's lines up to the reply. The hang deadline is the daemon's
/// first line within `extra`, then whatever the latest status line says: the
/// running request's start plus its budget plus `extra`. Time spent queued
/// behind a healthy request never runs it out.
async fn wait_reply(conn: Conn, extra: Duration) -> Wait {
    let mut reader = BufReader::new(conn);
    let mut deadline = tokio::time::Instant::now() + extra;
    let (mut secs, mut pid, mut queued) = (extra.as_secs(), None, false);
    loop {
        let mut buf = Vec::new();
        let line = match tokio::time::timeout_at(deadline, reader.read_until(b'\n', &mut buf)).await {
            Err(_) => return Wait::Hung { secs, pid },
            Ok(Ok(0) | Err(_)) => return Wait::Closed { queued },
            Ok(Ok(_)) => match serde_json::from_slice::<Value>(&buf) {
                Ok(v @ Value::Object(_)) => v,
                _ => return Wait::Closed { queued },
            },
        };
        match status(&line, extra) {
            None => return Wait::Reply(line),
            Some((left, s, p, q)) => {
                deadline = tokio::time::Instant::now() + left;
                (secs, queued) = (s, q);
                pid = p.or(pid);
            }
        }
    }
}

/// One reply line as a JSON object; `None` when the connection ended without
/// one or the line was not a JSON object.
async fn read_reply(conn: Conn) -> Option<Value> {
    let mut reader = BufReader::new(conn);
    let mut buf = Vec::new();
    match reader.read_until(b'\n', &mut buf).await {
        Ok(0) | Err(_) => None,
        Ok(_) => match serde_json::from_slice::<Value>(&buf) {
            Ok(v @ Value::Object(_)) => Some(v),
            _ => None,
        },
    }
}

async fn connect_or_start(ep: &Endpoint) -> Res<Conn> {
    if let Ok(c) = connect(ep).await {
        return Ok(c);
    }
    spawn_daemon(ep).map_err(|e| unreachable(format!("cannot start the daemon: {e}")))?;
    let until = Instant::now() + POLL_FOR;
    loop {
        tokio::time::sleep(POLL_EVERY).await;
        if let Ok(c) = connect(ep).await {
            return Ok(c);
        }
        if Instant::now() >= until {
            return Err(unreachable(format!("the daemon did not come up; see {}", ep.log.display())));
        }
    }
}

/// Start `<this exe> daemon --udid <udid>` detached, output to its log.
fn spawn_daemon(ep: &Endpoint) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    crate::paths::private_dir(&ep.dir)?;
    let log = crate::paths::open_private_append(&ep.log)?;
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.args(["daemon", "--udid", &ep.udid]).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        /// Runs in the forked child just before exec: start a new session so the
        /// daemon has no controlling terminal and is not hung up with the client's.
        /// The result of `setsid` is ignored: should it fail, the daemon still
        /// starts, only in the client's session.
        fn new_session() -> std::io::Result<()> {
            // SAFETY: setsid takes no arguments and touches no memory of ours.
            unsafe { libc::setsid() };
            Ok(())
        }
        // SAFETY: `new_session` only calls setsid, which is async-signal-safe.
        unsafe { cmd.pre_exec(new_session) };
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;
    // Reap it when it ends, so a long-lived client (MCP) leaves no zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Ask the phone's daemon to exit. `true` when one was running.
pub async fn stop(udid: &str) -> bool {
    stop_at(&Endpoint::for_udid(udid)).await
}

pub async fn stop_at(ep: &Endpoint) -> bool {
    stop_with(ep, crate::registry::budget("shutdown")).await
}

pub async fn stop_with(ep: &Endpoint, wait: Duration) -> bool {
    let Ok(mut conn) = connect(ep).await else { return false };
    let line = request_line(&crate::build::stamp(), "shutdown", &Value::Null);
    let sent = conn.write_all(line.as_bytes()).await.is_ok();
    let replied = sent && matches!(tokio::time::timeout(wait, read_reply(conn)).await, Ok(Some(_)));
    if !replied {
        kill_stuck(ep, None);
        return true;
    }
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if connect(ep).await.is_err() {
            break;
        }
        tokio::time::sleep(POLL_EVERY).await;
    }
    true
}

/// Kill the daemon found hung (`hung`: its pid as it told the client; else the
/// one the pid file names), only when that pid is this same program run as
/// this phone's daemon; then remove the socket and pid files, unless the pid
/// file now names another live daemon (one started after the hang was found).
pub fn kill_stuck(ep: &Endpoint, hung: Option<u32>) {
    let named = std::fs::read_to_string(&ep.pid).ok().and_then(|s| s.trim().parse::<u32>().ok());
    let (kill, remove) = stop_plan(hung, named, |p| is_our_daemon(p, &ep.udid));
    if let Some(pid) = kill {
        kill_pid(pid);
    }
    if remove {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&ep.sock);
        let _ = std::fs::remove_file(&ep.pid);
    }
}

/// Which pid to kill and whether to remove the files, from the hung daemon's
/// pid, the pid file's pid and a test for "this phone's daemon".
fn stop_plan(hung: Option<u32>, named: Option<u32>, is_daemon: impl Fn(u32) -> bool) -> (Option<u32>, bool) {
    let newer = matches!((hung, named), (Some(h), Some(n)) if n != h && n > 1 && is_daemon(n));
    let kill = hung.or(named).filter(|p| *p > 1 && is_daemon(*p));
    (kill, !newer)
}

fn is_our_daemon(pid: u32, udid: &str) -> bool {
    let Some((program, args)) = process_command(pid) else { return false };
    let ours = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let theirs = Path::new(&program).file_name().map(|n| n.to_string_lossy().to_lowercase());
    match (ours, theirs) {
        (Some(a), Some(b)) if a == b => {}
        _ => return false,
    }
    // The arguments after the program.
    let rest = args
        .strip_prefix(program.as_str())
        .unwrap_or_else(|| args.split_once(char::is_whitespace).map_or("", |(_, r)| r));
    daemon_args_match(rest, udid)
}

/// The executable path and the whole command line of a process.
#[cfg(unix)]
fn process_command(pid: u32) -> Option<(String, String)> {
    let ps = |field: &str| -> Option<String> {
        let out = std::process::Command::new("ps").args(["-o", field, "-p", &pid.to_string()]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    Some((ps("comm=")?, ps("args=")?))
}

#[cfg(windows)]
fn process_command(pid: u32) -> Option<(String, String)> {
    let script = format!(
        "$p = Get-CimInstance Win32_Process -Filter \"ProcessId = {pid}\"; if ($p) {{ $p.ExecutablePath; $p.CommandLine }}"
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let exe = lines.next()?.to_string();
    let cmdline = lines.next()?.to_string();
    // The command line starts with the program, maybe quoted.
    let rest = if let Some(r) = cmdline.strip_prefix('"') {
        r.split_once('"').map_or("", |(_, rest)| rest).to_string()
    } else {
        cmdline.split_once(char::is_whitespace).map_or(String::new(), |(_, r)| r.to_string())
    };
    Some((exe.clone(), format!("{exe} {rest}")))
}

#[cfg(unix)]
fn kill_pid(pid: u32) {
    // SAFETY: plain kill(2) on a pid we checked.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn kill_pid(pid: u32) {
    let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
}

/// Whether the words after the program are exactly `daemon` once and
/// `--udid <udid>` (or `--udid=<udid>`) once, optionally with `--human` /
/// `--json`, in any order, and nothing else.
pub fn daemon_args_match(rest: &str, udid: &str) -> bool {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let (mut daemon, mut udids) = (0, 0);
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            "daemon" => daemon += 1,
            "--human" | "--json" => {}
            "--udid" => {
                if words.get(i + 1) != Some(&udid) {
                    return false;
                }
                udids += 1;
                i += 1;
            }
            w => match w.strip_prefix("--udid=") {
                Some(u) if u == udid => udids += 1,
                _ => return false,
            },
        }
        i += 1;
    }
    daemon == 1 && udids == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_rule_argument_shapes() {
        let ok = [" daemon --udid 0000-AB", " --udid 0000-AB daemon", " --human daemon --udid=0000-AB"];
        for a in ok {
            assert!(daemon_args_match(a, "0000-AB"), "{a}");
        }
        let bad = [
            " daemon --udid 0000-CD",
            " read --udid 0000-AB",
            " --udid 0000-AB type daemon",
            " daemon daemon --udid 0000-AB",
            " daemon",
        ];
        for a in bad {
            assert!(!daemon_args_match(a, "0000-AB"), "{a}");
        }
    }

    // Real case: the lines a daemon writes before its reply while a 900 s
    // `script` holds the phone and a `read` waits behind it.
    #[test]
    fn hang_counts_from_the_running_request_start_plus_its_budget_plus_100() {
        let extra = Duration::from_secs(PATIENCE_EXTRA_SECS);
        let s = |v: Value| status(&v, extra);
        let queued = json!({"queued": true, "running": {"budget_ms": 900_000, "running_ms": 240_000}, "pid": 42});
        assert_eq!(s(queued), Some((Duration::from_secs(760), 1000, Some(42), true)));
        assert_eq!(
            s(json!({"started": true, "budget_ms": 90_000, "pid": 42})),
            Some((Duration::from_secs(190), 190, Some(42), false))
        );
        assert_eq!(s(json!({"queued": true, "running": null})), Some((extra, 100, None, true)));
        let overdue = json!({"queued": true, "running": {"budget_ms": 90_000, "running_ms": 200_000}});
        assert_eq!(s(overdue), Some((Duration::ZERO, 190, None, true)));
        assert_eq!(s(json!({"ok": true, "outcome": "done"})), None);
        assert_eq!(s(json!({"ok": true, "build": "b", "pid": 42})), None, "a ping reply");
        // `view` still waits for its reply line from its send.
        assert_eq!(patience("view").as_secs(), 190);
    }

    // Real case: a client finds the daemon it waited on hung while `ifa stop`
    // plus the next command already started a new one for the same phone.
    #[test]
    fn only_the_daemon_found_hung_is_stopped() {
        let daemons = |p: u32| p == 10 || p == 20;
        assert_eq!(stop_plan(Some(10), Some(10), daemons), (Some(10), true), "the hung one");
        assert_eq!(stop_plan(Some(10), Some(20), daemons), (Some(10), false), "a newer daemon keeps its files");
        assert_eq!(stop_plan(Some(10), Some(30), daemons), (Some(10), true), "stale pid file of no daemon");
        assert_eq!(stop_plan(Some(10), None, daemons), (Some(10), true));
        assert_eq!(stop_plan(None, Some(30), daemons), (None, true), "an unrelated process is never killed");
        assert_eq!(stop_plan(None, Some(20), daemons), (Some(20), true), "no word from the daemon: the pid file");
        assert_eq!(stop_plan(Some(1), Some(1), |_| true), (None, true));
    }

    fn short_dir() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("iphc").tempdir_in("/tmp").unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn silent_daemon_is_timed_out_and_an_unrelated_pid_survives() {
        let dir = short_dir();
        let ep = Endpoint::in_dir(dir.path(), "FAKE");
        let listener = tokio::net::UnixListener::bind(&ep.sock).unwrap();
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        std::fs::write(&ep.pid, other.id().to_string()).unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(s);
        });
        let opts = Opts { stamp: "s".into(), extra: Duration::from_secs(1), spawn: false };
        let e = request_at(&ep, "read", json!({}), &opts).await.unwrap_err();
        assert_eq!(e.code, "daemon_timeout");
        assert_eq!(e.outcome, crate::reply::Outcome::Unknown);
        assert_eq!(e.message, "the daemon did not answer within 1 s and was stopped");
        assert!(other.try_wait().unwrap().is_none(), "an unrelated process was killed");
        assert!(!ep.pid.exists());
        let _ = other.kill();
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn closed_without_reply_is_connection_lost_and_not_resent() {
        let dir = short_dir();
        let ep = Endpoint::in_dir(dir.path(), "FAKE");
        let listener = tokio::net::UnixListener::bind(&ep.sock).unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(s);
            let mut line = String::new();
            r.read_line(&mut line).await.unwrap();
            drop(r);
            let again = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
            (line, again.is_ok())
        });
        let opts = Opts { stamp: "s".into(), extra: Duration::from_secs(5), spawn: false };
        let e = request_at(&ep, "type", json!({"text": "x"}), &opts).await.unwrap_err();
        assert_eq!(e.code, "daemon_connection_lost");
        assert_eq!(e.message, "the daemon closed the connection before answering");
        let (line, second) = server.await.unwrap();
        assert!(line.contains("\"type\""));
        assert!(!second, "the request was sent twice");
    }

    /// A daemon that writes `before` after the request line, then closes.
    #[cfg(unix)]
    async fn closes_after(before: Vec<&'static str>) -> (Fail, usize) {
        let dir = short_dir();
        let ep = Endpoint::in_dir(dir.path(), "FAKE");
        let listener = tokio::net::UnixListener::bind(&ep.sock).unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(s);
            let mut line = String::new();
            r.read_line(&mut line).await.unwrap();
            for l in before {
                r.get_mut().write_all(format!("{l}\n").as_bytes()).await.unwrap();
            }
            // Anything more on this connection would be a second request line.
            let mut more = String::new();
            let _ = tokio::time::timeout(Duration::from_millis(100), r.read_line(&mut more)).await;
            drop(r);
            let again = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
            usize::from(line.contains("\"type\"")) + usize::from(!more.is_empty()) + usize::from(again.is_ok())
        });
        let opts = Opts { stamp: "s".into(), extra: Duration::from_secs(5), spawn: false };
        let e = request_at(&ep, "type", json!({"text": "x"}), &opts).await.unwrap_err();
        (e, server.await.unwrap())
    }

    // Real case: `ifa type` queued behind a script when `ifa stop` (queued
    // ahead of it) ends the daemon, or the daemon dies mid-run.
    #[cfg(unix)]
    #[tokio::test]
    async fn closed_while_queued_is_not_sent_and_after_start_is_unknown() {
        let queued = r#"{"queued":true,"running":{"budget_ms":900000,"running_ms":5},"pid":7}"#;
        let started = r#"{"started":true,"budget_ms":90000,"pid":7}"#;
        let (e, writes) = closes_after(vec![queued]).await;
        assert_eq!((e.code.as_str(), e.outcome), ("daemon_unreachable", crate::reply::Outcome::NotSent));
        assert_eq!(e.message, "the daemon closed the connection before running the request");
        assert_eq!(writes, 1, "the request line was written once");
        let (e, writes) = closes_after(vec![queued, started]).await;
        assert_eq!((e.code.as_str(), e.outcome), ("daemon_connection_lost", crate::reply::Outcome::Unknown));
        assert_eq!(writes, 1, "the request line was written once");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn outdated_three_times_gives_up() {
        let dir = short_dir();
        let ep = Endpoint::in_dir(dir.path(), "FAKE");
        let listener = tokio::net::UnixListener::bind(&ep.sock).unwrap();
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            loop {
                let Ok(Ok((s, _))) = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await else {
                    break;
                };
                let mut r = BufReader::new(s);
                let mut line = String::new();
                let _ = r.read_line(&mut line).await;
                if line.trim().is_empty() {
                    continue;
                }
                let v: Value = serde_json::from_str(&line).unwrap();
                let cmd = v["cmd"].as_str().unwrap().to_string();
                let reply = if cmd == "shutdown" {
                    json!({"ok": true})
                } else {
                    Fail::not_sent("daemon_outdated", "the daemon runs an older build").to_json(0)
                };
                let mut s = r.into_inner();
                s.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                seen.push(cmd);
            }
            seen
        });
        let opts = Opts { stamp: "s".into(), extra: Duration::from_secs(5), spawn: false };
        let e = request_at(&ep, "read", json!({}), &opts).await.unwrap_err();
        assert_eq!(e.code, "daemon_unreachable");
        assert_eq!(e.message, "the daemon keeps reporting an older build");
        let seen = server.await.unwrap();
        assert_eq!(seen.iter().filter(|c| *c == "read").count(), 3);
    }
}
