# Connect MCP Agents

`ifa mcp` runs a Model Context Protocol (MCP) server over stdio (JSON-RPC 2.0, one message per line). It exposes 22 tools backed by the same per-phone resident daemon that the CLI uses.

## 1. Register `ifa mcp` in an MCP client

### Claude Code

Register the binary as a stdio MCP server:

```bash
claude mcp add ifa -- /path/to/ifa mcp
```

### Generic MCP JSON configuration

Add an entry to your client's MCP server config (for example, Claude Desktop, Cursor, or Codex):

```json
{
  "mcpServers": {
    "ifa": {
      "command": "/path/to/ifa",
      "args": ["mcp"]
    }
  }
}
```

Use an absolute path to the `ifa` binary so the client can spawn it regardless of `PATH`.

## 2. Restrict the offered tools (optional)

Pass `--tools` with a comma-separated list to expose only a subset of tools. Entries match with or without the `ifa_` prefix.

For a read-only diagnostic agent:

```bash
ifa mcp --tools read,find,apps,screenshot,devices,doctor
```

To allow only saved scripts and screen inspection:

```bash
ifa mcp --tools ifa_devices,ifa_read,ifa_run,ifa_scripts
```

If an agent calls a tool excluded by `--tools`, the server returns JSON-RPC error `-32602` (`this server does not offer that tool`).

## 3. Drive multiple iPhones from one MCP session

One `ifa mcp` process can operate several iPhones at the same time.

### How default phone selection works

When `ifa mcp` starts, it resolves a default phone in this order:

1. `--udid <UDID>` flag on `ifa mcp`
2. `IFA_UDID` environment variable
3. `udid` key in `config.toml`
4. The single iPhone connected via `usbmuxd`

If multiple iPhones are connected and no default is set, `ifa mcp` still starts cleanly with `default: null`.

### Multi-phone tool workflow

1. Call `ifa_devices` (takes no arguments) to list every connected iPhone, its UDID, readiness state, and the server's `default` UDID.
2. Pass `"udid": "<UDID>"` in the arguments of any phone tool (every tool except `ifa_devices` and `ifa_scripts`).
3. If multiple phones are connected and no default is set, omitting `udid` fails safely with `outcome: "not_sent"` and `error.code: "multiple_devices"`.

```json
{
  "name": "ifa_read",
  "arguments": {
    "udid": "00008130-0011223344556677",
    "app": true
  }
}
```

### Concurrency guarantees

- **Different phones run in parallel:** Calls targeting different UDIDs execute concurrently on separate per-phone daemons. Replies can arrive in any order; clients match them by JSON-RPC `id`.
- **One phone stays strictly serial:** Calls for the same UDID wait in a per-phone FIFO queue. The server dispatches the next call to a phone only after writing the previous reply to stdout.
- **Scripts and batches run on one phone:** Each `ifa_script`, `ifa_run`, or `ifa_batch` call targets a single UDID. Send two calls side by side to automate two phones simultaneously.

To pin a server instance to one default iPhone while still allowing overrides via `udid`:

```bash
claude mcp add ifa -- /path/to/ifa mcp --udid 00008130-0011223344556677
```

## 4. Handle tool results and agent safety rules

Every `tools/call` for a valid offered tool returns a standard MCP text payload containing compact JSON, with `"isError": true` whenever `"ok"` is not `true`:

```json
{
  "content": [
    {
      "type": "text",
      "text": "{\"ok\":true,\"outcome\":\"done\",\"elapsed_ms\":412,...}"
    }
  ],
  "isError": false
}
```

Follow these rules in agent prompts and harnesses (also included in MCP `initialize` `instructions`):

- **Check `screen_changed`** after every action (`ifa_tap`, `ifa_swipe`, `ifa_type`, `ifa_key`, `ifa_button`).
- **Check `value_changed` and `warning`** after `ifa_type`. `verified: true` only means the field value was read back; never retype automatically when `warning` is present.
- **Never resend blindly on `outcome: "unknown"`.** Input may have reached the phone. Call `ifa_read` first to inspect the actual screen state.
- **Hand off `guarded_action` refusals to a human.** When the money guard blocks a tap or submit, leave the screen as is and ask the user to press the button.
- **Prefer `ifa_script` or `ifa_run` for known sequences.** One script call avoids round-trip latency and runs with front-app verification.
- **Use absolute paths for `ifa_syslog` and `ifa_record`.** `ifa_syslog` rejects relative `output` paths before contacting the daemon. `ifa_screenshot` converts a relative `path` against the MCP server's working directory.

## Related Documentation

- Full MCP tool table: [Reference Index — MCP Tools](../reference/index.md#mcp-tools)
- Wire protocol and schemas: [`spec/mcp.md`](../../spec/mcp.md) and [`spec/acceptance-data/mcp_tools_schema.json`](../../spec/acceptance-data/mcp_tools_schema.json)
