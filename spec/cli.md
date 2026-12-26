# CLI surface

The program is one binary named `ifa`. It has subcommands, two global options, prints one result per call and exits
with a code that tells the caller whether input may have reached the phone.

Related files: `daemon.md` (how a command reaches the phone), `config-env.md` (config keys, env vars, paths),
`mcp.md`, `scripting.md`, `accessibility.md`, `media.md`, `syslog.md`, `guard.md`, `device-protocol.md`.

## 1. Help text

`ifa <path> --help` for every command shows the set of commands, their positional arguments, flag names, short
flags, value placeholders and shown defaults; sections 3 and 4 list all of them. Help text is English only; it is not
localized.

Structure facts that must hold:

- `ifa --help` lists the commands in this order: `devices`, `connect`, `diagnose`, `setup`, `doctor`, `ready`, `read`,
  `find`, `tap`, `swipe`, `pinch`, `scroll`, `type`, `key`, `button`, `launch`, `apps`, `screenshot`, `record`, `view`,
  `record-script`, `batch`, `script`, `run`, `scripts`, `mcp`, `dnd`, `syslog`, `stop`, then the parser's own `help`.
- Hidden commands (not listed, still accepted): `daemon`, `debug <COMMAND>`.
- Top level has `-h, --help` and `-V, --version`. Subcommands have `-h, --help` only.
- `ifa --version` prints `ifa <crate version>` and exits 0. `--help` exits 0.
- The top-level help states the three exit codes (0 ok, 1 nothing was sent, 2 outcome unknown) and that output is
  JSON unless `--human` is given.

## 2. Global options

| Flag | Type | Default | Effect |
|---|---|---|---|
| `--udid <UDID>` | string | none | The phone to use. Accepted before or after the subcommand. An empty value counts as not given. |
| `--human` | bool | false | Print the result for a person (section 6) instead of JSON. |
| `--json` | bool | false | Hidden. Accepted and ignored (JSON is the default). |

Both visible globals appear in every subcommand's help.

## 3. Commands

Phone column: **no** = runs without selecting a phone; **CLI** = selects a phone, then works in the CLI process; **daemon**
= selects a phone and sends one request to that phone's daemon (`daemon.md`).

| Command | Positional args | Flags (type, default) | Phone |
|---|---|---|---|
| `devices` | — | — | no |
| `connect` | — | `--ip <IP>` (address, **required**) | CLI |
| `diagnose` | `[-- <IFA_COMMAND>...]` (trailing, optional) | `-o, --output <OUTPUT>` (path, none); `--wifi` (bool); `--duration <DURATION>` (integer seconds 1..=300, default 30, shown as `[default: 30]`); `--command-timeout <COMMAND_TIMEOUT>` (integer seconds 1..=900, default 120, shown as `[default: 120]`) | no |
| `setup` | — | `--fix-wifi` (bool) | CLI (drives `doctor` through the daemon) |
| `doctor` | — | `--no-touch-test` (bool); `--fix-wifi` (bool) | daemon |
| `ready` | — | — | daemon (section 3.9) |
| `read` | — | `--app` (bool); `--all` (bool); `--full` (bool); `--raw` (bool); `--max-age <MAX_AGE>` (u64 ms, none) | daemon |
| `find` | `<SELECTOR>` | `--all` (bool) | daemon |
| `tap` | `<TARGET>` (selector or `x,y`) | `--long <LONG>` (u64 ms, none); `--double` (bool); `--no-wait` (bool) | daemon |
| `swipe` | `<DIRECTION>` (`up`/`down`/`left`/`right` or `x1,y1,x2,y2`) | `--duration <DURATION>` (u64 ms, none); `--drag` (bool) | daemon |
| `pinch` | `[DIRECTION]` (`in`/`out`, optional) | `--scale <SCALE>` (f64, none; valid 0.25..4); `--rotate <ROTATE>` (f64 degrees, none; valid -180..180; negative numbers accepted as values); `--at <AT>` (selector or `x,y`, none); `--duration <DURATION>` (u64 ms, none; the phone side uses 500) | daemon |
| `scroll` | `<DIRECTION>` (`up`/`down`) | `--until <UNTIL>` (selector, none); `--max <MAX>` (u32, none) | daemon |
| `type` | `<TEXT>` | `--clear` (bool); `--submit` (bool) | daemon |
| `key` | `<KEY>` | — | daemon |
| `button` | `<BUTTON>` (`home`/`lock`/`volume_up`/`volume_down`) | — | daemon |
| `launch` | `<APP>` (bundle id or name), then `[-- <ARGUMENTS>...]` | `--restart` (bool); `--env <K=V>` (repeatable string) | daemon |
| `apps` | — | — | daemon |
| `screenshot` | — | `-o, --output <OUTPUT>` (path, none) | daemon |
| `record` | `<ACTION>` (`start`/`stop`/`status`) | `-o, --output <OUTPUT>` (path, none); `--display <DISPLAY>` (i64, none) | daemon |
| `view` | — | `--port <PORT>` (u16, default 0 = any free port, shown as `[default: 0]`); `--display <DISPLAY>` (i64, none) | CLI (serves a page on 127.0.0.1 until Ctrl-C; opens `view` streams on the daemon, `view.md`) |
| `record-script` | `<ACTION>` (`start`/`stop`/`status`) | `--name <NAME>` (string, none) | daemon (request kind `record_script`, `scripting.md` §1.7) |
| `batch` | `<FILE>` (path or `-` for stdin) | `--check-ready` (bool; check the phone first, `scripting.md` §1.7) | daemon |
| `script` | `<FILE>` (path or `-` for stdin) | `--arg <K=V>` (repeatable string); `--check-ready` (bool; check the phone first, `scripting.md` §1.7) | daemon |
| `run` | `<NAME>` | `--arg <K=V>` (repeatable string); `--check-ready` (bool; check the phone first, `scripting.md` §1.7); `--phones <all\|UDID,...>` (string, none; several phones at once, section 3.10) | daemon (request kind `script`) |
| `scripts` | — | — | no |
| `mcp` | — | `--tools <TOOLS>` (comma separated list, none = all) | CLI (stdio server, `mcp.md`) |
| `dnd` | `<ACTION>` (`on`/`off`/`status`) | — | daemon |
| `syslog` | `<ACTION>` (`start`/`read`/`stop`/`status`) | `--process <PROCESS>` (repeatable); `--app <APP>` (repeatable); `--pid <PID>` (u32); `--level <LEVEL>` (string); `-o, --output <OUTPUT>` (path); `--max-mb <MAX_MB>` (u64); `--buffer-entries <BUFFER_ENTRIES>` (u64); `--buffer-mb <BUFFER_MB>` (u64); `--after <AFTER>` (u64); `--grep <GREP>` (regex string); `--max <MAX>` (u64). All default to none. Ranges and defaults are applied by the daemon (`syslog.md`): max-mb 1..4096 default 64, buffer-entries 1..1000000 default 100000, buffer-mb 1..1024 default 64, max default 50 at most 1000. | daemon |
| `stop` | — | — | CLI (talks to the daemon) |
| `daemon` (hidden) | — | — | is the daemon |
| `debug <COMMAND>` (hidden) | `<COMMAND>` (raw daemon command name) | — | daemon |

Usage lines shown in help that must match in shape: `ifa connect [OPTIONS] --ip <IP>`,
`ifa diagnose [OPTIONS] [-- <IFA_COMMAND>...]`, `ifa launch [OPTIONS] <APP> [-- <ARGUMENTS>...]`,
`ifa pinch [OPTIONS] [DIRECTION]`, `ifa find [OPTIONS] <SELECTOR>`, `ifa tap [OPTIONS] <TARGET>`.

Words the CLI does not check itself (direction words, key names, button names, record/record-script/dnd/syslog actions,
syslog level, saved-script names)
are passed to the daemon, which refuses a bad one with `invalid_argument` (details in the feature files).

### 3.1 What the CLI does before sending

Order of work for a daemon command: parse flags → select the phone (section 5) → build the request arguments →
send. So a phone-selection failure wins over a bad argument: `ifa swipe nonsense,1` with no phone connected fails with
`no_device`, not `invalid_argument`. `run --phones` has its own order (section 3.10).

The request arguments each command sends are listed in `daemon.md` §5. Local checks the CLI does, each failing with
`outcome: "not_sent"`, `error.code: "invalid_argument"` and exit 1 without contacting the daemon:

| Command | Condition | `error.message` (exact) |
|---|---|---|
| `swipe` | the argument contains a comma but does not give exactly 4 numbers (pieces that are not numbers are dropped before counting) | `swipe takes a direction or x1,y1,x2,y2` |
| `launch` | an `--env` value has no `=` or an empty name | `--env takes NAME=value, got "<value>"` |
| `script`, `run` | an `--arg` value has no `=` | ``--arg expects name=value, got `<value>` `` |
| `batch`, `script` | the file (or stdin) cannot be read | `<file>: <OS error text>` |
| `batch` | the text is not JSON | `<file>: not JSON: <parser error>` |
| `batch` | the JSON is not an array | `batch needs a JSON array of steps` |
| `run` | the name ends in `.js`, is empty, starts with `.`, or contains `/`, `\`, `:` or NUL | `"<name>" is a file, not the name of a saved script` (with a hint to use `ifa script <file>`) |
| `run` | `--phones` is not `all` or a comma-separated list of UDIDs (1 to 128 ASCII letters, digits or `-` each; an empty value, an empty entry, a space and `all` inside a list are refused) | ``--phones takes `all` or UDIDs separated by commas, not "<value>"`` (with a hint to use `ifa devices`) |
| `run` | `--phones` with a non-empty `--udid` | `--phones and --udid cannot be used together` |
| `run` | no personal or built-in script by that name | code `script_not_found`, message `no script named "<name>"`, hint names `ifa scripts` and the personal scripts folder |

`--env NAME=value` splits at the first `=`: `TOKEN=a=b` gives `TOKEN` → `a=b`; `EMPTY=` gives an empty value.
`--arg` also splits at the first `=`; values stay strings (a script converts them itself).

Output paths: `screenshot -o`, `record -o` and `syslog -o` are turned into absolute paths against the **CLI's** working
directory before they are sent (the daemon's own working directory is unrelated). A path that cannot be made absolute
is sent as given, and the daemon refuses it (`` `<field>` must be an absolute path ``).

Default file names (in the CLI's working directory):

| Command | Default when `-o` is absent |
|---|---|
| `screenshot` | `ifa-screenshot-<YYYYMMDDTHHMMSSZ>.png` (UTC, `-` and `:` removed) |
| `record start` | `ifa-record-<YYYYMMDDTHHMMSSmmmZ>.mp4` (UTC with milliseconds, 19 characters before `.mp4`) |
| `record stop` / `status` | no path is sent unless `-o` was given |
| `diagnose` | `ifa-diagnostics-<YYYYMMDDTHHMMSSZ>-<pid>.txt` |

### 3.2 Commands that need no phone

- `devices` — see section 7.1. Never starts a daemon.
- `scripts` — lists saved scripts: personal ones (`<config dir>/scripts/*.js`, sorted by file name) first, then the
  built-in examples whose names are not shadowed. Built-in names: `settings-version`, `calculator-multiply`,
  `clock-world-list`, `settings-list` (their content is in `scripting.md`). A script's description is its first
  non-empty line if it starts with `//` (text after `//`, trimmed), else empty.
- `diagnose` — collects an issue attachment (section 7.3).

### 3.3 `setup`

Selects the phone, prints an intro line, then loops: sends `doctor` (with `fix_wifi`) to the daemon and prints the
result in the human format of `doctor` (always human text, whatever `--human` says). When `ready` is true it prints a
line suggesting `ifa read` and exits 0. Otherwise, when stdin is not a terminal, it exits 1. When stdin is a terminal it
prompts the user to fix the listed items and press Enter (or `q` to quit); Enter repeats the check, `q` or a read error
exits 1. With `--fix-wifi` it prints one extra line saying it will enable the Wi-Fi flags. All these lines are
localized (section 8).

### 3.4 `stop`

Selects the phone and asks its daemon to exit (`daemon.md` §7). Prints `{"ok":true,"outcome":"done","elapsed_ms":N,
"stopped":B}` where `stopped` is true when a daemon was running and has stopped. When the daemon gave no answer to
`shutdown`, or did not let go of the phone within 5 s of its answer, and still owns it (`daemon.md` §7), nothing is killed or removed: `stopped` is false and the result
adds `"still_running":true`. Exits 0 once a phone is selected (running daemon or not); if no
phone can be selected it fails like any command (`no_device` / `multiple_devices`, exit 1).

### 3.5 `connect`

Runs in the CLI process: checks the selected UDID's form, opens a paired session to `--ip`, reads the phone's identity
and saves the address only if the reported UDID matches (case-insensitive). Then it stops the phone's daemon so the next
command opens a fresh connection. Details of the probe: `device-protocol.md`.

`--ip` accepts IPv4, IPv6, and link-local IPv6 with a numeric scope (`fe80::1%12`). Parse failures are flag errors
(exit 2, section 4) with these messages (exact): `use a unicast iPhone address` (unspecified or multicast),
`an IPv4 address cannot have an interface scope`, `a link-local IPv6 address needs a numeric interface, e.g. fe80::1%12`.

| Failure | `error.code` | `error.message` (exact where shown) | extra keys |
|---|---|---|---|
| UDID not 1..128 ASCII letters, digits, `-` | `invalid_argument` | `UDID must contain only ASCII letters, digits and hyphens` | — |
| no pairing record | `not_paired` | `cannot get this phone's pairing record: <detail>` | — |
| identity from another phone | `wifi_device_mismatch` | `the address belongs to a different iPhone` | `expected_udid`, `observed_udid` |
| file write failed | `connection_save_failed` | `cannot save the verified address: <detail>` | — |
| session/identity probe failed | from `device-protocol.md` (for example `wifi_session_failed`, `wifi_identity_unavailable`) | — | hint: wake/unlock, check IP, pair by USB first |

All are `not_sent`. A failure never changes an existing saved address. Success keys: `udid`, `connection: "wifi"`,
`source: "direct_ip"`, `ip`, `paired: true`, `udid_verified: true`, `address_saved: true`, `ios_version`, `model`,
`hint` (localized), `daemon_stopped` (bool).

### 3.6 `mcp`

Selects the phone first (a selection failure prints the JSON envelope and exits by the usual rule), then serves MCP on
stdio until stdin closes; tool calls go through the same daemon as the CLI. Exit 0 on a clean end; on an error it
writes `ifa mcp: <error>` to stderr and exits 1. `--tools read,find,run` limits the offered tools. See `mcp.md`.

### 3.7 `view`

Selects the phone, listens on 127.0.0.1, prints one result with the page's `url` and serves until Ctrl-C (exit 0).
A port it cannot listen on fails with `listen_failed` (exit 1). Everything else is in `view.md`.

### 3.8 Hidden commands

- `daemon` — runs the resident process for the selected phone (`daemon.md`). Exit 0 on a normal end. On a start
  failure it writes `ifa daemon: <error>` to stderr and exits 1.
- `debug <COMMAND>` — sends `<COMMAND>` with `args: null` to the daemon as a raw request and prints the reply (for
  example `ifa debug status`, `ifa debug ping`). Exit code by the usual rule.

### 3.9 `ready`

Asks the daemon whether the phone can run a scenario now, by looking only: it sends no launch, close, tap, swipe,
button, key, unlock, dismissal or display wake, restarts nothing on the phone and changes no Wi-Fi or developer
setting. One result: `ready` (bool), `failing` (the ids of the `fail` rows) and `rows`, always these five in this
order, each `{id, status, reason, hint?}` with `status` `ok`, `fail` or `unknown`:

| `id` | `ok` | `fail` | `unknown` |
|---|---|---|---|
| `connected` | the phone answers over its connection | it does not (the other four rows are then `unknown`, `phone not connected`) | no answer in time |
| `unlocked` | the phone reports it is not locked | it reports it is locked | the lock state could not be read |
| `uncovered` | an app is in front and nothing covers it | a system alert, banner, Control Center or Notification Center is in front of an app, or Control Center is open with its Focus control showing | the phone is locked, the screen could not be read, or the Home Screen is in front (a panel pulled over it without the Focus control reads the same) |
| `battery` | above 10 %, or known to be charging | 10 % or less and known not to be charging | anything else |
| `accessibility` | a fresh reading answered (an empty one included) | a fresh reading ran to its own give-up on an open connection and nothing came | the connection closed, could not be opened, or the check's time ran out; not checked while locked |

`unknown` never makes `ready` false. A `fail` row has a `hint` in the user's language (section 8). Reasons and hints
never quote screen text or phone ids. The check is a snapshot that takes at most 30 s; a row that has not answered
by then is `unknown` with reason `no answer in time`. With no phone selected it fails like any command
(`no_device` / `multiple_devices`). Like `doctor`, `ready: false` is still exit 0.

### 3.10 `run --phones`

`ifa run <name> --phones <all|UDID,...>` runs one saved script, with the same `--arg` values, on several phones at the
same time and prints one result when every phone has answered.

Order of work: read the selection → build the request (script name, `--arg`) → for `all`, list the phones → send. A
failure in any step before the send is one ordinary failure (`not_sent`, exit 1, no `phones`) and no daemon is
contacted or started.

- `all` (any letter case) is every phone usbmuxd lists, one per UDID, in listing order. `IFA_UDID` and the config's
  `udid` are not read. No phone → `no_device`; usbmuxd unreachable → `usbmuxd_unreachable` (section 5).
- Listed UDIDs are used as given and need not be connected. One UDID given twice, in any letter case, runs once, at its
  first place in the list.
- Each phone gets its own request, to its own daemon, addressed to that phone: an uncertain result pauses only the phone
  it came from, and a paused phone answers `paused_for_human` in its own row. `--check-ready` checks each phone
  separately. A phone that fails, or whose daemon is lost, changes nothing for the others.

The result is the normal envelope with these fields:

| Field | Value |
|---|---|
| `count` | phones in the selection |
| `passed`, `failed` | how many phones answered `ok: true`, and how many did not |
| `phones` | `[{udid, result}]` in selection order; `result` is the phone's own reply, unchanged |

`ok` is true only when every phone passed. Otherwise the code is `phones_failed`, message
`<failed> of <count> phones failed` (exact form), with a hint to read each phone's result before running again. The
outcome is `not_sent` only when no phone was sent any input: every row has `inputs_sent: 0` and an outcome other than
`unknown`, or has no `inputs_sent` and the outcome `not_sent`. In every other failure it is `unknown`. Exit codes follow
section 4.2.

## 4. Output and exit codes

### 4.1 The result envelope (JSON)

Every command except `setup`, `daemon` and `mcp` prints exactly one JSON object and a newline to stdout. When stdout
is a terminal it is pretty-printed; otherwise it is one compact line.

Success:

```
{"ok": true, "outcome": "done", "elapsed_ms": <int>, ...command fields}
```

Failure:

```
{"ok": false, "outcome": "not_sent" | "unknown" | "done", "error": {"code": <str>, "message": <str>, "hint"?: <str>},
 "elapsed_ms": <int>, ...extra fields}
```

- `outcome` describes the input, not success: `done` = ran to the end; `not_sent` = nothing reached the phone; safe to
  retry; `unknown` = input may have reached the phone; read the screen before trying again.
- A failure is `not_sent` only when the whole command sent nothing. When an earlier input of the same command went out,
  a `not_sent` failure becomes `unknown`, keeping its `code`, `message`, `hint` (or a hint to read the screen) and
  extra fields. This holds for every command, `batch`, `script` and `run` included.
- `hint` is present only when there is one; it is localized (section 8). `code` and `message` are English.
- Extra failure fields sit at the top level next to `error` (for example `candidates`, `devices`, `screen_summary`,
  `failed_step`, `failed_call`, `inputs_sent`, `expected_udid`).
- `elapsed_ms` is measured from the start of the CLI process's work (it includes phone selection and daemon start). The
  daemon's own reply carries its own `elapsed_ms`; the CLI prints the daemon's reply as it came.
- Keys are English snake_case. The one exception to the envelope is the raw daemon `ping` reply seen through
  `ifa debug ping`: `{"ok":true,"build":…,"pid":…,"udid":…}`, no `outcome`.

### 4.2 Exit codes

| Exit | When |
|---|---|
| 0 | `ok: true`. Also `--help`, `--version`, `stop` once a phone is selected, a normal `daemon`/`mcp` end, `setup` that reached ready. |
| 1 | `ok: false` with `outcome` other than `unknown` (`not_sent`, or a `done` failure of `scroll --until`: `not_found` with `found: false`, or `ambiguous_selector` after it scrolled). Also `setup` not ready, `daemon`/`mcp` errors, and a refused nested `diagnose` command. |
| 2 | `ok: false` with `outcome: "unknown"`. |
| 2 | A command-line parse error (unknown flag, missing argument, bad number, out-of-range `--duration`, bad `--ip`). The parser prints its usage error to stderr and nothing to stdout. This collides with "outcome unknown"; callers tell them apart by the empty stdout. |

`batch`, `script` and `run` follow the same table: a run that fails before any input went out exits 1 with `not_sent`; a
script that returns without sending input exits 0.

## 5. Phone selection

Used by every command marked CLI or daemon in section 3. First match wins:

1. `--udid` if non-empty;
2. `IFA_UDID` if set and non-empty;
3. `udid` in `config.toml` if non-empty (only now is the config file read; a config that fails to load gives
   `config_invalid` with message `<config path>: <parse or read error>`);
4. the phones usbmuxd lists (USB and Wi-Fi entries of one UDID count once):
   - exactly one → that UDID;
   - none → `no_device`, message `no iPhone is connected` (exact), hint: plug in or put on the same LAN and wake it;
     for a USB-paired phone missing from discovery use `ifa --udid <UDID> connect --ip <phone IP>`; first time run
     `ifa setup`;
   - several → `multiple_devices`, message `<n> iPhones are connected` (exact form), hint: pick with `--udid <UDID>` or
     put `udid = "…"` in `~/.config/ifa/config.toml`; extra key `devices: [{udid, connection}]` (`connection` is
     `usb`, `wifi` or `unknown`; `usb` wins when a UDID shows on both).
   - usbmuxd unreachable → `usbmuxd_unreachable` with the connection error text.

All are `not_sent`, exit 1. Selection writes a `device_selection` event (`config-env.md` §4) when it had to list.
`ifa mcp` uses this selection for its default phone, but starts with no default instead of failing on
`multiple_devices`; its calls then pick a phone with a `udid` argument (`mcp.md` "Several phones"). Separate CLI calls
with different `--udid` values run at the same time, each against its own phone's daemon. `run --phones` names its
phones itself and does not use this selection (section 3.10).

A UDID given by flag, env or config is used as is; it need not be connected (the request may then fail on the phone
side). Selection does not consult saved Wi-Fi addresses; the connection layer does (`device-protocol.md`).

## 6. Human output (`--human`)

Same result, as lines of text. The renderer looks at the command name and the result. Marks: `✓` success, `✗`
failure, `→` a hint or action, `·` a candidate, `⚠` a warning, `!` a doctor warning, `-` skipped.

### 6.1 Any failure

```
✗ <code> (<outcome>): <message>
  → <hint>                         (if any)
  · <element line>                 (one per entry of `candidates`)
  step <index> (<kind>)            (if `failed_step`)
  line <n>: <cmd>   |   in <cmd>   (if `failed_call`, with or without a line)
  line <n>                         (if a top-level `line`)
  <n> calls had already sent input (if `inputs_sent` > 0)
  on screen: <label> · <label> …   (if `screen_summary.labels`)
  <type observation lines>         (6.3)
  <elapsed> ms
```

`run --phones` prints its rows instead, passed or failed: per phone `✓ <udid>` or
`✗ <udid>  <code> (<outcome>): <message>` (the message on one line), then
`<passed> passed, <failed> failed  <elapsed> ms`. A failure before any phone was contacted has the form above.

### 6.2 Success, per command

- **element line** (read, find, candidates): role padded to 13 columns; then ` "<label>"`, ` = "<value>"`,
  ` #<identifier>` when present; `  @x,y wxh` when there is a frame; flags `  (disabled)`, `  (selected)`,
  `  (focused)`, `  (off screen)`; then `  [<id>]`. Each element is indented two spaces per `depth`.
- **read**: header `<app names joined by ", ">  <width>x<height>  <count> elements`, then element lines.
- **find**: header `<count> match(es) for <selector>`, then element lines.
- **connect**: `✓ <udid>  wifi  <ip>  UDID verified, address saved`, then the hint line.
- **devices**: one line per device `<udid>  <connection>  iOS <ios_version>  <model>  <state>`; `no devices` when empty.
- **apps**: `<bundle_id padded to 44> <name>` per app.
- **scripts**: `<name padded to 24> <description>  [<source>]` per script.
- **doctor**: per check `<mark> <check padded to 22> required|recommended  (<detail>)`, with `    → <user_action>` under
  any check whose status is not `ok`; marks: ok `✓`, fail `✗`, warn `!`, skipped `-`, other `·`. Last line `ready` or
  `not ready`.
- **ready**: per row `<mark> <id padded to 14> <reason>`, with `    → <hint>` under a failing row; marks: ok `✓`,
  fail `✗`, unknown `?`. Last line `ready` or `not ready`.
- **diagnose**: the report path, then each finding indented two spaces, then the hint.
- **script / batch**: each `logs` line indented two spaces; one line per step `✓ <index right-aligned 2> <kind padded
  13> <elapsed right-aligned 5> ms` (type steps add their observation lines); each `outputs` entry as `<key> = <value>`
  (strings bare, other values pretty JSON); last line `<elapsed> ms`.
- **syslog**: formats are in `syslog.md` (human section). Examples that must hold:
  `✓ syslog running  seen 5000  kept 1234  unparsed 0`,
  `  buffer 1234/100000 entries, 683 KiB of 64.0 MiB, seq 1 to 1234, 0 evicted`,
  `✓ syslog: no capture` (state `none`).
- **everything else** (tap, swipe, pinch, scroll, type, key, button, launch, screenshot, record, record-script, dnd,
  stop, debug): one
  line `✓` then `  key=value` for each of these keys that is present and non-null, in this order: `screen_changed`,
  `foreground`, `found`, `scrolls`, `value`, `clipboard_restored`, `path`, `state`, `duration_s`, `frames`,
  `lost_packets`, `stopped`, `on`, `focus`, `set_by_ifa` (for a `type` result, `value` and `screen_changed` are left
  out here because 6.3 prints them); then `  element="<label or value or role>"` when there is an `element`; then
  `  <elapsed> ms`. Strings print bare, other values as JSON. Example (exact):
  `{"ok":true,"element":{"role":"search_field","value":"검색"},"elapsed_ms":5}` → `✓  element="검색"  5 ms`.

### 6.3 Type observation lines

When a result (or a batch `type` step) has `value_changed`, print one line
`  verified=<v>  value_before=<v>  value=<v>  value_changed=<v>  screen_changed=<v>  submit_sent=<v>` with every value
as JSON (`""`, `null`, `true`). When it has `warning.message`, print `  ⚠ <code>: <message>` and `  → <hint>` if any.

## 7. No-phone command outputs

### 7.1 `devices`

`--udid` (or `IFA_UDID`, or config `udid`; config errors are ignored here) marks one phone as chosen. Lists usbmuxd's
phones; when the chosen UDID is not listed but has a saved Wi-Fi address, it is added as a `wifi` entry.

Result: `count`, `selected` (chosen UDID or null), `devices`, `discovery_error` (string or null),
`discovery_warnings` (array). Each device:

| Key | Meaning |
|---|---|
| `udid`, `connection` | `usb`/`wifi`/`unknown` (updated to the route found) |
| `source` | `usbmuxd`, `cached_wifi_address`, or the route's source (`device-protocol.md`) |
| `transport` | `usbmuxd` or `tcp` |
| `listed_by_usbmuxd` | false for the added cached entry |
| `ip` | for a cached or TCP route |
| `paired`, `ios_version`, `model`, `ready`, `state` | only probed for the chosen phone, or all phones when none is chosen. `state` is `not paired`, `unreachable` (paired but no version read) or `ready`; `ready` = paired and version read. |
| `connection_error` | when the route could not be opened |

A phone that is not the chosen one gets `state: "not selected"`, `ready: false` and is not contacted. Fails with
`usbmuxd_unreachable` only when discovery failed and the list is empty. Each probe is bounded (pair record 4 s,
lockdown connect 8 s, each value 5 s).

### 7.2 `scripts`

`{count, scripts: [{name, description, source}]}` where `source` is the file's path or `builtin:<name>`.

### 7.3 `diagnose`

Writes a JSON report file (pretty, private to the user, created new: an existing file is never overwritten; a create
failure is `diagnostic_file`). Prints to stderr a localized "Collecting diagnostics: <path>" line. With a command after
`--`, runs `ifa <that command>` once as a child, bounded by `--command-timeout`, and stores its exit code and output
(each output capped to its last 256 KiB). The child command may not be `diagnose`, `daemon`, `mcp` or `setup`: that is
refused before anything runs with `invalid_argument`, message (exact)
`diagnose can capture a finite ifa command; diagnose, daemon, mcp and setup cannot be nested`, exit 1.
`--wifi` takes a USB baseline then watches discovery for `--duration` seconds (otherwise 5 s). Ctrl+C saves a partial
report (`interrupted: true`). Result keys: `report` (path), `interrupted`, `findings` (array of strings), `hint`
(localized: attach the file to a GitHub issue). Exit 0 when the report was saved. The report's content belongs to
`device-protocol.md`; it records the env vars listed in `config-env.md` §2.

## 8. Language (i18n)

Two languages: Korean and English. Chosen once per process, first match wins:

1. `IFA_LANG`: Korean if it starts with `ko` (case-insensitive), else English.
2. macOS: the first entry of the user's system language list (`defaults read -g AppleLanguages`); Korean if it starts
   with `ko`.
3. Windows: the user's locale name (`HKCU\Control Panel\International`, `LocaleName`); Korean if it starts with `ko`.
4. The first non-empty of `LC_ALL`, `LC_MESSAGES`, `LANG`; Korean if it starts with `ko`.
5. English.

Localized: `error.hint`, doctor `user_action`, `connect`/`diagnose` hints, `setup` prompts, the diagnose stderr line,
other guidance text. Never localized: JSON keys, `error.code`, `error.message`, `outcome`, help text. The daemon picks
its own language the same way in its own process (its environment is inherited from the CLI that started it).

## Acceptance tests

1. `ifa --help` (with `IFA_LANG=en`) lists exactly the commands of section 1 in that order, plus `help`; `daemon` and
   `debug` are absent; exit 0.
2. For every command, `ifa <cmd> --help` shows exactly the flags, short flags, positional arguments and value names of
   section 3 plus `--udid`, `--human`, `-h`; `diagnose --help` shows `[default: 30]` and `[default: 120]`.
3. `ifa --version` → `ifa 0.1.10` (or the current crate version), exit 0.
4. `ifa diagnose --duration 0` → usage error on stderr, nothing on stdout, exit 2.
5. With `IFA_UDID` set to a fake id, a sandboxed state/config dir, `ifa batch f.json` where `f.json` is
   `[{"fly":"away"}]` → `outcome: "not_sent"`, exit 1.
6. Same sandbox, `ifa script f.js` with `throw new Error("stop here")` → `not_sent`, exit 1.
7. Same sandbox, `ifa script f.js` with `return { n: 1 + 1 }` → `ok: true`, `outputs.n == 2`, exit 0.
8. A fake daemon that reads the request line and closes without replying: `ifa type test`, `ifa tap 1,1` and
   `ifa script <file>` each → stdout JSON `outcome: "unknown"`, `error.code: "daemon_connection_lost"`, exit 2, and
   the fake daemon sees exactly one request (no replay).
9. `ifa swipe 1,2,3` (phone selected) → `invalid_argument`, `swipe takes a direction or x1,y1,x2,y2`, exit 1, no
   daemon request.
10. `ifa launch a --env NOEQUALS`, `--env =v`, `--env ""` → `invalid_argument`, exit 1. `--env TZ=UTC --env TOKEN=a=b
    --env EMPTY= -- -k v` sends `environment {"TZ":"UTC","TOKEN":"a=b","EMPTY":""}` and `arguments ["-k","v"]`.
11. `ifa run foo.js` → `invalid_argument` with `"foo.js" is a file, not the name of a saved script`; `ifa run ../x`
    → same code; `ifa run nosuch` → `script_not_found`, `no script named "nosuch"`.
12. No phone, no `IFA_UDID`, no config: `ifa read` → `no_device`, `no iPhone is connected`, exit 1. With two phones →
    `multiple_devices`, `2 iPhones are connected`, `devices` array present.
13. `ifa syslog read --after 120 --grep row --max 5` sends `action "read", after 120, grep "row", max 5`;
    `ifa syslog start --process A --process B --app com.naver.papago --app 설정 -o cap.jsonl --max-mb 8
    --buffer-entries 500 --buffer-mb 2` sends both lists, an absolute `output`, and the numbers.
14. `ifa stop` with no daemon running → `{"ok":true,"outcome":"done",…,"stopped":false}`, exit 0.
15. `ifa --human tap …` rendering of `{"ok":true,"element":{"role":"search_field","value":"검색"},"elapsed_ms":5}` is
    exactly `✓  element="검색"  5 ms`.
16. `ifa diagnose -- setup` → `invalid_argument`, the exact nested message, exit 1, no report file written.
17. `IFA_LANG=ko ifa read` with no phone → `error.hint` is Korean, `error.message` is `no iPhone is connected`.
18. `ifa screenshot -o shot.png` run in `/tmp/x` sends `path` `/tmp/x/shot.png`.
19. stdout piped: the JSON is a single line; stdout a terminal: pretty-printed.
20. Two phones A and B, each daemon taking 1.5 s per request: `ifa --udid A read` and `ifa --udid B read` started
    together each answer from their own phone, and their requests overlap in time.
21. `ifa record-script start --name 정보-보기` sends `record_script {"action":"start","name":"정보-보기"}`;
    `ifa record-script stop` sends `{"action":"stop","name":null}`.
22. The same two phones: `ifa run settings-version --phones all` gives two rows in listing order, exit 0, and the two
    runs overlap in time. When B fails with `not_sent` and A passed with `inputs_sent: 1`: `phones_failed`, `unknown`,
    exit 2, and each row holds that phone's own reply. When neither phone was sent input: `not_sent`, exit 1.
23. `--phones ""`, a malformed UDID, `--phones` with `--udid`, or an unknown script name: one failure, exit 1, and no
    daemon is contacted.
