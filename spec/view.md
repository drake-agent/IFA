# Live view: the screen in a browser

`ifa view` shows the phone's screen live in a browser on the same computer. It uses the same video the phone sends
for a recording (`media.md` §2.4–§2.5: the phone's own hardware HEVC over RTP); nothing is encoded on the computer. The
browser decodes the frames itself. Viewing is watch-only: the page sends nothing to the phone.

Contracts: the command and flag names, the JSON keys of the start line and of the daemon's `view` reply, the error
codes, the messages marked **exact**, the record format of §5 and the HTTP routes of §2.

## 1. The command

`ifa view [--port <PORT>] [--display <DISPLAY>]`, plus the global `--udid` and `--human` (`cli.md`).

| Flag | Type | Default | Effect |
|---|---|---|---|
| `--port <PORT>` | u16 | 0 | TCP port on 127.0.0.1; 0 = any free port |
| `--display <DISPLAY>` | i64 | none | Watch this display only (as `record start --display`, `media.md` §2.3) |

1. Select the phone (`cli.md` §5); a selection failure is printed as usual and the command exits 1.
2. Listen on **127.0.0.1** only (IPv4 loopback; never `0.0.0.0`, never another interface). A bind failure prints
   `listen_failed` (`not_sent`, exit 1), message (exact form) `cannot listen on 127.0.0.1:<port>: <OS error>`, with a
   hint to pick another `--port`.
3. Print one result and keep running: `{"ok": true, "outcome": "done", "elapsed_ms": …, "udid": <udid>, "url":
   "http://127.0.0.1:<port>/?t=<token>"}` (the actual port when 0 was given; `<token>` is 32 random hex characters made
   fresh for each run, §2 "Token"). With `--human`: `Watching <udid> at <url>` and
   `Press Ctrl-C to stop.` Nothing else is printed to stdout afterwards.
4. Serve until Ctrl-C (SIGINT), then end every stream (§3) and exit 0.

The phone is not contacted until a browser tab opens the stream (§3). `ifa view` never sends input and does not
start a recording.

## 2. HTTP

A hand-written HTTP/1.1 server, one request per connection (`Connection: close`).

- A connection whose peer is not a loopback address is closed at once.
- The request head (up to the blank line) must arrive within 5 s and fit in 8 KiB; otherwise the connection is closed
  without an answer.
- **Host check.** The `Host` header (case-insensitive name and value) must be exactly `127.0.0.1:<port>` or
  `localhost:<port>`. Anything else, or no `Host`, gets `403 Forbidden`. So a web page of another site that points one
  of its own names at 127.0.0.1 (DNS rebinding) cannot read the page or the stream. The check runs before any route.
- **Token.** The stream answers only a request whose query carries `t=<token>` of this run (compared in constant
  time); without it, or with another value, `GET /stream` gets `401 Unauthorized` and the phone is not contacted. The
  page is served without a token and passes the one in its own URL to the stream. So another local account or
  program that can reach 127.0.0.1 cannot watch the screen unless it has the printed URL.
- Routes (other query parameters ignored):

| Request | Answer |
|---|---|
| `GET /` or `GET /index.html` | `200`, the page (§6), `text/html; charset=utf-8`, `Cache-Control: no-store`, a `Content-Security-Policy` that allows only the page's own inline script and style and requests to its own origin, `frame-ancestors 'none'` |
| `GET /stream?t=<token>` | `200`, `application/octet-stream`, `Cache-Control: no-store`, no length: records (§5) until the tab or the server goes away |
| `GET /stream` without this run's token | `401` |
| another `GET` path | `404` |
| another method | `405` |
| a request line without a method and a path | `400` |

No answer carries `Access-Control-Allow-Origin`: pages of other origins cannot read anything.

A stream connection is watched both ways: when the tab closes it (the read side ends), the tab leaves at once, even
when no frame is being sent (a still screen). A write to a tab that does not finish within 5 s drops the tab.

## 3. One stream for all tabs

`ifa view` holds at most one `view` stream from the daemon (§4) as the **current** stream, plus at most one
**pending** stream being opened, and passes the current stream's records to every tab that started on it.

- The phone sends a single keyframe, at the start of a stream (`media.md` §2.5); a decoder can only start there. A tab
  starts on a stream when it receives that stream's setup record (`config`) before its first frame.
- **A tab opens the stream** (`GET /stream`): it gets `status connecting` at once. When no pending stream is being
  opened, a new one is opened — also while a current stream runs, since that stream's keyframe has passed.
- **A pending stream becomes ready** (the daemon replied with its setup): it becomes the current stream for **every**
  tab (each gets `config` then `status live` and from then on only that stream's records), and the old current
  stream is closed. So a tab joining makes all tabs restart on a fresh keyframe, with no gap in between (make before
  break).
- **Damage and new setups.** A frame marked damaged (§5; a packet was lost), or a `config` record in the middle of the
  current stream (the decoder restarts on it and would wait for a keyframe the phone does not send again), asks for a
  fresh stream the same way. Fresh streams for this open at most once per 5 s (a later ask waits for that time); the
  ask stays until a fresh stream is ready, so a fresh stream that fails is tried again at the next retry time.
- **A stream ends** (the daemon or the phone went away, the daemon refused, the view was ended, §4.4): its tabs get
  `status lost` with the reason, and a new stream is tried after 1 s, then 2 s, 4 s and 5 s from then on, while any
  tab is open. A ready stream resets the wait to 1 s. If the daemon is not running, opening a stream starts it as any
  command does (`daemon.md` §3), replacing an older build.
- **No tab open** (checked every 250 ms): the current and pending streams are closed. The daemon's video stops on the
  phone (§4.4), and the daemon may exit for idleness (`daemon.md` §8). The next tab starts a stream again.
- A tab's queue holds 512 records; a tab that falls further behind is dropped (its stream connection closes; the page
  reconnects and starts on a fresh stream).
- Ctrl-C closes every stream before exit.

Browsers allow about 6 open connections per host and port; each tab holds one, so about 6 tabs of one browser can
watch at once.

## 4. The daemon's `view` request

### 4.1 Request and reply

`{"build": …, "cmd": "view", "args": {"display": <int 0..=15> | null}}` (`daemon.md` §4). Argument checks
(`invalid_argument`, messages exact; `null` counts as absent): arguments not an object or null →
`view takes an object of arguments`; another key `k` → `` `view` takes no `k` ``; `display` not an integer 0..=15 →
`` `display` takes a display number from 0 to 15 ``.

Unlike every other request, the connection stays open after the reply (`daemon.md` §4):

1. The daemon takes the session lock (in arrival order like any command), opens the video (§4.2), registers the view
   and **releases the lock**. Every other command, including `record`, keeps running while the view streams.
2. It replies one line: an error envelope (and closes), or a success envelope whose fields are the setup:

| Key | Value |
|---|---|
| `codec` | RFC 6381 codec string of the first parameter sets, e.g. `hvc1.1.6.L153.90` |
| `description` | the `hvcC` record (HEVCDecoderConfigurationRecord, without its box header) as lowercase hex |
| `width`, `height` | the picture in pixels (as in the SPS) |
| `display` | the display number the video comes from |
| `scale` | pixels per point (3 decimals), as `media.md` §3.4 |
| `turn` | `rot0`, `rot90`, `rot180` or `rot270`: how to turn the picture to show the screen as it looks (§4.3) |

3. After the reply line the daemon writes records (§5) on the same connection: first the keyframe (and any frames
   that came with it), then every frame as it completes, until the view ends (§4.4).

The budget of `view` is 90 s (`acceptance-data/daemon_budget.txt`) and covers step 1 only. If it passes, the session
is reset and the reply is `timeout` (`not_sent`), message ``` `view` did not finish within 90 s ```.

### 4.2 Opening the video

Exactly as `record start` (`media.md` §2.3–§2.4) without a file: the same displays in the same order, the same shape
check, the same 20 s / 5 s / 45 s limits, the same error codes (`record_failed` for a stream that cannot be opened,
`no_video`, `display_mismatch`, `display_unknown`), the same `tried` field. The whole-open limit fails with
`start_timeout`, message (exact) `` `view` gave up after 45 s before any display sent video ``. The client session id
is marked in the media marker before the video is asked for, like a recording's.

A view does not use the recording slot (`media.md` §2.2): it has its own media session on the phone. A recording and
any number of views run side by side; `record start` while viewing and `view` while recording both work.
REAL-PHONE: two video sessions at once on one phone.

### 4.3 Displays and rotation

- One-display phone: `turn` is `rot0`; the picture is shown as it comes.
- Two-display phone: `turn` is the display's rotation when the video has the panel's shape (the shape check turned it),
  else `rot0`. Housekeeping (every 5 s, `daemon.md` §8) asks which display is in use while a view is open:
  - same display, other rotation → a `turn` record (§5) to each view whose picture is turned;
  - another display in use (fold/unfold) → the view ends with reason (exact) `the display in use changed` and its
    stream is stopped on the phone; `ifa view` then opens a fresh stream, which picks the display now in use;
  - no answer → nothing changes; the next tick asks again.
- A frame that carries other parameter sets than the stream's last ones (a size change) is preceded by a new `config`
  record with the new setup.

### 4.4 Ending a view

| Cause | What the client sees | The stream on the phone |
|---|---|---|
| the client closes the connection (read side ends, or a write fails or takes over 5 s) | — | stopped (`media.md` §2.4, under the session lock) |
| the feed ends (the phone's stream socket closed) | `status lost`, `the phone stopped sending the video` | stopped |
| a tunnel reset that dropped the view's tunnel | `status lost`, the reset reason (`the connection to the phone was reset: …`) | left to the leftover sweep (`media.md` §2.4) |
| the display in use changed | `status lost`, `the display in use changed` | stopped |
| the daemon stops (`ifa stop`, replaced, shutdown) | `status lost`, the daemon's stop reason | stopped by the daemon's exit sweep |

Then the daemon closes the connection.

- **An open view holds the daemon**: no idle exit while any view is open (`daemon.md` §8). When the last one ends,
  the idle clock starts again from that moment.
- A view never ends for silence: a still screen sends no frames.
- `status` (daemon) reports `views`: the number of open views.

## 5. Records

The daemon→`ifa view` stream (after the reply line) and the `ifa view`→tab stream (`GET /stream`) use the same records:

```
[kind: u8][length: u32 big-endian][payload: length bytes]
```

| Kind | Name | Payload |
|---|---|---|
| 1 | `config` | JSON object: the setup of §4.1 (`codec`, `description`, `width`, `height`, `display`, `scale`, `turn`) |
| 2 | `frame` | `[flags: u8][RTP timestamp: u32 big-endian][sample]`; flags bit 0 = keyframe, bit 1 = damaged; the sample is the MP4 sample form of `media.md` §2.6 (each NAL behind a 4-byte big-endian length; no VPS, SPS, PPS, AUD) |
| 3 | `status` | JSON object `{"state": "connecting" \| "live" \| "lost", "message": <string, optional>}` |
| 4 | `turn` | JSON object `{"turn": "rot0" \| "rot90" \| "rot180" \| "rot270"}` |

- Only frames with a picture are sent (`media.md` §2.5); the timestamps are the RTP clock (24 000 per second).
- **Damaged**: from the first frame a lost packet touched (also when the loss left that frame without a picture, so it
  is not sent) until the next keyframe (with one keyframe per stream: until
  the stream ends). The keyframe itself is damaged when a packet inside it was lost.
- A record longer than 16 MiB is refused by the reader (`ifa view` ends that stream).
- The daemon sends `status` only to end a view (`lost`); `ifa view` adds `connecting` and `live` for its tabs and does
  not pass the daemon's `status` records on (it reports the end itself, §3).

## 6. The page

One self-contained HTML page (no outside files).

- It opens `GET /stream` and reads records. On a `config` it sets up a WebCodecs `VideoDecoder` with `codec`,
  `description` (the `hvcC` bytes; samples are then length-prefixed), the coded size and `optimizeForLatency`. Frames
  before the first keyframe of a setup are skipped.
- It draws each decoded picture on a canvas turned by `turn` with the `tkhd` matrix of `media.md` §2.6 (the canvas
  takes the played size: width and height swapped at `rot90`/`rot270`), scaled down to fit the window.
- A status line: `connecting`; `live · <width>x<height> · display <n>` with the frames decoded in the last second
  (`<n> fps`, and `(screen still)` at 0); `phone lost: <reason> · retrying`; `ifa view stopped · retrying` when the
  stream connection ends. A browser without WebCodecs or without HEVC decoding says so on the status line.
- When the stream connection ends or the decoder fails, the page drops its decoder and opens the stream again after
  1 s (which gives a fresh keyframe, §3).
- `window.ifaView` exposes `decoded` (pictures decoded), `fps` and `state` (the status line text), for tests.

Tapping on the page is not part of this version.

## Acceptance tests

1. `ifa view --help` lists `--port <PORT>` (default 0) and `--display <DISPLAY>`; `ifa --help` lists `view` right after
   `record`.
2. `ifa view --port <a port in use>` → `listen_failed`, `not_sent`, message starts `cannot listen on 127.0.0.1:`, exit 1.
3. Routes: `GET /` with `Host: 127.0.0.1:<port>` → page; `Host: localhost:<port>` → page; `GET /stream?x=1&t=<token>` →
   stream; `GET /stream` with no `t`, an empty `t` or another token → 401; `GET /other` → 404; `POST /` → 405; `Host: attacker.example:<port>`, `Host: 127.0.0.1:<other port>`,
   `Host: 127.0.0.1` and no `Host` → 403; a line `nonsense` → 400.
4. Nothing is sent to the daemon before a tab opens `/stream`; the stream then carries `status connecting`, the
   daemon's setup as `config`, `status live` and the daemon's frames unchanged; the daemon got `view` with
   `{"display": null}`.
5. Records: `frame_record(key, damaged, ts, sample)` is `[2][len][flags][ts][sample]` with flags 1 (key), 2
   (damaged), 3 (both); `status_record("lost", m)` holds `{"state":"lost","message":m}`; length is big-endian.
6. Setup: for the parameter sets of a 1408x2016 SPS, `config` gives `width` 1408, `height` 2016, a `codec` starting
   `hvc1.`, a `description` that is lowercase hex of the `hvcC` record (its first byte `01`), and `turn` `rot0` when no
   turn was chosen.
7. `view` arguments: `{"display": 16}` and `{"display": "1"}` → `` `display` takes a display number from 0 to 15 ``;
   `{"path": "/tmp/x"}` → `` `view` takes no `path` ``; `"x"` → `view takes an object of arguments`; `null` and
   `{"display": null}` → no display named.
8. Pump (fake phone): a keyframe then a P-frame → the client reads a key `frame` record then a delta one; a loss before
   the second P-frame marks it and every later frame damaged until a keyframe; a frame with a changed PPS is preceded
   by a `config` record; a frame whose slice was lost entirely marks the next frame damaged; the client closing its side ends the pump with `stop_phone: true`; a `Turn(rot90)` event
   writes a `turn` record; an `End(reason)` event writes `status lost` with the reason and ends without stopping.
9. Holding: a daemon context with an open view `holds_daemon()`; after the client went away it does not; a reset of
   the view's tunnel ends it with the reset reason; `end_all` ends every view.
10. Hub: a tab joining opens a stream; a second tab joining while it runs opens a pending one; when that is ready both
    tabs get its `config` and only its frames, and the first stream is closed; a damaged frame opens a fresh stream
    at most once per 5 s, and a fresh stream that fails is tried again; a mid-stream `config` opens a fresh stream; a
    stream that ends sends `status lost` to its tabs and retries after 1 s, then 2 s; with
    no tab left both streams are closed and no retry is scheduled.
11. `view` with `display_unknown` / `no_video` / `start_timeout` replies an error envelope and closes; the message of
    `start_timeout` names `view`.
12. REAL-PHONE: `ifa view`, a browser on the printed URL shows the phone's screen with the frame rate above 0 while it
    changes; after `ifa launch com.apple.Preferences` and `ifa button home` the picture changes; two tabs both show it;
    closing every tab stops the phone's stream (its screen-sharing indicator goes away) and the daemon later exits for
    idleness; unplugging the phone shows `phone lost` and plugging it back makes the picture return without reloading.
13. REAL-PHONE: `ifa record start` while a view is open, then `ifa record stop` → a complete file; the view keeps going.
