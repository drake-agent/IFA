# Resident daemon and IPC

Every phone command goes through one long-lived process per phone, the **daemon** (`ifa daemon`, hidden subcommand).
Between calls it holds open the tunnel, the input session and the accessibility subscription, so a call after the
first one does not pay for connecting. The CLI (`cli.md`) and the MCP server (`mcp.md`) are both clients of it.

## 1. One daemon per phone

- A daemon serves exactly one UDID. Several daemons for different phones may run at once on one computer.
- The daemon's files are named by the phone's **key**: the UDID in ASCII lowercase (section 7.1). Every spelling of
  one UDID finds the same daemon; the phone itself is reached with the UDID as given.
- A daemon owns its phone through the **ownership lock** (section 7.1), an exclusive OS lock on
  `<state dir>/<key>.lock` that it takes before it binds the endpoint or writes the pid file and holds until the
  process ends. A second daemon for the same UDID (in any case) refuses to start: when the lock stays taken for 0.5 s,
  or a daemon of an older build answers on the endpoint or may own the phone by the stale-file check's rule (7.1,
  rule 3: at the key's paths, or under any other spelling of the UDID whose files the state dir holds), it exits 1 with
  `ifa daemon: a daemon for <udid> is already running` on stderr. So two daemons started in the same instant never
  both bind; Windows also refuses the second by the pipe's first-instance rule.
- Start order: set up logging (`IFA_LOG`), ensure the state dir (0700), take the ownership lock, refuse if an older
  daemon still owns the phone, load the config (`config-env.md` §1; a bad config ends the daemon with exit 1 before it
  binds), bind the endpoint, write the pid file, start the watchdog (section 6), log
  `daemon for <udid> listening, build <stamp>`. Effective idle limit = `max(idle_exit_secs, 30)` s.
- The daemon does **not** contact the phone at start. It connects on the first command that needs the phone, so a
  daemon for a UDID that is not connected starts fine and answers commands that need no phone (for example a batch
  refused at validation, a script that sends nothing).

## 2. Transport and endpoint

| OS | Endpoint | Notes |
|---|---|---|
| macOS (Unix) | Unix stream socket at `<state dir>/<key>.sock` | Any stale file at the path is removed before binding, with the ownership lock held. Mode 0600. The state dir is 0700. |
| Windows | Named pipe `\\.\pipe\ifa-<key>` | Created as first instance only; remote clients rejected. A client that gets "pipe busy" retries every 20 ms, up to 100 times, then fails with `the daemon's pipe stayed busy`. |

Unix socket paths are limited to about 104 bytes on macOS; a long `IFA_STATE_DIR` makes binding fail (tests use short
dirs under `/tmp`).

`<key>` is the UDID in ASCII lowercase (section 7.1). Also at start the daemon writes its pid as decimal text to
`<state dir>/<key>.pid` (for people and tools; no client
signals the pid it names).

## 3. How the CLI finds or starts the daemon

For each request:

1. Connect to the endpoint. On success go to step 4.
2. Otherwise start one: ensure the state dir exists (0700); open `<state dir>/<key>.log` for append (created 0600);
   spawn the same executable (`current exe`) with arguments `daemon --udid <udid>`, stdin from null, stdout and stderr
   both appended to that log, detached from the terminal (macOS: a new session; Windows: detached, new process group,
   no console window, and the CLI's own std handles must not be inherited so a caller reading the CLI through a pipe
   is not held open by the daemon). The child inherits the CLI's environment and working directory.
   A spawn failure → `daemon_unreachable`, message `cannot start the daemon: <OS error>`.
3. Poll the endpoint every 40 ms for up to 8 s. If it never answers → `daemon_unreachable`, message
   `the daemon did not come up; see <log path>` (exact form).
4. Send the request (section 4). A write failure → `daemon_unreachable`, message `write: <OS error>`.
5. Read the daemon's status lines, then one reply line (section 4), with **no time limit of its own**: however long
   the request waits for its turn or runs, and even while the daemon is frozen (for example SIGSTOP), the client
   waits. Only the daemon decides it is hung (section 6); a client never signals a daemon and never removes its files
   because time ran out.

All `daemon_unreachable` results are `not_sent` (exit 1).

### 3.1 Build check and replacement

Each request carries the client's **build stamp**: `<crate version>-<size of the executable in bytes>-<its mtime in
Unix seconds>`, or `<crate version>-unknown` when the executable cannot be inspected. A daemon compares it with its own
stamp; on a mismatch it does nothing and replies `daemon_outdated` (`not_sent`, message
`the daemon runs an older build`). The client then stops that daemon (section 7), starts a new one and sends the same
request again. At most 3 attempts in all; then `daemon_unreachable`, message
`the daemon keeps reporting an older build`. `ping` and `shutdown` skip the build check.

So after `ifa` is rebuilt or reinstalled, the next call transparently replaces the old daemon. Anything held in the old
daemon (syslog capture buffer, a recording) ends with it, with the reason
`the daemon was stopped (ifa stop, or replaced by a newer build)`.

## 4. Wire contract

One connection carries **one request line, the daemon's status lines and one reply line**, then both sides close.
Lines are UTF-8 JSON objects terminated by `\n` (the JSON itself contains no raw newline). The one exception is `view`
(`view.md` §4): after its reply line the daemon keeps writing records on the same connection until the view ends.

Status lines come only for a request that takes the session (every row below marked "its result", plus `status` and
the debug commands; not `ping`, `shutdown`, `view` or a refused request). A status line has no `ok` key:

- `{"queued": true, "running": {"budget_ms": <int>, "running_ms": <int>} | null, "pid": <int>}`: the request waits for
  its turn behind the request that has run `running_ms` of its `budget_ms` (`null`: the session is between two
  holders). Housekeeping (section 8) counts as a holder with the default budget, `shutdown` with its own.
  Written when the request starts waiting and again each time another request takes the session.
- `{"started": true, "budget_ms": <int>, "pid": <int>}`: the request now runs, for at most its budget. Written before
  any work; when it cannot be written (the client is gone), the request does not run.

`pid` is the daemon's process id.

Request:

```
{"build": "<stamp>", "cmd": "<command name>", "args": <JSON value>}
```

`args` may be missing (treated as `null`). Arguments of each command: section 5.

Reply: a result envelope as in `cli.md` §4.1, except `ping`.

| Received | Reply |
|---|---|
| empty or whitespace-only line, or EOF | connection closed, no reply |
| a line that is not a valid request | `invalid_argument`, message `bad request: <parser error>` |
| `ping` | `{"ok": true, "build": <daemon stamp>, "pid": <int>, "udid": <str>}` (no envelope); answered at once even while another command runs |
| `shutdown` | waits for the command in flight, replies `{"ok": true}`, then exits 0 (section 7) |
| any other name with a different build | `daemon_outdated` (3.1) |
| `status` | session state: `udid`, `connection`, `tunnel` (bool), `accessibility` (bool: subscription open), `input_session` (bool), `connects` (int), `ax_restarts` (int), `capture` (syslog state), `recording` (recording state or null), `views` (int: open live views, `view.md`), `pid`, `build` |
| `debug_drop_tunnel` | only when the daemon's env has `IFA_DEBUG=1`: closes the tunnel under the open connections (as a pulled cable would) and replies `{closed: bool}`; otherwise it is an unknown command |
| `debug_media_status` | only with `IFA_DEBUG=1`: asks the phone about its media streams on a new connection and replies `{status: <text>}`; otherwise unknown |
| a command of the registry (section 5) | its result |
| anything else | `invalid_argument`, message ``unknown command `<name>` `` |

A request that waited for its turn and the reply both refresh the daemon's "last request" clock (section 8).

## 5. Commands and their request arguments

Absent CLI options are sent as JSON `null`. The CLI builds these; MCP builds the same shapes (`mcp.md`).

| `cmd` | `args` |
|---|---|
| `read` | `{app, all, full, raw: bool, max_age_ms: int|null}` |
| `find` | `{selector: str, all: bool}` |
| `tap` | `{target: str, long_ms: int|null, double: bool, no_wait: bool}` |
| `swipe` | `{direction: str}` or `{from: [x, y], to: [x, y]}` (numbers), plus `duration_ms` when given, and `drag: bool` |
| `pinch` | `{direction, scale, rotate, at, duration_ms}` (each may be null) |
| `scroll` | `{direction: str, until: str|null, max: int|null}` |
| `type` | `{text: str, clear: bool, submit: bool}` |
| `key` | `{key: str}` |
| `button` | `{button: str}` |
| `launch` | `{app: str, restart: bool, arguments: [str], environment: {str: str}}` |
| `apps` | `null` |
| `screenshot` | `{path: <absolute path>}` |
| `record` | `{action: str, path: <absolute path>|null, display: int|null}` |
| `view` | `{display: int|null}`; the reply is followed by records (`view.md` §4) |
| `dnd` | `{action: str}` |
| `syslog` | `{action, process: [str]|null, app: [str]|null, pid, level, output: <absolute path>|null, max_mb, buffer_entries, buffer_mb, after, grep, max}` (empty lists are sent as null) |
| `doctor` | `{no_touch_test: bool, fix_wifi: bool}` (`setup` sends `{fix_wifi}` only) |
| `ready` | `null` |
| `batch` | `{steps: [ … ]}` (`scripting.md`), plus `check_ready: bool` when given |
| `script` | `{code: str, args: {str: str}}`, plus `script` (name) and `source` (path or `builtin:<name>`) for `ifa run` (`scripting.md`), and `check_ready: bool` when given (the readiness gate, `scripting.md` §1.7: run in the same turn before the script or batch, with the shorter of 30 s and the budget left) |

The daemon refuses an output path that is not a string (`` `<field>` takes a path ``) or not absolute
(`` `<field>` must be an absolute path ``) with `invalid_argument` (both exact).

## 6. Time budgets

Each command has a budget: the longest the daemon lets one request run. The authoritative list is
`acceptance-data/daemon_budget.txt`: one line per name,
`<name> <seconds>s`, including names outside the registry to pin the default.

| Budget | Commands |
|---|---|
| 600 s | `batch` |
| 900 s | `script` (the longest script time, 840 s, plus 60 s, so a script stops itself first; see `[script] timeout_secs`) |
| 120 s | `doctor` |
| 90 s (default) | every other name: `ping`, `shutdown`, `ready`, `read`, `find`, `tap`, `swipe`, `pinch`, `scroll`, `type`, `key`, `button`, `launch`, `apps`, `screenshot`, `dnd`, `syslog`, `record`, `view`, `status`, `debug_drop_tunnel`, `debug_media_status`, and any unknown name |

When a command passes its budget, the daemon abandons it and **resets the session**: tunnel, accessibility and input
connections are dropped (a syslog capture and a recording end, with a reason that starts
`the connection to the phone was reset: `), and the next command reconnects. Reply: `outcome: "unknown"`,
`error.code: "timeout"`, message ``` `<cmd>` did not finish within <N> s ``` (exact form), hint (localized): some input
may have gone out, check the screen with `ifa read`.

**The watchdog.** The daemon itself decides when it is hung. A watchdog on its own OS thread (not a task of the async
runtime, so a stuck runtime cannot stop it) watches whatever holds the session (section 7.1, rule 1): a request from
the moment it takes its turn (before its `started` line) until its reply line is written, with its command's budget;
`shutdown` with the `shutdown` budget; housekeeping (section 8) with the default budget; a `view`'s opening and its
phone cleanup after the stream ends, each with the `view` budget (the frame stream in between holds nothing). When
a hold passes its budget + 100 s (the 100 s cover the reset, the after-command cleanup and the reply write that
follow the budget with the session still held), the daemon is hung: the watchdog removes its own socket and pid
files, writes the holding request's client a reply, and ends the process at once (exit 1), with nothing on that
path that can wait (section 7.1, rule 2); it logs `hung for <N> s, stopping` only if the log takes the line within
100 ms. Time spent queued behind a healthy request never counts, however long the queue.

That reply is `outcome: "unknown"`, `error.code: "daemon_timeout"`, message
`the daemon did not answer within <N> s and was stopped` (N = the running request's budget + 100), hint (localized):
the input may have gone out, do not resend, check the screen with `ifa read`. Exit 2. It is one write that never
waits; when it cannot go out whole (the client stopped reading, or Windows), that client sees the connection end and reports
`daemon_connection_lost` (section 10). Queued clients see the connection end before `started` and report
`not_sent` (section 10).

## 7. Stopping (`ifa stop`, replacement)

1. Connect.
2. Send `{"build": …, "cmd": "shutdown", "args": null}`. The daemon takes the session lock (so the command in
   flight finishes first), ends any syslog capture and recording with the reason above (a recording's file is
   completed), replies `{"ok": true}`, closes the session, removes the socket file and the pid file, and exits 0.
3. The client waits up to 90 s (the `shutdown` budget) for the reply. Every outcome other than a reply (no endpoint,
   a refused or failed connection, a failed write, an end with no reply, a line that is not a JSON object, the wait
   passing) goes to the one stale-file path (7.1, rule 4). It never kills: when nobody owns the phone the stale
   files are removed and the daemon counts as stopped; when ownership cannot be ruled out nothing is removed and
   `ifa stop` says it did not stop (`cli.md` §3.4); with no files and nobody owning the phone, "no daemon was
   running" (`stopped: false`). A frozen or hung daemon is ended by its own watchdog (section 6), never by a client.
4. After a reply it waits up to 5 s, polling every 40 ms, until the endpoint no longer accepts connections **and**
   nobody owns the phone (the old daemon let go of the lock), so a replacement can start; if that does not happen in
   5 s, the daemon counts as still running. The build replacement (3.1) uses this same stop.

### 7.1 Ownership lock and self-stop

Five rules hold by construction, each in one place:

1. **Holding the session means being watched.** The only way to the session state is a guard that registers the hold
   (budget, start, and the holding request's client if any) with the watchdog when taken and clears it when dropped.
   Requests, `shutdown`, housekeeping (it only takes a free session) and a `view`'s opening and closing cleanup all
   take it, with the budgets of section 6. Housekeeping and a view's cleanup have no client to tell.
2. **The watchdog's stop never waits.** It removes its own socket and pid files, makes at most one non-blocking write
   of the `daemon_timeout` reply to the holding client (dropped if it would block), and ends the process with no
   exit-time flushing. Its log line is best effort: written from another thread and waited for at most 100 ms.
3. **One phone, one key.** A UDID is 1-128 ASCII letters, digits or `-`; any other `--udid`, `IFA_UDID` or config
   `udid` is refused (`invalid_argument`) before a file is named. The phone's key is its UDID in ASCII lowercase
   (any other byte becomes `_`, so the key never leaves the state dir); the lock, socket, pid and log paths (and the
   Windows pipe name) come only from it, so two spellings of one UDID can never start two daemons. The "live daemon
   of this phone" check below compares the UDID ignoring case. A daemon of an older build may have named its files by
   the UDID as given (they differ from the key's only on a case-sensitive volume); it is not migrated. **The phone may
   be owned elsewhere** when the key's pid file names a live daemon of this phone, or when the state dir holds
   socket, pid or lock files of another spelling of the UDID (not the key's own files under another name) whose lock
   is held or cannot be checked, or whose pid file names a live daemon of this phone. A starting daemon and the
   stale-file check use this one rule; a new daemon also refuses while any spelling's endpoint answers. A client
   (a request, `ifa stop`) that finds no daemon at the key's endpoint connects to another spelling's endpoint that
   answers, so an older build's daemon there is reached, told to stop when outdated, and replaced. After a
   shutdown reply and release, `ifa stop` still clears what older daemons of the phone left through `clear_stale`;
   a state folder that cannot be read counts as still running. A USB route names the pairing record by usbmuxd's
   own spelling of the UDID.
4. **One stop path.** In `ifa stop`, every outcome other than a `shutdown` reply goes to the lock-guarded stale-file
   check. It takes the key's lock and the lock of every other spelling that has one, and reads every spelling's pid
   file: all locks free and no live daemon of this phone named → the socket and pid files of every spelling removed
   while those locks are held, stopped (still running when a file could not be removed); a lock held or not
   checkable, or a live daemon named → nothing removed, still running; no socket and no pid file of any spelling,
   locks free → not running.
5. **The daemon's log never waits.** From its start the daemon hands its log lines (and its tracing output) to a
   writer thread through a queue of 1024 lines; a line that does not fit is dropped, so a full stderr pipe holds up
   neither a request, nor its start, nor its watchdog. Before it exits it waits at most 100 ms for the queue.

- Each phone has one ownership lock: an exclusive OS lock (`flock` on macOS, `LockFileEx` on Windows) on
  `<state dir>/<key>.lock` (created 0600, never removed). A daemon takes it before it binds or writes its pid file and
  holds it until its process ends; the OS lets go of it however the process ends.
- Only the daemon that holds the lock removes its own socket and pid files: on `shutdown`, at idle exit and from its
  watchdog (it removes the pid file only when it names its own pid).
- Removing files of another process (the stale socket before a bind, `ifa stop` with no reply) happens only while
  holding the lock. When another process holds it, nothing is removed. When the lock is free but the pid file names a
  live daemon of this phone (an older build that takes no lock), nothing is removed either.
- "A live daemon of this phone": the pid is > 1, and that process is this same program (its executable file name
  equals this executable's file name, case-insensitive) whose arguments after the program are exactly the `daemon`
  word once plus `--udid <udid>` or `--udid=<udid>` (the UDID in any ASCII case) at most once, optionally with
  `--human`/`--json`, in any order, and nothing else. With no `--udid` that daemon chose its phone by `IFA_UDID` or
  the config, which cannot be read from outside, so it counts as possibly this phone's. (macOS reads `/bin/ps -o comm=` and `/bin/ps -o args=`; Windows reads the command line through CIM.) A
  process that exists but whose command line cannot be read counts as a live daemon of this phone (nothing is
  removed); only a process that does not exist counts as gone.
- No client ever sends a signal to a daemon. A daemon that hangs stops itself (section 6).

Examples of the argument rule: ` daemon --udid 0000-AB` ✓; ` --udid 0000-AB daemon` ✓;
` --human daemon --udid=0000-AB` ✓; ` daemon --udid 0000-CD` ✗; ` read --udid 0000-AB` ✗;
` --udid 0000-AB type daemon` ✗; ` daemon daemon --udid 0000-AB` ✗; ` daemon` ✓ (no `--udid`); ` --json` ✗.

## 8. Idle behavior and housekeeping

Every 5 s the daemon runs housekeeping, **only if no command holds the session** (it never waits for one):

- finish closing connections abandoned by a reset;
- check a running recording (it may end on its own, `media.md`);
- close the input session when unused for more than `[daemon] input_idle_secs` (default 120 s);
- stop media streams left on the phone by an earlier killed daemon (`media.md`);
- **idle exit**: when the time since the last request is more than `max(idle_exit_secs, 30)` seconds (default 1800),
  and no recording or live view holds the daemon, it ends a capture/recording with the reason
  `the daemon exited after its idle time`, closes the session, removes socket and pid file, logs `idle, exiting` and
  exits 0. A running recording holds the daemon (it ends itself at `record_max_secs`). A recording that ended on its
  own and was not yet reported holds the daemon for one more idle period. An open live view holds it (`view.md` §4.4);
  the end of a view counts as a request for the idle clock. A syslog capture does not hold it.

After every command: if `input_idle_secs = 0`, the input session is closed right away (the phone shows screen sharing
only while input is sent, at 3 to 4 s more per input); abandoned connections are cleaned up.

Before every command: if the tunnel was found closed (heartbeat lost, cable pulled), the session is reset (an event
`connection`/`closed` is recorded) and the command reconnects (`device-protocol.md`). The command itself is never
re-sent by the daemon.

## 9. Concurrency

- Connections are accepted concurrently, but **commands run one at a time** per daemon, in arrival order (a fair
  lock). There is no command that may run beside another: a `read` sent while a `script` runs waits until the script
  ends. Its daemon budget starts when it gets the lock; while it waits, its client simply waits (section 3), and the
  watchdog counts only the request in front (section 6), so a queue behind a healthy long request never stops the
  daemon.
- `ping` never waits for the lock.
- `shutdown` waits for the command in flight.
- Long-lived work that runs *between* commands (a recording, a syslog capture, a live view) lives in the daemon and
  does not block other commands; see `media.md`, `syslog.md`.
- A script runs inside one `script` request; its calls are executed by the daemon in that request, not as new
  requests, so they do not queue behind other clients mid-script.

## 10. Connection loss between CLI and daemon

- **Reply lost after the request was sent** (the daemon died, or closed the connection with no reply line, or sent a
  line that is not JSON, or its watchdog stopped it and could not write the `daemon_timeout` reply): the client returns `outcome: "unknown"`, `error.code: "daemon_connection_lost"`, message
  `the daemon closed the connection before answering` (exact), hint (localized): the input may have gone out, do not
  resend, check the screen with `ifa read`. Exit 2. **The request is never sent again**, whatever the command (this
  holds for `type`, `tap` and `script`, on sockets and named pipes).
  That holds once the daemon said `started`, or when it wrote no status line at all.
- **Connection closed while queued** (the daemon said `queued` and never `started`, for example a `shutdown` ahead of
  it ended the daemon): the daemon never ran it, so the client returns `outcome: "not_sent"`,
  `error.code: "daemon_unreachable"`, message `the daemon closed the connection before running the request` (exact).
  Exit 1. Still never sent again by the client.
- **Cannot connect or write before sending**: `daemon_unreachable`, `not_sent` (section 3).
- **Client goes away mid-command** (Ctrl+C, closed pipe): the daemon finishes the command anyway; writing the reply
  fails and is logged as `connection error: <detail>`. The input is not undone. A client that went away while its
  request was queued: the request runs only if the daemon can still write its `started` line.
- The only automatic resend is after `daemon_outdated`, which the daemon guarantees came before any work.

## 11. Logs and files

| Path (under the state dir, `config-env.md` §3; `<key>`: the UDID in ASCII lowercase) | Written by | Content |
|---|---|---|
| `<key>.sock` | daemon | the endpoint (macOS) |
| `<key>.pid` | daemon | its pid, decimal |
| `<key>.lock` | daemon (and `ifa stop`, for an instant) | empty; the ownership lock (7.1) |
| `<key>.log` | daemon stdout/stderr (append) | lines `[<YYYY-MM-DDTHH:MM:SSZ>] <message>`: `daemon for <udid> listening, build <stamp>` at start; `<cmd> -> <outcome> <code>` for each failed command; `shutdown requested`; `idle, exiting`; `hung for <N> s, stopping`; `connection error: …`. Also library warnings (filter `IFA_LOG`, default `warn`, no colors) and, with `IFA_TRACE=1`, timing lines `[trace <ms since first trace, right-aligned 8>] <text>`. |
| `events/<pid>.jsonl` | CLI and daemon | event records (`config-env.md` §4) |

Request payloads, screen contents and pairing records are never written to the log or events.

## Acceptance tests

1. With no daemon running, `ifa read` starts `ifa daemon --udid <udid>` detached; a second `ifa read` reuses it (one
   pid in `<key>.pid`, same `pid` from `ifa debug ping`).
2. `ifa daemon --udid X` while a daemon for X runs → stderr `ifa daemon: a daemon for X is already running`, exit 1.
3. A request line `{"cmd":"read"}` (no build) → `invalid_argument` starting `bad request: `.
4. A request with a wrong `build` for `read` → `daemon_outdated`, `not_sent`; the same for `ping` → `ping` reply.
5. After replacing the `ifa` binary, `ifa read` stops the old daemon and the reply comes from a new pid.
6. `{"build":<ok>,"cmd":"no_such_command"}` → `invalid_argument`, ``unknown command `no_such_command` ``.
7. `debug_drop_tunnel` without `IFA_DEBUG=1` in the daemon's env → unknown command.
8. The budget of each name equals `acceptance-data/daemon_budget.txt` line by line (25 lines, `no_such_command 90s`).
9. A fake daemon that reads one request and closes: the CLI prints `daemon_connection_lost`, `unknown`, exit 2, and no
   second connection arrives within 100 ms.
10. A fake daemon that writes nothing for 2 s, then replies: the client waits and gets the reply; a pid file naming
    an unrelated process is not killed and no file is removed. A real daemon frozen with SIGSTOP for 3 s: the client
    keeps waiting and gets its reply from the same pid after SIGCONT.
10a. With shortened budgets (`script` 8 s, `status` 1 s) and extra time (1 s): a recording runs, a `script` holds the
    daemon for 3 s, and a `status` queued behind it hears nothing for 2 s; the daemon is not stopped, both get their
    replies, and `record stop` publishes the MP4.
10b. A daemon whose running `read` blocks its thread past its budget (1 s) + extra (1 s): the watchdog answers that
    read's client `daemon_timeout`, `unknown`, `the daemon did not answer within 2 s and was stopped`, exit 2, removes
    the socket and pid files and stops the daemon.
10c. A daemon that says `queued` and closes: `daemon_unreachable`, `not_sent`; one that says `started` and closes:
    `daemon_connection_lost`, `unknown`. Either way the request line was written once.
10d. Two clients clean up after a daemon that never answered `shutdown`, and a new daemon starts; two late cleanups
    of the old one, racing, remove neither the new daemon's socket nor its pid file, and it answers from the same pid.
    `ifa stop` with no reply removes the files when nobody holds the lock and nothing while a daemon holds it.
10e. With the daemon's log sink blocked and the hung `read`'s client socket full and never read: the watchdog still
    stops the daemon at budget (1 s) + extra (1 s), and its socket and pid files are gone.
10f. A `view` whose video start blocks on the phone past its budget (1 s) + extra (1 s): the watchdog stops the daemon
    and its files are gone; an `ifa ready` sent behind it gets a `queued` line naming the view's 1 s budget. The same
    for a view whose phone cleanup after the client left blocks.
10g. One made-up UDID in upper and lower case names the same lock, socket, pid and log paths; a daemon started with the
    other spelling while one runs exits 1 as already running.
10h. A socket file nothing listens on plus a pid file naming a dead process: with the lock free `ifa stop` removes both
    and reports stopped; with another process holding the lock it removes nothing and reports not stopped; with no
    files it reports not running.
11. `ifa stop` with a daemon running → `stopped: true`; socket and pid files are gone within 5 s.
12. `ping` sent while a long `script` runs is answered at once; `read` sent at the same time is answered after the
    script ends.
13. `[daemon] idle_exit_secs = 10` → the daemon exits after about 30 s idle (the floor), not 10.
14. A daemon with a running recording does not exit at its idle time.
15. On macOS the socket file is mode 0600, the state dir 0700, the log file 0600.
16. REAL-PHONE: `ifa debug debug_drop_tunnel` (daemon started with `IFA_DEBUG=1`) then `ifa read` → the read succeeds
    on a new tunnel; `ifa debug status` shows `connects` one higher.
17. REAL-PHONE: a command that exceeds its budget (for example a hung read) → `timeout`, `unknown`; the next command
    reconnects and works.
