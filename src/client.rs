//! The client side of the daemon: find the phone's daemon or start one, send
//! one request line, read the daemon's status lines and then one reply line.
//! A request is never sent twice,
//! except after `daemon_outdated`, which the daemon answers before any work.
//! A client waits for its reply with no time limit of its own: only the
//! daemon decides it is hung (its watchdog), and a client never signals a
//! daemon. Another process's socket and pid files are removed only while
//! holding the phone's ownership lock.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::i18n::t;
use crate::reply::{Fail, Res};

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
    /// The ownership lock: the daemon holds it for its whole life.
    pub lock: PathBuf,
}

impl Endpoint {
    pub fn for_udid(udid: &str) -> Endpoint {
        Endpoint::in_dir(&crate::paths::state_dir(), udid)
    }

    /// The files are named by the UDID's path key (any spelling of one UDID
    /// gives the same ones); `udid` keeps the spelling given.
    pub fn in_dir(dir: &Path, udid: &str) -> Endpoint {
        let key = crate::paths::udid_key(udid);
        let sock =
            if cfg!(windows) { PathBuf::from(format!(r"\\.\pipe\ifa-{key}")) } else { dir.join(format!("{key}.sock")) };
        Endpoint {
            udid: udid.to_string(),
            dir: dir.to_path_buf(),
            sock,
            pid: dir.join(format!("{key}.pid")),
            log: dir.join(format!("{key}.log")),
            lock: dir.join(format!("{key}.lock")),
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
    let opts = Opts { stamp: crate::build::stamp(), spawn: true };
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
    fields.insert("daemon_stopped".into(), json!(stopped == Stop::Stopped));
    Ok(fields)
}

/// Knobs of one request.
#[derive(Debug, Clone)]
pub struct Opts {
    pub stamp: String,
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
        let reply = match wait_reply(&mut BufReader::new(conn)).await {
            Wait::Reply(v) => v,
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
        let reply = match wait_reply(&mut reader).await {
            Wait::Reply(v) => v,
            Wait::Closed { queued: true } => {
                return Err(unreachable("the daemon closed the connection before running the request"));
            }
            Wait::Closed { queued: false } => return Err(connection_lost()),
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
    /// The connection ended with no reply; `queued`: the daemon said the
    /// request waits for its turn and never said it started, so it never ran.
    Closed {
        queued: bool,
    },
}

/// Read the daemon's lines up to the reply, however long that takes. A line
/// with no `ok` key that says `queued` or `started` is a status line (only
/// whether the request still waits matters here); any other line is the
/// reply. The daemon's watchdog answers a hung request itself.
async fn wait_reply(reader: &mut BufReader<Conn>) -> Wait {
    let mut queued = false;
    loop {
        let mut buf = Vec::new();
        let line = match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return Wait::Closed { queued },
            Ok(_) => match serde_json::from_slice::<Value>(&buf) {
                Ok(v @ Value::Object(_)) => v,
                _ => return Wait::Closed { queued },
            },
        };
        if line.get("ok").is_some() {
            return Wait::Reply(line);
        }
        if line.get("started") == Some(&Value::Bool(true)) {
            queued = false;
        } else if line.get("queued") == Some(&Value::Bool(true)) {
            queued = true;
        } else {
            return Wait::Reply(line);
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
    crate::paths::create_dir_synced(&ep.dir)?;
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

/// What `ifa stop` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// Nobody owns the phone and no daemon files were there.
    NotRunning,
    /// The daemon exited, or it gave no answer and nobody owns the phone (its
    /// stale files were removed).
    Stopped,
    /// It gave no answer, or did not let go after its answer, and ownership
    /// could not be ruled out: nothing was removed.
    StillRunning,
}

/// Ask the phone's daemon to exit.
pub async fn stop(udid: &str) -> Stop {
    stop_at(&Endpoint::for_udid(udid)).await
}

pub async fn stop_at(ep: &Endpoint) -> Stop {
    stop_with(ep, crate::registry::budget("shutdown")).await
}

/// Send `shutdown` and wait up to `wait` for its reply. With a reply, wait up
/// to 5 s for the daemon to let go of the phone (its endpoint stops answering
/// and its lock is free), so a replacement can start, and count it stopped
/// only when [`clear_stale`] finds its files gone. Anything else (no
/// connection, a failed write, no reply in time, a line that is not a reply)
/// never kills: it goes to [`clear_stale`].
pub async fn stop_with(ep: &Endpoint, wait: Duration) -> Stop {
    if !shutdown_replied(ep, wait).await {
        return clear_stale(ep);
    }
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if connect(ep).await.is_err() && owner_gone(ep) {
            return match clear_stale(ep) {
                Stop::StillRunning => Stop::StillRunning,
                Stop::Stopped | Stop::NotRunning => Stop::Stopped,
            };
        }
        if Instant::now() >= until {
            return Stop::StillRunning;
        }
        tokio::time::sleep(POLL_EVERY).await;
    }
}

/// Whether the daemon answered `shutdown` within `wait`.
async fn shutdown_replied(ep: &Endpoint, wait: Duration) -> bool {
    let Ok(mut conn) = connect(ep).await else { return false };
    let line = request_line(&crate::build::stamp(), "shutdown", &Value::Null);
    if conn.write_all(line.as_bytes()).await.is_err() {
        return false;
    }
    // A refusal (an unreleased build that kept its script recording in
    // memory) is no stop either.
    let reply = tokio::time::timeout(wait, read_reply(conn)).await.ok().flatten();
    reply.is_some_and(|r| r.get("ok") == Some(&Value::Bool(true)))
}

/// Take the phone's ownership lock if it is free: `None` when another
/// process holds it. Created 0600; the file itself is never removed.
pub fn own(ep: &Endpoint) -> std::io::Result<Option<std::fs::File>> {
    let f = crate::paths::private_options().create(true).truncate(false).write(true).open(&ep.lock)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Whether nobody owns the phone now: the lock is free and the pid file names
/// no possibly-live daemon of this phone (an older build that takes no lock).
fn owner_gone(ep: &Endpoint) -> bool {
    matches!(own(ep), Ok(Some(_))) && !older_daemon_alive(ep)
}

/// Remove the phone's stale socket and pid files, only while holding its
/// lock and only when the pid file names no possibly-live daemon of this
/// phone.
/// [`Stop::Stopped`]: nobody owned the phone and its files are gone;
/// [`Stop::NotRunning`]: nobody owned it and there were none;
/// [`Stop::StillRunning`]: the lock is held or cannot be checked, a
/// possibly-live daemon is named, a removal failed, or the state folder
/// cannot be read.
pub fn clear_stale(ep: &Endpoint) -> Stop {
    match std::fs::read_dir(&ep.dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Stop::NotRunning,
        Err(_) => return Stop::StillRunning,
        Ok(_) => {}
    }
    let Ok(Some(_lock)) = own(ep) else { return Stop::StillRunning };
    if older_daemon_alive(ep) {
        return Stop::StillRunning;
    }
    let files: Vec<&PathBuf> = [cfg!(unix).then_some(&ep.sock), Some(&ep.pid)]
        .into_iter()
        .flatten()
        .filter(|p| std::fs::symlink_metadata(p).is_ok())
        .collect();
    if files.is_empty() {
        return Stop::NotRunning;
    }
    for p in &files {
        match std::fs::remove_file(p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Stop::StillRunning,
        }
    }
    if files.iter().any(|p| std::fs::symlink_metadata(p).is_ok()) { Stop::StillRunning } else { Stop::Stopped }
}

/// Whether the pid file names a live process other than this one that may be
/// this phone's daemon (one that does not take the lock: an older build). A
/// pid file that cannot be read, or a process that cannot be checked, may
/// name one (fail closed).
pub fn older_daemon_alive(ep: &Endpoint) -> bool {
    let text = match std::fs::read_to_string(&ep.pid) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let named = text.trim().parse::<u32>().ok();
    named.is_some_and(|p| p > 1 && p != std::process::id() && may_be_our_daemon(p, &ep.udid))
}

/// What a look at a process found.
enum Probe {
    /// No such process.
    Gone,
    /// It exists, but its command line could not be read.
    Unknown,
    /// Its executable path and whole command line.
    Found(String, String),
}

fn may_be_our_daemon(pid: u32, udid: &str) -> bool {
    let (program, args) = match process_command(pid) {
        Probe::Gone => return false,
        Probe::Unknown => return true,
        Probe::Found(program, args) => (program, args),
    };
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

/// Whether a process exists (a signal-0 probe sends nothing; one of another
/// user exists too).
#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let Ok(p) = i32::try_from(pid) else { return false };
    // SAFETY: signal 0 only checks that the process exists; nothing is sent.
    let r = unsafe { libc::kill(p, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// The executable path and the whole command line of a process.
#[cfg(unix)]
fn process_command(pid: u32) -> Probe {
    if !process_exists(pid) {
        return Probe::Gone;
    }
    let ps = |field: &str| -> Option<String> {
        let out = std::process::Command::new("/bin/ps").args(["-o", field, "-p", &pid.to_string()]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    match (ps("comm="), ps("args=")) {
        (Some(program), Some(args)) => Probe::Found(program, args),
        _ if process_exists(pid) => Probe::Unknown,
        _ => Probe::Gone,
    }
}

#[cfg(windows)]
fn process_command(pid: u32) -> Probe {
    match windows_command(pid) {
        Some(Some((exe, args))) => Probe::Found(exe, args),
        Some(None) => Probe::Gone,
        None => Probe::Unknown,
    }
}

/// `None`: the lookup failed; `Some(None)`: no such process.
#[cfg(windows)]
fn windows_command(pid: u32) -> Option<Option<(String, String)>> {
    let script = format!(
        "$p = Get-CimInstance Win32_Process -Filter \"ProcessId = {pid}\"; if ($p) {{ $p.ExecutablePath; $p.CommandLine }}"
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(exe) = lines.next().map(str::to_string) else { return Some(None) };
    let cmdline = lines.next()?.to_string();
    // The command line starts with the program, maybe quoted.
    let rest = if let Some(r) = cmdline.strip_prefix('"') {
        r.split_once('"').map_or("", |(_, rest)| rest).to_string()
    } else {
        cmdline.split_once(char::is_whitespace).map_or(String::new(), |(_, r)| r.to_string())
    };
    Some(Some((exe.clone(), format!("{exe} {rest}"))))
}

/// Whether the words after the program may be this phone's daemon: `daemon`
/// is among them, and its `--udid <u>` / `--udid=<u>` values name this phone
/// (which value won cannot be told from here) or leave its phone open. A
/// daemon with no `--udid`, or with any empty value (typed empty, or dropped
/// by `ps` so the next word is a flag, `daemon` or nothing), may have chosen
/// its phone by `IFA_UDID` or the config: fail closed. The UDID matches in
/// any ASCII case (one daemon per phone, whatever spelling started it).
pub fn daemon_args_match(rest: &str, udid: &str) -> bool {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let values: Vec<Option<&str>> = words
        .iter()
        .enumerate()
        .filter_map(|(i, w)| match *w {
            "--udid" => Some(words.get(i + 1).copied()),
            w => w.strip_prefix("--udid=").map(Some),
        })
        .map(|u| u.filter(|u| !u.is_empty() && *u != "daemon" && !u.starts_with('-')))
        .collect();
    words.contains(&"daemon")
        && (values.is_empty() || values.iter().any(|u| u.is_none_or(|u| u.eq_ignore_ascii_case(udid))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_rule_argument_shapes() {
        let ok = [
            " daemon --udid 0000-AB",
            " --udid 0000-AB daemon",
            " --human daemon --udid=0000-AB",
            " daemon --udid 0000-ab",
            " daemon --udid=0000-aB",
            " daemon",
            " daemon --udid=",
            " daemon --udid",
            " --udid daemon --json",
            " daemon --udid --json",
            " daemon --",
            " daemon daemon --udid 0000-AB",
            " --udid 0000-AB type daemon",
            " --udid 0000-CD daemon --udid 0000-AB",
            " daemon --udid 0000-AB --udid 0000-CD",
            " --udid 0000-CD daemon --udid=",
            " --udid 0000-CD daemon --udid",
            " --udid= daemon --udid 0000-CD",
            " --udid 0000-CD daemon --udid --json",
        ];
        for a in ok {
            assert!(daemon_args_match(a, "0000-AB"), "{a}");
        }
        let bad = [
            " daemon --udid 0000-CD",
            " read --udid 0000-AB",
            " --udid=0000-CD daemon",
            " daemon --udid 0000-CD --udid=0000-EF",
            "",
        ];
        for a in bad {
            assert!(!daemon_args_match(a, "0000-AB"), "{a}");
        }
    }

    fn short_dir() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("iphc").tempdir_in("/tmp").unwrap()
    }

    // Real case: a pid file that cannot be read may name a live daemon, so
    // stop keeps the phone's files.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_pid_file_keeps_the_files() {
        let dir = short_dir();
        let ep = Endpoint::in_dir(dir.path(), "FAKE");
        std::fs::create_dir(&ep.pid).unwrap();
        std::fs::write(&ep.sock, b"").unwrap();
        assert!(older_daemon_alive(&ep));
        assert_eq!(clear_stale(&ep), Stop::StillRunning);
        assert!(ep.pid.exists() && ep.sock.exists());
    }

    // Real case: a daemon that says nothing for longer than the old patience
    // (for example frozen, then resumed): the client waits, signals nothing
    // and removes no file.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_silent_daemon_is_waited_for_and_never_stopped() {
        let dir = short_dir();
        let ep = Endpoint::in_dir(dir.path(), "FAKE");
        let listener = tokio::net::UnixListener::bind(&ep.sock).unwrap();
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        std::fs::write(&ep.pid, other.id().to_string()).unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(s);
            let mut line = String::new();
            r.read_line(&mut line).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            r.get_mut().write_all(b"{\"ok\":true,\"outcome\":\"done\",\"elapsed_ms\":1}\n").await.unwrap();
        });
        let opts = Opts { stamp: "s".into(), spawn: false };
        let sent = Instant::now();
        let v = request_at(&ep, "read", json!({}), &opts).await.unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert!(sent.elapsed() >= Duration::from_millis(1900));
        assert!(other.try_wait().unwrap().is_none(), "an unrelated process was killed");
        assert!(ep.pid.exists() && ep.sock.exists(), "the daemon's files were removed");
        let _ = other.kill();
        server.await.unwrap();
    }

    // Real case: `ifa stop` finds a daemon that takes `shutdown` but never
    // answers. Nobody holds the lock: its stale files go and it counts as
    // stopped. A daemon holds the lock: nothing is removed.
    #[cfg(unix)]
    #[tokio::test]
    async fn stop_without_answer_removes_files_only_when_nobody_owns_the_phone() {
        let dir = short_dir();
        let ep = Endpoint::in_dir(dir.path(), "FAKE");
        let listener = tokio::net::UnixListener::bind(&ep.sock).unwrap();
        std::fs::write(&ep.pid, "1").unwrap();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = listener.accept().await {
                held.push(s);
            }
        });
        let owner = own(&ep).unwrap().expect("the lock is free");
        assert_eq!(stop_with(&ep, Duration::from_millis(200)).await, Stop::StillRunning);
        assert!(ep.sock.exists() && ep.pid.exists(), "an owned phone's files were removed");
        drop(owner);
        assert_eq!(stop_with(&ep, Duration::from_millis(200)).await, Stop::Stopped);
        assert!(!ep.sock.exists() && !ep.pid.exists(), "the stale files stayed");
        assert_eq!(stop_with(&ep, Duration::from_millis(200)).await, Stop::NotRunning);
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
        let opts = Opts { stamp: "s".into(), spawn: false };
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
        let opts = Opts { stamp: "s".into(), spawn: false };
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
        let opts = Opts { stamp: "s".into(), spawn: false };
        let e = request_at(&ep, "read", json!({}), &opts).await.unwrap_err();
        assert_eq!(e.code, "daemon_unreachable");
        assert_eq!(e.message, "the daemon keeps reporting an older build");
        let seen = server.await.unwrap();
        assert_eq!(seen.iter().filter(|c| *c == "read").count(), 3);
    }
}
