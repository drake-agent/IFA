# IFA — iPhone for Agents

IFA lets an agent read and operate a real iPhone over USB or Wi-Fi: it reads the screen's accessibility tree,
taps, swipes, types, presses keys and buttons, launches apps, takes screenshots, records the screen to MP4, shows
the screen live in a browser (`ifa view`), captures the system log, and runs JavaScript scripts or JSON batches of
steps.

The command is `ifa`. It comes as one binary with three faces:

- a CLI (`ifa <command>`), one JSON object per call;
- a resident daemon that keeps the phone connection open between calls (started on demand, exits when idle);
- an MCP server on stdio (`ifa mcp`).

## Build

```bash
cargo build --release
```

The binary is `target/release/ifa`. Run `ifa setup` once with the phone plugged in, then `ifa doctor` to check that
everything the other commands need is ready (pairing, Developer Mode, developer disk image, screen reading, touch
input).

## Exit codes

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | failed, nothing reached the phone (safe to retry) |
| 2 | outcome unknown: input may have reached the phone; read the screen before retrying |

## Money guard

Taps, typing, submits and launches pass one input gate that refuses actions which move money (send, pay, buy,
transfer and the like) and typing into finance apps. See `spec/guard.md`.

## Use from an agent (MCP)

`ifa mcp` serves the same commands as MCP tools over stdio. For example, with Claude Code:

```bash
claude mcp add ifa -- /path/to/ifa mcp
```

Any other MCP client can run `/path/to/ifa mcp` as a stdio server. The tools and their schemas are in `spec/mcp.md`.

## Several phones

One agent session can drive several iPhones at once. Each phone gets its own daemon. On the CLI, pick the phone with
`--udid` on each call. In MCP, `ifa_devices` lists the phones and every phone tool takes an optional `udid`; calls to
different phones run at the same time, while calls to one phone keep their order. Without `udid` a call uses the
server's default phone (`ifa mcp --udid <UDID>`, `IFA_UDID`, config `udid`, or the only phone connected). With several
phones and no default, a call without `udid` fails with `multiple_devices` and nothing is sent. A script or batch runs
on one phone. See `spec/mcp.md` ("Several phones").

## Layout

- `src/` — the code: CLI, daemon, MCP server, accessibility reading, input, scripting, media and the money guard.
- `tests/` — integration tests; checks that need a real iPhone are `#[ignore]`d (see `REAL-PHONE.md`).
- `spec/` — the behavior spec: commands, wire contracts, messages and acceptance tests, one file per area
  (start with `spec/README.md`).
- `vendor/` — vendored dependencies (`jktcp`, the userspace TCP stack).
- `REAL-PHONE.md` — checks that need a real iPhone plugged in.

## Origins

IFA is an idea fork of [iphone-cli](https://github.com/HyunSeob/iphone-cli) by HyunSeob (MIT): the idea of driving
a real iPhone from an agent through its accessibility tree, with no XCUITest, WebDriverAgent or Xcode signing, comes
from that project. IFA is a separate rewrite from its own behavior spec (`spec/`); the only text kept from
iphone-cli is some diagnostic wording, retained for compatibility and credited in `LICENSE`.

IFA also builds on [idevice](https://github.com/jkcoxson/idevice) and [jktcp](https://github.com/jkcoxson/jktcp) by
Jackson Coxson (MIT); `jktcp` is vendored in `vendor/jktcp` with a longer retransmit give-up.

## License

MIT, see `LICENSE`.
