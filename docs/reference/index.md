# IFA Reference Index

Quick lookup for CLI commands, MCP tools, selectors, configuration keys, environment variables, daemon budgets, and canonical specifications.

## Global Options and Exit Codes

### Global flags

| Flag | Default | Effect |
|---|---|---|
| `--udid <UDID>` | none | Target iPhone UDID (accepted before or after the subcommand). |
| `--human` | `false` | Print human-readable lines instead of JSON. |
| `--json` | `false` | Hidden compatibility flag (JSON is the default). |
| `-h`, `--help` | — | Show help and exit `0`. |
| `-V`, `--version` | — | Print `ifa <version>` and exit `0` (top level only). |

### Exit codes

| Exit Code | Meaning |
|---|---|
| `0` | Success (`ok: true`), `--help`, `--version`, `stop`, normal `daemon`/`mcp` end, or `setup` ready. |
| `1` | Failed with `outcome: "not_sent"` (nothing reached the phone; safe to retry), or `scroll --until` did not end on one matching element (`outcome: "done"`). Also `setup` not ready or `daemon`/`mcp` errors. |
| `2` | Failed with `outcome: "unknown"` (input may have reached the phone; read the screen before trying again), or CLI parse error (empty stdout, usage on stderr). |

### Phone selection precedence

1. `--udid <UDID>`
2. `IFA_UDID` environment variable
3. `udid` in `config.toml`
4. Sole iPhone reported by `usbmuxd` (0 phones → `no_device`; ≥ 2 phones → `multiple_devices`, except `ifa mcp` which starts with no default)

`ifa run --phones` names its phones itself: it reads none of these and refuses `--udid`.

## CLI Commands

Commands appear in canonical `ifa --help` order.

| Command | Positional Args | Key Flags | Runs In |
|---|---|---|---|
| `devices` | — | — | CLI (no phone) |
| `connect` | — | `--ip <IP>` (required) | CLI |
| `diagnose` | `[-- <IFA_COMMAND>...]` | `-o/--output <PATH>`, `--wifi`, `--duration <1..300>` (default `30`), `--command-timeout <1..900>` (default `120`) | CLI (no phone) |
| `setup` | — | `--fix-wifi` | CLI → daemon |
| `doctor` | — | `--no-touch-test`, `--fix-wifi` | daemon |
| `ready` | — | — | daemon (looks only; `ready: false` is exit 0) |
| `read` | — | `--app`, `--all`, `--full`, `--raw`, `--max-age <MS>` | daemon |
| `find` | `<SELECTOR>` | `--all` | daemon |
| `tap` | `<TARGET>` (selector or `x,y`) | `--long <MS>`, `--double`, `--no-wait` | daemon |
| `swipe` | `<DIRECTION>` (`up`/`down`/`left`/`right` or `x1,y1,x2,y2`) | `--duration <MS>`, `--drag` | daemon |
| `pinch` | `[DIRECTION]` (`in`/`out`) | `--scale <0.25..4>`, `--rotate <-180..180>`, `--at <TARGET>`, `--duration <MS>` | daemon |
| `scroll` | `<DIRECTION>` (`up`/`down`) | `--until <SELECTOR>`, `--max <N>` | daemon |
| `type` | `<TEXT>` | `--clear`, `--submit` | daemon |
| `key` | `<KEY>` | — | daemon |
| `button` | `<BUTTON>` (`home`/`lock`/`volume_up`/`volume_down`) | — | daemon |
| `launch` | `<APP> [-- <ARGUMENTS>...]` | `--restart`, `--env <K=V>` (repeatable) | daemon |
| `apps` | — | — | daemon |
| `screenshot` | — | `-o/--output <PATH>` | daemon |
| `record` | `<start\|stop\|status>` | `-o/--output <PATH>`, `--display <0..15>` | daemon |
| `view` | — | `--port <PORT>` (default `0` = any free port), `--display <DISPLAY>` | CLI (serves a page on 127.0.0.1 until Ctrl-C) |
| `record-script` | `<start\|stop\|status>` | `--name <NAME>` | daemon |
| `batch` | `<FILE>` (path or `-`) | `--check-ready` | daemon |
| `script` | `<FILE>` (path or `-`) | `--arg <K=V>` (repeatable), `--check-ready` | daemon |
| `run` | `<NAME>` | `--arg <K=V>` (repeatable), `--check-ready`, `--phones <all\|UDID,...>` (several phones at once; one result with a row per phone) | daemon |
| `scripts` | — | — | CLI (no phone) |
| `mcp` | — | `--tools <LIST>` | CLI (stdio server) |
| `dnd` | `<on\|off\|status>` | — | daemon |
| `syslog` | `<start\|read\|stop\|status>` | `--process`, `--app`, `--pid`, `--level`, `-o/--output`, `--max-mb`, `--buffer-entries`, `--buffer-mb`, `--after`, `--grep`, `--max` | daemon |
| `stop` | — | — | CLI → daemon |
| `daemon` *(hidden)* | — | — | daemon process |
| `debug` *(hidden)* | `<COMMAND>` | — | daemon |

Full CLI specification: [`spec/cli.md`](../../spec/cli.md).

## MCP Tools

`ifa mcp` serves 24 tools in canonical `tools/list` order. Every tool except `ifa_devices` and `ifa_scripts` accepts an optional `udid` string.

| Tool | Required Args | Optional Args (besides `udid`) | Purpose |
|---|---|---|---|
| `ifa_devices` | — | *(no `udid`)* | List connected iPhones, readiness, and server `default` UDID. |
| `ifa_connect` | `ip` | — | Verify a paired iPhone at `ip` and save the Wi-Fi address. |
| `ifa_read` | — | `app`, `all`, `full`, `max_age_ms` | Read the accessibility tree. |
| `ifa_find` | `selector` | `all` | Return every matching element on a fresh reading. |
| `ifa_tap` | `target` | `long_ms`, `double`, `no_wait` | Tap one element or `"x,y"` point. |
| `ifa_swipe` | — | `direction`, `from`, `to`, `duration_ms`, `drag` | One-finger flick or ease-to-stop drag. |
| `ifa_pinch` | — | `direction`, `scale`, `rotate`, `at`, `duration_ms` | Two-finger pinch, spread, or rotate. |
| `ifa_scroll` | `direction` | `until`, `max` | Scroll once or until `until` is on screen and tappable. |
| `ifa_type` | `text` | `clear`, `submit` | Paste text via clipboard into the focused field. |
| `ifa_key` | `key` | — | Press a key or modifier combo (`cmd+a`). |
| `ifa_button` | `button` | — | Press `home`, `lock`, `volume_up`, or `volume_down`. |
| `ifa_launch` | `app` | `restart`, `url`, `arguments`, `environment` | Launch an app by bundle ID or display name, optionally opening a link in it. |
| `ifa_apps` | — | — | List installed apps. |
| `ifa_dnd` | `action` | — | Toggle or check Do Not Disturb (`on`/`off`/`status`). |
| `ifa_syslog` | `action` | `app`, `process`, `pid`, `level`, `buffer_entries`, `buffer_mb`, `output`, `max_mb`, `after`, `grep`, `max` | Start, read, stop, or inspect background syslog capture. |
| `ifa_screenshot` | `path` | — | Save a PNG screenshot (relative paths resolved from server CWD). |
| `ifa_record` | `action` | `path`, `display` | Start, stop, or inspect MP4 screen recording. |
| `ifa_record_script` | `action` | `name` | Watch a person use the phone and save what they did as a saved script (`start`/`stop`/`status`). |
| `ifa_batch` | `steps` | `check_ready` | Run an ordered JSON array of batch steps. |
| `ifa_script` | `code` | `args`, `check_ready` | Run QuickJS code (`script` alias accepted if `code` is absent). |
| `ifa_run` | `name` | `args`, `check_ready` | Run a personal or built-in saved script by name. |
| `ifa_scripts` | — | *(no `udid`)* | List personal and built-in saved scripts. |
| `ifa_doctor` | — | `no_touch_test`, `fix_wifi` | Run phone readiness checks. |
| `ifa_ready` | — | — | Look, without touching the phone, whether it can run a scenario now (connected, unlocked, uncovered, battery, accessibility). |

Authoritative schemas: [`spec/mcp.md`](../../spec/mcp.md) and [`spec/acceptance-data/mcp_tools_schema.json`](../../spec/acceptance-data/mcp_tools_schema.json).

## Selectors, Keys, and Buttons

### Selector syntax

- **Text form:** Space-separated `key op value` terms, or bare text matched as exact `label` (`"Wi-Fi"` matches `"Wi-Fi"` and `"Wi-Fi, HomeNet"`).
  - Keys: `label`, `value`, `role`, `id`, `within`, `index`
  - Operators: `=` (exact), `~=` (case-insensitive contains), `/regex/` (Rust regex, e.g. `label/^General$/`). `role`, `within`, and `index` support `=` only.
- **Object form** (scripts, MCP, batch): `label`, `label_contains`, `label_regex`, `value`, `value_contains`, `value_regex`, `role`, `id` (or `identifier`), `id_contains`, `id_regex`, `within`, `index`.

### Keys and hardware buttons

- **Modifiers:** `cmd`/`command`, `ctrl`/`control`, `opt`/`option`/`alt`, `shift` (join with `+`, e.g. `cmd+shift+z`).
- **Named keys:** `return`/`enter`, `esc`/`escape`, `backspace`, `tab`, `space`, `delete`/`forward_delete`, `up`, `down`, `left`, `right`, `home`, `end`, `pageup`, `pagedown`, letters `a`–`z`, digits `0`–`9`, punctuation (`- = [ ] \ ; ' ` , . /`), or raw HID usage `0xNN`.
- **Hardware buttons:** `home`, `lock` (CLI alias `power`), `volume_up`, `volume_down`.

### Batch step kinds

13 canonical step kinds ([`spec/acceptance-data/step_kinds.txt`](../../spec/acceptance-data/step_kinds.txt)): `launch`, `wait_for`, `tap`, `type`, `swipe`, `pinch`, `scroll_until`, `read_field`, `read_list`, `assert`, `button`, `key`, `sleep`.

## Configuration (`config.toml`)

Location: `~/.config/ifa/config.toml` (macOS), `%APPDATA%\ifa\config.toml` (Windows), or `$IFA_CONFIG_DIR/config.toml`. The daemon reads it once at startup; run `ifa stop` after editing.

| Key | Type | Default | Effect |
|---|---|---|---|
| `udid` | string | none | Default phone UDID. |
| `[dnd] focus` | string | none | Focus name `ifa dnd on` selects instead of Do Not Disturb. |
| `[dnd] control` | string | none | Focus control label in Control Center for non-Korean/English iOS. |
| `[daemon] input_idle_secs` | int ≥ 0 | `120` | Close touch-input session after idle seconds (`0` closes after each command). |
| `[daemon] idle_exit_secs` | int ≥ 0 | `1800` | Daemon idle exit timeout (floor `30` s). |
| `[daemon] screen_video` | bool | `false` | Stream video whenever an input session is open. |
| `[daemon] restart_accessibility` | bool | `true` | Restart stalled `axauditd` once when silent or empty. |
| `[daemon] record_max_secs` | int ≥ 0 | `1800` | Maximum duration for one screen recording. |
| `[script] timeout_secs` | int ≥ 0 | `300` | Script wall-clock limit (capped at `840` s). |
| `[script] memory_mb` | int ≥ 0 | `64` | Script memory cap in MiB (clamped `8..1024`). |
| `[guard] enabled` | bool | `true` | Enable or disable the money guard. |
| `[guard] extra_words` | `[string]` | `[]` | Additional money action words (substring match). |
| `[guard] extra_finance_apps` | `[string]` | `[]` | Additional finance app bundle prefixes or display names. |

## Environment Variables

| Variable | Default | Effect |
|---|---|---|
| `IFA_UDID` | unset | Default target phone UDID. |
| `IFA_LANG` | system locale | UI hint language (`ko*` → Korean, else English). |
| `IFA_PREFER` | USB first | Set `wifi` to prefer Wi-Fi over USB when both exist. |
| `USBMUXD_SOCKET_ADDRESS` | platform default | Custom `usbmuxd` `host:port` or Unix socket path. |
| `IFA_STATE_DIR` | `~/Library/Application Support/ifa` / `%LOCALAPPDATA%\ifa` | Override daemon state folder (keep short on macOS for 104-byte Unix socket limit). |
| `IFA_CONFIG_DIR` | `~/.config/ifa` / `%APPDATA%\ifa` | Override config and personal scripts folder. |
| `IFA_FLEET_STATE_DIR` | `~/.local/state/ifa/fleet` | Fleet state folder whose `state.json` is checked for human-takeover pauses before every input. |
| `IFA_LOG` | `warn` | `tracing` filter for daemon stderr log. |
| `IFA_TRACE` | off | Set `1` for `[trace <ms>]` accessibility and input timing lines. |
| `IFA_DEBUG` | off | Set `1` in daemon env to enable `debug_drop_tunnel` and `debug_media_status`. |
| `IFA_PCAP` | off | Directory to capture tunnel packets (`<udid>-tunnel-<unix ms>.pcap`, created new, never over an existing file). |
| `IFA_DUMP_DIR` | off | Existing directory for raw accessibility payloads (`<udid>-payload-<n mod 8>.raw.bin`, `<udid>-failed-<n>.raw.bin`). |
| `IFA_REUSE_MS` | `1500` | Cache reuse window for screen readings in ms. |
| `IFA_INPUT_WARMUP_MS` | `300` | Warm-up delay when opening an input session in ms. |
| `IFA_INPUT_PRIME` | on | Set `0` to disable priming finger-up report on new input sessions. |
| `IFA_REOPEN_GAP_MS` | `2000` | Minimum gap between closing and reopening an input session in ms. |
| `IFA_TODAY` | local date | Override `YYYY-MM-DD` for batch `{{today.*}}` / `{{ago.*}}` expansion. |

## Daemon Time Budgets

Authoritative list: [`spec/acceptance-data/daemon_budget.txt`](../../spec/acceptance-data/daemon_budget.txt). A client waits for its reply with no time limit of its own and never stops a daemon. The daemon's own watchdog stops it when whatever holds its session passes that budget + 100 s; the running request's client then gets `daemon_timeout`. Time spent queued never counts.

| Budget | Commands |
|---|---|
| `900 s` | `script` |
| `600 s` | `batch` |
| `120 s` | `doctor` |
| `90 s` | All other daemon commands (`read`, `find`, `tap`, `swipe`, `pinch`, `scroll`, `type`, `key`, `button`, `launch`, `apps`, `screenshot`, `ready`, `dnd`, `syslog`, `record`, `view`, `record_script`, `status`, `ping`, `shutdown`, debug commands, unknown names) |

## Canonical Behavior Specs

| File | Scope |
|---|---|
| [`spec/README.md`](../../spec/README.md) | Spec overview, contracts, dependencies, and vendored `jktcp` rationale |
| [`spec/cli.md`](../../spec/cli.md) | CLI commands, flags, envelope, exit codes, i18n, and `--human` output |
| [`spec/mcp.md`](../../spec/mcp.md) | MCP stdio transport, 24 tools, multi-phone lanes, `ifa_launch`, and `ifa_dnd` |
| [`spec/daemon.md`](../../spec/daemon.md) | Resident daemon lifecycle, IPC framing, build-stamp replacement, and budgets |
| [`spec/config-env.md`](../../spec/config-env.md) | `config.toml`, env vars, state files, and `events/<pid>.jsonl` records |
| [`spec/scripting.md`](../../spec/scripting.md) | QuickJS runtime, globals, saved scripts, batch steps, selectors, and typing |
| [`spec/device-protocol.md`](../../spec/device-protocol.md) | `usbmuxd`, pairing, DDI mount, CoreDevice tunnel, RSD, and HID input |
| [`spec/accessibility.md`](../../spec/accessibility.md) | `axAuditDaemon` DTX protocol, `NSKeyedArchiver` decoding, and two-pass dumps |
| [`spec/media.md`](../../spec/media.md) | PNG screenshots, HEVC-to-MP4 recording, rotation, and dual-display phones |
| [`spec/syslog.md`](../../spec/syslog.md) | `os_trace_relay` capture, filtering, ring buffer, and JSONL file rotation |
| [`spec/guard.md`](../../spec/guard.md) | Money guard rules, finance-app detection, `0600`/`0700` files, and no-overwrite |
| [`REAL-PHONE.md`](../../REAL-PHONE.md) | Physical-device `#[ignore]` integration test suite |
