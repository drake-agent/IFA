# Media: screenshots, screen recording, displays

This file fixes how `ifa` captures what the phone shows: a PNG screenshot, an MP4 recording of the screen made from the
phone's own screen-sharing video, and how both pick and orient the right display on a phone with two displays
(iPhone Duo). Error codes, JSON keys and the messages marked **exact** are contracts.

The shared reply envelope (`ok`, `outcome`, `error.code`, `error.message`, `error.hint`, extra fields on an error) is in
`cli.md` / `daemon.md`. Below, "fails with `X`" means an error reply with `error.code = X`. `invalid_argument` errors
have outcome `invalid`; every other error in this file has outcome `not_sent` (nothing reached the phone's screen).

## 1. Screenshot

### 1.1 Surfaces

| Surface | Input | Default path |
|---|---|---|
| CLI `ifa screenshot [-o FILE]` | `-o/--output` optional | `ifa-screenshot-<STAMP>.png` in the caller's working directory, `<STAMP>` = current UTC time as `YYYYMMDDTHHMMSSZ` (ISO-8601 with `-` and `:` removed, whole seconds) |
| MCP `ifa_screenshot` | `path` required (string) | none |
| Daemon command `screenshot` | `{"path": <string>}`; any other key is rejected (`invalid_argument`) | none |

- The daemon writes the file, and its working directory is wherever the first `ifa` call started it. So the CLI and the
  MCP server resolve a relative path against **their own** working directory before sending it (an unresolvable path
  is sent as given). The daemon refuses a path that is not absolute: `invalid_argument`, message (exact)
  ``screenshot path `<path>` is not absolute``, with a hint asking for an absolute path.
- Not available inside scripts or batches as its own global/step (see `scripting.md`).

### 1.2 Capture

- Service: `com.apple.coredevice.screencaptureservice` over RSD (CoreDevice XPC). Public API:
  `idevice::core_device::ScreenCaptureServiceClient::take_screenshot(display_unique_id, ImageFormat::Png)`. On the
  wire this is feature `com.apple.coredevice.feature.capturescreenshot` / action
  `com.apple.coredevice.action.capturescreenshot` with input `{requestedFormat: "png"}` plus
  `displayUniqueID: <uniqueId>` when a display is named; the answer's `image` (data) is the PNG bytes, written as-is.
- Display: on a phone known to have more than one display (see §3), first ask which display is in use and pass its
  `uniqueId`; on any other phone pass none (the phone uses its primary display). If the phone has two displays and
  cannot say which is in use, fail with `display_unknown` (§3.5) and take no picture.
- Time limit 20 s: on expiry fail with `screenshot_failed`, message `screenshot: no answer within 20 s`. Any service
  error is also `screenshot_failed` (message `screenshot: <error>`).
- The picture shows the display as it looks: a landscape screen gives a landscape PNG.
  REAL-PHONE: that the inner display of an iPhone Duo in landscape returns a landscape PNG.

### 1.3 Writing the file

- Missing parent directories are created.
- The bytes go to a **new** file next to the target, named `.<name>.<32 hex>.tmp`, created exclusively with mode 0600
  (user read/write only: a screenshot may show a balance or a code), fully written and synced, then renamed over the
  target. So:
  - a screenshot **does replace** an existing file at the path (unlike recordings), and the result is 0600 even if the
    old file was 0644;
  - a failed write never empties or changes an existing file at the path, and leaves no temporary file behind.
- Write failure: `write_failed`, message `<path>: <io error>`.
- Success reply fields: `path` (as given), `bytes` (PNG size).

## 2. Screen recording

### 2.1 Surfaces and arguments

| Surface | Form |
|---|---|
| CLI | `ifa record <start\|stop\|status> [-o FILE] [--display N]` |
| MCP | `ifa_record` with `action` (required, `start`/`stop`/`status`), `path`, `display` |
| Script | `record(action, opts)` |
| Daemon command | `record` with `{"action", "path", "display"}` |

Defaults for the file of `start` when no path is given:

| Who starts it | Default file |
|---|---|
| CLI | `ifa-record-<FSTAMP>.mp4` in the caller's working directory, made absolute by the CLI |
| MCP / daemon with no `path` | `<state dir>/ifa-record-<FSTAMP>.mp4` (state dir: `config-env.md`) |
| Script | always the daemon default; a script that passes `path` (any value) fails `invalid_argument`, message (exact) `a script cannot choose the file; the recording goes to ifa's state directory` |

`<FSTAMP>` is UTC to the millisecond: `YYYYMMDDTHHMMSSmmmZ`, 19 characters, 17 digits, ending in `Z`.

Argument checks (all `invalid_argument`; messages exact; `null` values count as absent):

| Input | Message |
|---|---|
| arguments not an object (and not null) | `record takes an object of arguments` |
| no `action` | `record needs an action: start, stop or status` |
| unknown action `X` | ``unknown record action `X` (start, stop, status)`` |
| a key the action does not take (`start` takes `path`, `display`; `stop`/`status` take nothing) | `` `record <action>` takes no `<key>` `` |
| `path` not a string | `` `path` takes a path `` |
| `path` relative | `` `path` must be an absolute path `` |
| `display` not an integer 0..=15 | `` `display` takes a display number from 0 to 15 `` |

### 2.2 One recording slot per daemon

The daemon holds at most one recording. States: `idle`, `recording`, `stopped`, `failed` (a stopped recording whose
file could not be completed).

- `start` while recording: fail with `recording_running` (message `a recording is already running`), extra field `path`
  = the running recording's path, hint to stop it first. Nothing changes.
- `stop` with nothing running and no uncollected report: fail with `no_recording` (`no recording to stop`). Nothing
  changes.
- `status` never changes state. Idle: `{"state": "idle"}`. Recording: the live report (§2.9). After an end: the last
  report again (`state: "stopped"`), or `{"state": "failed", "error": {…}}` when the file could not be finished.
- A recording that **ended on its own** (§2.8) keeps its final report "uncollected". It is handed out exactly once: by the
  next `stop` (which returns it as its own result), or by the next `start` (which returns it under `previous`, both
  on success and on failure of that start), or by the end of the script that started it.
- The daemon must not exit for idleness while recording. After a recording ended on its own with the report not yet
  collected, it stays up for one more idle period (the normal idle-exit time) so the report can be collected, and no
  longer.
- Taps, swipes, reads and every other command keep working while a recording runs. The recording has its own media
  session; starting, closing or retrying the input session never stops the recording's video, and stopping the
  recording never stops the input session's streams (§2.4).

### 2.3 Which display is recorded

1. If the caller named `display`, only that display is tried; its failure is the answer.
2. Else, on a phone known to have two displays: the display in use (§3), by the number the phone gives it
   (`displayId`). If the phone gives no number, fail with `display_unknown` (message includes
   `the phone gave no number for the display in use`).
3. Else (one display, or not yet known): try displays **1, 0, 2** in that order.

What the video must match ("shape check"):

- Phone with one display: the screen size in points as an accessibility reading reports it (a fresh-enough reading is
  taken if needed). The video's pixel size must have the same aspect as those points (§3.4), else `display_mismatch`.
- Phone with two displays: the active display's **panel** size (portrait, unrotated). If it fits, the file is marked to
  be turned by the display's current rotation (§2.6). If it does not fit the panel but fits the rotated screen size,
  it is kept unturned. Neither: `display_mismatch`.

Per candidate: open the video (time limit 20 s; failure → `record_failed`, message `video stream: <error>` or
`video stream: no answer in time`, extra `display`), then wait up to **5 s** for the first keyframe. None →
`no_video`, message `display <n> sent no video`, hint to pick another display with `--display`. On any failure of a
candidate its working file is discarded at once and its video stopped on the phone before the next candidate starts
(the next candidate writes the same target path).

Across candidates (only when no display was named): `no_video`, `display_mismatch` and `record_failed` move on to the
next candidate and are recorded in `tried` as `{"display": n, "error": <code>, "message": <message>}`. Any other error
is returned as is. The whole `start` gives up after **45 s** (`start_timeout`, message (exact)
`` `start` gave up after 45 s before any display sent video ``, with `tried`); a `start_timeout` is never treated as a
display's failure. When every candidate failed: if all were `record_failed`, return the last of those with `tried`;
else fail with `no_video`, message (exact) `no display sent video of the screen being read`, with `tried` and a hint
to unlock the phone.

Measured: an iPhone Duo folded sends the cover screen on displays 0 and 1, nothing on 2. Cover display video measured
1408x2048; inner display video 1408x2016 (portrait, even with the screen in landscape).

### 2.4 Obtaining the video (session setup, data contract)

Service `com.apple.coredevice.displayservice` over RSD, a RemoteXPC connection (handshake first). Each request is a
CoreDevice invocation dictionary:

| Key | Value |
|---|---|
| `CoreDevice.CoreDeviceDDIProtocolVersion` | int64: 2 when an action id is present, else 0 |
| `CoreDevice.action` | empty dictionary |
| `CoreDevice.coreDeviceVersion` | `{originalComponentsCount: 2 (int64), components: [629, 3] (uint64), stringValue: "629.3"}` |
| `CoreDevice.deviceIdentifier` | a fresh UUID string |
| `CoreDevice.featureIdentifier` | the feature |
| `CoreDevice.input` | the input dictionary |
| `CoreDevice.invocationIdentifier` | a fresh UUID string |
| `CoreDevice.actionIdentifier` | only for actions |

The answer's `CoreDevice.output` is the result; without it, `CoreDevice.error` (or the whole answer) is the error.

| Feature | Input | Use |
|---|---|---|
| `com.apple.coredevice.feature.startmediastream` | start parameters (below) | start the video |
| `com.apple.coredevice.feature.getmediastreamserverstatus` | empty | list running streams |
| `com.apple.coredevice.feature.stopmediastream`, action `com.apple.coredevice.action.mediastreamstop` | `{stopAll: false, identifiers: [UInt64…]}` or `{stopAll: true}` | stop streams |

Starting the video:

1. Pick a fresh client session id (UUID v4). **Before** asking for the video, append it as a line to the media marker
   file `<state dir>/<udid>.media` (one session id per line; duplicates not added).
2. Bind a UDP socket on the tunnel (any port).
3. Build the offer with `idevice::core_device::build_screen_video_offer(call_id, call_info, ssrc)`: `call_id` a fresh
   UUID in upper case; `ssrc` a random u32; `call_info` an `idevice::core_device::CallInfoBlob` with `call_id 0`,
   `client_version 1`, `device_type "Mac17,7"`, `framework_version "2205.3.1"`, `os_version "25F71"`, no device name,
   no audio device uid (what Xcode's device window sends).
4. Send `startmediastream` with `idevice::core_device::build_start_video_parameters(host_ip, udp_port, phone_ip, 50001,
   offer, 140, display, session_id)` (140 = client supported features, as Xcode sends).
5. The phone then sends RTP datagrams to the socket. Every datagram counts as "video is arriving" (§2.8) even if it
   forms no frame.

REAL-PHONE: the recorder starts only a video stream for its session (no audio stream first), alongside the input
session's own audio session. Whether a video-only session works with no input session open is not covered by any test.

Each stream in the `getmediastreamserverstatus` answer (`sessions` array) belongs to a client session found at
`connection.options.avcMediaStreamOptionClientSessionID.uuid` (compare case-insensitively), and is named by
`connection.streamConfig.RemoteSSRC` (must fit in u32; a larger value is no usable name).

Stopping one client session's streams (never another client's, e.g. Xcode's screen view or the input session):

1. Ask the status. Not a dictionary with a `sessions` array → send `stopAll: true` once and treat that as done.
2. None of ours listed → done.
3. First round and all ours have a name → stop them by name: `stopAll: false`, `identifiers` = the names as **UInt64**
   XPC values (the phone decodes each as UInt32 and refuses int64). Then allow the phone up to **1.5 s** to drop them
   from its list (re-ask every 100 ms).
4. Still listed (or nameless), and nothing of other sessions runs, and `stopAll` not yet sent → `stopAll: true`, then
   allow 1.5 s again.
5. Still listed after `stopAll`, or other sessions' streams run → error: `the phone kept the streams of session <id>
   (<n> stream(s) of other sessions run)`. Never send `stopAll` while another session's stream runs.
6. The whole stop is bounded by **5 s** (`no answer within 5 s`). Only a confirmed stop removes the session id from the
   marker file (the file is deleted when it becomes empty).

A request cut off by a timeout may leave its answer on the connection; such a connection is never reused (open a new
one for the next request).

Leftover streams: a session id left in the marker (from a killed `ifa`, a start cut off, a failed stop, a tunnel reset)
keeps the phone encoding for its RTCP timeout, about an hour (measured after `kill -9`). Housekeeping (every 5 s tick,
`daemon.md`) takes the first marked id that no live session (input session or recording) owns, moves it to the end of
the file (so a hung one does not block others), and stops it with a budget of 3 s to connect + 5 s to stop. After a
failed try, no leftover is tried for 30 s. On daemon exit, if the marker names any session, the daemon (within 20 s in
all) rebuilds a tunnel and tries each leftover once.

### 2.5 The video wire format (HEVC over RTP)

- RTP (RFC 3550) datagrams; only payload type **100** is used, anything else and any payload shorter than 2 bytes is
  ignored. Parse with `idevice::core_device::RtpPacket::parse`.
- Payload: HEVC per RFC 7798. NAL type = `(first byte >> 1) & 0x3f`.
  - Type 48 (aggregation packet): after the 2-byte payload header, repeated `[u16 big-endian length][NAL]`; stop at a
    truncated entry; skip NALs shorter than 2 bytes.
  - Type 49 (fragmentation unit): byte 2 is the FU header (S = 0x80, E = 0x40, type = low 6 bits). On S, rebuild the
    NAL header as `(p[0] & 0x81) | (type << 1), p[1]` and start the NAL with `p[3..]`; middle fragments append
    `p[3..]`; on E the NAL is complete. An FU with fewer than 3 bytes is ignored.
  - Any other type: the payload is one whole NAL.
- RTP clock: **24 000 ticks per second** (measured against sender-report wall clock on iOS 27.2.1; not 90 kHz).
- A frame (access unit) = all NALs under one RTP timestamp. A frame is complete when its packet carries the RTP marker
  bit, or when a packet with a different timestamp arrives (it closes the previous frame even without a marker). A
  frame is never held back waiting for the end of the stream.
- Sequence numbers (16-bit, wrapping): delta 0 or delta > 0x8000 from the last accepted packet = duplicate or late
  packet, dropped without counting. Delta > 1 = `delta − 1` packets lost; the fragment in progress is dropped; the frame
  continues without it. The "first damaged frame" is the frame being received at the gap, or, when the gap fell
  between frames, the frame of the packet after the gap.
- Keyframe = a frame with any NAL of type 16..=23 (IRAP). A frame "has a picture" when it has any NAL of type < 32.
- Parameter sets in band: VPS (32), SPS (33), PPS (34). AUD is 35. The phone sends them with the keyframe.
- **The phone sends exactly one keyframe, at the start of the stream, and never another.** Consequences that the
  recorder must implement:
  - writing starts at the first keyframe; every frame before it is discarded (undecodable), and packets lost before
    that keyframe's first packet are forgiven (not counted; they damaged nothing in the file);
  - the file has one sync sample; it cannot be cut or seeked to a later independent point;
  - a lost packet after the start damages every later frame until the end; it is reported, not repaired (§2.9);
  - a keyframe that arrives again with **identical** parameter sets changes nothing (it is written as a normal
    sample, counted in `keyframes`);
  - a keyframe or frame carrying a VPS, SPS or PPS **different** from the first ones ends the recording with reason
    (exact) `the phone changed the video's parameter sets`, and that frame and later ones are not written (the file's
    single sample description describes only the first sets).
- A completed frame with no picture (parameter sets only, SEI only, or its slices lost) is not written; the previous
  frame lasts through it.
- Picture size: decode from the first keyframe's SPS (an SPS cut short is refused, not read past). The public API
  `shiguredo_mp4::bitstream::h265::build_hvc1_box(&[vps], &[sps], &[pps], &config)` both builds the sample entry and
  yields width and height. If that first keyframe lacks any of the three sets or its SPS does not parse, it is not used
  and the recorder keeps waiting for a usable keyframe.

### 2.6 MP4 file requirements

- One video track, HEVC, sample entry `hvc1` whose `hvcC` holds the first VPS, SPS and PPS; NAL length size 4 bytes;
  average frame rate "unspecified"; constant frame rate "unknown".
- Samples: each written frame's NALs except types 32..=35 (VPS, SPS, PPS, AUD), each prefixed with a 4-byte big-endian
  length. Sample 0 carries the sample entry. Keyframes are marked as sync samples.
- Timescale = 24 000 (the RTP clock). No composition offsets.
- Sample duration = RTP timestamp difference to the next written frame, across the 32-bit wrap; a zero or backwards
  difference (difference > 2^31) counts as 1 tick. The last sample's duration = wall-clock time from its arrival to
  the stop time, converted to ticks (at least 1). So a still screen (the phone sends few or no frames while nothing
  moves; an iPhone 16 Pro once sent none for 3 s) still yields a file as long as the recording.
- `duration_s` = total ticks / 24 000.
- The file cannot exceed u32 ticks of total duration: a frame that would push the total to `u32::MAX` or past ends the
  recording with reason (exact) `the file reached the longest length it can hold`.
- Creation time in the header = now.
- `moov` goes at the end (no faststart). The samples are appended right after the initial boxes as they come; only the
  sample table stays in memory.
- Rotation: when the shape check (§2.3) chose a turn, the track header (`tkhd`) matrix plays the `W x H` panel frame
  turned. Matrix `[a, b, u, c, d, v, tx, ty, w]`, 16.16 fixed point except `w` in 2.30 (`0x40000000`); a frame point
  (x, y) plays at `(a·x + c·y + tx, b·x + d·y + ty)`. With `ONE = 0x00010000`, `W' = W·ONE`, `H' = H·ONE`:

  | Display rotation | a | b | c | d | tx | ty |
  |---|---|---|---|---|---|---|
  | rot0 | ONE | 0 | 0 | ONE | 0 | 0 |
  | rot90 | 0 | ONE | −ONE | 0 | H' | 0 |
  | rot180 | −ONE | 0 | 0 | −ONE | W' | H' |
  | rot270 | 0 | −ONE | ONE | 0 | 0 | W' |

  `u = v = 0`. rot0 is the identity (equal to the default `tkhd` matrix). A turned file has the same size and the same
  samples as the unturned one; only the matrix differs. The turn is fixed at start: turning the phone during a
  recording is not followed. Reported `width`/`height` are the frame's (panel) pixels, not the played size.
  REAL-PHONE: rot180 is not measured on a phone.

### 2.7 Files on disk; never overwrite

- `start` fails at once if the target path exists: `write_failed`, message (exact form)
  `<path>: <path> already exists: a recording never replaces a file; choose another path`.
- Missing parent directories are created.
- Frames are written to a working file next to the target named `.<file name>.<32 hex chars>.ifa-part`, created
  exclusively with mode 0600. Two recordings to one path at once each get their own working file.
- Finishing: write the index, cut the file right after the end of the index (a half-written last sample may lie past
  it), sync, then publish with an **atomic no-replace** operation: hard-link the working file to the target (the link
  fails if anything is at the target), then remove the working file; where hard links are not available, an atomic
  rename that refuses an existing target (`renamex_np` with `RENAME_EXCL` on macOS, `renameat2` with
  `RENAME_NOREPLACE` on Linux). Never publish by creating an empty placeholder and renaming over it: a file another
  writer puts there between those two steps would be replaced. The target is therefore always a complete file and
  never replaces another.
  - Target taken meanwhile: the finish fails, the working file stays complete, message
    `writing <path>: <path> already exists; the recording is kept as <working file>`.
  - Index write failed (e.g. a full disk): the working file stays, message
    `writing <path>: <error>; the frames are kept in <working file>`.
  - These are `record_failed` errors of the final report.
- A recording that never got a usable keyframe: its working file is deleted and the report fails with
  `record_failed`, message `the phone sent no video`.
- A start that is cut off or abandoned (timeout, a failed candidate, the attempt dropped) deletes its working file and
  leaves no target file; a late cleanup of an abandoned attempt must not touch the next attempt's working file.
- A daemon killed outright leaves only the working file, without an index.
- A file whose name merely looks like another's working file (e.g. `run.mp4.part`) is an ordinary target.

### 2.8 Ending

`stop` ends the file at the moment `stop` is received (frames still arriving while the phone stops the stream are not
written), completes it, then stops the recording's streams on the phone (§2.4), then replies.

A recording also ends on its own; the file is completed with what came, the stream is stopped on the phone, and the
reason goes in `ended_reason` (exact strings):

| Cause | `ended_reason` |
|---|---|
| parameter sets changed | `the phone changed the video's parameter sets` |
| u32 duration reached | `the file reached the longest length it can hold` |
| a sample write failed | `writing the file failed: <io error>` |
| ran for `record_max_secs` (config `[daemon]`, default 1800; minimum 1) | `the recording reached its longest length, <N> s (record_max_secs)` |
| silent and the phone no longer lists the stream | `the phone stopped sending the video` |
| silent and 3 status checks in a row unanswered | `the phone stopped sending the video and did not answer 3 checks in a row (<last error>)` |
| tunnel reset / connection closed | `the connection to the phone was reset: <cause>` |
| the daemon stops (`ifa stop`, newer build, shutdown) | `the daemon stopped` |
| the script that started it ended | `the script ended` |

- Silence: when no datagram has arrived for more than **2.5 s**, each housekeeping tick (5 s) checks with the phone:
  reconnect to the display service if needed (5 s limit, own time), then ask the status (2 s limit). The stream still
  listed → reset the miss count. Not listed → end. Error → count a miss; one miss proves nothing; the third miss in a
  row ends it. Any datagram resets the count. Silence alone never ends a recording (a still screen is silent too). A
  silent recording that ends this way ends at the arrival time of its last datagram (its last frame lasts until then).
- Ends caused by frames (parameter sets, length, write error) end at the arrival time of the frame that was not written.
- A reset of only the accessibility connection or of the input session does not end a recording; a full tunnel reset
  does. After a reset the video's stream is stopped by leftover housekeeping once a tunnel is back.
- The daemon's shutdown completes the file before exiting.
- For `record_max_secs`: at the phone's cap of about 6 Mbit/s, 30 minutes is up to about 1.4 GB.

### 2.9 Reports

Live (`start` success and `status` while recording):

| Key | Meaning |
|---|---|
| `state` | `"recording"` |
| `path`, `display`, `started_at` (UTC ISO-8601, whole seconds) | |
| `seconds` | wall time since start, 1 decimal |
| `frames`, `keyframes`, `lost_packets` | so far |
| `width`, `height` | video pixels; `scale` = pixels per point (§3.4) |
| `ended_reason` | `null` while running |
| `first_loss_s`, `warning` | only when `lost_packets > 0` |

Final (`stop`, uncollected report, `previous`, script `recording`): `state: "stopped"`, `path`, `duration_s` (3
decimals), `frames`, `keyframes`, `lost_packets`, `bytes` (final file size), `width`, `height`, `scale`, `display`,
`started_at`, `ended_reason` when it ended on its own, plus the loss fields. A finish that failed gives
`record_failed` (with `ended_reason` in the error's extra fields when it ended on its own); in `status`/`previous`/
script results that is shown as `{"state": "failed", "error": {…}}`.

Loss: `lost_packets` counts from the first written keyframe on. `first_loss_s` = seconds into the file of the first
damaged frame (3 decimals; 0 when the damage hit the first keyframe itself). `warning` =
`{"code": "packets_lost", "message": "<n> video packets were lost; the picture is likely damaged from <s> s to the
end", "hint": …}` (when the position is unknown the message says `from a lost packet to the end`). The result stays
`ok: true`. Advice: record over USB. Measured: iPhone 16 Pro over Wi-Fi, 2 of 9 short recordings lost packets (9 and
51); none lost over USB in the runs measured. AVFoundation still calls a damaged file playable. iPhone Duo folded over
USB: 1408x2048, 50–52 fps while the screen moves, about 0.5 Mbit/s.

The phone shows its screen-sharing indicator while recording.

## 3. Displays

### 3.1 How `ifa` knows a phone has two displays

A phone with two displays (iPhone Duo) has one touchscreen per display. The count of touchscreens is learned when an
input session lists its HID devices (`device-protocol.md`) and saved to `<state dir>/<udid>.touchscreens` (a decimal
number), so later daemons know it. More than 1 → "several displays". Unknown or 1 → treated as one display: no display
question is asked; screenshots name no display (the primary, i.e. the cover display on a Duo) and recordings use the
1, 0, 2 search.

### 3.2 Asking which display is in use

- Service `com.apple.coredevice.deviceinfo` (RSD, RemoteXPC with handshake); feature
  `com.apple.coredevice.feature.getdisplayinfo`, empty input, the invocation dictionary of §2.4 (no action). Time limit
  5 s for connecting and 5 s per answer (answers measured 15 ms median, up to 150 ms over Wi-Fi). The connection may
  be kept for the next question; after any error it is discarded, and it goes with the tunnel.
- Answer: `CoreDevice.output.displays` = array of dictionaries. Per display: `uniqueId` (string), `displayId`
  (integer, optional), `bounds` = `[[x, y], [w, h]]` in pixels (reals or integers), `pointScale` (> 0), `active`
  (bool), `currentOrientation` (`rot0`, `rot90`, `rot180`, `rot270`).
- Ignore displays whose size is not positive (the phone lists zero-size ones, even marked active). Of the rest,
  exactly one must have `active: true`; else error `<n> displays are active, not one`.
- Errors: no `displays` → `the answer lists no displays`; missing `uniqueId`/`currentOrientation`/`pointScale`/`bounds`
  → `the active display has no <key>`; unknown orientation → ``unknown display orientation `<value>` ``; no output →
  the `CoreDevice.error` text.
- Result: `uniqueId`, optional `displayId`, panel size in points = pixel bounds ÷ `pointScale`, rotation.

Measured on an iPhone Duo (iOS 27.2.1):

| Display | `displayId` | pixels | scale | panel points | rotation |
|---|---|---|---|---|---|
| cover (active folded) | 1 | 1398x2034 | 3 | 466x678 | always rot0 |
| inner (active unfolded) | 2 | 2007x2853 | 3 | 669x951 | rot0/rot90/rot270 |

### 3.3 Two coordinate spaces and rotation

- **Panel space**: the panel's own points, however it is turned. The frames of the system's own surfaces (home
  screen, Control Center) are in panel space.
- **Screen space**: the screen as turned: panel width/height swapped at rot90 and rot270. App frames and the screen a
  direction gesture is laid out on are in screen space.
- Mapping a point of screen space, as shares `(u, v)` of its width and height, onto panel shares:

  | Rotation | panel share |
  |---|---|
  | rot0 | (u, v) |
  | rot90 | (v, 1 − u) |
  | rot180 | (1 − u, 1 − v) — REAL-PHONE: not measured |
  | rot270 | (1 − v, u) |

  Panel-space points map straight through. Panel points = share × panel size. Touch report units = round(share ×
  65535), clamped to 0..=65535 (points outside the space clamp to the edge).
- A reading's points are valid only on the same display (`uniqueId`), with the same rotation and the same space size
  (±0.5 pt). rot90 and rot270 have equal sizes but are not interchangeable. A reading that did not know its display
  is never valid on a two-display phone. Describing a reading for messages: `<w>x<h> on display <uniqueId> turned
  <rotation>`, or `<w>x<h> on a display that was not known`. (Gesture use of this is in `scripting.md` /
  `device-protocol.md`.)

### 3.4 Pixels vs points ("shape check")

Given a size in points `(pw, ph)` and an image `(w, h)` in pixels: `sx = w/pw`, `sy = h/ph`. Fits when all are positive
and `|sx − sy| ≤ 0.01 × max(sx, sy)`; then `scale = (sx + sy)/2`. Otherwise `display_mismatch`, message
`the image is <w>x<h> pixels but the screen reads <pw>x<ph> points`, with a hint that the picture is of another display
(retry after folding/unfolding settles; for a recording pick another with `--display`). Examples: 402x874 pt vs
1206x2622 px → fits, scale 3; vs 2622x1206 → mismatch; 400x800 vs 1200x2422 (0.9% off) fits, vs 1200x2436 (1.5%) does not.

### 3.5 `display_unknown`

When a two-display phone cannot say which display is in use (folding/unfolding, an error, no touchscreen for it),
commands that touch or capture fail with `display_unknown`, message beginning `the display in use is not known: `,
hint: wait a moment and retry. `ifa read` alone goes on with a warning (see `accessibility.md`).

## Acceptance tests

1. `ifa screenshot` with no `-o` in `/tmp/w` → daemon receives an absolute `/tmp/w/ifa-screenshot-YYYYMMDDTHHMMSSZ.png`.
2. Daemon `screenshot` with `{"path": "shot.png"}` → `invalid_argument`; with an absolute path → accepted.
3. Screenshot over an existing 0644 file `old` → file now holds the PNG, mode 0600, no other file left in the directory.
4. Screenshot into a read-only directory holding `keep` → `write_failed`; the existing file still reads `keep`.
5. On a phone with `touchscreens` = 2, screenshot passes the active display's `uniqueId`; with 1 or unknown it passes none.
6. `record` argument table of §2.1: `{"action":"start","path":"a.mp4"}` → message contains `absolute`; `display: 16`
   and `display: "1"` → message contains `display`; `{"action":"stop","path":"/tmp/a.mp4"}` → ``takes no `path` ``;
   `{"action":"pause"}` → `unknown record action`; `{}` → `needs an action`; `"start"` → `object`; `display: null`
   → treated as absent and default path used.
7. Script `record("start", {path: "/tmp/x.mp4"})` → `invalid_argument` with the exact script message.
8. Candidates: no display named, one-display phone → tries [1, 0, 2]; named 0 → [0]; two-display phone, inner active
   (`displayId` 2) → [2]; cover active → [1]; named 0 wins over the active display; active display without
   `displayId` → `display_unknown`.
9. Shape: one-display screen 402x874 pt with video 1206x2622 → fits, no turn; screen 951x669 with 1408x2016 →
   `display_mismatch`.
10. Inner panel 669x951 at rot90 or rot270 with video 1408x2016 → width 1408, height 2016, file turned by that
    rotation; at rot90 with video 2016x1408 → no turn; cover 466x678 with 1408x2048 → no turn; cover with 1408x2016 →
    `display_mismatch`; inner at rot0 with 1408x2048 → `display_mismatch`.
11. `start_timeout` message contains `45 s`, and it is not passed over as a display failure.
12. RTP assembly: an AP holding VPS+PPS, then an IDR slice (type 19) in two FUs with S then E → one frame of 3 NALs,
    the rebuilt slice NAL is `[19<<1, 1, 1, 2, 3]`, it is a keyframe, its sample is 4+5 bytes (parameter sets left
    out), lost 0.
13. Seq 10 then 13 within one timestamp (FU start, then FU end) → lost 2, frame has no NALs, first damaged timestamp =
    that frame's; a late seq 11 is ignored and not counted; a new timestamp without marker closes the previous frame;
    a 4-byte datagram is skipped; a later loss does not move the first damaged timestamp.
14. A frame missing its marker packet followed by a whole frame with marker → both frames come out, in order.
15. Gap between two frames (seq 20 marker, then seq 23) → lost 2, damaged = the later frame.
16. SPS built for 1408x2016 → picture 1408x2016; a 3-byte truncated SPS → no parameter sets.
17. Recording: P-frame (ts 600) then keyframe (ts 1000) then P (1400) then P with seq gap (1800), stop 1 s after last
    arrival → 3 frames, 1 keyframe, 1 lost packet, duration = (800 + 24 000)/24 000 s, `bytes` = file size; a second
    finish fails.
18. Params-only frame, SEI-only frame and a frame whose slice was lost are not samples; the frame before lasts through
    them.
19. Packets lost before the first keyframe → `lost_packets` 0, no warning. Loss inside the keyframe → lost 1,
    `first_loss_s` 0; loss right after it (2 packets) → lost 2, `first_loss_s` 400/24 000.
20. A changed PPS in a later keyframe ends the recording with the exact reason; `frames` stays 2; the same keyframe
    again changes nothing (frames 4, still recording).
21. Silent check: misses on two checks → continue; an answer resets the count; third miss in a row → reason contains
    `did not answer 3 checks in a row` and the last error; `not listed` → `the phone stopped sending the video`.
22. Silence threshold: last datagram at t; at t + 2.5 s exactly not silent, at t + 2.5 s + 1 µs silent; a datagram
    that forms no frame still counts; a recording ended this way has `duration_s` measured to the last datagram.
23. A recording checked against a longest length it has already reached ends with
    `the recording reached its longest length, <N> s (record_max_secs)` (N = the limit in whole seconds; a configured
    0 is raised to 1), and its file exists. The length counts from the first keyframe's arrival, so a slow start does
    not make the file longer than the limit.
24. Slot: `stop` when idle → `no_recording`, still idle; `start` while recording → `recording_running` with `path`;
    after `stop` → `state: stopped`, no `warning` without loss, file exists; `status` keeps the last report; a new
    start is allowed.
25. Ended on its own → file complete without `stop`; held for collection within the idle period only; `status` does
    not collect; collected once; then `stop` → `no_recording`. `stop` also collects an uncollected report.
26. Loss of 2 packets with the next frame 1 s into the file → live and final `first_loss_s` 1.0, `warning.code`
    `packets_lost`, message contains `1 s`, hint present.
27. MP4: four samples with durations 400, 400, 800, 400 → timescale 24 000, track duration 2000, sample timestamps
    0/400/800/1600, data intact, first sample carries the `hvc1` entry; no working file remains.
28. Timing helpers: 1000→1400 = 400; `u32::MAX−99`→300 = 400; 1400→1000 = 1; 7→7 = 1; 500 000 µs = 12 000 ticks;
    0 µs = 1 tick; 240 000 ticks = 10 s.
29. Matrix: for every rotation and frame 1408x2016, the panel point of screen share (u, v) plays at share (u, v) of the
    played size (swapped at 90/270); rot0 equals the default `tkhd` matrix; a rot90 file has the same length and
    samples as a rot0 file, only the matrix differs.
30. Never overwrite: two writers to one path → two 0600 working files; first finishes into place; second fails with
    AlreadyExists, leaves the landed file untouched and keeps its working file; creating a writer for an existing path
    fails AlreadyExists; `run.mp4.part` is an ordinary target.
31. Discarding a writer or dropping an unfinished attempt leaves neither target nor working file; a late drop of an
    abandoned attempt leaves the next attempt's working file alone.
32. Media status parsing: only streams whose client session uuid matches (case-insensitively) are ours; RemoteSSRC
    2 292 078 377 is a name, `u32::MAX + 1` is none; a non-dictionary status names nothing.
33. Stop decisions: nothing of ours → done; ours named → stop by name; asked by name and still listed with nothing
    else → `stopAll`; still listed with another session's stream → error (1 other), never `stopAll`; nameless stream
    alone → `stopAll`; still listed after `stopAll` → error; status without `sessions` → `stopAll`, then done.
34. Marker: mark a, b, a → [a, b]; unmark removes; empty marker file is deleted; a file `c` without line end reads [c];
    leftovers skip live ids and rotate (stuck, old, stuck), trying does not strike.
35. getdisplayinfo: folded answer (cover active, inner inactive, a zero-size display) → cover, 466x678, rot0, id 1;
    unfolded (inner active rot270, a zero-size active display) → inner; none active, two active, `rot45`, no
    `uniqueId`, empty answer → error; active without `displayId` → still the display, id absent.
36. Coordinates: cover panel = screen = 466x678; inner home screen at any rotation maps panel share (0.2, 0.6) straight;
    inner rot270 screen point at share (0.2, 0.6) → panel share (0.4, 0.2); rot90 → (0.6, 0.8); rot0 unchanged; rot180
    → (0.8, 0.4); point (−5, 700) on cover → (0, 65535).
37. Reading validity: rot90 reading valid on rot90 only, not rot270, rot0, cover, nor another display of same size and
    turn; a reading with no display is never valid; a size differing by more than 0.5 pt is invalid; description
    strings as in §3.3.
38. Shape check examples of §3.4.

REAL-PHONE items: video-only session without an input session (§2.4); landscape screenshot on the inner display
(§1.2); rot180 mapping and matrix (§2.6, §3.3); the one-keyframe behavior and 24 kHz clock on other iOS versions;
display numbering 0/1/2 on phones other than the iPhone Duo and iPhone 16 Pro.
