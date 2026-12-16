# ifa — behavior spec

`ifa` is a CLI, a resident daemon and an MCP server that let an agent read and operate a real iPhone (accessibility
tree, touch, keys, screenshots, screen recording, syslog, JS scripts and batches). This folder is the plain behavior
spec: what each command, daemon request, tool and file does today.

## Files

| File | What it fixes |
|---|---|
| `cli.md` | Every command, flag, output shape and exit code |
| `daemon.md` | The resident process, IPC wire contract, per-command budgets, idle exit, connection loss |
| `config-env.md` | Config TOML keys, `IFA_*` and other env vars, on-disk paths |
| `mcp.md` | The MCP server: transport and every tool with its schema and result |
| `scripting.md` | JS script globals, batch step kinds, selectors, keys, how actions land on the screen |
| `device-protocol.md` | Discovery, pairing, DDI, tunnel, iOS services, input session, measured quirks |
| `accessibility.md` | Reading and decoding the accessibility tree; output form |
| `media.md` | Screenshot, HEVC recording to MP4, displays, rotation, iPhone Duo |
| `view.md` | `ifa view`: the screen live in a browser on 127.0.0.1 |
| `syslog.md` | Syslog capture |
| `guard.md` | The money guard, private files, never-overwrite outputs |
| `acceptance-data/` | Data the build must reproduce or decode (see below) |

Every file ends with `## Acceptance tests`. `REAL-PHONE:` marks a point only a run against a real iPhone can settle.

## Contract

These are fixed; callers depend on them:
- command, subcommand and flag names, their types and defaults; JSON keys; exit codes;
- MCP tool names and input schemas (`acceptance-data/mcp_tools_schema.json`);
- JS global names and their arguments; batch step kind names (`acceptance-data/step_kinds.txt`);
- per-command time budgets (`acceptance-data/daemon_budget.txt`);
- config keys, env var names, file locations;
- error messages the spec marks "exact".

Not part of the contract: help text, MCP tool descriptions, all other prose and error wording.

## Structure

One-way layers: CLI and MCP front ends → one command registry → one input gate (the money guard sits here; every
touch, key, type and button from the CLI, MCP, batches and scripts passes it) → device session → transport.

The command registry is the single source for command names, budgets, the MCP tool list, batch step kinds and script
globals. Adding a command in one place adds it everywhere it belongs.

## Dependencies

| Crate | Use |
|---|---|
| `idevice = "=0.1.68"` | usbmuxd, lockdown, pairing, `core_device_proxy` tunnel, RSD, XPC, CoreDevice, DVT, DDI mount, display stream, syslog relay, heartbeat |
| `jktcp = "0.1.8"` | The userspace TCP stack over the tunnel, vendored in `vendor/jktcp` (see below) |
| `rquickjs` | JS scripts |
| `shiguredo_mp4` | MP4 muxing |
| `tokio`, `clap`, `serde`, `serde_json`, `plist`, `toml`, `regex`, `unicode-normalization`, `uuid`, `sha2`, `anyhow`, `tracing` | as usual |

### Why `jktcp` is vendored

`idevice` depends on `jktcp` behind its `tunnel_tcp_stack` feature. Stock `jktcp` 0.1.8 gives a connection up after 5
retransmissions from a 200 ms first timeout (about 12.6 s without an acknowledgement). Over Wi-Fi the phone's link can
stall longer than that, and the accessibility connection then died ("timed out after 5 retransmissions").

`vendor/jktcp` is `jktcp` 0.1.8 with only the retransmission schedule changed, wired in through `[patch.crates-io]`:
14 retransmissions, RTO capped at 6.4 s (`device-protocol.md` §1.1). Acceptance: an open tunnel connection survives a
60 s stall with no acknowledgements.

## Acceptance data

- `acceptance-data/mcp_tools_schema.json` — the 21 MCP tools: names and input schemas, descriptions removed.
- `acceptance-data/step_kinds.txt` — batch step kind names, in order.
- `acceptance-data/daemon_budget.txt` — command name → time budget, including the default for an unknown name.
- `acceptance-data/calculator-initial.bin`, `calculator-additional.bin` — synthetic initial and additional replies
  for the calculator practice screen in `accessibility.md`. Regenerate them with `python3 tests/fixtures/make_calculator.py`.
