# Syslog capture

`ifa syslog` collects what the phone logs into a buffer inside the resident daemon while every other command keeps
working, so a test or agent can read what an app logged after each tap. Optionally the kept entries are also written to
a JSON Lines file. Nothing is needed on the Mac (no `sudo log collect`).

Error codes, JSON keys and messages marked **exact** are contracts; other wording is yours. The reply envelope is in
`cli.md` / `daemon.md`. `invalid_argument` errors have outcome `invalid`; the others below have outcome `not_sent`.

## 1. Surfaces

| Surface | Form |
|---|---|
| CLI | `ifa syslog <start\|read\|stop\|status> [flags]` |
| MCP | `ifa_syslog` (`action` required; other keys as below) |
| Script | `syslog(action, opts)`; a script may not pass `output` (any non-null value): `invalid_argument`, message (exact) `a script cannot write a file; read the log back with syslog("read")` |
| Batch | not available (a capture outlives the call that started it) |
| Daemon command | `syslog` with the keys below; `null` values count as absent |

CLI flags map 1:1 to keys: `--process` (repeatable) → `process`, `--app` (repeatable) → `app`, `--pid` → `pid`,
`--level` → `level`, `-o/--output` → `output` (made absolute against the CLI's working directory), `--max-mb` →
`max_mb`, `--buffer-entries` → `buffer_entries`, `--buffer-mb` → `buffer_mb`, `--after` → `after`, `--grep` → `grep`,
`--max` → `max`. An empty repeatable list is sent as absent. Help text: `ifa syslog --help`; MCP schema: `acceptance-data/mcp_tools_schema.json`.

## 2. Arguments

Keys each action takes (any other key: `invalid_argument`, message (exact) `` `syslog <action>` takes no `<key>` ``):

| Action | Keys |
|---|---|
| `start` | `process`, `app`, `pid`, `level`, `output`, `max_mb`, `buffer_entries`, `buffer_mb` |
| `read` | `after`, `grep`, `max` |
| `stop` | `grep`, `max` |
| `status` | none |

Checks (all `invalid_argument`; messages exact):

| Input | Message |
|---|---|
| arguments not an object (and not null) | `syslog takes an object of arguments` |
| no `action` | `syslog needs an action: start, read, stop or status` |
| unknown action `X` | ``unknown syslog action `X` (start, read, stop, status)`` |
| a number key that is not a non-negative integer | `` `<key>` takes a whole number `` |
| `process`/`app` not a string or list of strings | `` `<key>` takes a name or a list of names ``; a list with a non-string: `` `<key>` takes names `` |
| `process` empty or containing `/` | `` `process` takes executable names such as Preferences, not paths `` |
| `app` empty or whitespace only | `` `app` takes a bundle id or an app's name, as `ifa launch` does `` |
| `level` not one of the names below | `` `level` takes debug, info, notice, error or fault `` |
| `pid` above u32 | `` `pid` is out of range `` |
| `buffer_entries` outside 1..=1 000 000 | `` `buffer_entries` takes a whole number from 1 to 1000000 `` |
| `buffer_mb` outside 1..=1024 | `` `buffer_mb` takes a whole number from 1 to 1024 `` |
| `max_mb` without `output` | `` `max_mb` sizes the file that `output` names `` |
| `max_mb` outside 1..=4096 | `` `max_mb` takes a whole number from 1 to 4096 `` |
| `output` not a string / relative | `` `output` takes a path `` / `` `output` must be an absolute path `` |
| `grep` not a string | `` `grep` takes a regular expression `` |
| `grep` not a valid regex (Rust `regex` syntax) | `` `grep`: <regex error> `` |
| `read` with `max` 0 | `` `max` must be at least 1 `` |

Defaults: `buffer_entries` 100 000, `buffer_mb` 64, `max_mb` 64 (only with `output`), `read` `after` 0 and `max` 50.
`max` above 1000 is lowered to 1000 (not an error). `level` is case-insensitive; `default` (Apple's name) means
`notice`. `stop` with neither `grep` nor `max` returns counts only; with either, `max` defaults to 50 (capped at 1000)
and `max: 0` is allowed (count only).

## 3. Service and stream

- Service: `com.apple.os_trace_relay.shim.remote` over the RSD tunnel. Public API:
  `idevice::os_trace_relay::OsTraceRelayClient` → `start_trace(pid)` → `OsTraceRelayReceiver::next()` yielding
  `OsTraceLog`. On the wire `start_trace` sends `{Request: "StartActivity", Pid: <pid or -1>, MessageFilter: 65535,
  StreamFlags: 60}`.
- `pid`: the phone filters to that process (and so narrows what `app`/`process` can match on this side).
- Connecting: the service's port from RSD, then a TCP connect over the tunnel (12 s limit); a transport error on the
  first try resets the tunnel and tries once more; `start_trace` has a 12 s limit. Failure: `service_unavailable`,
  message `com.apple.os_trace_relay.shim.remote: <error>`.
- The connection must be **reset** (TCP RST) when the capture ends, not merely dropped: a dropped relay connection
  held the next capture silent for about 30 s (seen live). The reset is sent when the capture
  ends, before any tunnel teardown; on `stop` and before the daemon exits, wait up to 1 s for the reset to go out.
- Reading never runs under a timeout (one entry is several reads; abandoning mid-entry desynchronizes the stream).
  It runs in its own task and never blocks other commands.
- Stream errors:
  - an entry the library could not parse (`IdeviceError::UnexpectedResponse` whose text does **not** contain
    `leading byte`) is counted in `unparsed` and the stream goes on;
  - an `UnexpectedResponse` containing `leading byte` (lost its place), or any other error (socket closed, reset), ends
    the capture with reason `the log stream ended: <error>`.
- If the reading task stops without a reason (a panic), the capture is treated as ended with reason
  `the log reader stopped unexpectedly` the next time anything looks at it.

## 4. Entries

Each received log becomes an entry:

| Key | From | Notes |
|---|---|---|
| `seq` | the buffer | 1 for the first **kept** entry of a capture, +1 per kept entry; never reused; restarts at 1 with each capture |
| `time` | log timestamp | UTC, `YYYY-MM-DDTHH:MM:SS.ffffffZ` (6 fraction digits). With idevice 0.1.68 the sub-second value read as "nanoseconds" is in fact microseconds: use it as microseconds, clamped to 999 999. E.g. device time 01:02:03.004005 → `2026-11-19T01:02:03.004005Z` |
| `pid` | `pid` | |
| `process` | last path component of `filename` (the executable) | stable across app restarts |
| `sender` | last path component of `image_name` (the library or executable that logged) | |
| `level` | `level` | `debug`, `info`, `notice`, `error`, `fault` |
| `subsystem`, `category` | `label` | omitted when the log has no label |
| `message` | `message` | |
| `message_cut` | | `true` only when the message was cut (replies only) |

Severity order (for filtering) is debug < info < notice < error < fault, regardless of the device's own numeric
codes.

Privacy: values an app marks private arrive from the phone as `<private>` (as in Console); ifa does no masking of its
own. In one app's launch about a fifth of its entries carried one.

Replies (`read`, `stop`) cut `message` to its first **500 characters** (characters, not bytes) and add
`message_cut: true`; the file always keeps the whole message.

## 5. Filters (applied on the computer)

- Neither `process` nor `app`: every entry is selected.
- `process`: an entry is selected when its `process` equals one listed name exactly (a prefix is another process;
  Settings is `Preferences`).
- `app`: each name is resolved the way `ifa launch` resolves an app (bundle id or display name; see `cli.md` — an
  unknown or ambiguous name fails there with that command's error) against a **fresh** app list from the phone (not a
  cache: a reinstall moves an app to a new container). The app's install path is normalized: `file://` prefix removed,
  percent-escapes decoded, trailing `/` removed, a leading `/private` removed (so `/private/var/…` and `/var/…` are the
  same). An app with no usable absolute path, or not in the list: `app_not_found`, message
  `no installed app has the bundle id <id>, or the phone gave no path for it`, hint to see `ifa apps`. The same app
  named twice (by name and bundle id) is kept once. An entry is selected when its executable path (normalized the same
  way) lies **inside** the bundle directory: it starts with the bundle path followed by `/`. So the app's own
  executable and its extensions (`…/Papago.app/PlugIns/Share.appex/Share`) match; another install of the same app, a
  sibling directory that only starts alike (`Papago.appex`), and the bundle directory itself do not. Non-ASCII paths
  work (`/Applications/메모.app/메모`).
  Normalization in order: drop a leading `file://`; decode each `%XX` hex escape into a byte (invalid escapes stay as
  text), then read the bytes as UTF-8 (invalid sequences replaced); strip trailing `/` (keeping a lone `/`); drop a
  leading `/private`.
- With both, an entry is selected if it matches any listed process or any listed app.
- `level`: drops entries below it, applied on top of whatever selected them.
- App resolution happens before anything is opened or created; a failure leaves everything as it was.

## 6. The buffer

- A ring in daemon memory bounded by entry count (`buffer_entries`) and by bytes (`buffer_mb` MiB). When a new entry
  takes either over its limit, the oldest entries are evicted until both fit. An entry larger than the whole byte
  budget evicts everything including itself (its seq is still used), and the ring goes on.
- Byte weight of an entry: a fixed per-entry overhead plus the byte lengths of `time`, `process`, `sender`,
  `subsystem`, `category` and `message`. The weight must be above the entry's JSON size (an entry of about 290 B of
  JSON weighs about 430 B). The exact overhead is not part of the contract; tests only depend on weights being
  consistent and summing exactly.
- Seqs of kept entries run without gaps from the oldest held to the newest, so a seq locates its entry by position.
- Sizing: unfiltered over Wi-Fi the phone sent about 4 800 entries/s, 1.4 MB/s; the default buffer holds about 20 s of
  that; a full default buffer takes about 41 MiB; the 64 MiB limit binds when messages average above about 540 B.
- The buffer belongs to the capture: it is gone after `stop`, and with the daemon.

`buffer` object (in `status`, `start`, `stop`): `entries`, `bytes`, `max_entries`, `max_bytes`, `evicted` (= oldest
held seq − 1, i.e. how many kept entries are gone), `oldest_seq` (only when the ring holds something), `newest_seq`
(only once anything was kept, even if since evicted).

## 7. Actions and replies

### start

- One capture per daemon. If a capture exists: running → `capture_running` (`a capture is already running`); ended but
  not stopped → `capture_ended` (`an ended capture has not been stopped`). Both carry extra `started_at` and a hint to
  stop it first.
- Order: resolve apps → open the relay → only then create the file (so a start that fails leaves an earlier capture's
  file untouched) → write the `start` line → start reading.
- File open failure: `invalid_argument`, message `<path>: <io error>`.
- Reply: the status report (below).

### read

- No capture: `no_capture`, message `no capture to read`, hint to start one.
- Returns the kept entries with seq > `after` whose `message` matches `grep` (regex search anywhere in the message), at
  most `max`, oldest first.
- Reply keys: `state` (`running`/`ended`), `count`, `entries`, `cursor`, `more`, `dropped`, plus `ended_reason` once
  ended, plus `hint` when silent (below). Reading does not stop or change the capture, and works after it ended (until
  `stop`).
- Cursor rules (contract):
  - `more` = `max` cut the page short and another matching entry is already waiting. `cursor` is then the seq of the
    last entry returned.
  - Otherwise `cursor` = the newest seq (everything was looked at, even if nothing matched); 0 when nothing was ever
    kept.
  - An `after` newer than every entry (e.g. a cursor from an earlier capture) returns nothing and gets the newest seq
    back, never a larger number.
  - `dropped` = how many seqs newer than `after` were evicted before this read (= max(0, oldest held − (after + 1)));
    for a ring that evicted everything it is the count up to the newest.
  - Hence paging with `after = previous cursor` returns every kept entry at most once, oldest first, never skips one
    still held, and every seq is either returned or counted in `dropped`.

### stop

- No capture: `no_capture`, message `no capture to stop`.
- Ends the capture with reason `stopped`, waits up to 1 s for the connection reset, removes the capture, and replies
  with the status report. With `grep` or `max`: also `matched` (how many held entries match) and `entries` = the latest
  `max` of them, oldest first, cut like `read`'s.

### status

- No capture: `{"state": "none"}`. Else the status report.

### Status report

`state` (`running`/`ended`), `seen` (entries the phone sent), `kept` (entries put in the buffer), `unparsed`, `buffer`,
`started_at` (UTC, whole seconds), `ended_reason` (when ended), `process` and `app` (bundle ids) when given, `pid` and
`level` when given; with a file also `path`, `rotations`, and `previous_part` (= `<file>.1`) once a rotation happened.
`hint` when silent.

Silent hint: in `status`/`start`/`read` replies, while running, without `pid`, nothing at all received yet, and more
than 5 s since start, add `hint` saying no entries yet and that right after a dropped connection the phone starts
sending about 30 s later.

## 8. The file (only with `output`)

- JSON Lines, mode 0600 (set even when the file already existed). Opening truncates it, and deletes any `<file>.1`
  left from an earlier capture (it would read as this capture's).
- Lines:
  1. `{"event": "start", "time", "udid", "process": [...], "app": [bundle ids], "pid": <n|null>, "level": <name|null>,
     "max_mb": <n>}`
  2. one line per **kept** entry, with the entry keys of §4 and the **whole** message (never `message_cut`), the same
     `seq` as the buffer;
  3. `{"event": "end", "time", "reason", "seen", "kept", "unparsed", "rotations"}`, written exactly once when the
     capture ends, after the last entry, and flushed at once. A file without an `end` line belongs to a daemon that was
     killed.
- Buffered writes (32 KiB); the buffer holds only whole lines; a timer flushes every 250 ms while running; flush before
  a rotation and at the end. A killed process loses at most the last few lines, never half a line.
- Rotation at `max_mb` MiB: when the file is not empty and the next line (plus newline) would take it past the size,
  flush, close, delete the old `<file>.1`, rename the file to `<file>.1`, open a new empty file (0600), write the line.
  Only the latest full part is kept; both parts hold whole lines and stay within the size (the `start` line goes with
  the first part). The `end` line is appended without a size check.
- Rotation failure: the file holding the last entry is reopened for append so the `end` line still lands after it; the
  write error ends the capture with reason `cannot write the file: <error>`. Any other write error ends it the same way.
- Without `output` nothing touches the disk.

## 9. What ends a capture

A capture is never restarted on its own (a gap is never hidden). Once ended, later entries are ignored and the end
reason is fixed (first one wins). Reasons (exact):

| Cause | Reason |
|---|---|
| `stop` | `stopped` |
| stream error | `the log stream ended: <error>` |
| file write error | `cannot write the file: <error>` |
| reading task died | `the log reader stopped unexpectedly` |
| tunnel reset (dropped connection, a command timed out, the phone stopped answering) | `the connection to the phone was reset: <cause>` |
| `ifa stop` or replaced by a newer build | `the daemon was stopped (ifa stop, or replaced by a newer build)` |
| daemon idle exit | `the daemon exited after its idle time` |

An ended capture stays (readable, `status` shows `ended`) until `stop`. A capture does not keep the daemon alive.
Measured cost: an unfiltered capture over Wi-Fi did not slow taps (median 10.0 s vs 10.1 s); the daemon used at most
12% of a core; with 9 000 entries/s a `read` took 2.3 s vs 1.0 s without capture, so use `pid` when reads must stay
fast.

## Acceptance tests

1. Feed an Error from `/Applications/Meter.app/Meter` with sender image `/opt/ProbeKit`,
   subsystem `org.example.meter`, category `sample`, pid 73, and message `sensor paused`. At sequence 12
   and device time 2030-02-03 04:05:06.007008 UTC, check the entire exported object:

   ```json
   {"message":"sensor paused","level":"error","category":"sample","subsystem":"org.example.meter","process":"Meter","sender":"ProbeKit","pid":73,"time":"2030-02-03T04:05:06.007008Z","seq":12}
   ```

   A second, unlabeled Notice from `/usr/libexec/backboardd` has process `backboardd`, level `notice`
   and no subsystem.
2. A 900-char message → reply has 500 characters and `message_cut: true`; file line has all 900 and no `message_cut`;
   a short message has no `message_cut`; 600 Hangul characters cut to 500 characters.
3. No filter keeps a SpringBoard debug entry. `process` [Preferences, Papago] + `level` notice: Preferences/notice and
   Papago/fault kept; Preferences/info, SpringBoard/error, PreferencesExtension/error dropped.
4. App bundle `file:///private/var/containers/Bundle/Application/AAAA-1111/Papago.app/` normalizes to
   `/var/containers/Bundle/Application/AAAA-1111/Papago.app`; executables in it, with or without `/private`, and its
   extension match; `BBBB-2222/Papago.app/Papago`, `Papago.appex/Papago`, the bundle dir itself, `/usr/libexec/backboardd`
   and `""` do not; three other spellings of the same bundle normalize equal; any pid matches;
   `file:///Applications/%EB%A9%94%EB%AA%A8.app/` → `/Applications/메모.app` and matches `/Applications/메모.app/메모`.
5. `process` SpringBoard + `app` Papago + `level` notice: listed process notice kept, app error kept, app info dropped,
   process debug dropped, unlisted fault dropped; `process` Papago alone keeps `/elsewhere/Papago`; `app` alone does not.
6. App list lookup: bundle id found → path; `com.apple.Preferences` → `/Applications/Preferences.app`; missing id or
   empty path → none; `Papago` and `com.naver.papago` → one bundle; `Unknown` or a missing id → `app_not_found`.
7. Parse errors: `unknown log level byte value` is skipped (counted); `expected leading byte 0x02 …` and a connection
   reset end the capture.
8. Device levels Fault, Debug, Error, Notice, Info sort to debug, info, notice, error, fault.
9. Ring of 3 entries after 5 pushes → entries 3, oldest 3, newest 5, evicted 2, max_entries 3; next push gets seq 6;
   read(0) gives m4, m5, m6; a fresh ring has no oldest/newest and evicted 0.
10. Byte budget of 3 weights: 5 pushes keep 3, bytes exact, oldest 3; a heavy entry evicts more, bytes stay ≤ budget,
    newest 6, oldest 5, entries 2.
11. Budget of 2 weights, push m1 then a 10 000-char entry (seq 2) → entries 0, bytes 0, evicted 2; read(0) → 0 entries,
    cursor 2, dropped 2; next push seq 3; read(2) → [3].
12. Ring of 4 after 6: read(0) → [3,4,5,6], cursor 6, more false, dropped 2; roomy ring of 3: read(0) → [1,2,3], cursor
    3, dropped 0.
13. Ring of 4 after 6: read(4) → [5,6], cursor 6, dropped 0; read(2) → [3,4,5,6], dropped 0. Ring of 4 after 10:
    read(3) → [7..10], dropped 3, cursor 10.
14. read(3) on 3 entries → empty, cursor 3; read(5000) → empty, cursor 3, dropped 0; empty ring read(0) and
    read(u64::MAX) → cursor 0.
15. grep with no match on 5 entries, after 1 → empty, cursor 5; a new matching entry then reads as [6] from cursor 5.
16. 7 entries, max 3: pages [1,2,3] cursor 3 more; [4,5,6] cursor 6 more; [7] cursor 7 not more; read(4) max 3 →
    [5,6,7] cursor 7 not more.
17. "hit" every 3rd of 10, max 2: [3,6] cursor 6 more; then [9] cursor 10 not more.
18. 60 entries, every 4th a hit: paging with max 1, 2, 3, 7, 15 gives the same seqs as one read, cursor ends at 60, never
    goes back, dropped 0.
19. Capacity 5, hits on even seqs: after 8 pushes read(0) max 2 → [4,6] cursor 6 more dropped 3; push 9..12; next →
    [8,10] cursor 10 more dropped 1; next → [12] cursor 12 not more dropped 0.
20. For (capacity, page, burst) in (6,3,4), (5,1,2), (10,4,9), (3,2,5), (50,7,1) over 40 rounds with every third round
    skipped: returned seqs strictly increase, cursor reaches the newest after each non-cut page, returned + dropped =
    pushed.
21. `stop` query on [hit 0, hit 1, hit 2, miss, hit 3+900 chars], grep `^hit`, max 2 → matched 4, seqs [3, 5], first
    message `hit 2`, second cut to 500 with `message_cut`; max 0 → no entries, matched 5 (no grep); max 1000 → 5.
22. File rotation: with a stale `<file>.1` present, create removes it; 25 lines of a size where 10 fit → 2 rotations,
    `.1` holds lines 10–19, file holds 20–24, both within the size, whole lines, both 0600.
23. Rotation blocked (a directory sits at `<file>.1`) → the second write errors; ending the capture leaves the file
    with the first entry then the `end` line.
24. A rotation flushes buffered data first: `.1` holds the first line, the file the second.
25. With paused time, a single entry is in the file after 4 flush periods without an explicit flush; after the capture
    ends the flusher stops within 4 periods.
26. Filter Papago; feed `one` (Papago), `other` (SpringBoard); end with `the log stream ended: socket closed`, end again
    with `stopped`, feed `late` → file has 2 lines: seq 1 `one`, then `end` with that first reason, seen 2, kept 1.
27. Without `output` nothing is written to disk; reads work from the ring; no `rotations` key.
28. File lines and ring replies number the same entry with the same seq.
29. Filter Papago; feed one, SpringBoard, two → read(0): running, cursor 2, dropped 0, no `ended_reason`; after ending
    with `the connection to the phone was reset`: read(1) → ended, that reason, entry seq 2 `two`; counts seen 3,
    kept 2, buffer entries 2.
30. `start` with `process: "Preferences"`, `level: "default"`, `pid: null` → processes [Preferences], level notice, no
    file, limits 100 000 / 64 MiB; `process` [A,B], pid 7, output, max_mb 2 → file size 2 MiB; output alone → 64 MiB;
    max_mb 4096 accepted; buffer_entries 500, buffer_mb 2 accepted.
31. `app` as one string or a list (`com.naver.papago`, `설정`) is accepted for start; `""`, `["a", " "]`, `7`, `[1]`,
    and `app` on read or stop → `invalid_argument`.
32. Bare read → after 0, max 50, no grep; read after 120 grep `a+` max 5000 → max 1000; bare stop → counts only; stop
    with grep and max 5000 → max 1000; stop max 0 → allowed.
33. Each of these is `invalid_argument`: `{}`, action `pause`, stop+process, stop+after, read+process, read+output,
    start+after, start+grep, status+grep, after `"three"`, after −1, read max 0, grep `(` on read and on stop, relative
    output, level `loud`, process given as a path.
34. Each is `invalid_argument`: max_mb 0, 4097, u64::MAX (with output); max_mb without output; buffer_entries 0 and
    1 000 001; buffer_mb 0, 1025, u64::MAX. buffer_entries 1 000 000 with buffer_mb 1024 is accepted.
35. Script `syslog("start", {output: "/tmp/x.jsonl"})` → the exact script refusal.
36. Second `start` while running → `capture_running` with `started_at`; after the stream ended and before `stop` →
    `capture_ended`; `read`/`stop` with no capture → `no_capture`; `status` with none → `{"state":"none"}`.

REAL-PHONE: the 20–30 s silence after a dropped (not reset) relay connection; that `<private>` arrives already masked;
the microsecond-in-nanosecond-field quirk on other iOS versions; throughput figures.
