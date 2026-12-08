# IFA — iPhone for Agents

Drive a real iPhone from an AI agent over USB or Wi-Fi — **no XCUITest, no WebDriverAgent, no Xcode signing.**

One Rust binary (`ifa`) gives an agent a JSON-first CLI (`ifa <command>`), an on-demand per-phone resident daemon, and a 22-tool stdio MCP server (`ifa mcp`) — with an optional zero-dependency Node layer (`app-api/`) for structured app recipes, Set-of-Mark (`--som`) OCR fallback, and multi-iPhone fleet control.

```mermaid
flowchart LR
    CLI["CLI (ifa command)"] --> DAEMON["Resident Daemon (1 per UDID)"]
    MCP["MCP Server (ifa mcp)"] --> DAEMON
    DAEMON --> GATE["Input Gate & Money Guard"]
    GATE --> TUNNEL["CoreDevice Tunnel (idevice + jktcp)"]
    TUNNEL --> IPHONE["Real iPhone (USB or Wi-Fi)"]
```

## Why IFA Exists

Driving a real iPhone from an AI agent breaks in three places: Xcode signing ceremony, accidental taps on real money, and blind retries when Wi-Fi stalls. IFA is built around those failures:

1. **Zero Xcode setup.** Plug in once (`ifa setup`), verify with `ifa doctor --human`, and read or operate any screen over USB or Wi-Fi — accessibility tree, touch, swipe, pinch, Unicode typing, screenshots, HEVC-to-MP4 recording, syslog, QuickJS scripts, and JSON batches.
2. **A money guard on by default across every input path.** By default, every tap, drag, key, typed string, submit, script, batch step, and MCP tool passes one daemon-side gate before leaving the Mac — agents cannot skip it from the CLI, scripts, or MCP, and only the human can disable or customize `[guard]` in `config.toml` (see [Configure the Safety Guard](docs/how-to/configure-safety-guard.md) and [`spec/guard.md`](spec/guard.md)). Reading a banking app stays open; pressing pay stays with a human.
   - `Payment history` and `결제 내역` pass. `Pay ₩30,000`, `Buy now`, and `송금` are refused before anything hits the phone.
   - Inside finance apps, IFA blocks typing, confirmations, numeric keypads, unnamed controls, sliders, and sideways drags, and refuses double taps outright.
3. **Honest Wi-Fi failure semantics.** Exit code `2` (`unknown`) tells the agent *"input may have reached the phone — inspect with `ifa read` before retrying"* instead of tapping twice. Because stock `jktcp 0.1.8` dropped Wi-Fi tunnels after ~12.6 s (5 retransmissions), IFA vendors a patched `jktcp` (14 retransmissions, 6.4 s RTO cap) that survives a 60-second stall.
4. **Structured App API and OCR fallback when needed.** [`app-api/`](app-api/README.md) adds zero-dependency Node REST and MCP endpoints over QuickJS recipes for Coupang (read-only), Toss (read-only), and KakaoTalk (read + 2-step confirmed send), plus Apple Vision / Korean PaddleOCR Set-of-Mark (`--som`) and a multi-iPhone fleet manager.

## 30-Second Start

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

For full walkthrough steps (selectors, taps, screenshots, and Wi-Fi setup), follow [Getting Started with IFA](docs/tutorials/getting-started.md).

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
