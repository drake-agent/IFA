# IFA — iPhone for Agents

IFA lets AI agents and developers read and operate a real iPhone over USB or Wi-Fi without XCUITest, WebDriverAgent, or Xcode signing.

One `ifa` binary provides three faces: a JSON CLI (`ifa <command>`), a per-phone resident daemon (auto-started on demand), and an MCP server over stdio (`ifa mcp`).

```mermaid
flowchart LR
    CLI["CLI (ifa command)"] --> DAEMON["Resident Daemon (1 per UDID)"]
    MCP["MCP Server (ifa mcp)"] --> DAEMON
    DAEMON --> GATE["Input Gate & Money Guard"]
    GATE --> TUNNEL["CoreDevice Tunnel (idevice + jktcp)"]
    TUNNEL --> IPHONE["Real iPhone (USB or Wi-Fi)"]
```

## Quick Start

Build the release binary (requires Rust with edition 2024):

```bash
cargo build --release
```

Connect your unlocked iPhone over USB, run guided setup once, and read the screen:

```bash
./target/release/ifa setup
./target/release/ifa doctor --human
./target/release/ifa read --human
```

Connect IFA to Claude Code (or any stdio MCP client):

```bash
claude mcp add ifa -- /path/to/ifa mcp
```

For full walkthrough steps (including selectors, taps, screenshots, and Wi-Fi setup), follow [Getting Started with IFA](docs/tutorials/getting-started.md).

## Documentation Map

IFA documentation is organized using the [Diátaxis](https://diataxis.fr/) framework:

| Quadrant | What You Will Find | Links |
|---|---|---|
| **Tutorials** | Step-by-step walkthrough from build to first tap and screenshot | [Getting Started with IFA](docs/tutorials/getting-started.md) |
| **How-to Guides** | Focused recipes for MCP, automation scripts, guard rules, and App API | [Connect MCP Agents](docs/how-to/connect-mcp-agents.md) · [Write Automation Scripts](docs/how-to/write-automation-scripts.md) · [Configure the Safety Guard](docs/how-to/configure-safety-guard.md) · [App API, SoM & Fleet (`app-api/`)](app-api/README.md) |
| **Reference** | Scannable CLI commands, 22 MCP tools, env vars, config, and specs | [Reference Index](docs/reference/index.md) · [Behavior Specs](spec/README.md) · [Real-Phone Checks](REAL-PHONE.md) |
| **Explanation** | Architecture layers, safety gate, daemon IPC, and vendored `jktcp` | [Architecture & Design](docs/explanation/architecture.md) |
| **For AI Agents** | Machine-readable doc index and single-file context bundle | [`llms.txt`](llms.txt) · [`llms-full.txt`](llms-full.txt) |

Browse the full documentation hub at [`docs/README.md`](docs/README.md).

## Key Capabilities

| Area | What IFA Does |
|---|---|
| **Read & Search** | Reads the live accessibility tree (`read`, `find`) with roles, labels, values, identifiers, and frames. |
| **Touch & Input** | Sends taps, long presses, swipes, drags, two-finger pinches/rotations, scrolls, clipboard-based Unicode typing, hardware keys, and buttons. |
| **Apps & System** | Lists and launches apps with arguments/env (`apps`, `launch`), toggles Do Not Disturb (`dnd`), and captures live `syslog`. |
| **Media** | Captures private (`0600`) PNG `screenshot` files and never-overwrite HEVC-to-MP4 screen recordings (`record`). |
| **Automation** | Runs sandboxed QuickJS scripts (`script`, `run`, `scripts`) and JSON step batches (`batch`) inside the daemon. |
| **Multi-Phone** | Runs one daemon per UDID; CLI `--udid` and MCP `udid` calls to different iPhones execute in parallel while per-phone calls stay ordered. |

## Exit Codes & Outcome Safety

Every command prints one JSON object (`--human` prints plain text) carrying `ok` and `outcome`:

| Code | Outcome | Meaning |
|---|---|---|
| `0` | `done` | Succeeded. |
| `1` | `not_sent` | Failed before anything reached the phone (safe to retry). Also returned if `scroll --until` finishes without a match. |
| `2` | `unknown` | Input may have reached the phone; inspect with `ifa read` before retrying. Also returned on CLI flag parse errors (empty stdout). |

## Money Guard

Every tap, drag, key, typed string, and submit passes one input gate inside the daemon. By default, IFA refuses actions that spend or move money (pay, send, buy, transfer, and Korean equivalents) and blocks confirmations, numeric keypads, unnamed controls, sliders, sideways drags, and typing inside finance apps.

Only the human can disable or customize `[guard]` in `config.toml`. See [Configure the Safety Guard](docs/how-to/configure-safety-guard.md) and [`spec/guard.md`](spec/guard.md).

## Repository Layout

- `app-api/` — Zero-dependency Node REST/MCP App API, Coupang/Toss/KakaoTalk QuickJS recipes, Set-of-Mark (`--som`) OCR sidecar, and Multi-iPhone Fleet manager ([`app-api/README.md`](app-api/README.md)).
- `docs/` — Diátaxis tutorials, how-to guides, reference index, and architecture explanations.
- `spec/` — Authoritative behavior specs, wire contracts, and acceptance fixtures ([`spec/README.md`](spec/README.md)).
- `src/` — Rust implementation: CLI, daemon, MCP server, accessibility reader, HID input, QuickJS scripting, media, syslog, and money guard.
- `tests/` — Integration and structural layer tests; hardware tests are `#[ignore]`d (see [`REAL-PHONE.md`](REAL-PHONE.md)).
- `vendor/jktcp/` — Vendored userspace TCP stack (`jktcp 0.1.8`) patched for 60-second Wi-Fi stall survival.
- `llms.txt` / `llms-full.txt` — Agent-ready documentation index and bundle.

## Origins & License

IFA is an idea fork of [iphone-cli](https://github.com/HyunSeob/iphone-cli) by HyunSeob (MIT), which pioneered driving a real iPhone from an agent through its accessibility tree without XCUITest, WebDriverAgent, or Xcode signing. IFA is a separate rewrite built from its own behavior spec (`spec/`); select diagnostic wording is retained for compatibility and credited in [`LICENSE`](LICENSE).

IFA also builds on [idevice](https://github.com/jkcoxson/idevice) and [jktcp](https://github.com/jkcoxson/jktcp) by Jackson Coxson (MIT).

Licensed under the MIT License — see [`LICENSE`](LICENSE).
