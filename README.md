# IFA — iPhone for Agents

Drive a real iPhone from an AI agent over USB or Wi-Fi — without XCUITest, WebDriverAgent, or Xcode signing.

One Rust binary (`ifa`) exposes a JSON CLI, an on-demand per-phone daemon, and a 22-tool stdio MCP server.

```bash
$ ./target/release/ifa tap "송금"
# exit 1 — nothing sent to the phone (example envelope; see spec/guard.md)
{
  "ok": false,
  "outcome": "not_sent",
  "error": {
    "code": "guarded_action",
    "message": "ifa does not press this: money action `송금`",
    "hint": "A person presses buttons that spend money. Leave the screen as it is and hand over to the user. Only the user can turn this off, with [guard] enabled = false in config.toml."
  },
  "elapsed_ms": 42,
  "element": { "id": "b1", "role": "button", "label": "송금" }
}
```

## Why IFA Exists

1. **A money guard on by default across every input path.** Reading a banking app stays open (`Payment history` and `결제 내역` pass); pressing pay (`Pay ₩30,000`, `Buy now`, `송금`) is refused before anything leaves the Mac. Double taps are refused in **any** app (`spec/guard.md` §1.1); inside finance apps, IFA also blocks typing, confirmations, numeric keypads, unnamed controls, sliders, and sideways drags.
   - **Boundary:** No CLI flag, script call, or MCP argument turns the guard off, and `tests/input_gate.rs` enforces that raw phone input cannot bypass `Session`'s gate in code. IFA is **not** an OS sandbox: an agent with host shell access can edit `config.toml` or set `IFA_CONFIG_DIR` and restart the daemon with `ifa stop`, so restrict host shell access separately. See [Configure the Safety Guard](docs/how-to/configure-safety-guard.md) and [`spec/guard.md`](spec/guard.md).
2. **Survives Wi-Fi stalls without blind double-taps.** Exit code `2` (`unknown`) tells the agent to inspect the screen with `ifa read` instead of tapping twice. Stock `jktcp 0.1.8` dropped Wi-Fi tunnels after ~12.6 s (5 retransmissions), so IFA vendors a patched `jktcp` (14 retransmissions, 6.4 s RTO cap) that keeps an open tunnel alive through a 60-second stall.

## Limits

- **Real iPhone + Mac required:** needs a Mac with a physical iPhone (Developer Mode enabled; USB for initial `ifa setup`, USB or Wi-Fi afterward). Not for headless iOS Simulators or Linux-only CI.
- **Not a host sandbox:** guard rules bind CLI, script, batch, and MCP calls; they do not stop an agent that already has write access to the host filesystem or environment variables.

## Quick Start

Build the release binary (Rust edition 2024):

```bash
cargo build --release
```

Connect your unlocked iPhone over USB, run setup once, and read the screen:

```bash
./target/release/ifa setup
./target/release/ifa doctor --human
./target/release/ifa read --human
```

Register the MCP server with Claude Code (from the repo root) or point any stdio MCP client at `target/release/ifa mcp`:

```bash
claude mcp add ifa -- "$(pwd)/target/release/ifa" mcp
```

For selectors, taps, screenshots, and Wi-Fi pairing, follow [Getting Started with IFA](docs/tutorials/getting-started.md).

---

## Reference (for Agents & Maintainers)

### Architecture

```mermaid
flowchart LR
    CLI["CLI (ifa command)"] --> DAEMON["Resident Daemon (1 per UDID)"]
    MCP["MCP Server (ifa mcp)"] --> DAEMON
    DAEMON --> GATE["Input Gate & Money Guard"]
    GATE --> TUNNEL["CoreDevice Tunnel (idevice + jktcp)"]
    TUNNEL --> IPHONE["Real iPhone (USB or Wi-Fi)"]
```

### Key Capabilities

| Area | What IFA Does |
|---|---|
| **Read & Search** | Reads the live accessibility tree (`read`, `find`) with roles, labels, values, identifiers, and frames. |
| **Touch & Input** | Sends taps, long presses, swipes, drags, two-finger pinches/rotations, scrolls, clipboard-based Unicode typing, hardware keys, and buttons. |
| **Apps & System** | Lists and launches apps with arguments/env (`apps`, `launch`), toggles Do Not Disturb (`dnd`), and captures live `syslog`. |
| **Media** | Captures private (`0600`) PNG `screenshot` files and never-overwrite HEVC-to-MP4 screen recordings (`record`), and shows the screen live in a local browser page (`ifa view`, 127.0.0.1 only). |
| **Automation** | Runs sandboxed QuickJS scripts (`script`, `run`, `scripts`) and JSON step batches (`batch`) inside the daemon. |
| **Multi-Phone** | Runs one daemon per UDID; CLI `--udid` and MCP `udid` calls to different iPhones execute in parallel while per-phone calls stay ordered. |
| **Optional App API** | [`app-api/`](app-api/README.md) adds zero-dependency Node REST/MCP endpoints over QuickJS recipes (Coupang read-only, Toss read-only, KakaoTalk read + 2-step confirmed send), Apple Vision / Korean PaddleOCR Set-of-Mark (`--som`), and a multi-iPhone fleet manager. |

### Exit Codes & Outcome Safety

Every CLI subcommand prints one JSON object (`--human` prints plain text) carrying `ok` and `outcome`, except `ifa mcp` (which speaks MCP JSON-RPC over stdio) and CLI flag parse errors (which exit `2` with empty stdout).

| Code | Outcome | Meaning |
|---|---|---|
| `0` | `done` | Succeeded. |
| `1` | `not_sent` | Failed before anything reached the phone (safe to retry). Also returned if `scroll --until` finishes without a match. |
| `2` | `unknown` | Input may have reached the phone; inspect with `ifa read` before retrying. Also returned on CLI flag parse errors (empty stdout). |

### Documentation Map

IFA documentation follows [Diátaxis](https://diataxis.fr/):

| Quadrant | What You Will Find | Links |
|---|---|---|
| **Tutorials** | Step-by-step walkthrough from build to first tap and screenshot | [Getting Started with IFA](docs/tutorials/getting-started.md) |
| **How-to Guides** | Focused recipes for MCP, scripts, guard rules, and App API | [Connect MCP Agents](docs/how-to/connect-mcp-agents.md) · [Write Automation Scripts](docs/how-to/write-automation-scripts.md) · [Configure the Safety Guard](docs/how-to/configure-safety-guard.md) · [App API, SoM & Fleet](app-api/README.md) |
| **Reference** | CLI commands, 22 MCP tools, env vars, config, and specs | [Reference Index](docs/reference/index.md) · [Behavior Specs](spec/README.md) · [Real-Phone Checks](REAL-PHONE.md) |
| **Explanation** | Architecture layers, safety gate, daemon IPC, and tunnel patch | [Architecture & Design](docs/explanation/architecture.md) |
| **For AI Agents** | Machine-readable doc index and single-file context bundle | [`llms.txt`](llms.txt) · [`llms-full.txt`](llms-full.txt) |

Full index: [`docs/README.md`](docs/README.md).

### Repository Layout

- `app-api/` — Optional Node App API, QuickJS recipes, `--som` OCR sidecar, and fleet manager ([`app-api/README.md`](app-api/README.md)).
- `docs/` — Diátaxis tutorials, how-to guides, reference index, and architecture explanations.
- `spec/` — Authoritative behavior specs, wire contracts, and acceptance fixtures ([`spec/README.md`](spec/README.md)).
- `src/` — Rust implementation: CLI, daemon, MCP server, accessibility reader, HID input, QuickJS scripting, media, syslog, and money guard.
- `tests/` — Integration and structural layer tests (`tests/input_gate.rs`); real-phone checks are `#[ignore]`d ([`REAL-PHONE.md`](REAL-PHONE.md)).
- `vendor/jktcp/` — Vendored `jktcp 0.1.8` with the 60-second stall patch.
- `llms.txt` / `llms-full.txt` — Agent-ready documentation index and bundle.

## Origins & License

IFA is an idea fork of [iphone-cli](https://github.com/HyunSeob/iphone-cli) by HyunSeob (MIT), which pioneered driving a real iPhone through its accessibility tree without XCUITest, WebDriverAgent, or Xcode signing. IFA is a separate rewrite built from its own behavior spec (`spec/`); select diagnostic wording is retained for compatibility and credited in [`LICENSE`](LICENSE).

IFA also builds on [idevice](https://github.com/jkcoxson/idevice) and [jktcp](https://github.com/jkcoxson/jktcp) by Jackson Coxson (MIT).

Licensed under the MIT License — see [`LICENSE`](LICENSE).
