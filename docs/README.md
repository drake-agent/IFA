# IFA Documentation

IFA lets AI agents and developers read and operate a real iPhone over USB or Wi-Fi without XCUITest, WebDriverAgent, or Xcode signing.

This documentation follows the [Diátaxis](https://diataxis.fr/) framework. Pick the quadrant that matches your goal.

| Quadrant | Purpose | Start Here |
|---|---|---|
| **Tutorials** | Learn by doing from zero to a working result | [Getting Started with IFA](tutorials/getting-started.md) |
| **How-to Guides** | Solve a specific task step by step | [Connect MCP Agents](how-to/connect-mcp-agents.md) · [Write Automation Scripts](how-to/write-automation-scripts.md) · [Configure the Safety Guard](how-to/configure-safety-guard.md) · [App API, SoM & Fleet](../app-api/README.md) |
| **Reference** | Look up commands, tools, flags, env vars, and specs | [CLI, MCP, Config & Spec Index](reference/index.md) |
| **Explanation** | Understand architecture, protocols, and safety design | [Architecture & Design](explanation/architecture.md) |

## For AI Agents

Machine-readable entry points live at the repository root:

- [`llms.txt`](../llms.txt) — Compact index of IFA documentation in `llmstxt.org` format.
- [`llms-full.txt`](../llms-full.txt) — Self-contained bundle of `README.md` and the core `docs/` guides for single-context loading.

## Canonical Behavior Specifications

IFA is built against plain behavior specs and acceptance data under [`spec/`](../spec/README.md). Each spec defines exact wire contracts, error codes, and acceptance tests:

- [CLI surface](../spec/cli.md) — Subcommands, flags, JSON envelope, exit codes, and `--human` formatting.
- [MCP server](../spec/mcp.md) — JSON-RPC 2.0 stdio transport, 22 tools, and multi-phone queuing.
- [Resident daemon & IPC](../spec/daemon.md) — Socket/pipe transport, build-stamp replacement, time budgets, and idle exit.
- [Configuration & environment](../spec/config-env.md) — `config.toml` keys, `IFA_*` variables, state files, and event logs.
- [Scripts, batches & actions](../spec/scripting.md) — QuickJS globals, JSON batch steps, selectors, keys, and input semantics.
- [Device protocol](../spec/device-protocol.md) — `usbmuxd` discovery, pairing, DDI mount, CoreDevice tunnel, and vendored `jktcp`.
- [Accessibility reading](../spec/accessibility.md) — `axAuditDaemon` DTX stream, `NSKeyedArchiver` decoding, and two-pass dumps.
- [Media & displays](../spec/media.md) — PNG screenshots, HEVC-to-MP4 recording, rotation, and dual-display phones.
- [Syslog capture](../spec/syslog.md) — Background `os_trace_relay` capture, filters, ring buffer, and JSONL output.
- [Money guard & privacy](../spec/guard.md) — Single input gate, finance-app rules, `0600`/`0700` files, and never-overwrite outputs.
- [Real-phone tests](../REAL-PHONE.md) — `#[ignore]` integration checks that run against physical hardware.
