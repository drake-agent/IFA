# Configuration, environment and files

## 1. `config.toml`

Location: `<config dir>/config.toml` (section 3): `~/.config/ifa/config.toml` on macOS, `%APPDATA%\ifa\config.toml`
on Windows, or `$IFA_CONFIG_DIR/config.toml`.

Loading rules:

- Missing file → every default below. The tool never creates or writes this file.
- Every key and table is optional; a missing key takes its default.
- Unknown keys and unknown tables are ignored (a `[safety]` table with any content is accepted and has no
  effect). `[[rules]]` is the exception: it is parsed strictly (§1.1).
- A file that cannot be read, is not valid TOML, or has a wrong type (for example a string or a negative number where
  an integer is expected) is an error whose text is `<config path>: <reason>`. Where it surfaces:
  - phone selection, when neither `--udid` nor `IFA_UDID` is given: `config_invalid` (`not_sent`, exit 1);
  - daemon start: the daemon exits 1 and writes `ifa daemon: <config path>: <reason>` to its log, so the CLI reports
    `daemon_unreachable` / `the daemon did not come up; see <log>` after 8 s. The new daemon must load the config
    **before** it binds its endpoint.
  - `devices`: ignored (no chosen phone from config);
  - `diagnose`: recorded in the report.
- The CLI reads the file per call; the daemon reads it once at start. A changed config reaches the daemon only after
  `ifa stop` (or an idle exit, or a build replacement).

| Key | Type | Default | Effect |
|---|---|---|---|
| `udid` | string | none | Phone to use when `--udid` and `IFA_UDID` are not given (`cli.md` §5). Empty = not set. |
| `[dnd] focus` | string | none | The Focus `ifa dnd on` switches to instead of Do Not Disturb, by the name the phone shows. |
| `[dnd] control` | string | none | Label of the Focus control in Control Center, for a phone whose language is neither Korean nor English. |
| `[daemon] input_idle_secs` | integer ≥ 0 | 120 | Close the touch-input session after this many seconds unused. `0` closes it at the end of every command (screen-sharing indicator shows only while input is sent; each input costs 3 to 4 s more). |
| `[daemon] idle_exit_secs` | integer ≥ 0 | 1800 | The daemon exits after this many seconds without requests. Values below 30 act as 30. |
| `[daemon] screen_video` | bool | false | Stream screen video as well whenever an input session is open. Input does not need it, and it uses several Mbit/s of tunnel bandwidth. |
| `[daemon] restart_accessibility` | bool | true | If the accessibility service on the phone goes silent or returns only empty readings, kill it, let iOS relaunch it, then read again (takes about 20 s). See `accessibility.md`. |
| `[daemon] record_max_secs` | integer ≥ 0 | 1800 | A recording ends after this many seconds (`media.md`). |
| `[script] timeout_secs` | integer ≥ 0 | 300 | A script is stopped after this many seconds; values above 840 act as 840 (`scripting.md`). |
| `[script] memory_mb` | integer ≥ 0 | 64 | A script is stopped when it holds more than this many MB. |
| `[script] check_ready` | bool | false | Check the phone with `ifa ready` before every script and batch and send nothing if a check fails; a request's `check_ready: false` still turns it off (`scripting.md` §1.7). |
| `[guard] …` | table | guard on | The money guard. Its keys, defaults and rules are in `guard.md`; it is on unless the file says `enabled = false`. |
| `[[rules]]` | array of tables | none | Per-app allow and deny rules (§1.1, `guard.md` §1.12). |

Example (all defaults spelled out):

```toml
udid = "00008130-…"

[dnd]
# focus = "Work"
# control = "Focus"

[daemon]
input_idle_secs = 120
idle_exit_secs = 1800
screen_video = false
restart_accessibility = true
record_max_secs = 1800

[script]
timeout_secs = 300
memory_mb = 64
check_ready = false
```

For `record_max_secs`, `timeout_secs` and `memory_mb`, `0` means "the limit is zero" (ends at once / refuses), not
"no limit".

### 1.1 `[[rules]]`

Each `[[rules]]` table is one rule, judged in file order (index 0 first). What they refuse and the refusal shape are in
`guard.md` §1.12.

| Key | Type | Default | Effect |
|---|---|---|---|
| `app` | string, required | — | A bundle id, matched exactly ignoring case, or `*` for every app. Blank is an error. |
| `deny` | array of words or selectors | `[]` | Never press an element that matches. A word matches as a substring of the label, value or hint, with whitespace removed and lowercased. A selector is an inline table in the `scripting.md` §3 form. |
| `allow` | array of words or selectors | not set | When set, only a control that matches may be pressed or typed into. `[]` allows nothing. |
| `mode` | `"read-only"` | not set | No touch, key or text in the app. Reads, screenshots and `launch` still work. |

```toml
[[rules]]
app = "com.example.notes"
deny = ["Delete", { identifier = "trash" }]

[[rules]]
app = "com.example.bank"
mode = "read-only"
```

Strict parsing: an unknown key in a rule, a missing or blank `app`, a wrong type, or a `mode` other than `read-only` is
a config error (`<config path>: <reason>`, surfaced as above). A selector that does not parse is caught when the daemon
starts (it exits with `<config path>: rules[<i>].deny[<j>]: <reason>`) and by `ifa doctor`.

## 2. Environment variables

Read by both the CLI and the daemon unless noted. The daemon inherits the environment of the CLI call that started
it, so a variable changed later reaches the daemon only after `ifa stop`.

### 2.1 User-facing

| Variable | Values | Effect |
|---|---|---|
| `IFA_UDID` | UDID | Phone to use when `--udid` is not given; also the chosen phone for `devices` and `diagnose`. Empty = unset. |
| `IFA_LANG` | e.g. `ko`, `en` | Language of guidance text: Korean if it starts with `ko` (any case), else English (`cli.md` §8). |
| `IFA_PREFER` | `wifi` (any case) | Try Wi-Fi routes before USB when both exist. Anything else: USB first (`device-protocol.md`). |
| `USBMUXD_SOCKET_ADDRESS` | `host:port`, or on macOS a Unix socket path (no `:`) | A non-default usbmuxd endpoint, for every command and `diagnose`. An unparsable value fails usbmuxd access (`invalid USBMUXD_SOCKET_ADDRESS`). Parsed by `idevice::usbmuxd::UsbmuxdAddr::from_env_var`. |

### 2.2 Diagnostics and tuning

| Variable | Values | Default | Effect |
|---|---|---|---|
| `IFA_LOG` | a `tracing` env-filter string (e.g. `warn`, `debug`, `<crate>::tcp=debug`) | `warn` | Library warnings to stderr (the daemon's stderr is its log), no ANSI colors. |
| `IFA_TRACE` | `1` | off | Timing lines for accessibility requests/dumps and input sessions to stderr (daemon log), format `[trace <ms>] <text>`. |
| `IFA_DEBUG` | `1` | off | Enables the daemon commands `debug_drop_tunnel` and `debug_media_status` (`daemon.md` §4). Read in the daemon. |
| `IFA_PCAP` | a folder | off | Writes every packet of each tunnel to `<folder>/<udid>-tunnel-<unix ms>.pcap` (holds screen contents). Created new, never over an existing file. A failure to open it is a warning only. |
| `IFA_DUMP_DIR` | a folder (must exist) | off | Keeps raw accessibility payloads before parsing: `<udid>-payload-<n mod 8>.raw.bin` (a ring of 8 per phone), and `<udid>-failed-<n>.raw.bin` for one the parser rejected (holds screen contents). Write errors are ignored. |
| `IFA_REUSE_MS` | integer ms | 1500 | How old a cached screen reading may be to be reused by a closely following command (`accessibility.md`). Unparsable = default. |
| `IFA_INPUT_WARMUP_MS` | integer ms | 300 | Warm-up wait at the start of an input session (`device-protocol.md`). Unparsable = default. |
| `IFA_INPUT_PRIME` | `0` | on | `0` turns off the priming "finger up" report sent first on a new input connection. Any other value or unset = on. |
| `IFA_REOPEN_GAP_MS` | integer ms | 2000 | Least time between closing one input session and opening the next. Unparsable = default. |
| `IFA_TODAY` | `YYYY-MM-DD` | the computer's local date | The date batch steps use for date substitution (`scripting.md`). A malformed value = the real date. |

### 2.3 Test and install only

| Variable | Effect |
|---|---|
| `IFA_STATE_DIR` | Replaces the state dir (section 3). Keep it short on macOS: the socket path must fit about 104 bytes. |
| `IFA_CONFIG_DIR` | Replaces the config dir (section 3). |
| `IFA_FLEET_STATE_DIR` | Folder whose `state.json` is checked for human-takeover pauses before every device input (default `~/.local/state/ifa/fleet`). |

### 2.4 Other variables read

| Variable | Use |
|---|---|
| `HOME`, then `USERPROFILE` | The home folder; `.` if neither is set. |
| `LOCALAPPDATA` (Windows) | State dir base; fallback `<home>/AppData/Local`. |
| `APPDATA` (Windows) | Config dir base; fallback `<home>/AppData/Roaming`. |
| `LC_ALL`, `LC_MESSAGES`, `LANG` | Language fallback (`cli.md` §8). |

`diagnose` records the values of exactly these variables when set: `IFA_UDID`, `IFA_PREFER`, `IFA_LOG`, `IFA_TRACE`,
`IFA_STATE_DIR`, `IFA_CONFIG_DIR`, `IFA_INPUT_WARMUP_MS`, `IFA_INPUT_PRIME`, `IFA_REUSE_MS`, `IFA_REOPEN_GAP_MS`,
`IFA_PCAP`, `IFA_DUMP_DIR`, `USBMUXD_SOCKET_ADDRESS`.

## 3. Folders and files

| Folder | macOS | Windows | Override |
|---|---|---|---|
| state dir | `~/Library/Application Support/ifa` | `%LOCALAPPDATA%\ifa` | `IFA_STATE_DIR` |
| config dir | `~/.config/ifa` | `%APPDATA%\ifa` | `IFA_CONFIG_DIR` |

Whenever the tool creates the state dir (or `events/`, `ddi/<…>`) it makes it private: mode 0700 on macOS, set again
each time. The log, `.addr`, `.dnd.json`, events files and diagnose reports are created 0600 on macOS; the small
marker files (`.pid`, `.media`, `.touchscreens`) are written with default permissions inside the private dir. On
Windows the profile folders are private already.

### 3.1 Config dir (read only)

| Path | Use |
|---|---|
| `config.toml` | Section 1. |
| `scripts/<name>.js` | Personal saved scripts for `ifa run` / `ifa scripts`; win over built-in examples of the same name. |

### 3.2 State dir

| Path | Written by | Content and life |
|---|---|---|
| `<key>.sock` | daemon | IPC endpoint (macOS). Removed on clean exit. |
| `<key>.pid` | daemon | Pid, decimal text. Removed on clean exit. |
| `<key>.log` | daemon (stdout+stderr, append) | Daemon log (`daemon.md` §11). Never rotated; it grows without bound. |
| `<udid>.addr` | `connect`, and verified Wi-Fi discovery | The phone's last verified Wi-Fi address as text (`192.0.2.1`, `fe80::1%12`). Replaced atomically through `<udid>.addr.<uuid>.tmp` + rename; the temp file is removed on failure; a failure leaves the old content. Written only for a UDID of 1..128 ASCII letters, digits, `-`. |
| `<udid>.media` | daemon | One media-session id per line: sessions whose streams may still run on the phone; kept across daemons so leftovers are stopped later; deleted when empty (`media.md`). |
| `<udid>.touchscreens` | daemon | Number of touchscreens the phone reported (more than 1 on a two-display phone), decimal text; read at daemon start (`media.md`). |
| `<udid>.dnd.json` | daemon (`dnd on`) | `{"previous": <Focus name or null>, "at": <UTC time>}`: what `dnd on` replaced, so `dnd off` can put it back, across daemons; removed by `dnd off`. |
| `events/<pid>.jsonl` | CLI and daemon | Section 4. |
| `ddi/<12-char commit>/` | daemon / doctor | Downloaded developer disk image files (`BuildManifest.plist`, `Image.dmg`, `Image.dmg.cryptex_info`, `Image.dmg.root_hash`, `Image.dmg.trustcache`, with `<name>.<pid>-<n>.part`, one per download, while downloading), checked by SHA-256 (`device-protocol.md`). |
| `ifa-record-<stamp>.mp4` | daemon | A recording started by a script, which cannot name a file (`media.md`). |

### 3.3 Other paths

| Path | Use |
|---|---|
| `/Library/Developer/DeveloperDiskImages/iOS_DDI/Restore`, `~/Library/Developer/DeveloperDiskImages/iOS_DDI/Restore` | Read: Xcode's developer disk image, used before downloading (macOS). |
| caller's working dir | Default output files of `screenshot`, `record start`, `diagnose` (`cli.md` §3.1). |
| `.<file>.<random>.ifa-part` next to a recording's target | Working file while recording, private to the user (`media.md`). |
| `<syslog -o file>` and `<file>.1` | Syslog JSON Lines output and its rotation (`syslog.md`). |
| `$IFA_PCAP/<udid>-tunnel-<ms>.pcap`, `$IFA_DUMP_DIR/<udid>-*.raw.bin` | Section 2.2. |
| usbmuxd socket (platform default or `USBMUXD_SOCKET_ADDRESS`) | Device list and pairing records come from usbmuxd; the tool keeps no pairing records of its own. |

Recordings and diagnose reports never overwrite an existing file (`media.md`, `guard.md`, `cli.md` §7.3).

## 4. Event records

Small connection events, written by every process (CLI and daemon), including failures before a phone is chosen. They
never hold pairing records or request payloads (only command names, UDIDs, outcomes, error texts, timings).

- File: `<state dir>/events/<pid>.jsonl`, one JSON object per line:
  `{"at": "<YYYY-MM-DDTHH:MM:SSZ>", "unix_ms": <int>, "pid": <int>, "stage": <str>, "status": <str>,
  "elapsed_ms": <int>, "details": <object>}`.
- `status` is `started`, `ok`, `error`, or a stage-specific word (for example `closed`).
- Stages include `device_selection` (details `devices`, `count`), `request` (CLI: `udid`, `command`, then `outcome`,
  `error`), `daemon.command` (daemon: `udid`, `command`, `error`), `connection`/`closed` (`udid`, `reason`),
  `discovery`, and timed connection steps (`usbmuxd.connect` and the steps in `device-protocol.md`) whose details are
  `{"context": …, "error"?: …}`.
- A file that reaches 512 KiB is renamed to `<pid>.previous.jsonl` (replacing an older one) before the next write.
- After each write, only the 32 most recently modified `.jsonl` files in `events/` are kept; older ones are deleted
  (never the file just written).
- Any failure to write an event is ignored: events never turn a command into a failure.

## Acceptance tests

1. No config file → `[daemon] idle_exit_secs` behaves as 1800, `[script] timeout_secs` as 300, `memory_mb` as 64,
   `input_idle_secs` as 120, `record_max_secs` as 1800, guard on.
2. `udid = "X"\n[daemon]\ninput_idle_secs = 0\n` → udid X, input_idle_secs 0, every other key default.
3. `[dnd]\nfocus = "업무"\n` → `dnd on` uses the Focus named 업무.
4. `[safety]\nonly_apps = ["com.apple.Preferences"]\ndnd = false\n` → accepted, no effect.
5. `[guard]\nenabled = false\n` → guard off; any file without that line → guard on.
6. `udid = 5` with no `--udid`/`IFA_UDID` → `ifa read` fails `config_invalid`, message starts with the config path;
   with `--udid X` the CLI passes selection and the daemon fails to start → `daemon_unreachable`.
7. `IFA_STATE_DIR=/tmp/s IFA_CONFIG_DIR=/tmp/c` → socket `/tmp/s/<key>.sock`, events under `/tmp/s/events/`,
   config read from `/tmp/c/config.toml`, scripts from `/tmp/c/scripts/`.
8. On macOS a fresh state dir is created 0700; `<key>.log`, `<udid>.addr`, `<udid>.dnd.json` and events files are 0600.
9. `ifa connect --ip 192.0.2.2` whose probe reports another UDID leaves `<udid>.addr` holding the old address and no
   `.tmp` file behind; a `<udid>.addr` that is a directory → `connection_save_failed`, directory content untouched.
10. Writing 600 KiB of events in one process → `<pid>.jsonl` plus `<pid>.previous.jsonl`; with 40 old `.jsonl` files
    present, after one write 32 remain and the current one is among them.
11. A read-only `events/` folder → commands still succeed.
12. `IFA_DEBUG` unset in the daemon → `debug_drop_tunnel` is an unknown command.
13. `IFA_LANG=ko` → hints Korean; `IFA_LANG=en-US` on a Korean Mac → English.
14. `IFA_TODAY=2026-01-31` → batch date substitution uses 2026-01-31.
15. REAL-PHONE: `IFA_PREFER=wifi` with USB and Wi-Fi both available → `ifa debug status` shows a Wi-Fi connection.
16. REAL-PHONE: `IFA_PCAP=<dir>` → a `<udid>-tunnel-*.pcap` file that Wireshark opens.
17. `[[rules]]\napp = ""\n` or `[[rules]]\napp = "x"\ncolor = 1\n` → config error naming the path; `[[rules]]\napp = "x"\ndeny = [{ label_regex = "(" }]\n` → the daemon does not start, and `ifa doctor` reports a failing `app_rules` check naming the file and `rules[0].deny[0]` without starting it.
