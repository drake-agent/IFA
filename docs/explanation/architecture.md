# Architecture & Design

IFA compiles into one Rust binary (`ifa`) with three faces: a JSON CLI, a per-phone resident daemon, and a stdio MCP server. It drives a real iPhone through Apple's own CoreDevice, RemoteXPC, and DTX services without XCUITest, WebDriverAgent, or Xcode signing.

## 1. System Overview

Every front end routes phone work through a single command registry, one per-phone daemon, and one input gate before any packet reaches the iPhone.

```mermaid
flowchart TD
    CLI["CLI (ifa subcommand)"] --> IPC["IPC Socket or Named Pipe"]
    MCP["MCP Server (ifa mcp stdio)"] --> LANES["Per-Phone FIFO Lanes"]
    LANES --> IPC
    IPC --> DAEMON["Resident Daemon (1 per UDID)"]
    DAEMON --> REG["Single Command Registry"]
    REG --> HANDLERS["Action, Script and Batch Handlers"]
    HANDLERS --> GATE["Input Gate & Money Guard"]
    GATE --> SESSION["Device Session (Tunnel + jktcp)"]
    SESSION --> IPHONE["Real iPhone (CoreDevice, DTX, HID)"]
```

### Why one command registry

[`src/registry.rs`](../../src/registry.rs) is the single source of truth for command names, daemon time budgets, strict argument lists, MCP tool eligibility, QuickJS globals, input accounting, and front-app checks. Structural tests in [`tests/layers.rs`](../../tests/layers.rs) enforce that no secondary hand-written command table drifts out of sync.

### Strict one-way module layers

[`tests/layers.rs`](../../tests/layers.rs) also enforces a strict 10-layer dependency DAG across `src/` (top modules may only depend on lower layers, with zero cycles):

1. **surfaces** — `main`, `cli`, `client`, `daemon`, `mcp`, `script`, `batch`, `human`, `viewer`
2. **commands** — `registry`
3. **handlers** — `actions`, `typing`, `dnd`, `listread`, `doctor`, `ready`, `diagnose`, `devices`, `connect`, `scripts`
4. **context** — `ctx`
5. **streams** — `syslog`, `record`, `view`
6. **device** — `device`, `video`, `ddi`
7. **reading** — `ax`, `selector`, `geometry`, `guard`, `rules`, `keys`
8. **model** — `model`
9. **transport** — `usbmux`, `route`, `addr`, `wireless`
10. **base** — `build`, `reply`, `codes`, `config`, `env`, `log`, `paths`, `i18n`, `events`, `clock`

## 2. Request & Safety-Gate Flow

Every touch, key, typed string, and submit passes through `Session::check` and `Session::press` in [`src/device/gate.rs`](../../src/device/gate.rs). The underlying phone transport link is private to `device::session`, so no handler, script, batch, or MCP tool can bypass the money guard.

```mermaid
sequenceDiagram
    participant C as Client (CLI or MCP)
    participant D as Per-Phone Daemon
    participant G as Input Gate & Guard
    participant S as Device Session
    participant P as Real iPhone

    C->>D: JSON request line (with build stamp)
    D->>D: Verify build stamp & acquire phone lock
    D->>G: Check intent (gesture, typing, or submit)
    G->>S: Read accessibility tree (if stale or multi-display)
    S->>P: DTX clientNeedsAccessibility:
    P-->>S: Two-pass NSKeyedArchiver tree dump
    S-->>G: Screen & front app
    alt Guard refuses action
        G-->>D: guarded_action (outcome: not_sent)
        D-->>C: JSON error envelope (exit 1)
    else Guard allows action
        G->>S: Send HID touch / key / pasteboard op
        S->>P: CoreDevice XPC / HID report
        P-->>S: Settled screen reading
        S-->>D: Result with screen_changed
        D-->>C: JSON result envelope (exit 0)
    end
```

### Why readings expire immediately after input

The moment any gesture, button press, or app launch passes the gate, IFA invalidates prior cached readings. The next guarded action must judge the screen that the previous input produced, preventing a tap from being validated against a stale screenshot or tree.

## 3. Resident Daemon & Connection Lifecycle

Opening a CoreDevice tunnel, mounting the Developer Disk Image (DDI), and subscribing to the accessibility service take several seconds. The resident daemon keeps those links warm across CLI and MCP calls.

- **One daemon per UDID:** macOS binds `<state dir>/<key>.sock` (`0600`, `<key>` = the lower-case UDID); Windows creates named pipe `\\.\pipe\ifa-<key>` (first-instance only, remote clients rejected).
- **Auto-start and build-stamp replacement:** Clients spawn `ifa daemon --udid <udid>` detached on demand. Every request carries `<crate version>-<exe bytes>-<mtime>`. On mismatch, the daemon returns `daemon_outdated` (`not_sent`) before doing work, and the client transparently stops it and starts the new binary.
- **Fair serial lock per phone:** Commands to the same phone execute one at a time in arrival order (`ping` bypasses the lock). Background `syslog` captures and MP4 `record` sessions run in separate tasks without blocking interactive commands.
- **Idle cleanup:** Every 5 seconds (when no command holds the lock), the daemon closes idle touch sessions (`input_idle_secs`, default `120 s`), checks active recordings, and exits cleanly after `max(idle_exit_secs, 30)` seconds (default `1800 s`, paused while a recording is active).

```mermaid
stateDiagram-v2
    [*] --> Stopped
    Stopped --> Starting : Client spawns daemon
    Starting --> Idle : Endpoint bound & config loaded
    Idle --> Running : Request acquires lock
    Running --> Idle : Reply sent
    Running --> Resetting : Command exceeds budget or tunnel drops
    Resetting --> Idle : Tunnel & streams torn down
    Idle --> Stopped : Idle timeout or shutdown
```

## 4. Device Protocol & Vendored `jktcp`

IFA talks to an iPhone using `idevice` (`=0.1.68`) without requiring root privileges or a system `utun` network interface:

1. **Discovery & Pairing:** Reads devices and pairing records from `usbmuxd` (preserving IPv6 interface scope IDs) or connects directly to a verified Wi-Fi IP saved by `ifa connect` (`<udid>.addr`).
2. **Tunnel & Userspace TCP:** Opens a `core_device_proxy` tunnel over Lockdown and runs a userspace TCP/IP stack (`jktcp`) inside the daemon process.
3. **RSD Service Discovery:** Performs an `RsdHandshake` over the tunnel to resolve dynamic ports for iOS services:
   - `com.apple.accessibility.axAuditDaemon.remoteAXService` (DTX) — Two-pass accessibility tree dumps (`InitialDump` at ~1.1 s, `AdditionalData` ~0.5 s later) and fast single-attribute queries.
   - `com.apple.coredevice.appservice` (XPC) — App listing, process listing, and launching with arguments/environment.
   - `com.apple.coredevice.pasteboardservice` (XPC) — Unicode-safe clipboard typing with save/restore of user clipboard contents.
   - `com.apple.coredevice.screencaptureservice` (XPC) — PNG screenshots with multi-display support (including iPhone Duo orientation checks).
   - Universal/Indigo HID & DisplayStream — Single-touch, drag, two-finger pinch/rotate, temporary hardware keyboard, hardware buttons, and HEVC RTP video muxed to MP4 via `shiguredo_mp4`.
   - `com.apple.os_trace_relay.shim.remote` — Live syslog streaming with explicit TCP RST on stop so the next capture never stalls for 30 s.

### Why `vendor/jktcp` is patched

Stock `jktcp 0.1.8` abandons a TCP connection after 5 retransmissions (~12.6 s without an ACK). Over Wi-Fi, an iPhone radio can pause longer than that and drop the accessibility stream. [`vendor/jktcp`](../../vendor/jktcp) adjusts the retransmission schedule (14 retries, 6.4 s RTO cap) so open tunnel connections survive a 60-second link stall without dropping.

## 5. Outcome Safety Model (`done`, `not_sent`, `unknown`)

IFA separates *command success* (`ok`) from *whether input may have reached the phone* (`outcome`):

- **`done`**: Execution completed cleanly (or a `scroll --until` scrolled without ending on one matching element).
- **`not_sent`** (exit `1`): Nothing reached the phone; safe to retry. Validation, phone selection, selector lookup, or the money guard failed before any input.
- **`unknown`** (exit `2`): Input may have reached the phone; read the screen before trying again. Examples: the daemon connection closed mid-call, the command exceeded its time budget, or a batch, script or `type --submit` failed after some input went out.

`Session` (`src/device/session.rs`) counts every input that leaves, and `registry::on_phone` settles each command's outcome on that count, so no command can answer `not_sent` after it sent input.

**No automatic replay:** Once a request is written to the daemon or an input leaves for the iPhone, IFA never resends it automatically. The only automatic retry is `daemon_outdated`, which the daemon guarantees happens before any work runs.

## 6. Multi-Phone Execution Model

Because every daemon serves a single UDID, multi-phone operation is isolated by design:

- Separate CLI calls with distinct `--udid` flags connect to separate daemons and run concurrently.
- A single `ifa mcp` server maintains one FIFO lane per UDID (case-insensitive). Calls to Phone A and Phone B run in parallel, while calls to Phone A stay strictly ordered and wait for each reply to flush to stdout before dispatching the next.
- Guard state, recordings, syslog buffers, and DND restore state remain strictly per-phone.

## Further Reading

- [`spec/README.md`](../../spec/README.md) — Contract boundaries and acceptance data
- [`spec/daemon.md`](../../spec/daemon.md) — Wire framing, time budgets, and stuck-daemon kill rules
- [`spec/device-protocol.md`](../../spec/device-protocol.md) — Discovery, pairing, DDI fetch, and measured iOS quirks
- [`spec/guard.md`](../../spec/guard.md) — Complete money guard specification
