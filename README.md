# IFA — iPhone for Agents

IFA lets you or your AI agent read and tap a real iPhone from the command line or over MCP.
It works through the phone's accessibility tree, so you need no Xcode signing, XCUITest or WebDriverAgent.

It is for people who want an agent to use their own iPhone apps.
You need a Mac with Rust and an iPhone with Developer Mode on. It does not work with the iOS Simulator.

## Quick start

Build IFA (Rust edition 2024):

```bash
cargo build --release
```

Connect your unlocked iPhone with a USB cable. Run setup once, check the connection, and read the screen:

```bash
./target/release/ifa setup
./target/release/ifa doctor --human
./target/release/ifa read --human
```

After setup, IFA can also reach the phone over Wi-Fi.

To let Claude Code use the phone, run this from the repo root:

```bash
claude mcp add ifa -- "$(pwd)/target/release/ifa" mcp
```

Other MCP clients can start `target/release/ifa mcp` over stdio. For the next steps and Wi-Fi pairing, follow [Getting Started](docs/tutorials/getting-started.md).

## Output and exit codes

Each command prints one JSON object. Add `--human` for plain text.

| Code | Outcome | Meaning |
|---|---|---|
| `0` | `done` | It worked. |
| `1` | `not_sent` | Nothing reached the phone. It is safe to try again. |
| `2` | `unknown` | The input may have reached the phone. Run `ifa read` to check the screen before you try again. |

A mistyped command or flag also exits with `2`, but prints nothing.

## Money guard

> **Warning:** IFA refuses to press anything that spends or moves money, such as Pay, Buy now or 송금. It is on by default. No command, script or MCP call can turn it off. Only you should change the `[guard]` section of `config.toml`. IFA is not a sandbox: an agent that can run shell commands on your Mac can edit that file, so do not give an agent shell access you do not trust.

Read [Configure the Safety Guard](docs/how-to/configure-safety-guard.md) and the [guard spec](spec/guard.md).

## More

- [Tutorial](docs/tutorials/getting-started.md) and [all docs](docs/README.md)
- How-to guides: [MCP agents](docs/how-to/connect-mcp-agents.md), [automation scripts](docs/how-to/write-automation-scripts.md)
- [Reference](docs/reference/index.md), [architecture](docs/explanation/architecture.md), [specs](spec/README.md), [real-phone checks](REAL-PHONE.md)
- [App API](app-api/README.md): optional REST and MCP endpoints for some apps
- For agents: [llms.txt](llms.txt) and [llms-full.txt](llms-full.txt)

## Credits and license

IFA is an idea fork of [iphone-cli](https://github.com/HyunSeob/iphone-cli) by HyunSeob (MIT). It is a separate rewrite from its own spec. Some diagnostic wording is kept from iphone-cli and credited in [LICENSE](LICENSE).

IFA uses [idevice](https://github.com/jkcoxson/idevice) and [jktcp](https://github.com/jkcoxson/jktcp) by Jackson Coxson (MIT).

MIT License. See [LICENSE](LICENSE).
