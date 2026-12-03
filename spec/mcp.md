# MCP server (`ifa mcp`)

`ifa mcp` exposes the phone commands as Model Context Protocol tools. Every tool except `ifa_scripts` and `ifa_connect`
is forwarded to the same resident daemon the CLI uses (see `daemon.md`), so a tool returns exactly the JSON object the
CLI command of the same name prints (see `cli.md` for the shared result envelope and exit codes).

Authoritative input schemas: `spec/acceptance-data/mcp_tools_schema.json` (names, property types, `required`, enums,
min/max, `additionalProperties: false`). Tool descriptions and property descriptions are free text,
one plain line each. Defaults that a client needs to know (they are not in the schema file) are listed below.

## Command line

`ifa mcp [--tools <LIST>] [--udid <UDID>] [--human]`

- `--tools` takes a comma-separated list. An entry matches a tool by its full name (`ifa_read`) or by the name without
  the `ifa_` prefix (`read`). An empty list (flag absent) offers every tool. The offered tools keep the canonical order
  below, whatever order the list gives.
- `--udid` selects the phone exactly as for every other command (see `cli.md`).
- On a fatal stdio error the process prints `ifa mcp: <error>` to stderr and exits 1; on end of stdin it exits 0.

## Transport

- JSON-RPC 2.0 over stdio. One message per line on stdin, one reply per line on stdout, flushed after each line.
- Blank (whitespace-only) lines are ignored.
- Requests are handled one at a time, in arrival order: the next line is read only after the previous reply is written.
- A line that is not valid JSON gets `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}`.
- A message without a string `method`, or without an `id` (a notification), gets no reply at all.
- `params` that is absent or not an object is treated as `{}`.
- The reply echoes the request's `id` value as given (number, string or other JSON).

### Methods

| Method | Reply `result` / `error` |
|---|---|
| `initialize` | `result`: `protocolVersion` = the client's `params.protocolVersion` string echoed back unchanged when present, else `"2025-06-18"`; `capabilities` = `{"tools": {}}`; `serverInfo` = `{"name": "ifa", "version": <package version>}`; `instructions` = a short paragraph for agents (see below). |
| `ping` | `result`: `{}` |
| `tools/list` | `result`: `{"tools": [...]}` — the offered tools, each `{name, description, inputSchema}` |
| `tools/call` | see below |
| `resources/list` | `result`: `{"resources": []}` |
| `prompts/list` | `result`: `{"prompts": []}` |
| anything else (with an id) | `error`: `{"code": -32601, "message": "method not found"}` |

`notifications/initialized` and every other notification are accepted silently.

The `instructions` text tells an agent: the server drives a real iPhone through its accessibility tree;
read with `ifa_read`, act with `ifa_tap` / `ifa_type` / `ifa_scroll`, check `screen_changed` in every result; for typing
also check `value_changed` and `warning` (`verified` only means read back) and never retype automatically on a warning;
prefer one `ifa_script` (or a saved one through `ifa_run`) for a known sequence; outcome `"unknown"` means input may
have gone out, so read the screen and never resend.

### `tools/call`

- `params.name` missing or not a string: `error` `{"code": -32602, "message": "tools/call needs a tool name"}` (exact).
- A name that is not among the offered tools (unknown, or filtered out by `--tools`):
  `error` `{"code": -32602, "message": "this server does not offer that tool"}` (exact).
- `params.arguments` absent or `null` is treated as `{}`.
- Otherwise the reply is always a `result` (never a JSON-RPC `error`), even when the command failed:

```
{"content": [{"type": "text", "text": "<the command's result object, serialized as compact JSON>"}],
 "isError": <true unless the result object has "ok": true>}
```

So `isError` is `true` for every `ok: false`, including the one `ok: false` with `outcome: "done"` (`ifa_scroll` with
`until` that did not find its target).

The result object is the common envelope (`cli.md`): `{ok, outcome, elapsed_ms, ...fields}` on success,
`{ok: false, outcome, error: {code, message, hint?}, elapsed_ms, ...extra}` on failure. `outcome` is `done`,
`not_sent` or `unknown`.

### Argument checks done by the MCP server itself (before the daemon is contacted)

| Tool | Check | Failure (all `ok: false`, `outcome: "not_sent"`, `error.code: "invalid_argument"`) |
|---|---|---|
| `ifa_syslog` | `output`, when it is a string, must be an absolute path | message `` `output` must be an absolute path `` (exact) |
| `ifa_screenshot` | a relative `path` is made absolute against the MCP server's own working directory before forwarding | (no failure; the daemon refuses relative paths, so this conversion is required) |
| `ifa_connect` | arguments parsed strictly: `ip` required, must parse as an IP address, no other keys | any `invalid_argument` message |
| `ifa_script` | `code` (string) required; `args` must be an object, `null` or absent | ``ifa_script needs `code` ``; `` `args` takes an object `` |
| `ifa_run` | `name` (string) required; `args` as above; the saved script must exist | ``ifa_run needs `name` ``; see `scripting.md` for saved-script errors (`script_not_found` etc.) |
| `ifa_apps` | any arguments are dropped | — |
| `ifa_script`, `ifa_run` | `phones`, when not absent or `null`: `"all"`, a comma-separated string, or an array of udid strings | `` phones takes `all` or a comma-separated list of udids ``; `` phones takes `all` or udids, not both `` |

`ifa_script` also accepts the code under the key `script` instead of `code`, but only when `code` is absent (models
that guess the key from the tool name send that). With both present, `code` is used.

`ifa_script` and `ifa_run` send the daemon a script request `{code, args}`; `ifa_run` adds `script` (the name) and
`source` (where it was loaded from: the personal file's path, or `builtin:<name>`). The saved script is read by the MCP
server process, not by the daemon. The result then carries `script` and `source` as well (see `scripting.md`).

With `phones`, `ifa_script` and `ifa_run` run that same request on every named phone at once, whatever phone the
server was started for, and answer with the combined result of `cli.md` §5.1 (ready check, skipped rows, one row per
phone, `phones_failed` unless every phone passed). `isError` is true unless every phone passed; the rows are in the
result either way. The daemon request carries no `phones`. Starting `ifa mcp` itself still needs one phone (several
phones and no choice keep `multiple_devices`).

## Tools

Canonical order (also the `tools/list` order): `ifa_connect`, `ifa_read`, `ifa_find`, `ifa_tap`, `ifa_swipe`,
`ifa_pinch`, `ifa_scroll`, `ifa_type`, `ifa_key`, `ifa_button`, `ifa_launch`, `ifa_apps`, `ifa_dnd`, `ifa_syslog`,
`ifa_screenshot`, `ifa_record`, `ifa_batch`, `ifa_script`, `ifa_run`, `ifa_scripts`, `ifa_doctor`.

Every input schema is `{"type": "object", "properties": ..., "required": [...], "additionalProperties": false}`. A
selector-typed property has `"type": ["string", "object"]` (a selector string or a structured selector object, see
`scripting.md`). The server does not validate against the schema itself; the daemon's argument parsing rejects unknown
keys and wrong types with `invalid_argument` / `not_sent` for read, find, tap, swipe, pinch, scroll, type, key, button,
launch and dnd. The argument parsing of syslog, record and doctor is specified in `syslog.md`, `media.md` and
`cli.md`.

| Tool | Required | Inputs and defaults | What it does | Success fields (besides `ok`, `outcome`, `elapsed_ms`) |
|---|---|---|---|---|
| `ifa_connect` | `ip` | `ip` string; link-local IPv6 needs `%<numeric interface index>` | Verify a paired phone at that address (paired session + reported UDID) and save the address for later commands. Does not repair discovery. Details: `device-protocol.md`, `cli.md` (`ifa connect`). | per `cli.md` |
| `ifa_read` | — | `app` bool (only the front app's elements), `all` bool (include off-screen), `full` bool (wait for identifiers, ~0.6 s more), `max_age_ms` int (accept a cached reading this young; absent = always a fresh reading, ~1.2 s) | Read the screen. | `screen {width, height}`, `apps`, `count`, `pass` (`"full"` or `"initial"`), `seq`, `elements`, optional `warning` (`display_unknown`). Element shape: `accessibility.md`. |
| `ifa_find` | `selector` | `selector`, `all` bool | Fresh reading, then every element the selector matches (no ambiguity error). | `selector` (normalized description), `count`, `elements` (full element objects); `note` when the selector uses `id` but the reading carried no identifiers: `this reading came without identifiers, so id= could not match; try again` |
| `ifa_tap` | `target` | `target` = selector or `"x,y"`; `long_ms` int 1..60000 (hold); `double` bool; `no_wait` bool | One tap (see `scripting.md` "Tap"). Does not wait for the target to appear (scripts and batches do). | `sent`, `verified`, `screen_changed`, `x`, `y`, `element`?, `app_changed`/`app`?, `note`?; unless `no_wait`: `screen`, `apps`, `count`, `seq`, `elements` of the settled screen |
| `ifa_swipe` | — | `direction` ∈ up/down/left/right, or `from`+`to` (each `[x, y]`); `duration_ms` default 250, clamped 50..10000; `drag` bool (ease to a stop instead of a flick) | One-finger swipe. | `sent`, `verified`, `screen_changed`, `from`, `to`, `note`? |
| `ifa_pinch` | — | `direction` in/out (= scale 0.5 / 2), or `scale` 0.25..4; `rotate` degrees -180..180, clockwise positive; `at` selector or `"x,y"` (default: middle of the screen); `duration_ms` default 500, clamped 100..10000 | Two-finger pinch/spread/rotate. | `sent`, `verified`, `screen_changed`, `center [x, y]`, `scale`, `rotate`, `span [start, end]`, `note`? |
| `ifa_scroll` | `direction` | `direction` up/down; `until` selector; `max` default 10, clamped 1..100 | One scroll step, or scroll until the element is on screen and tappable. | without `until`: `sent`, `verified`, `screen_changed`, `scrolls: 1`. With `until`: `found: true`, `scrolls`, `screen_changed`, `element` |
| `ifa_type` | `text` | `text` string (may be `""` with `clear`); `clear` bool; `submit` bool | Paste text into the focused field through the clipboard (see `scripting.md` "Typing"). | `sent`, `verified`, `value_before`, `value`, `value_changed`, `field`, `submit_sent`, `clipboard_restored`, `screen_changed`, `warning`?, `clipboard_note`? |
| `ifa_key` | `key` | key name or combo (`scripting.md` "Keys") | One key press. | `sent`, `verified`, `screen_changed`, `key` (as given) |
| `ifa_button` | `button` | enum home/lock/volume_up/volume_down | One hardware button press. | `sent`, `verified`, `screen_changed`, `button` (as given), `note`? |
| `ifa_launch` | `app` | `app` bundle id or display name; `restart` bool; `arguments` string array; `environment` object of strings | Launch and check it came to the front (see below). | `sent`, `verified`, `foreground`, `bundle_id`, `pid`, `restart`; with arguments/environment also `restart_implied`, `arguments`, `environment_keys` |
| `ifa_apps` | — | none | Installed apps. | `count`, `apps: [{bundle_id, name, version, first_party, removable}]` |
| `ifa_dnd` | `action` | `action` on/off/status | Do Not Disturb through Control Center (see below). | see below |
| `ifa_syslog` | `action` | `action` start/read/stop/status; start: `app` [string], `process` [string], `pid` int, `level` debug/info/notice/error/fault, `buffer_entries` 1..1000000 default 100000, `buffer_mb` 1..1024 default 64, `output` absolute path, `max_mb` 1..4096 default 64 (with `output`); read: `after` int (cursor), `grep` regex, `max` default 50, at most 1000; stop: `grep`, `max` | Background log capture. | `syslog.md` |
| `ifa_screenshot` | `path` | `path` (made absolute by the server) | PNG to a file on the computer. | `path`, `bytes` (see `media.md`) |
| `ifa_record` | `action` | `action` start/stop/status; start: `path` absolute (default: in ifa's state directory), `display` int | Screen recording to MP4. | `media.md` (stop: `path`, `duration_s`, `frames`, `lost_packets`, `first_loss_s`?, `packets_lost` warning?) |
| `ifa_batch` | `steps` | `steps` array of step objects | Run steps in order; stop at the first failure (`scripting.md` "Batch steps"). | `steps`, `outputs` |
| `ifa_script` | `code` | `code` string (function body), `args` object, `phones` (`"all"`, or udids as a string or an array) | Run JavaScript (`scripting.md`); with `phones`, on those phones at once (`cli.md` §5.1). | `outputs`, `logs`, `calls`, `inputs_sent`, `recording`?; with `phones`: `count`, `counts`, `phones` |
| `ifa_run` | `name` | `name`, `args` object, `phones` as `ifa_script` | Run a saved script by name. Same result as `ifa_script` plus `script`, `source`. | as `ifa_script` |
| `ifa_scripts` | — | none | List saved scripts (answered by the MCP process, no phone). | `count`, `scripts: [{name, description, source}]` |
| `ifa_doctor` | — | `no_touch_test` bool (omit the Settings scroll test), `fix_wifi` bool (enable the wireless connection and debugging flags over USB, then check network discovery) | Readiness checks. | `cli.md` (`ifa doctor`) |

`?` = present only in the case described in `scripting.md` or the referenced file.

The tool name minus `ifa_` is the daemon command name (`ifa_tap` → `tap`); budgets per command are in
`spec/acceptance-data/daemon_budget.txt` (for example `batch` 600 s, `script` 900 s).

### `ifa_launch` details

- `app` is a bundle id when it contains a `.` and no space; otherwise it is a display name, matched against installed
  app names after Unicode NFC normalization and lowercasing on both sides. No match: `not_sent` `app_not_found`
  (`no installed app is named "<app>"`, hint to list apps). Several: `not_sent` `ambiguous_app`
  (`<n> apps are named "<app>"`) with `candidates` = their bundle ids.
- Environment variable names must be non-empty and contain no `=`; otherwise `invalid_argument`
  ``environment names must be non-empty and contain no `=`: "<name>"`` before anything is sent. Values may contain `=`.
  A non-string value, a non-array `arguments` or a non-string argument is `invalid_argument`.
- `arguments` or `environment` (non-empty) imply a restart: the running app is killed first, since only a new process
  receives them. `restart` in the result is `restart || has options`; `restart_implied` is `true` when the restart came
  only from the options; `environment_keys` lists the names (never the values).
- The launch request may reach the phone once sent: a failure or no answer within 30 s is `unknown` `launch_failed`
  (message `no answer within 30 s` on timeout). If the message mentions "lock" (any case) the hint asks the user to
  unlock the phone, otherwise to check the bundle id.
- Front check: read the screen 600 ms after the launch began, then up to three more times 300 ms apart; the app is in
  front once a reading lists its pid among the applications. `foreground` and `verified` report that. The plain command
  succeeds even when `foreground` is false; batches and scripts turn that into a failure (`scripting.md`).

### `ifa_dnd` details

No phone service switches Focus, so ifa does it the way a person does, through Control Center, and needs the input
session (nothing is sent if it cannot be opened). Strings it looks for (NFC-normalized):

- Focus control label in Control Center: `집중 모드` or `Focus`, plus `[dnd] control` from config when set.
- Do Not Disturb mode label in the modes list: `방해금지 모드` or `Do Not Disturb`; `[dnd] focus` in config replaces
  both with that one name. A button label matches a name when it equals it or starts with `<name>, `.

Sequence:
1. Fresh reading (no size → `not_sent` `no_screen_size` `the reading has no application frame`). If Control Center or
   the modes list is already showing, close it first (step 6) and start from the screen underneath.
2. Pull Control Center: a one-finger drag that eases to a stop, from (`max(w-30, 0.9w)`, 2) to (same x, `0.32h`) in
   screen coordinates, 350 ms. Then read every 200 ms (first read after 300 ms) for up to 5 s until either the Focus
   control appears (a button with that label that was not already on the screen before the pull) or the modes list
   shows. If not, close the input session and pull once more. If the modes list is what shows, press Home once to go
   back to the controls.
3. Status, or nothing to change (on while DND already on; off while DND already off): skip to step 6.
4. Hold the control's centre for 800 ms (opens the modes list), read until the list shows (≤ 5 s), else `unknown`
   `focus_list_unavailable`. Modes are the buttons in one column with the DND row (same x and width within 2 pt).
5. Tap the chosen row: `on` → the DND row; `off` → the Focus remembered from `on` (exact label first, then
   prefix match) or, if none/gone, the DND row again to turn it off; if DND is no longer selected (the user chose
   another Focus meanwhile), nothing is tapped. Before the `on` tap the previous Focus is saved to a per-phone state
   file (written first, so a crash still knows what to restore; write failure → `unknown` `state_write_failed`). Read
   until the list shows the wanted state (≤ 5 s), else `unknown` `focus_not_changed`.
6. Close: press Home once per panel seen (two for the list over Control Center, 600 ms apart; one for Control Center or
   another new system screen), reading 500 ms after; a panel still seen after a press is re-read once after 300 ms
   before it is believed; at most 4 presses. Home is never pressed for a panel not seen.
7. On any failure after the pull, the close step runs; if it also fails, the result gains
   `"control_center": "may still be open"`. Readings taken during this are discarded so the next command reads afresh.

No Focus control found: `unknown` `control_center_unavailable` with a hint about the first page of Control Center and
`[dnd] control`. Unknown action: `invalid_argument` ``unknown action `<x>` (on, off, status)``.

Results: `on` → `{on: true, changed, focus, previous, set_by_ifa}`; `off` → `{on: false, changed, focus}` and the saved
state is deleted; `status` → `{on, focus, set_by_ifa, previous}` where `on` = the active Focus is the DND mode,
`set_by_ifa` = a saved record exists, `previous` = the Focus it will restore.

REAL-PHONE: Control Center layout, labels and the 800 ms hold opening the list were measured on iOS 27.0.1 only.

## Acceptance tests

1. `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{}}}` →
   `result.protocolVersion == "2024-11-05"`, `result.serverInfo.name == "ifa"`, `result.capabilities == {"tools":{}}`.
2. `initialize` without `protocolVersion` → `result.protocolVersion == "2025-06-18"`.
3. `{"jsonrpc":"2.0","method":"notifications/initialized"}` → no output line.
4. `{"jsonrpc":"2.0","id":2,"method":"nope"}` → `error.code == -32601`, message `method not found`.
5. Line `not json` → `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}`.
6. `tools/list` → tool names and input schemas equal `spec/acceptance-data/mcp_tools_schema.json` (ignoring
   descriptions), in that order; every description non-empty; every schema has `type: "object"`.
7. `ifa mcp --tools read,ifa_find`, `tools/list` → exactly `["ifa_read", "ifa_find"]`; `tools/call` of `ifa_tap` →
   `error.code == -32602`.
8. `tools/call` without `params.name` → `-32602` `tools/call needs a tool name`.
9. `tools/call ifa_connect` with `{}`, `{"ip":"not-an-ip"}` or `{"ip":"192.0.2.1","submit":true}` (no phone) → result
   object `ok: false`, `outcome: "not_sent"`, `error.code: "invalid_argument"`, `isError: true`.
10. `tools/call ifa_syslog {"action":"start","output":"log.jsonl"}` → `not_sent`, message
    `` `output` must be an absolute path ``, no phone contacted.
11. `tools/call ifa_screenshot {"path":"shot.png"}` → the daemon receives `<server cwd>/shot.png`.
12. `ifa_script` with `{"code":"return 1","args":{"n":2}}` → daemon request `{"code":"return 1","args":{"n":2}}`;
    with `{"script":"return 2"}` → `code == "return 2"`; with `{}`, `{"code":1}` or `{"code":"x","args":[1]}` →
    `invalid_argument`.
13. `ifa_run {"name":"settings-version"}` → request has `script: "settings-version"`,
    `source: "builtin:settings-version"`, and code containing `launch(`; `{"name":"nope"}` → `script_not_found`.
14. `ifa_scripts` → `count` ≥ 4 and the four built-in names present with non-empty descriptions.
15. A successful tool result → `content[0].type == "text"`, its text parses to an object with `ok: true`,
    `isError: false`.
16. `ifa_pinch` schema properties are exactly `at, direction, duration_ms, rotate, scale`, none required,
    `direction` enum `["in","out"]`.
17. `ifa_syslog` schema requires only `action` with enum `start, read, stop, status` and has `after, grep, max,
    output, max_mb, buffer_entries, buffer_mb, app, process, pid, level`; `app` items are strings.
18. `ifa_record` schema requires `action` (enum `start, stop, status`); `display` is an integer.
19. `ifa_launch` schema: `arguments.items.type == "string"`, `environment.additionalProperties.type == "string"`.
20. `ifa_launch {"app":"x","environment":{"A=B":"1"}}` → `invalid_argument` before anything is sent;
    `{"app":"x","environment":{"A":"1=2"}}` passes validation.
