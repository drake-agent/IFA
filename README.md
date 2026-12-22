# IFA — iPhone for Agents

IFA lets you or your AI agent read the screen of a real iPhone and tap on it, from the command line or over MCP.
Use it when you want an agent to work in your own iPhone apps.

IFA works through the phone's accessibility tree, so you do not need Xcode signing, XCUITest or WebDriverAgent.

**You need:**

- a Mac with Rust (IFA uses Rust edition 2024)
- an iPhone with Developer Mode on, and a USB cable for setup

IFA does not work with the iOS Simulator.

> **Warning:** IFA refuses the money actions it recognizes, such as Pay, but it can miss others, and it is not a sandbox. Read [Money guard](#money-guard) before you give an agent access.

## Quick start

1. Build IFA:

   ```bash
   cargo build --release
   ```

2. Unlock your iPhone and connect it with a USB cable. Then run setup. You only need to do this once:

   ```bash
   ./target/release/ifa setup
   ```

3. Check the connection, then read what is on the screen:

   ```bash
   ./target/release/ifa doctor --human
   ./target/release/ifa read --human
   ```

To use Wi-Fi too, run `./target/release/ifa setup --fix-wifi` while the cable is still connected. This turns on the phone's Wi-Fi connection settings. For the next steps, follow [Getting Started](docs/tutorials/getting-started.md).

## Connect an AI agent

To let Claude Code use the phone, run this from the repo root:

```bash
claude mcp add ifa -- "$(pwd)/target/release/ifa" mcp
```

Other MCP clients can start `target/release/ifa mcp` over stdio. See [MCP agents](docs/how-to/connect-mcp-agents.md).

## Money guard

IFA refuses to press controls that it recognizes as spending or moving money, such as Pay, Buy now or 송금. It reads the labels on the screen, so it can miss a payment button whose label does not say what it does.

The guard is on by default, and no IFA command, IFA script or MCP call can turn it off.

Its settings are in the `[guard]` section of `config.toml`. Only you should change them.

> **Warning:** An agent that can run shell commands on your Mac can edit that file or point IFA at another one. Do not give shell access to an agent you do not trust.

For details, see [Configure the Safety Guard](docs/how-to/configure-safety-guard.md) and the [guard spec](spec/guard.md).

## Output and exit codes

Most commands print one JSON object. Add `--human` for plain text. `setup`, `mcp` and `daemon` have their own output.

| Code | Outcome | Meaning |
|---|---|---|
| `0` | `done` | It worked. |
| `1` | `not_sent` | The command failed, and the failing step sent nothing to the phone. If the result has `inputs_sent` above 0 or `text_typed: true`, earlier input did reach the phone: run `ifa read` before you try again. |
| `1` | `done` | `scroll --until` scrolled but did not find its target. |
| `2` | `unknown` | The input may have reached the phone. Run `ifa read` to check the screen before you try again. |

A mistyped command or flag also exits with `2`. The error goes to stderr, and stdout stays empty.

## Documentation

- **Start here:** [Tutorial](docs/tutorials/getting-started.md) and [all docs](docs/README.md)
- **How-to guides:** [MCP agents](docs/how-to/connect-mcp-agents.md), [automation scripts](docs/how-to/write-automation-scripts.md)
- **Details:** [reference](docs/reference/index.md), [architecture](docs/explanation/architecture.md), [specs](spec/README.md), [real-phone checks](REAL-PHONE.md)
- **[App API](app-api/README.md):** optional REST and MCP endpoints for some apps
- **For agents:** [llms.txt](llms.txt) and [llms-full.txt](llms-full.txt)

## Credits and license

IFA is an idea fork of [iphone-cli](https://github.com/HyunSeob/iphone-cli) by HyunSeob (MIT): a separate rewrite, built from its own spec. Some diagnostic wording is kept from iphone-cli and credited in [LICENSE](LICENSE).

IFA uses [idevice](https://github.com/jkcoxson/idevice) and [jktcp](https://github.com/jkcoxson/jktcp) by Jackson Coxson (MIT).

MIT License. See [LICENSE](LICENSE).
