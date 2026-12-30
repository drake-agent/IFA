# Scripts, batches, selectors, keys and how actions land on the screen

This file fixes the behavior shared by `ifa script` / `ifa run` (MCP `ifa_script` / `ifa_run`), `ifa batch` (MCP
`ifa_batch`) and the single-action commands they call. The result envelope (`ok`, `outcome`, `error`, `elapsed_ms`) and
exit codes are in `cli.md`; screen readings and element fields are in `accessibility.md`; the money guard that every
key, type and submit passes is in `guard.md`.

A script or a batch runs on one phone: the one the call addresses (`--udid` or the MCP `udid` argument). No step,
global or argument names another phone; to drive two phones at once, send two calls (`mcp.md` "Several phones"), or run
one saved script on several phones with `ifa run <name> --phones <all|UDID,...>` (`cli.md` §3.10).

Terms used below:

- **reading**: one accessibility snapshot of the screen. A reading "≤ 1.5 s old" may be reused instead of asking the
  phone again (1500 ms, overridable with env `IFA_REUSE_MS`); a "fresh reading" always asks the phone (about 1.1–1.2 s).
- **brief element**: `{id, role, label?, value?, identifier?, frame?}` (keys present only when the element has them).
- **screen summary**: `{apps: [front app names], element_count, labels: [first N labels, application elements
  excluded]}`; N is 12 unless stated.
- **signature**: the list, in reading order, of each element's (role, label, value, frame rounded to whole points).
  `screen_changed` means the signatures before and after differ.
- **unread note**: the exact string
  `the screen could not be read; sent on the last known screen size, not verified`.

---

## 1. Scripts

### 1.1 Request and engine

- A script is JavaScript run by an embedded QuickJS engine (`rquickjs`) inside the daemon, on its own thread.
- The code is the **body of a function** with one parameter, `args`, run in strict mode. A top-level `return` ends the
  script; its value becomes the result's `outputs`.
- `args` is the object the caller passed (CLI `--arg k=v` gives strings; MCP `args` can hold any JSON). Absent → `{}`.
- The daemon request is `{code, args, script?, source?}`. `code` missing or not a string → `invalid_argument`
  ``script needs `code` ``. `args` that is not an object is treated as `{}` at this level (the MCP and CLI front ends
  reject it earlier). `script` and `source`, when strings, are copied into the result (success or failure).
- The script has only the language built-ins (`JSON`, `Date`, `RegExp`, `Map`, `Promise`, …) and the globals below.
  These are **undefined**: `require`, `process`, `fetch`, `XMLHttpRequest`, `std`, `os`, `Deno`, `Bun`, `WebSocket`,
  `setTimeout`, `importScripts`, `Worker`. A static `import` is a syntax error (`script_error`, `not_sent`); a dynamic
  `import()` must never load anything. No file, network, process or timer access.

### 1.2 Globals

Every phone function sends one call to the daemon and returns the **full result object** of the command of the same
name (`ok: true`, `outcome`, `elapsed_ms`, and the command's fields), except where noted. An options argument that is
not a plain object (absent, `null`, an array, a primitive) counts as `{}`. Options are merged with the positional
argument; the positional argument wins on a clash.

| Global | Call sent (name, arguments) | Returns |
|---|---|---|
| `read(opts)` | `read`, opts (`app`, `all`, `full`, `max_age_ms`, `raw`) | result |
| `find(selector, opts)` | `find`, `{...opts, selector}` (`all`) | result |
| `tap(target, opts)` | `tap`, `{...opts, target}`; `target` = selector, `"x,y"`, `{x, y}`, or an **array** of those (tap list) | result (§4.3, §4.4) |
| `swipe(how, opts)` | `swipe`; `how` a string → `{...opts, direction: how}`; an object → `{...opts, ...how}` (`from`, `to`, `duration_ms`, `drag`) | result |
| `pinch(how, opts)` | `pinch`; string → `direction`; object → merged (`scale`, `rotate`, `at`, `duration_ms`) | result |
| `scroll(direction, opts)` | `scroll`, `{...opts, direction}` (`until`, `max`) | result |
| `type(text, opts)` | `type`, `{...opts, text: String(text)}` (`clear`, `submit`) | result |
| `key(name, opts)` | `key`, `{...opts, key: name}` | result |
| `button(name, opts)` | `button`, `{...opts, button: name}` | result |
| `launch(app, opts)` | `launch`, `{...opts, app}` (`restart`, `arguments`, `environment`, `foreground_timeout_ms`) | result |
| `apps()` | `apps`, `{}` | result |
| `waitFor(selector, opts)` | `wait_for`, `{...opts, selector}` (`timeout_ms`, default 8000) | result with `element` (brief) |
| `readField(spec)` | `read_field`, spec (`selector`, `take`, `regex`, `timeout_ms`) | **the text value only** (a string) |
| `readList(spec)` | `read_list`, spec (§6.3) | result with `rows`, `count`, `scrolls`, `ended` |
| `syslog(action, opts)` | `syslog`, `{...opts, action}` | result (`syslog.md`) |
| `record(action, opts)` | `record`, `{...opts, action}` | result (`media.md`) |
| `sleep(ms)` | none | `undefined`; waits `Number(ms)` ms (non-numbers → 0), clamped to 0..600000; ends early if the run is stopped |
| `log(...xs)` | none | `undefined`; appends one log line: each argument as-is if a string, else its `JSON.stringify`, joined by one space |
| `output(key, value)` | none | `undefined`; sets `outputs[String(key)]` to the JSON value (`undefined` → `null`); a later call with the same key replaces it |
| `console.log/info/warn/error` | none | same as `log` |

`log`, `output`, `sleep` and `console.*` are not calls: they do not count in `calls` and never reach the phone.

Every call accepts an extra option `hint: "<text>"`. It is removed before the command runs; if that call fails, its
`error.hint` is replaced by this text (what the person should be told, e.g. "look at the phone" on a `waitFor` that
sits out Face ID).

Script-only `tap` options: `timeout_ms` (how long to wait for a selector target to appear, default 5000; `0` = do not
wait) and `settle` (default `true`: wait until the target holds still, §6.2). Both are removed before the tap. For a
selector target the order is: wait for it (§6.1), let it settle (§6.2), then tap (§4.3). A point target is tapped at
once. For an array target, the tap list (§4.4) runs and the remaining options are ignored. Any other unknown option
key is `invalid_argument`.

Script restrictions on calls (checked before anything is sent; `invalid_argument`, `not_sent`):
- `syslog` with a non-null `output`: `a script cannot write a file; read the log back with syslog("read")` (exact).
  `output: null` is accepted.
- `record` with a `path` key (any value, `null` included):
  `a script cannot choose the file; the recording goes to ifa's state directory` (exact).

### 1.3 When a call fails

A call whose result has `ok` other than `true` throws an `Error` with:
`name: "IfaError"`, `message` = `error.message` (or `"the call failed"`), and own properties `cmd` (the call name,
e.g. `"wait_for"`, `"read_field"` — snake case), `code` (`error.code`), `outcome`, `hint` (`error.hint`), `result`
(the whole result object).

The script may catch it and go on, **except** after a call whose own `outcome` is `"unknown"`: the run is stopped
before that call's answer is handed back, so no later call can reach the phone, whatever the script catches. Every call
made after the run was stopped fails with `{"ok":false,"outcome":"not_sent","error":{"code":"script_stopped",
"message":"the script was stopped"}}` and the run ends.

### 1.4 Rules a run applies

- **Front app.** After a successful `launch` in this run, the launched app's pid is remembered. Before each of `tap`,
  `swipe`, `pinch`, `scroll`, `type`, `key`, `button`, `read_field`, `read_list`, the latest reading must list that
  pid among the applications (if the accessibility connection is closed, a reading is taken first). Otherwise the call
  fails `not_sent` `unexpected_app`, message `another app came to the front: <names joined by ", ">`, a hint about
  banners and Focus, and a screen summary of 6 labels. `read`, `find`, `apps`, `wait_for`, `syslog`, `record`,
  `launch` are not checked (so `waitFor` can sit out a Face ID panel that covers the app for a moment).
- **Launch must land.** In a script a `launch` whose result has `foreground` not `true` fails `unknown`
  `launch_not_verified`, message `the app was launched but is not in front` (which stops the run, §1.3).
  Use `launch(app, {foreground_timeout_ms: 30000})` to extend the PID check while a person completes Face ID.
  This only waits for the launched app (up to 600000 ms, within the run limit), without sending any other input.
- **Inputs.** `inputs_sent` counts calls that sent input or may have: `launch`, `tap`, `swipe`, `pinch`, `scroll`,
  `type`, `key`, `button`, `read_list` — counted when the result is `ok: true` or its outcome is `done` or `unknown`;
  `scroll` and `read_list` are also counted when they fail with any code except `invalid_argument` (they may have
  scrolled before failing). A call cut off by the time limit counts if it is one of these. `read`, `find`, `apps`,
  `wait_for`, `read_field`, `syslog`, `record` never count. A `scroll` or `read_list` that reports `scrolls: 0`
  (without an `unknown` outcome) sent no scroll gesture and does not count either.
- **Recording.** A `record("start")` that succeeds makes the recording the run's; a later `record("stop")` (whatever
  its result) releases it. If the run ends (returned, threw, stopped or timed out) while it still owns a recording,
  the recording is stopped with reason `the script ended` and its stop report is added to the result as `recording`.
  `record("status")` and a refused start take nothing.
- **Limits.** Wall-clock limit `[script] timeout_secs` (default 300) clamped to 1..840 s; memory limit
  `[script] memory_mb` (default 64) clamped to 8..1024 MiB; JS stack limit 1 MiB. At the time limit the engine is
  interrupted wherever it is (a busy loop, `sleep`, or waiting on a phone call: that call is abandoned and the phone
  connection is reset with reason ``the script ran out of time during `<cmd>` ``). If the engine has not stopped
  10 s after the run ends, the result is `script_error` `the script did not stop`.
- **Logs.** At most 200 log lines are kept; each is cut to 2000 characters.
- `calls` = number of phone calls the script made (including failed and refused ones).

### 1.5 Result

Success (`ok: true`, `outcome: "done"`):
`{outputs, logs, calls, inputs_sent}` plus `script`/`source` when run by name and `recording` when §1.4 applied.
`outputs` = the `output()` values, then the returned value merged in: a returned object's keys are added (overwriting
same-named `output()` keys); any other non-null returned value goes under `outputs.result`; `undefined`/`null` adds
nothing.

Failure (`ok: false`): always carries `outputs`, `logs`, `calls`, `inputs_sent` (and `script`, `source`, `recording`
when applicable), and `screen_summary` (from the failed call, else from the latest reading if any).

| How it ended | `error.code` | `error.message` | Extra fields |
|---|---|---|---|
| A call failed and was not caught | `script_failed` | `` `<cmd>` failed: <call's message> `` | `failed_call: {cmd, line, outcome}` (the call's outcome), `reason: {code, message}` of the call, `error.hint` = the call's hint, and every other top-level field of the call's result (`candidates`, `warning`, `value`, …; `ok`, `outcome`, `error`, `elapsed_ms` excluded; fields already set are not overwritten) |
| Stopped after a call with outcome `unknown` | `script_failed` | as above, for that call | as above, with `failed_call.line: null` |
| The script threw (its own `throw`, a JS error, a syntax error, out of memory) | `script_error` | the error's message (out of memory: the engine's message, which contains "memory") | `line` |
| Time limit | `script_timeout` | `the script ran longer than it is allowed to` (exact) | hint naming `[script] timeout_secs` and, if input had gone out, to read the screen first |
| Engine could not start / result unreadable / did not stop | `script_error` | a short reason | — |

Outcome of a failed run: `unknown` if the failing call's outcome was `unknown` or `inputs_sent > 0`; otherwise
`not_sent`. When `inputs_sent > 0` and no hint was set, the hint says the script stopped after it had sent input and
to check the screen with `ifa read` before running it again.

`line` (and `failed_call.line`) is the 1-based line of the script's own code where the uncaught error was raised (the
first stack frame inside the user's code, not inside the globals), clamped to the number of lines of the code; `null`
when no such frame exists. A syntax error reports the line it was found on.

### 1.6 Saved scripts

- `ifa run <name>` / `ifa_run`: looked up first as `<config dir>/scripts/<name>.js` (config dir: `IFA_CONFIG_DIR`, else
  `~/.config/ifa`, on Windows `%APPDATA%\ifa`; see `config-env.md`), then among the built-in examples. `source` is the
  personal file's path or `builtin:<name>`.
- A name that ends in `.js`, is empty, starts with `.`, or contains `/`, `\`, `:` or NUL →
  `invalid_argument` `"<name>" is a file, not the name of a saved script` (exact), hint: run a file with
  `ifa script <file>`. Non-ASCII names (`토스-지출`) are fine.
- Not found → `not_sent` `script_not_found`, `no script named "<name>"` (exact), hint: list with `ifa scripts`;
  personal scripts live in `~/.config/ifa/scripts/<name>.js`.
- `ifa run <name> --phones <all|UDID,...>` runs the script on each phone separately, with the same `--arg` values: each
  phone has its own run, limits and result (`cli.md` §3.10). `ifa_run` runs on one phone.
- `ifa scripts` / `ifa_scripts` → `{count, scripts: [{name, description, source}]}`: personal `*.js` files first,
  sorted by file name (name = file stem), then built-ins not shadowed by a personal file of the same name.
  `description` = the first non-blank line with `//` stripped and trimmed, if that line starts with `//`; else `""`.
- Built-in examples (written for a Korean-language phone; each has a non-empty description):

| Name | What it does | Returns |
|---|---|---|
| `settings-version` | Restart Settings, scroll down until "일반", tap "일반", tap "정보", read the value of the "iOS 버전" row (`take: "value"`) | `{ios_version}` |
| `calculator-multiply` | `args.a`, `args.b` (default 12, 34; must be digits, else throws); launch Calculator, wait for "등호", tap-list: clear key twice (label regex `^(모두 )?지우기$`), digits of a, "곱하기", digits of b, "등호"; read the display's identifier `StandardInputView;value:<n>` with regex `value:(.*)$` | `{result}` |
| `clock-world-list` | Launch Clock, tap tab "세계 시계", wait for its header, `readList` rows `role: text` with label matching `, (오전|오후) ?[0-9]`, columns `city` (label up to the first comma) and `time`, `key: "city"`, `max_scrolls: 6` | `{cities: rows}` |
| `settings-list` | `args.until` (default "VPN 및 기기 관리"), `args.max` (default 10); open Settings › 일반, then loop: read the app's buttons (not back buttons) top to bottom, collect names (label before the first comma) not yet seen, stop at `until` or after `max` scrolls or when `scroll("down")` does not change the screen; logs a summary line | `{names, found, scrolls}` |

The four example files are product data; only their names, their non-empty descriptions and that `settings-version`'s
code contains `launch(` are fixed.

### 1.7 Recording a script (`record-script`)

A person shows a flow once on the phone; ifa saves it as a saved script (§1.6) that `ifa run` and `ifa_run` replay.

- `ifa record-script start [--name <name>]` / MCP `ifa_record_script {action: "start", name?}`; daemon request
  `record_script {action, name?}`. One recording per daemon, like video `record`'s one slot: a second `start` →
  `not_sent` `recording_running`. Any CLI or MCP client of the same daemon may stop it. `start` takes one reading
  (failing as a reading fails) and answers `{state: "recording", name?, screen}` (`screen` = the first screen's title).
  `ifa record-script status` / `{action: "status"}` answers `{state: "recording", name?, steps}` (`steps` = settled
  steps so far) or `{state: "idle"}`; it reads nothing from the phone. Any client that reaches that phone's daemon may
  call `status` or `stop`; there is no per-caller ownership.
- **Private draft.** While it runs, the recording is only a private draft in the daemon's state folder, its own file
  for each recording: `<state dir>/record-script/<key>.<order>-<hex>.draft` (`<key>` = the lower-case UDID, as for the
  daemon's socket, `daemon.md` §2; `<order>` = 20 digits that sort in start order; `<hex>` = 32 random hex digits;
  folder 0700, file 0600; never ending in `.js`). Each successful `start` creates a new one (create-new, another name
  on a clash) and later writes replace only that file. It holds the name given at `start` (or none) on its first line
  and the script below it. Nothing of a running recording is in the scripts folder, so `ifa scripts` never lists it.
  Whenever the script it would hold changes (a settled step, or a new watch-list value that hides a written string),
  the daemon rebuilds the whole text from the steps with the watch list so far and replaces the draft atomically (a
  private temp file in the same folder, synced, renamed over), then syncs the folder; a write it skips because the
  text is unchanged is not a failure. A step is durable once its write finished: a daemon that ends in any way (SIGKILL
  and power loss included) leaves a complete draft with every durable step; at most the step being settled is lost.
  Until `stop` a launch names the app as the phone shows it; replay resolves that name (§1.6). The watch list is never
  written anywhere. `start` keeps the name checks below and creates nothing in the scripts folder; before the first
  draft write it syncs the drafts folder, the state dir and the state dir's parent. A taken name → `not_sent`
  `write_failed` (`path` = that file), a draft folder it cannot write or sync → `not_sent` `write_failed`, and nothing
  is recorded. Drafts left by earlier recordings never block a `start`. Files of the old fixed names
  (`<udid>.draft`, `<udid>.hidden`) are left untouched.
- **One publish at `stop`.** Before `record_max_secs` elapses, `ifa record-script stop [--name <name>]` /
  `{action: "stop", name?}` takes one last reading and looks up bundle ids for launches. Once the limit is reached,
  `stop` saves only the steps already settled, using the recorded app names without reading the screen or listing apps.
  In either case the daemon writes the final draft (its first line now the name it publishes under), then
  the script is published once as `<config dir>/scripts/<name>.js` (the daemon's config dir; the name `--name`, else
  `start`'s, else `recorded-<YYYYMMDDTHHMMSSmmmZ>` with `-2`, `-3`… if taken): the recording's own 0600 link
  file `.rec-<32 hex of its draft name>.tmp` in the scripts folder, hard-linked (else renamed) to the target without
  replacing anything, the folder synced, then the draft removed, then that link file (the draft is kept when the
  folder sync fails: the file is published all the same, and recovery finds it through the link file and only removes
  the draft). A scripts folder the publish creates is synced into its parent first, and a
  failure there refuses the publish. The answer is `{path, name, known_steps, unknown_steps, skipped_steps}`; exactly
  one file is left, under that name, and no draft. A name already used by a
  file (also one written there by someone else during the recording) → `not_sent` `write_failed` (`path` = that file):
  that file, the draft and the recording stay as they are, and `stop --name <free>` can still publish. A publish that
  fails for another reason (a scripts folder it cannot write) is answered the same way, `write_failed` with the target
  path: the draft and the recording stay and `stop` can be retried. With no recording → `not_sent` `no_recording` `no
  script recording to stop`. A name `ifa run` would refuse (§1.6), with surrounding spaces or control characters, or a
  built-in example's name → `invalid_argument`. Other keys or actions → `invalid_argument`.
- **Recovery.** Drafts left behind (the daemon was stopped, killed or crashed, or the power went) are handled at the
  next start of that phone's daemon, before it takes any command: every draft of that phone, only regular files named
  exactly as its drafts, one recording at a time in start order. A recording with a `.hidden` file, or an empty draft,
  is removed and never published. Any other is first taken out of its place (renamed to a `.claim` beside it), then
  published under its start name when free, else a `recorded-…` name, then removed; a `recorded-…` name is written into
  the claim before it is used. A target that is the same file as the recording's own link file is its own earlier
  publish (so only the claim is removed, never a second copy); a target holding the same text from any other
  recording is taken, and a free name is used. The claim goes only once the scripts folder is synced, and the link file
  only after the claim. New drafts take an order above every pending draft of the phone, so recordings are recovered
  in start order even when the clock was set back between daemon runs. Another recording's files are never
  touched. The daemon holds `<state dir>/<key>.lock` for its life, so one daemon per phone recovers and records. A
  draft that cannot be handled stays in the state folder. The next `record_script` call on that phone (whatever it
  answers) carries `recovered: [...]` once, one entry per recording: `{path}` (the published file),
  `{path, removed: true}` (removed unpublished) or `{path, error}` (left behind).
- **A write that fails** ends the recording there, and the next `record_script` call (`stop`, `start` or `status`) answers once
  `not_sent` `write_failed` with `<draft path>: <I/O error>` and `path` (no field value, no step text); the call after
  that works as usual, and a new `start` makes a new draft. The last good draft stays and is recovered as above. When
  a watch-list value new since the last good write is part of a phone string (a step's title, label or app name) that
  draft holds, the draft is made unpublishable instead and its steps are lost (a typed value is worse than a recording
  the person can redo); text ifa generated itself is never compared. Unpublishable means: deleted, else emptied in
  place, else renamed to its `.hidden` name (same stem), done only once the draft folder is synced. Until then the
  daemon retries every housekeeping tick (5 s) and at exit, and logs a draft still not done when it exits; only that
  recording's file is touched. Left case, accepted: every one of those failed, the daemon died, and the folder is
  writable again; recovery then publishes that draft (owner-only), which holds only text the phone showed before any
  field held it.
- While recording, the daemon reads the phone every 500 ms between commands (a command in flight is never waited for;
  a failed reading is skipped), for at most `record_max_secs` (config, default 1800 s); until then the recording keeps
  the daemon from exiting for idleness. A recording left running longer is no longer read. No exit has a rule of its
  own for a recording: `ifa stop`, idle exit, a newer build taking over and signals stop the daemon as they always do
  (a stop it does not answer in time is killed), and the daemon log names the recording's draft. A newer client stops
  a daemon that refuses `shutdown` the hard way too.
- A screen's **title** is the topmost labelled `header` element (role or trait) of the front app (the first listed
  app). Two readings differ when the front app, the title, or the value of a switch, text field, search field or
  secure text field present on both differs; scrolling, focus, the keyboard and other text do not count. A different
  reading becomes a step only when the next reading agrees with it (settled).
- Each settled change becomes one step, in this order of precedence:
  1. A new named front app → `launch(<bundle id>)` (the app's name when no single installed app has it), with
     `{ restart: true }` the first time that app comes to the front during the recording. The home screen or another
     system surface coming up is unknown.
  2. A new title → `tap({"label": <title>, "role": <role>})` on the one element of the screen before whose label is the
     new title (a row, or a back button); when several carry it, the one button, link, tab, cell or other. None, or
     still several → unknown.
  3. The same title: one switch's value changed → `tap({label, role: "switch"})`. One text, search or secure text
     field's value changed → the comment `// typed text not recorded: <field>` (`<field>` = its label, else its
     identifier, else `field`); typed text is never written, and the person fills it in by hand. Several changed →
     unknown.
  
  A `tap` needs a selector that picks one element on its screen (by label, else identifier, with the role); otherwise
  it is unknown. A `tap` is preceded by `scroll("down", { until: <its selector> })`
  when its element was not on screen in the first settled reading of that screen (the person scrolled to it), and
  always on the screen an app was launched fresh on (its scroll position at the start is not the replay's). After a `launch` or a title `tap`, `waitFor({label, role})` on the new screen's title follows (none when
  it has no title). More typing into the same field gives one comment. The app in front at `start` is the first step: `launch(<app>, { restart: true })` and a wait for
  its title.
- An unexplained change is the comment `// unknown step: <title before> → <title after>` (the app's name when a screen
  has no title, `?` when neither), never a coordinate tap. A script with unknown or skipped steps is still saved; the
  comments tell the person what to fill in, and replaying it past them is not promised.
- **Typed text stays out.** The **watch list** is every non-empty value any text, search or secure text field showed in
  any reading the recorder took (settled or not), plus each field's value at `start` unless it equals that field's
  label (a placeholder). A **phone string** is any string copied from a reading into the file: app names and bundle
  ids, selector labels, identifiers and roles, `waitFor`/`scroll` targets, description-line titles, `// unknown step:`
  titles and `<field>`. A phone string containing a watch-list value as a substring (compared after the selector NFC
  and trim, before escaping) is never written: its step (with its `scroll` and `waitFor`) becomes
  `// step hidden: it showed typed text`, and a description-line title becomes `?`. Short values are not exempt: a
  one-letter value hides every step whose phone strings contain it. The generator's own text (call names, comment
  words such as `field`) is not a phone string. Values the recorder never read are outside the rule.
- The file: the first line is the description `// 기록한 흐름: <title> › <title> …` (English: `Recorded flow: …`), then
  one call or comment per line. Phone strings are written as JSON string and object literals (U+2028/U+2029 escaped),
  so they stay data when the script runs; comment text is kept on one line (control characters become spaces).
  `known_steps` counts `launch` and `tap` steps, `skipped_steps` the `typed text not recorded` and `step hidden`
  comments, `unknown_steps` the unknown comments. With `--human` the `stop` line shows `path` and the three counts.
- Not recorded: coordinate taps, swipes, pinches, scrolls, keys and buttons as steps; several phones; editing a
  recorded script.

---

### 1.7 Readiness gate (`check_ready`)

A script or batch request may first check the phone with the `ready` check (`cli.md` §3.9). The gate is on when the
request says `check_ready: true` (`--check-ready`, MCP `check_ready: true`), or when it leaves `check_ready` out and
`[script] check_ready` is on; a request's `check_ready: false` turns it off whatever the config says. The CLI flag can
only turn it on. With the gate off no readiness snapshot runs. Each touchscreen gesture still checks
for a lock before sending, even if the screen was readable at the start of the run (guard.md §1.1).

- The daemon runs the check in the same turn as the run, before any call (a launch included), so nothing another
  client sends lands between the check and the run. A batch is checked once, before its first step; the check is a
  snapshot and is not repeated.
- Its time is the shorter of 30 s and what is left of the request's budget; the run's own time limit starts after it.
- Any `fail` row: nothing is sent, exit 1, `outcome: "not_sent"`, code `phone_not_ready`, message
  `the phone is not ready: <failing ids joined by ", ">`, a hint naming `ifa ready`, and a top-level `failing` with
  the ids. It is the request's own error, not a failed step.
- Only `ok` and `unknown` rows: the run goes on. A check that learned nothing at all (every row `unknown`) fails
  closed with `phone_not_ready`, `failing: []`.

## 2. Batch steps

`ifa batch` / `ifa_batch` takes `{steps: [...]}`. `steps` missing or not an array → `invalid_argument`
`batch needs a JSON array of steps`. Step kind names, in canonical order: `spec/acceptance-data/step_kinds.txt`
(`launch`, `wait_for`, `tap`, `type`, `swipe`, `pinch`, `scroll_until`, `read_field`, `read_list`, `assert`, `button`,
`key`, `sleep`). There is no `record` step (a recording spans requests; a failed batch would leave it running).

### 2.1 Step shape

A step is an object with exactly one kind key, plus optional `when` and `hint` (both strings). Errors (all
`invalid_argument`, reported as a step failure, §2.4):

| Problem | Message (exact) |
|---|---|
| not an object | ``a step is a map like `tap: {...}` `` |
| `when` or `hint` not a string | `` `when` must be text `` / `` `hint` must be text `` |
| `when` contains neither `==` nor `!=` | `` `when` must be `a == b` or `a != b` `` |
| no kind key | `a step needs a kind` |
| two kind keys (any other extra key counts as a kind) | ``a step has exactly one kind (plus optional `when`, `hint`)`` |
| unknown kind | ``unknown step kind `<kind>` (launch, wait_for, tap, type, swipe, pinch, scroll_until, read_field, read_list, assert, button, key, sleep)`` |

### 2.2 Substitution and `when`

Before a step runs, every string inside it is rewritten:
- `{{today.year}}`, `{{today.month}}`, `{{today.day}}`, and `{{ago.N.year|month|day}}` (N = 1–4 digits, days back),
  spaces allowed just inside the braces. Today is the computer's local date; env `IFA_TODAY=YYYY-MM-DD` overrides it.
  Values are plain integers (no zero padding); going back crosses months, years and leap days correctly. Other
  `{{…}}` text is left as is.
- `{{name}}` argument placeholders are also supported by the substitution, but a batch request carries no arguments,
  so they stay as written.

`when: "a == b"` / `"a != b"` (after substitution): split at the first `!=` if present, else at `==`; both sides
trimmed and compared as text. False → the step is skipped and recorded as
`{index, kind, ok: true, skipped: true, when: <substituted expression>}`.

### 2.3 Running

For each step in order (1-based `index`): substitute, validate, evaluate `when`, then — except for `wait_for` — the
front-app check of §1.4 against the pid of the last successful `launch` step. After the last step the front-app check
runs once more.

| Kind | Body | Behavior | Record fields |
|---|---|---|---|
| `launch` | app string, or `{app, restart, arguments, environment, foreground_timeout_ms}` (strict) | `launch`; `foreground` not true → `unknown` `launch_not_verified` `<app> was launched but is not in front` | `bundle_id`, `pid` |
| `wait_for` | selector, or `{selector, timeout_ms}` (default 8000) | §6.1 | `element` |
| `assert` | selector or `{selector}` | wait up to 1500 ms (§6.1); failure becomes `assert_failed` `expected <selector description> on screen` (outcome `not_sent`) | `element` |
| `tap` | selector, or `{selector, timeout_ms (5000), settle (true), long_ms, double, no_wait}` | wait for it (§6.1), settle unless `settle: false` (§6.2), tap (§4.3). A `"x,y"` string here is read as a label, not a point. | `screen_changed`, `element` |
| `tap` | array of targets (selectors, `"x,y"`, `{x, y}`) | tap list (§4.4) | `screen_changed`, `taps` |
| `type` | text string, or `{text, clear, submit}` | §5 | every field of the type result, nulls kept |
| `swipe` | direction string, or `{direction, from, to, duration_ms, drag}` | §4.5 | `screen_changed` |
| `pinch` | `in`/`out`, or `{direction, scale, rotate, at, duration_ms}` | §4.7 | `screen_changed` |
| `scroll_until` | selector, or `{selector, direction (down), max}` | §4.6 with `until` | `scrolls`, `element` |
| `read_field` | `{name (default "value"), selector, take, regex, timeout_ms}` | §6.2; `outputs[name] = value` | `name`, `value` |
| `read_list` | `{name (default "rows"), row, …}` | §6.3; `outputs[name] = rows` | `name`, `count`, `scrolls`, `ended` |
| `button` | name string (else `button needs a name`) | §4.9 | `screen_changed` |
| `key` | name string (else `key needs a name`) | §4.8 | `screen_changed` |
| `sleep` | non-negative integer ms (else `sleep needs milliseconds`), capped at 60000 | wait | — |

A successful step is recorded as `{index, kind, ok: true, elapsed_ms, ...record fields}`; record fields whose value is
`null` are left out (except for `type`). Unknown keys inside an object body for `tap`, `wait_for`, `assert`,
`scroll_until`, `read_field`, `read_list` are ignored; `launch`, `type`, `swipe`, `pinch` object bodies are strict.

Batch `inputs_sent` counts successful `launch`, `tap`, `type`, `swipe`, `pinch`, `scroll_until`, `read_list`,
`button`, `key` steps, plus a failing step of any kind whose outcome is not `not_sent`.

### 2.4 Result

Success: `{steps: [records], outputs: {...}}`.

Failure: `error.code: "step_failed"`, message `step <index> (<kind>) failed: <inner message>` (kind `?` when the step
could not be parsed; index = number of steps and kind `end` for the final front-app check), `error.hint` = the step's
`hint` if given, else the inner hint. `outcome` = the failing step's own outcome when `inputs_sent` is 0, else `unknown`
(with a hint to read the screen when there is no other).
Extra fields: `failed_step: {index, kind, step (the step as written, before substitution; null for the end check),
elapsed_ms}`, `reason: {code, message}`, `screen_summary` (or `null`), `steps` (records so far), `outputs` (so far),
`inputs_sent` (when the step itself ran and failed, or when it is above 0), and the inner failure's other extra fields.

---

## 3. Selectors

### 3.1 Text form

A selector string is a list of `key op value` terms separated by whitespace. Keys: `label`, `value`, `role`, `id`,
`within`, `index`. Operators: `=` (exact), `~=` (contains), `/regex/` (written right after the key: `label/^A$/`).
Values: `"…"` or `'…'` (a backslash escapes the next character), or bare text up to the next whitespace. Inside
`/…/` a `\/` stands for `/`.

If the string is not entirely in that syntax (a word that is not one of the keys, a key with no operator, an unclosed
quote or regex), the **whole trimmed string is an exact label**: `"Wi-Fi"`, `"100,200"`, `"label"` are labels.

| Error (`invalid_argument`) | Message |
|---|---|
| empty or whitespace-only | `empty selector` |
| `role`, `within`, `index` with `~=` or `/…/` | `` `<key>` does not support this operator `` |
| `index` not a non-negative integer | `index must be a number` |
| regex that does not compile | `bad regex /<pattern>/: <reason>` |

`role` values are lowercased. A later term for the same key replaces an earlier one. `within="<selector>"` takes a
nested selector string.

### 3.2 Object form (scripts, MCP, batch)

Keys: `label`, `label_contains`, `label_regex`, `value`, `value_contains`, `value_regex`, `role`, `id` (alias
`identifier`), `id_contains`, `id_regex`, `within` (a nested selector, string or object), `index` (non-negative
integer). Values may be strings, numbers or booleans (turned into text). Errors: `unknown selector field `` `<key>` ``,
``selector field `<key>` must be text``, `index must be a number`, `empty selector` (no keys),
`a selector is a string or an object` (any other JSON type). The `*_contains` / `*_regex` key for a field replaces
the plain one if both are given (last key processed wins).

### 3.3 Matching

- Text is compared after Unicode **NFC normalization and trimming** of both the element's text and the exact/contains
  pattern. Regex patterns are used as written (Rust `regex` syntax, unanchored search) against the NFC-trimmed text.
- Exact `label`: equal, **or** the element label has the form `"<name>, <rest>"` and `<name>` (the part before the
  first `", "`) equals the pattern (`"Wi-Fi"` matches `"Wi-Fi, HomeNet"`; `"HomeNet"` does not). Exact `value` and `id`
  have no such rule.
- Contains: case-insensitive substring (Unicode lowercase on both sides).
- `role`: equal to the element's role (lowercase role names, see `accessibility.md`).
- `id` exact: equals the element's per-reading `id` handle **or** its accessibility identifier. `id~=` / `id/…/` match
  the accessibility identifier only.
- A missing label/value/identifier never matches a text term.
- Elements with role `application` never match unless the selector says `role=application`.
- `within`: the element is a descendant (parent chain) of some element the inner selector matches, or its frame lies
  inside that element's frame (0.5 pt tolerance). An element is not inside itself.
- `index=N`: after all other terms, keep only the N-th match (0-based, reading order); out of range → no match.
- A selector that uses `id` (directly or in `within`) needs identifiers, which only a full reading carries (about
  0.5 s slower); commands then ask for a full reading.

### 3.4 One target, ambiguity

Where one element is needed (tap, pinch `at`, read_field, scroll `until`, …) matches are first **de-duplicated**:
two matches with the same label whose frame centres are within 2 pt of each other, or whose frames nest (the
intersection's area equals either one's area within 1 pt²), are one target; the kept element is the first one unless
a later one has a preferred role (`button`, `switch`, `link`, `tab`, `text_field`, `search_field`) and the kept one
does not. Elements without a frame are never merged. Then:

- 0 → `not_sent` `not_found`, `no element matches <description>`, hint (read the labels; scroll with `--until`),
  `selector`, `screen_summary`.
- ≥ 2 → `not_sent` `ambiguous_selector`, `<n> elements match <description>`, hint
  `Narrow it to one with role=, within= or index=.`, `selector`, `candidates` (up to 10 brief elements). Nothing is
  ever picked for the caller.

`find` returns all raw matches (no de-duplication, no ambiguity error).

The description used in messages joins, in this order and separated by spaces: `label="x"` / `label~="x"` /
`label/re/`, the same for `value`, `role=r`, the same three forms for `id`, `within="<inner description with " escaped
as \">"`, `index=N`.

---

## 4. Actions: where input lands

### 4.1 Coordinates

- All coordinates are logical points, origin top-left, as in readings.
- A point given by the caller (`"x,y"`, `{x, y}` with exactly those two numeric keys, swipe `from`/`to`) is in the
  coordinate space of the app in front as the reading reports it. It must lie within 0..width and 0..height of that
  space, else `invalid_argument` `point <x>,<y> is outside the <w>x<h> screen` (numbers printed in shortest form:
  `500`, `402.5`).
- A direction (swipe, scroll, list strides, the DnD pull) is laid out on the screen as currently turned, whatever app
  is in front. A selector target is placed in the space of the element's own frame. The mapping of these spaces to
  touch coordinates (rotation, panel vs app frames, two displays) is in `device-protocol.md` / `media.md`.
  REAL-PHONE: landscape and two-display phones.
- A reading with no application frame (width or height ≤ 0) → `not_sent` `no_screen_size`
  `the reading has no application frame`.

### 4.2 Where to touch an element

From the element's frame, intersected with its space's bounds (the visible part):
- no frame → `not_sent` `no_frame` `the element has no position on screen` (+ `element`);
- no visible part → `not_sent` `off_screen` `the element is outside the screen` (+ hint to scroll, `element`);
- try, in order, these points of the visible rectangle (fractions of width, height): (0.5, 0.5), (0.5, 0.25),
  (0.5, 0.75), (0.25, 0.5), (0.75, 0.5). The first one not **covered** wins. A point is covered when the smallest
  non-application element whose frame contains it is another element that neither lies inside the target's frame nor
  encloses it (1 pt tolerance both ways) — a child label inside a row is fine, a toolbar over a list is not;
- all covered → `not_sent` `covered` `another element covers the target`, hint to scroll it clear, `element`,
  `covered_by` (the first blocker, brief, or null).

### 4.3 Tap

Arguments: `target` (selector, `"x,y"`, `{x, y}`), `long_ms`, `double`, `no_wait`.
`double` with `long_ms` → `invalid_argument` `--double and --long cannot be combined`; `long_ms` outside 1..60000 →
`--long must be 1..60000 ms` (exact, also over MCP).

Locating (nothing is sent if any of this fails):
1. On a phone whose display layout is not yet known, open the input session first (it tells how many displays).
2. If the latest reading is older than 1.5 s but at most 10 s and every target is a selector, locate on it and confirm
   it with quick questions to the phone (≤ 1 s each): every application still has the same visible children, and each
   target still has the same frame (rounded). Any difference → step 3.
3. Otherwise locate on a reading ≤ 1.5 s old (fresh if none).
4. Make sure the input session is open; if that took ≥ 400 ms, locate again on a fresh reading (a tap must never go
   where something used to be).

Touch: one finger down for 50 ms (or `long_ms`); `double` = two 50 ms touches 80 ms apart. (Spacing between separate
touches: `device-protocol.md`.) A send failure is `unknown` `input_failed`.

After the tap (unless `no_wait`): wait 480 ms, fresh reading; while it still equals the before-screen and less than
2.5 s have passed since the input began, read again; once it differs, keep reading until two consecutive readings agree
or 5 s have passed since the input began. If the phone recently (within 5 s before the input) sent unsolicited
readings, a reading is repeated until two agree (up to 2 extra) before it is trusted. With `no_wait`: one reading
480 ms after.

Result: `sent: true`, `verified` (a reading came back), `screen_changed`, `x`, `y` (rounded to 0.1), `element` (brief:
the target, or for a point the smallest element under it), `note: "the tap was sent but no reading came back to
compare"` when no reading came back; `app_changed: true` and `app: {name, pid}` when the front app after is not among
the apps before. Unless `no_wait`, also the settled screen: `screen {width, height}`, `apps`, `count`, `seq`,
`elements` (as `read`).

The plain `tap` command does not wait for a selector to appear; batch and script taps do (§6.1, §6.2).

### 4.4 Tap list

`target` is an array (script `tap([...])`, batch `tap: [...]`). Empty → `invalid_argument` `the tap list is empty`.
Every target is located on one reading first (any failure → nothing sent), then each is tapped (50 ms hold) at the
point fixed then; targets are not looked up again in between. Each tap still passes the input gate on its own, and
with the guard on the gate judges it on the screen as it is just before that tap (`guard.md` §1.9), so a first tap
that brings up a payment sheet gets the second tap refused. If tap number i (0-based) is refused or fails to send and
i > 0, the outcome becomes `unknown`, with a hint not to resend and `taps_sent: i` (a refusal keeps `error.code`
`guarded_action`). Afterwards one reading 480 ms later, repeated until two agree (up to 2 extra). Result:
`sent`, `verified`, `screen_changed`, `taps` (count), `elements` (brief per target, `null` for points),
`app_changed`/`app` when applicable.

### 4.5 Swipe

`direction` alone, or `from` and `to` together; anything else → `invalid_argument`
`give a direction, or both from and to`; unknown direction → ``unknown direction `<d>` (up, down, left, right)``.
Direction paths (w, h = screen size): up (w/2, 0.70h)→(w/2, 0.30h); down (w/2, 0.30h)→(w/2, 0.70h); left
(0.80w, h/2)→(0.20w, h/2); right (0.20w, h/2)→(0.80w, h/2). Duration `duration_ms` default 250, clamped 50..10000.
Motion: a **flick** (constant speed, lifted while moving, content coasts) unless `drag: true` (**ease to a stop**).

One-finger drag motion: samples at i = 0..S with S = duration_ms / 16 clamped to 4..240; sample i at time
duration·i/S at progress t = i/S (flick) or 1 − (1 − t)³ (ease to a stop); ease-to-stop then repeats the end point 4
more times 30 ms apart; the finger always lifts, also after a failed sample.

Observation: one reading 300 ms after; for a flick, up to 3 more readings 150 ms apart until two agree. Result:
`sent`, `verified`, `screen_changed`, `from [x, y]`, `to [x, y]`.

### 4.6 Scroll

`direction` must be `up` or `down` (else `invalid_argument` `direction must be up or down`). One **scroll step** = an
ease-to-stop drag at x = w/2 from 0.68h to 0.32h (`down`, shows what is further down) or 0.32h → 0.68h (`up`),
500 ms, screen coordinates, observed as in §4.5. When the guard refuses where a scroll drag starts (a money control
under it, nothing sent), the same drag moved 6 % and then 12 % of the screen height up or down (kept within 5–95 %)
is tried, each checked by the guard; this holds for list-reading drags too. All refused → the last refusal.

Without `until`: one step → `{sent, verified, screen_changed, scrolls: 1}`.

With `until` (selector; `max` default 10, clamped 1..100):
1. Reading ≤ 1.5 s old (full if the selector needs identifiers).
2. De-duplicated matches (§3.4). If any match has a touchable point (§4.2): with more than one match →
   `ambiguous_selector` (`candidates` = all, `scrolls`), `not_sent` before the first scroll and `done` after; else success
   `{found: true, scrolls, screen_changed: scrolls > 0, element}`.
3. If `scrolls ≥ max` → `ok: false`, **`outcome: "done"`**, `not_found`,
   `<description> not found after <n> scrolls`, `found: false`, `scrolls`, `screen_summary`.
4. Scroll one step; if the screen did not change, one more step (a dropped drag); if still unchanged →
   `outcome: "done"` `not_found` `<description> not found; the list stopped moving after <n> scrolls` (same extras).
   Each step counts in `scrolls`.
5. Use the reading that came back (or a new full one if identifiers are needed) and go to 2.

### 4.7 Pinch

Arguments: `direction` (`in` = scale 0.5, `out` = scale 2), or `scale`; `rotate` (degrees, positive clockwise);
`at`; `duration_ms` default 500 clamped 100..10000. Errors (`invalid_argument`, before anything is sent, also before
the phone is asked for anything when the motion itself is invalid):
`a direction and a scale cannot be combined`; ``unknown direction `<d>` (in, out)``; `scale must be 0.25..4`;
`rotate must be -180..180 degrees`; `give a direction, a scale other than 1, or a rotation` (scale 1 and no rotation,
including `{}`); unknown keys; an `at` that is not a selector or point.

Centre: `at` resolved like a tap target (§4.3 locating, §4.2 point) in its space; default the middle of the screen
(screen coordinates). Plan, in points:
- room = (min(cx, w − cx) − 24, min(cy, h − cy) − 24); either ≤ 0 →
  `<cx>,<cy> is too close to the edge of the <w>x<h> screen; both fingers need 24 pt of room`.
- base = 0.6 × min(w, h). Spans (distance between fingers): scale ≥ 1 → start base/scale, end base; scale < 1 →
  start base, end base × scale.
- Steps S = duration_ms / 16 clamped 4..240; progress e = smoothstep(i/S) = t²(3 − 2t). At progress e the span is
  start + (end − start)·e and the pair is turned by rotate·e; finger A sits at centre + (span/2)(cos a, sin a), finger B
  at centre − the same (a = 0: fingers side by side horizontally).
- If any frame would put a finger outside the room, the whole motion is scaled down by one factor (never clamped
  point by point) so the span ratio stays as asked; if the smaller span is then under 40 pt →
  `no room for a <scale>x pinch at <cx>,<cy>: the fingers would be <n> pt apart, under 40`.
- Timeline: both down at 0, again at 40 ms (hold), S moving frames over the duration, 4 rest frames at the end pose
  30 ms apart, then both lift at the last rest frame's time. The pair is lifted even if a frame fails.

Observation: one reading 300 ms after. Result: `sent`, `verified`, `screen_changed`, `center [x, y]` and
`span [start, end]` (rounded to 0.1), `scale`, `rotate`. `screen_changed: false` is normal on a screen that does not
zoom. REAL-PHONE: two-finger contact identities and normalization (`device-protocol.md`).

### 4.8 Key

`key` name or combo (§7). Reading ≤ 1.5 s old; the typing guard runs for every key, and for Return, keypad Enter
(usage 0x58) and Space the submit guard as well (`guard.md`). Send failure → `unknown` `input_failed` (the input
session is dropped). One reading 480 ms after. Result `{sent, verified, screen_changed, key}` (`key` as given).

### 4.9 Button

Reading ≤ 1.5 s old only for comparison. Press with the hold of §7.2. One reading 600 ms after. Result
`{sent, verified, screen_changed, button}` (as given).

### 4.10 Input while the screen cannot be read

When a reading fails with `ax_timeout` on a phone not known to be locked (Control Center while a recording runs does
this) and a previous reading's screen size is known: a **point** tap, a swipe, a pinch (middle or a point; a selector
`at` fails with the read error) and a button are still sent, on the last known size and display, with nothing read
afterwards. Their result has `verified: false`, `screen_changed: false` and `note` = the unread note (button: `note`
only, `verified` false). Selector targets and every other failure of the reading fail with the reading's error.
REAL-PHONE.

---

## 5. Typing (clipboard paste)

Text is never typed key by key: it is put on the phone's clipboard and pasted with Cmd+V through a temporary hardware
keyboard, so any language and emoji work.

1. `text` empty and not `clear` → `invalid_argument` `nothing to type`; text over 1 MiB (UTF-8 bytes) →
   `text is larger than 1 MiB`.
2. Fresh reading; typing guard; with `submit` also the submit guard on that screen (`guard.md`).
3. The field is the **one** element with `focused: true`; none or several → `not_sent` `no_focused_field`
   `no text field has the keyboard right now` (hint: tap the field first; `screen_summary`).
4. Open the input session (failure: nothing touched). Connect to the pasteboard service
   `com.apple.coredevice.pasteboardservice`; at the same time **save** the current clipboard (5.1) and attach the
   temporary keyboard. Attach failure → `not_sent` `keyboard_failed`.
5. Put `text` on the clipboard (skipped for clear-only); failure → `not_sent` `clipboard_failed` (keyboard detached).
6. Keys: with `clear`, Cmd+A then Backspace; with text, Cmd+V. Failure → `unknown` `input_failed`, hint not to resend,
   `clipboard_restored`.
7. In parallel: **restore** the clipboard (5.1), and 200 ms after the keys read the field's value directly from the
   phone, asking every 100 ms until it differs from the value before or 1.5 s have passed; if the phone does not answer,
   take a full reading and use the same element (by `id`); never another field.
8. Observation and warning (first matching row):

| Condition | `warning.code` |
|---|---|
| value could not be read | `value_unreadable` |
| clear-only and value is `""` | none |
| clear-only and value nonempty | `clear_not_observed` |
| value equals value before | `value_unchanged` (also for an identical replacement with `clear`) |
| value is `""` | `value_empty` |
| value before was unknown | `value_change_unknown` |
| otherwise | none |

   `warning` is `{code, message, hint}`; the hint says not to retype automatically and to check with `ifa read` or a
   screenshot (for `value_unchanged` it also points at Settings → Apps → the app → Paste from Other Apps → Allow).
9. Submit: only when `submit` and there is no warning. A fresh reading is taken and the submit guard runs again on it
   (the text may have brought up a pay button); a guard failure becomes the result, `unknown`, with `text_typed: true`
   and `return_sent: false`. Then Return is pressed. Return failing → `submit_sent: null`, `unknown` `input_failed`.
   With a warning, Return is withheld: `ok: false`, `unknown`, `type_not_verified`
   `the input was sent, but its effect is uncertain; Return was not sent`.
10. Detach the keyboard; discard older readings (the on-screen keyboard comes back); a full reading taken 200 ms later
    is compared with the step-2 screen → `screen_changed` (`null` if no reading).

Result fields (success, and on `type_not_verified` / `input_failed` as extra fields): `sent: true`, `verified` (the
value was read), `value_before`, `value` (`""` readable empty, `null` unknown; whitespace kept), `value_changed`
(`true`/`false`/`null`), `field` (brief), `submit_sent` (`true`, `false` when not asked or withheld, `null` when
Return may have gone out), `clipboard_restored`, `screen_changed`, `warning`? and `clipboard_note`?. A warning without
`submit` keeps `ok: true`, `outcome: "done"`. After a failure following input, the hint asks the caller to inspect
the field with `ifa read` or a screenshot before typing or submitting again.

### 5.1 Saving and restoring the user's clipboard

- Every clipboard operation uses its own connection to the service, with an 8 s limit.
- **Save** (peek): read the general pasteboard with promised data. No items → empty. If any item carries a type other
  than `public.utf8-plain-text`, `public.plain-text`, `public.text`, `public.png`, `public.jpeg`, `public.tiff`, it was
  copied in an app: do **not** read its bytes (doing so stalls the phone's clipboard service for about a minute) →
  "app content". Otherwise take the first item's first available type in the order listed (text before pictures),
  resolving promised bytes with a 2 s limit (a timeout → "unknown"); text must be UTF-8. Nothing usable → "unknown".
- **Restore** (only when text was pasted; clear-only → restored `true`): wait 150 ms; if the clipboard no longer holds
  exactly the typed text (the user copied something meanwhile) → `false` without touching it. Previous text → write it
  back; previous picture → write it back with its type; previous empty / app content / unknown → set the clipboard to
  `""` (the typed text must not stay behind), restored = `true` only if it had been empty. After writing back, peek
  again: restored = same text, or a picture is present.
- When not restored and the saved content was app content or unknown, the result gets `clipboard_note`: a sentence
  saying something copied in an app could not be read (reading it would stall the phone's clipboard for about a
  minute), so it could not be put back, and the typed text was cleared from the clipboard.
  REAL-PHONE: app-provided clipboard items (Notes ⌘C) and the stall.

---

## 6. Waiting and reading values

### 6.1 Wait for an element

First a reading ≤ 1.5 s old, then fresh readings back to back until the selector (de-duplicated) has a match or the
timeout passes; the first match wins (several matches are not an error here). Timeout → `not_sent` `wait_timeout`
`<description> did not appear within <ms> ms` with `screen_summary`. Result field `element` (brief).
`timeout_ms` is read as a non-negative integer; any other value (string, negative) means the default.

### 6.2 Settle before a tap, and read one field

**Settle** (batch/script taps on a selector): on a reading ≤ 1.5 s old, if the selector has exactly one target with a
frame, ask the phone for its frame up to 8 times, 150 ms apart, until two answers in a row agree (rounded) → settled;
a zero-size answer or no answer falls through. Fallback: up to 4 fresh readings; settled when the single target's
rounded frame is the same on two in a row. After 4, the tap goes ahead anyway.

**Read field** (`read_field` step, `readField`): `selector` required (``read_field needs `selector` ``), `take`
(default `value`), `regex`, `timeout_ms` (default 5000). Wait for it (§6.1), resolve exactly one target on a reading
≤ 1.5 s old (§3.4 errors), take its text, then take up to two more fresh readings until the text is the same twice
(if the target is no longer a single match, the text is none). No text → `not_sent` `no_value`
`<description> has no <take> to read` with `element`.

`take`: `label`; `identifier`; `text` = value, else label; `value` (and any other string) = value, else the part of the
label after the first `", "` (`"iOS 버전, 27.0.1"` → `27.0.1`). `regex`: first capture group if it has one, else the
whole match; no match → no text. A bad regex → `invalid_argument` `bad regex: <reason>`.

### 6.3 Read a list (`read_list`, `readList`)

Arguments:

| Key | Meaning | Default / errors |
|---|---|---|
| `row` | selector for one row | required: ``read_list needs `row` `` |
| `columns` | `{name: spec}`; spec = `{value: <const>}`, or `{take, regex, selector}`, or a bare `take` string | absent: each row is `{label?, value?}` |
| `key` | a column name or list of names that identify a row | must name columns: ``key names `<x>`, which is not one of the columns``; wrong type: `key takes a column name or a list of them` / `key takes column names` |
| `group` | `{selector, take (label), regex, as ("group")}`: headings between rows | `group needs `` `selector` ``; not an object: `group must be a map: {selector, take, regex, as}` |
| `stop_below` | stop once a heading's number is below N | integer or numeric string, else `stop_below must be a whole number`; needs `group`: ``stop_below needs `group` `` |
| `until` | stop once this selector matches anything on screen | — |
| `max_scrolls` | | 15, at most 200 |
| `limit` | most rows | 500 |
| `direction` | `down` or `up` | `down` |
| `name` | batch output name | `rows` |

A column with `selector` reads the first element matching that selector **inside the row element**; otherwise the row
element itself; missing text → `null`. Row identity: label + value; with `columns` and no `key`, also the whole column
record; with `key`, only those columns' values (use it for rows whose text changes while read, like a clock).

Behavior (each reading uses a reading ≤ 1.5 s old unless said otherwise):
- Rows on a reading are the de-duplicated row matches with their y. With `group`, headings are interleaved by y and
  every row remembers the heading above it on that reading.
- **Lining up two readings.** For rows whose identity occurs exactly once in both readings and moved more than 2 pt,
  the list moved as one block by distance d when at least two thirds of those movements are within 3 pt of d (d = the
  movement with the most such neighbours). New rows: with a block move, a row is old if a row with the same identity
  sat where it would have been before the move (±3 pt) or sits exactly where one sat (±2 pt, pinned element); and each
  previous row that should still be on screen but is not at its expected place cancels one same-identity "new" row
  nearest to where it should be (rows pushed by loading content). Without a block move, a row is new only when there
  are more rows with its identity than the previous reading had.
- **Stride.** The first reading collects all its rows. Then the list is dragged so that the second-to-last row lands at
  the highest y any row has been seen at + 8 pt: travel = (that row's y − (top + 8)) + lag, capped at 0.72 × screen
  height; lag starts at 40 pt and is then measured as finger travel − list movement, clamped 0..200. Travel under
  120 pt, or fewer than 3 rows, → one fixed scroll step (§4.6) instead. The stride drag runs at x = w/2 from 0.82h to
  0.82h − travel (reverse for `up`), ease to a stop, 350 + 0.6 × travel ms. (From 0.88h, an iPhone Air on iOS 27 did
  not move the Settings list: that band sits above the bottom search field.)
- If after a stride no row is shared with the previous reading, drag back half the stride, add 40 pt to the lag and
  read again.
- If the list moved backwards, the reading adds nothing and a fixed step follows. It still counts as a barren
  reading. Once the list advances again, use the last accepted reading as the collection baseline when it
  overlaps the new one. A row seen during a bounce can still be new to the result.
- Before confirming the end, wait 500 ms and force a reading. Add any previously unseen rows in reading order.
  Check `limit`, `until`, `stop_below` and the remaining scroll budget before sending further input.
  Take one ordinary step in the requested direction and force another settled reading. Continue when this exposes
  more list content. A failed reading returns the error with `rows_so_far`. Exhausting the budget before the
  confirmation returns `max_scrolls`.
- Stop with `ended`: `stop_below` (a collected heading's trimmed text is an integer below N), `limit` (rows, headings
  not counted), `until`, `max_scrolls` (scrolls ≥ max), or `end_of_list`.
- **End check**, after two barren readings in a row: when at least three scrolls remain, step back once. If the
  screen did not change, close the input session and try once more. If it still did not change, proceed to the
  forward confirmation above. Otherwise take one fixed step forward, then read. Only rows
  beyond the previous moving edge by more than 3 pt count as new. A fixed control stays at the same position
  (within 2 pt) while other rows advance. When a moving row has the same identity as a possible fixed control,
  compare separate readings. Identical coordinates count once. Contradictory readings leave the match unresolved.
  The end check takes up to two fresh readings before returning `list_uncertain` with outcome `unknown`,
  the partial `rows_so_far` and the number of `scrolls`. Its exact message is
  `at the end of the list, the screen could not be lined up with what was read; rows may be missing or repeated`.
  The hint asks the caller to rerun the list read. New rows resume the walk. Without new rows, proceed to
  forward confirmation. The back-and-forth check runs at most once. Subsequent pairs of barren readings go
  directly to forward confirmation within the remaining budget.
- Result rows in collection order, truncated to `limit`. With `group`, each row gets column `as` = the heading it was
  seen under (`null` before any heading), headings are removed, and with `stop_below` rows under a heading with a
  number below N are dropped.

Result: `{rows, count, scrolls, ended}` (script) / outputs[name] and record `{name, count, scrolls, ended}` (batch).
REAL-PHONE: stride constants were tuned on iOS 27 Settings and Clock lists.

---

## 7. Keys and buttons

### 7.1 Key names (`key`, `ifa_key`)

Input is trimmed and lowercased, then split on `+` (a lone `+` is the key itself); all parts but the last are
modifiers: `cmd`/`command`, `ctrl`/`control`, `opt`/`option`/`alt`, `shift` (else ``unknown modifier `<m>` (cmd, ctrl,
opt, shift)``). The key:

| Name | HID usage (keyboard page) |
|---|---|
| `return`, `enter` | 0x28 |
| `esc`, `escape` | 0x29 |
| `backspace` | 0x2A |
| `tab` | 0x2B |
| `space` | 0x2C |
| `delete`, `forward_delete` | 0x4C |
| `right`, `left`, `down`, `up` | 0x4F, 0x50, 0x51, 0x52 |
| `home`, `end`, `pageup`, `pagedown` | 0x4A, 0x4D, 0x4B, 0x4E |
| `-` `=` `[` `]` `\` `;` `'` `` ` `` `,` `.` `/` | 0x2D 0x2E 0x2F 0x30 0x31 0x33 0x34 0x35 0x36 0x37 0x38 |
| a letter `a`–`z` | 0x04 + offset (US layout) |
| a digit `1`–`9`, `0` | 0x1E + (d − 1), `0` = 0x27 |
| `0xNN` | that usage |

Modifier usages: ctrl 0xE0, shift 0xE1, opt 0xE2, cmd 0xE3. Errors: `empty key`; ``bad key usage `<k>` `` (bad hex);
``unknown key `<k>` `` (single unknown character); a longer unknown name:
``unknown key `<k>` (return, esc, tab, space, backspace, delete, up, down, left, right, home, end, pageup, pagedown, a
letter, a digit, or 0xNN)``; a usage of 0 or above 0xE7 → `key usage 0x<n> is out of range`.

### 7.2 Buttons (`button`, `ifa_button`)

Trimmed, lowercased, `-` read as `_`:

| Name | Usage page / usage | Hold |
|---|---|---|
| `home` | 0x0C / 0x40 | 80 ms |
| `lock`, `power` | 0x0C / 0x30 | 200 ms |
| `volume_up` | 0x0C / 0xE9 | 80 ms |
| `volume_down` | 0x0C / 0xEA | 80 ms |

Else ``unknown button `<name>` (home, lock, volume_up, volume_down)``. (The MCP schema enum lists only the four
canonical names.)

---

## 8. Picture geometry (screenshots and recordings)

A picture is accepted as showing the display that was read only when pixels-per-point along x and y differ by at most
1 % of the larger ratio; the scale is their average, and a length in points becomes `round(points × scale)` pixels.
Otherwise, or with a zero size on either side → `not_sent` `display_mismatch`
`the image is <w>x<h> pixels but the screen reads <pw>x<ph> points`, with a hint about folding/unfolding and
`--display`. Use in `media.md`.

---

## Acceptance tests

Scripts (a fake phone that answers every call with `{"ok": true, "outcome": "done", "cmd": <name>}` unless stated):

1. `output('seen', read().cmd);\nlog('hello', {n: 1});\nreturn { who: args.name, twice: Number(args.n) * 2 };` with
   args `{"name":"설정","n":"21"}` → `outputs == {"seen":"read","who":"설정","twice":42}`,
   `logs == ["hello {\"n\":1}"]`, `calls == 1`, `inputs_sent == 0`.
2. `return 7` → `outputs == {"result": 7}`.
3. Calls arrive with these arguments: `tap("일반")` → tap `{"target":"일반"}`;
   `tap({label:"정보",role:"button"},{long_ms:300})` → `{"long_ms":300,"target":{…}}`;
   `scroll("down",{until:"개발자",max:5})`; `swipe("up")` → `{"direction":"up"}`;
   `swipe({from:[1,2],to:[3,4]},{drag:true})`; `type("안녕",{submit:true})` → `{"submit":true,"text":"안녕"}`;
   `waitFor("일반",{timeout_ms:100})` → `wait_for {"timeout_ms":100,"selector":"일반"}`; `pinch("out")` →
   `{"direction":"out"}`; `pinch({scale:1.5,rotate:-30,at:"지도"},{duration_ms:300})`. With also key, button, launch,
   find: `inputs_sent == 11`.
4. `launch("a.b",{arguments:["-AppleLanguages","(ko)"],environment:{TZ:"UTC"}})` → launch call carries both unchanged.
5. A tap answered `{"ok":false,"outcome":"not_sent","error":{"code":"not_found","message":"no element matches","hint":"scroll"},"screen_summary":{"labels":["a","b"]}}`,
   script `read();\ntap('없는 것');\nread();` → `script_failed`, `not_sent`, `reason.code == "not_found"`,
   `failed_call == {"cmd":"tap","line":2,"outcome":"not_sent"}`, `screen_summary.labels == ["a","b"]`, hint `scroll`,
   only 2 calls made.
6. Same tap failure caught: `try { tap('x') } catch (e) { output('code', e.code); output('outcome', e.outcome) }\nreturn { after: read().ok }`
   → success, `outputs == {"code":"not_found","outcome":"not_sent","after":true}`.
7. `pinch('out');\ntap('no such label');` with the tap failing `not_sent` → outcome `unknown`, `inputs_sent == 1`.
8. `tap('a');\n\nthrow new Error('기대한 화면이 아닙니다');` → `script_error`, message `기대한 화면이 아닙니다`, `line == 3`,
   outcome `unknown`, `inputs_sent == 1`.
9. `tap('a'` (syntax error) → `script_error`, `not_sent`, `line == 1`, 0 calls.
10. Tap answered with outcome `unknown`, script loops 5 times `try { tap(…) } catch {}` then `return 'went on'` →
    failure, outcome `unknown`, `reason.code == "input_failed"`, exactly 1 tap reached the phone.
11. `type` answered `ok: true` with `warning.code: "value_unchanged"` → `return type('hello')` gives that object as
    `outputs`. Answered `unknown` `type_not_verified` → `try { type('hello',{submit:true}) } catch {}\nkey('return');
    type('hello');` → failure `unknown`, `reason.code == "type_not_verified"`, extra `warning.code == "value_unchanged"`,
    only 1 call reached the phone.
12. Time limit 300 ms: `while (true) {}` → `script_timeout`, `not_sent`, ends within 5 s; `tap('a'); while (true) {}` →
    `unknown`; `sleep(60000)` → `script_timeout`; a call that takes 30 s → `script_timeout`, `unknown`.
13. Memory limit 8 MiB, an endless array-growing loop → `script_error`, message contains `memory`.
14. The 12 names in §1.1 are all `undefined`; `import fs from 'fs'` → `script_error`; a dynamic `import('std')` never
    resolves to loaded.
15. `syslog("start",{output:"/tmp/x.jsonl"})` and `record("start",{path:"/tmp/x.mp4"})` throw `invalid_argument`
    without reaching the phone; `syslog("start",{output:null})` is accepted; syslog and record calls do not count in
    `inputs_sent`.
16. `record("start"); throw new Error("boom")` and `record("start"); tap("일반")` leave the recording to the run's end
    (result has `recording`); `record("start"); record("stop")` and `record("status")` do not; a refused start does
    not.
17. A call with `hint: "폰을 봐 주세요"` that fails → the failure's hint is that text; the call itself did not receive
    `hint`.
18. Daemon request `{}` → `invalid_argument`; a request with `script: "answer", source: "builtin:answer"` and code
    `return { n: Number(args.n) + 1 }`, args `{"n":"41"}` → `outputs == {"n":42}`, `script == "answer"`,
    `source == "builtin:answer"`.
19. Saved-script names `../x`, `..\x`, `a\b`, `a/b`, `C:x`, `..`, `.hidden`, `""`, `x.js` → `invalid_argument`;
    `토스-지출` is a valid name. Description of `// 설정에서 iOS 버전 읽기\nlaunch('x')` is `설정에서 iOS 버전 읽기`;
    of `\n\n  // spaced  \ncode` is `spaced`; of `launch('x')` is `""`.

Batch:

20. Step kinds equal `spec/acceptance-data/step_kinds.txt`.
21. `{"fly":"away"}` → `unknown step kind`; `{"tap":"a","type":"b"}` → `exactly one kind`; `{"tap":"a","hint":"look"}`
    valid; `{"tap":"a","confirm":true}` invalid; `{"record":"start"}` → unknown step kind; `{"tap":"a","when":"maybe"}`
    → error mentioning `when`.
22. `{"pinch":"out"}` and `{"pinch":{"scale":1.5,"rotate":30,"at":"Map","duration_ms":300}}` valid; `{"pinch":{"zoom":2}}`
    → `invalid_argument`, `not_sent`.
23. With `IFA_TODAY=2026-11-03`: `{{today.month}}/{{today.day}}` → `11/3`; `{{ago.6.month}}/{{ago.6.day}}` → `10/28`;
    `{{ ago.0.year }}` → `2026`. With `2027-01-02`: `{{ago.6.year}}-{{ago.6.month}}-{{ago.6.day}}` → `2026-12-27`.
    The day before 2028-03-01 is 2028-02-29. `{{name}} {{today.week}}` stays unchanged.
24. `when`: `11 == 11` true; `10 == 11` false; `10 != 11` true; ` 11 !=11 ` false; `soon` → error.
25. A step that fails → `step_failed`, message `step <i> (<kind>) failed: …`, `failed_step.step` is the step as written.

Selectors (screen: application "설정"; header "설정"; switch "에어플레인 모드" value "0"; button "Wi-Fi, HomeNet" with
identifier `com.apple.settings.wifi`, id `b`; buttons "일반" (id `d`) and "일반 정보" (id `e`)):

26. `일반` → [d]; `설정` → [header] (the application is skipped).
27. `Wi-Fi` and `label="Wi-Fi"` → [b]; `HomeNet` → [].
28. `label~="일반"` → [d, e]; `label~=wi-fi` → [b]; `label/^일반$/` → [d]; `role=switch` → [switch];
    `id=com.apple.settings.wifi` → [b]; `id=e` → [e]; `id~=settings.wi` → [b]; `id/^com\.apple\.settings\./` → [b];
    `role=switch value=0` → [switch]; `label~=일반 index=1` → [e]; `label~=일반 index=5` → [].
29. Flat tree: row "행" (20,800,390,60), button "삭제" at (350,810,40,40) and another at (350,870,40,40) →
    `label="삭제" within="행"` matches only the first.
30. `{"label_contains":"일반","role":"button","index":0}` → [d]; `{"nope":1}` and `{}` → error.
31. Text "메인" (20,100,390,50) and button "메인" at the same frame collapse to the button; a third "메인" button at
    y 300 keeps two targets.
32. `""`, `label/[/`, `index=x` → errors.

Actions, keys, typing, geometry:

33. `return` → (0x28, []); `Cmd+V` → (0x19, [cmd]); `cmd+shift+z` → (0x1D, [cmd, shift]); `0x28` → (0x28, []); `a` →
    (0x04, []); `hyper+a`, `nope`, `` → errors.
34. `home` → (0x0C, 0x40, 80 ms); `volume-up` → usage 0xE9; `siri` → error.
35. Pinch `{direction: in}` → (0.5, 0); `{direction: out, rotate: -30}` → (2, -30); `{scale: 1.5, rotate: 90}` →
    (1.5, 90); `{rotate: 45}` → (1, 45). `{}`, `{scale: 1}`, `{direction: out, scale: 2}`, `{direction: sideways}`,
    `{scale: 0.2}`, `{scale: 5}`, `{rotate: 181}`, `{direction: in, rotate: -181}` → `invalid_argument`, `not_sent`,
    without any phone contact; `{direction: in, at: 7}` → `not_sent`.
36. Typing observations (text "30000", submit): values `30000`, `₩ 30,000`, `•••••`, `corrected text`, ` \n ` after
    `""` → `ok`, `done`, `verified`, `value_changed: true`, `submit_sent: true`, no warning.
37. Text "hello", submit, (before, after) = ("",""), ("old","old") → `value_unchanged`; ("old", null) →
    `value_unreadable`; (null, "hello") → `value_change_unknown`; ("old","") → `value_empty`; each: `ok: false`,
    `unknown`, `type_not_verified`, `submit_sent: false`, `sent: true`, `value` as observed.
38. Clear-only with submit, after `""` from before `""`, `"old"` or null → `ok`, `submit_sent: true`, no warning;
    ("old","old") → `clear_not_observed`, `submit_sent: false`; text "same" with clear, ("same","same") → `unknown`,
    `value_unchanged`.
39. Without submit, ("old", null) → `ok: true`, `verified: false`, `value`, `value_changed`, `screen_changed` all
    `null`, `value_unreadable`.
40. Clipboard types `public.utf8-plain-text`, `public.plain-text`, `public.text`, or `public.png` alone are not app
    content; any item with another type (as Notes puts there) is.
41. Screen 402×874 pt with a 1206×2622 px picture → scale 3, and 10.5 pt maps to 32 px; screen 402×874 pt with a
    2622×1206 px picture → `display_mismatch`, `not_sent`; 400×800 pt with 1200×2422 px fits; 400×800 pt with
    1200×2436 px does not; a zero size never fits.

`read_list` line-up (rows given as label @ y):

42. Before a@100 b@180 c@260 d@340, after c@100 d@180 e@260 f@340 → moved 160, new [e, f].
43. Pinned: 합계@60 a@100 b@180 받아쓰기@860 → 합계@60 b@100 c@180 받아쓰기@860 → new [c].
44. Identical rows: 커피@100 커피@180 빵@260 → 커피@100 빵@180 커피@260 우유@340 → new [커피 (the one at 260), 우유].
45. Pushed by loading: a@400 b@465 c@530 d@595 L@660 → a@130 b@195 c@260 d@325 L@430 next@495 → moved 270, new [next].
46. Not a block (a@94 b@143 c@193 d@242 e@326 → a@114 b@173 c@238 d@302 e@406) → no distance, nothing new; with
    `a` replaced by f@470 at the end → new [f].
47. Nothing in common → all new.
48. Stride: first reading rows at 500, 565, 630, 695, 760, 825 on a 932-pt screen → travel 760 − 508 + 40 = 292; next
    reading 528…853 (moved 232) → lag 60, next travel 788 − 508 + 60; top 100 with rows at 800, 900 → travel capped at
    0.72 × 932; two rows → fixed step.
49. Groups: [r0, H"11", a, b, H"9", c, H"4", d] → days [null, 11, 11, 9, 4]; with `stop_below: 5` labels
    [r0, a, b, c]; a row collected late but seen under "11" keeps "11".
50. World clock with `key: "city"` (minute changes between readings): new rows [뉴욕] only; without `key` [런던, 파리, 뉴욕].
51. `take: "value"` on label `iOS 버전, 27.0.1` with no value → `27.0.1`; regex `([\d,]+)원` on `합계 12,300원` →
    `12,300`.
52. End check: Settings › General at the end, a short forward reading 104 pt back → nothing past the end; a list that
    moves on shows exactly the four rows past the old last row; a smeared reading → cannot be lined up.
53. Record script, against the fake phone: Settings home → 일반 → 정보 (each settled) gives
    `launch("com.apple.Preferences", { restart: true })`, taps on 일반 and 정보 each followed by a wait on that title,
    saved as `<dir>/<name>.js` (0600) with a `기록한 흐름`/`Recorded flow` description; 3 known, 0 unknown.
54. Replaying that saved script on the fake phone, whose screens follow the replay's own launch, scroll and taps, ends
    on 정보 with no error and 4 inputs sent (the `scroll` to 일반 counts though it finds it at once). A row below the
    fold when its screen came up gets a `scroll("down", { until })` before its tap, and the replay scrolls to it.
55. A title change no element explains gives exactly one `// unknown step: 설정 → 개인정보` line; a back button labelled
    with the next title is a tap. Typing into one field gives one `// typed text not recorded: <field>` and no `type(`;
    a flipped switch is a tap on it. A screen seen in one reading only is no step.
56. A label holding quotes, `);`, `//`, a newline and U+2028 stays one JSON string in each line; the file has no raw
    U+2028.
57. `stop` with no recording → `no_recording` `no script recording to stop`; a taken name refuses `start` and `stop`
    with `write_failed`, leaves the old file and the recording's file unchanged and keeps the recording; `stop --name
    <other>` then leaves exactly one file under that name; `stop --name <its own>` is a plain stop; a generated name
    loads with `ifa run`. Path-like, built-in or space-padded names and unknown actions or keys →
    `invalid_argument`.
58. Write-through, against the fake phone: Settings › 일반 › 정보 recorded with no `stop` has each tap in the file once
    its screen settled, the folder holds only `<name>.js` (listed by `ifa scripts`) after every write, and with the
    recording dropped (no exit hook) the file (0600) replays to 정보. With the folder made read-only mid-recording the
    next write fails: the file keeps its last good bytes, no temp file is left, the recording ends, the next `stop`
    answers `write_failed` with the path and no screen text, the one after `no_recording`, and shutdown goes ahead.
    `start` into a folder it cannot write is refused and writes nothing; a file rewritten by someone else mid-recording
    is left as theirs and the next `start` tells it once.
59. Typed text never reaches the file: an unlabelled, unidentified field typed `Zq8` then `Zq81-mp` gives one
    `// typed text not recorded: field`; `geheim-Wx42` in a plain field labelled Kennwort is absent; `echo-Pt73` typed
    and then shown as the next title, or as the label of the row tapped next, hides that step as
    `// step hidden: it showed typed text` (the description shows `?`); a field holding `pre-Kv55` at `start` hides
    a later title showing it; a one-letter value hides the tap whose label holds it. `skipped_steps` equals those
    comments and `known_steps` the `launch` and `tap` calls. The file on disk after every write holds no value a field
    showed before that write.
