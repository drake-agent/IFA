# Getting Started with IFA

In this tutorial, you build `ifa`, pair a real iPhone, inspect its screen, tap an element, and capture a screenshot.

## Prerequisites

- macOS, Linux, or Windows with Rust (`cargo` 1.85+ for Rust edition 2024).
- A physical iPhone with a USB cable.
- The iPhone unlocked and trusted on this computer.

## 1. Build the `ifa` binary

Compile a release build from the repository root:

```bash
cargo build --release
```

Verify the binary prints its version and exits with code `0`:

```bash
./target/release/ifa --version
```

Add `target/release` to your `PATH`, or copy `target/release/ifa` into a directory on your `PATH`. The examples below assume `ifa` is on your `PATH`.

## 2. Check connected iPhones

Plug your iPhone into the computer by USB and unlock it.

List detected devices without starting a background daemon:

```bash
ifa devices --human
```

You see one line per iPhone showing its UDID, connection type (`usb` or `wifi`), iOS version, model, and state (`ready`, `not paired`, or `unreachable`).

## 3. Run guided first-time setup

Run the interactive setup wizard:

```bash
ifa setup
```

`ifa setup` checks pairing, Developer Mode, Developer Disk Image (DDI) mount, accessibility reading, and touch input.

- If a check fails, follow the printed `→` action on your iPhone and press `Enter` to re-check.
- If you also want to use Wi-Fi later, pass `--fix-wifi` while the iPhone is plugged in by USB:

```bash
ifa setup --fix-wifi
```

When every required check passes, `ifa setup` prints `ready` and exits with code `0`.

You can re-run the readiness checks at any time without the interactive loop:

```bash
ifa doctor --human
```

> [!TIP]
> To skip the diagnostic scroll inside Settings, run `ifa doctor --no-touch-test --human`.

## 4. Read the screen's accessibility tree

Open any safe screen on your iPhone, such as Settings.

Read the visible accessibility tree in human-readable text:

```bash
ifa read --human
```

The first call starts a resident background daemon for your iPhone and opens the CoreDevice tunnel. Later calls reuse that daemon and respond faster.

By default, every command prints one JSON object to stdout (pretty-printed on a terminal, compact when piped):

```bash
ifa read --app
```

Useful read flags:

| Flag | Effect |
|---|---|
| `--app` | Return elements from the front app only. |
| `--all` | Include off-screen elements. |
| `--full` | Wait for accessibility identifiers (about 0.6 s slower). |
| `--max-age <MS>` | Reuse a cached reading up to `<MS>` milliseconds old. |

## 5. Find and tap an element

Search for a specific label before tapping it:

```bash
ifa find "General" --human
```

`ifa find` returns every match without failing on ambiguity. Use `role=`, `within=`, or `index=` to narrow down duplicate labels.

Tap an element by selector:

```bash
ifa tap "General" --human
```

`ifa tap` locates the element, passes the coordinates through the [money guard](../how-to/configure-safety-guard.md), sends the touch, and waits for the screen to settle.

Check the output fields:

- `screen_changed`: tells you whether the accessibility tree changed after the tap.
- `ok`: `true` on success.
- `outcome`: `"done"`, `"not_sent"` (nothing reached the phone; safe to retry), or `"unknown"` (input may have reached the phone; read the screen before trying again).

## 6. Capture a screenshot

Save a PNG screenshot of the current iPhone display:

```bash
ifa screenshot -o screen.png --human
```

If you omit `-o`, `ifa` writes `ifa-screenshot-<YYYYMMDDTHHMMSSZ>.png` in your current working directory. On macOS, screenshots are created with mode `0600` (readable by your user only).

## 7. Connect over Wi-Fi (optional)

If your USB-paired iPhone does not appear in automatic Wi-Fi discovery, save its IP address explicitly:

```bash
ifa --udid <UDID> connect --ip 192.0.2.10 --human
```

`ifa connect` verifies the paired lockdown session and UDID, saves the address to the state directory, and stops any running daemon so the next command connects cleanly. For link-local IPv6 addresses, append the numeric interface index (for example `fe80::1%12`).

To prefer Wi-Fi when both USB and Wi-Fi routes exist, set `IFA_PREFER=wifi` before starting the daemon.

## 8. Stop the daemon when finished

The daemon exits on its own after 1800 seconds (30 minutes) of inactivity. To stop it immediately:

```bash
ifa stop --human
```

## Next Steps

- Connect an AI coding agent over MCP: [Connect MCP Agents](../how-to/connect-mcp-agents.md)
- Run multi-step automations in one call: [Write Automation Scripts](../how-to/write-automation-scripts.md)
- Customize or inspect safety rules: [Configure the Safety Guard](../how-to/configure-safety-guard.md)
- Look up every command and flag: [Reference Index](../reference/index.md)
