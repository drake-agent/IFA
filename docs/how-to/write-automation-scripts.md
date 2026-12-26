# Write Automation Scripts and Batches

Use JavaScript scripts (`ifa script` / `ifa run`) or JSON step batches (`ifa batch`) when you know the UI sequence in advance. Both run inside the resident daemon in a single request, avoid per-command overhead, wait for targets to appear and settle, and verify that the launched app stays in front.

## Choose between a script and a batch

| Need | Use |
|---|---|
| Conditionals, loops, string parsing, custom error handling, `syslog`, or `record` | **JavaScript script** (`ifa script`, `ifa run`, `ifa_script`, `ifa_run`) |
| Static linear sequence with `{{today.*}}` / `{{ago.N.*}}` dates and simple `when` checks | **JSON batch** (`ifa batch`, `ifa_batch`) |

## 1. Write and run a JavaScript script

Scripts run in strict mode inside an embedded QuickJS engine (`rquickjs`) as the body of a function taking one parameter, `args`. A top-level `return` sets the result's `outputs`.

Create `ios-version.js`:

```javascript
// Read the iOS version from Settings > General > About
launch("com.apple.Preferences", { restart: true });
scroll("down", { until: "General" });
tap("General");
tap("About");

const version = readField({ selector: "iOS Version", take: "value" });
log("Detected iOS:", version);
return { ios_version: version };
```

Run it from a file (or pass `-` to read from stdin):

```bash
ifa script ios-version.js --human
```

Pass arguments with repeatable `--arg NAME=value` flags (values arrive as strings in `args`):

```bash
ifa script multiply.js --arg a=12 --arg b=34
```

### Key script globals

- **Read & search:** `read(opts)`, `find(selector, opts)`, `waitFor(selector, opts)`, `readField(spec)`, `readList(spec)`, `apps()`
- **Interact:** `tap(target, opts)`, `swipe(how, opts)`, `pinch(how, opts)`, `scroll(direction, opts)`, `type(text, opts)`, `key(name, opts)`, `button(name, opts)`, `launch(app, opts)`
- **Capture & utilities:** `syslog(action, opts)`, `record(action, opts)`, `sleep(ms)`, `log(...xs)`, `console.log/info/warn/error`, `output(key, value)`

> [!NOTE]
> Inside a script, `tap(selector)` waits up to 5000 ms for the target to appear (`timeout_ms`) and waits for its frame to settle (`settle: true`). Pass an array like `tap(["1", "2", "3"])` to locate all targets once and tap them in sequence.

### Read structured scrolling lists with `readList`

Use `readList` to collect deduplicated rows across scroll strides without losing or duplicating items:

```javascript
launch("com.apple.mobiletimer");
tap("World Clock");
waitFor({ label: "World Clock", role: "header" });

const list = readList({
  row: { role: "text", label_regex: ", " },
  columns: {
    city: { take: "label", regex: "^([^,]*)" },
    time: { take: "label", regex: ", (.*)$" },
  },
  key: "city",
  max_scrolls: 6,
});

return { cities: list.rows, count: list.count };
```

### Add user-facing failure hints and error handling

Pass `hint` on any phone call to override the returned `error.hint` if that call fails:

```javascript
waitFor("Account", {
  timeout_ms: 15000,
  hint: "Complete Face ID on the iPhone, then retry.",
});
```

When a phone call fails, it throws an `IfaError` with `cmd`, `code`, `outcome`, `hint`, and `result`.

- If `e.outcome` is `"not_sent"`, you can catch `e` and continue.
- If `e.outcome` is `"unknown"`, `ifa` stops the script immediately so no later call can reach the phone, even inside a `try / catch`.

### Save reusable scripts for `ifa run`

1. Place your script in `<config dir>/scripts/<name>.js` (`~/.config/ifa/scripts/<name>.js` on macOS, `%APPDATA%\ifa\scripts\<name>.js` on Windows, or `$IFA_CONFIG_DIR/scripts/<name>.js`).
2. Put a short description on the first non-blank line starting with `//`.
3. List all personal and built-in scripts:

```bash
ifa scripts --human
```

4. Run a saved script by name (without `.js`):

```bash
ifa run settings-version --human
```

5. Run it on several phones at the same time. Use `all` for every connected phone, or list UDIDs separated by commas:

```bash
ifa run settings-version --phones all --human
```

The JSON result has one row per phone in `phones`. If `ok` is `false`, read each row's `result` before you run the script again: a phone that passed may already have received input.

Personal scripts override built-in examples (`settings-version`, `calculator-multiply`, `clock-world-list`, `settings-list`) of the same name.

### Sandbox and safety rules for scripts

- **No host I/O:** `require`, `process`, `fetch`, `XMLHttpRequest`, `std`, `os`, `WebSocket`, `setTimeout`, and `import` are unavailable.
- **No arbitrary output paths:** `syslog("start", { output: ... })` with a non-null `output` is refused; read logs back with `syslog("read")`. `record("start", { path: ... })` is refused; recordings go to the state directory and stop automatically when the script ends.
- **Front-app lock:** After a `launch(...)`, every input and read-field/list call verifies that the launched app's PID is still in front. If a banner or another app interrupts, the script fails with `unexpected_app`.
- **Resource limits:** Configure `[script] timeout_secs` (default `300`, max `840`) and `[script] memory_mb` (default `64`, range `8..1024`) in `config.toml`.
- **Money guard applies:** Every script call passes through the same input gate as CLI and MCP calls.

## 2. Write and run a JSON batch

A batch file is a JSON array of step objects. Each object has one step kind key plus optional `when` and `hint` strings.

Create `check-about.json`:

```json
[
  { "launch": { "app": "com.apple.Preferences", "restart": true } },
  { "scroll_until": { "selector": "General", "direction": "down", "max": 8 } },
  { "tap": "General" },
  { "tap": "About" },
  { "assert": "iOS Version" },
  {
    "read_field": {
      "name": "ios_version",
      "selector": "iOS Version",
      "take": "value"
    }
  }
]
```

Run the batch from a file or stdin (`-`):

```bash
ifa batch check-about.json --human
```

### Date substitution and `when` guards

Batch strings expand `{{today.year}}`, `{{today.month}}`, `{{today.day}}`, and `{{ago.N.year|month|day}}` using the host's local date (or `IFA_TODAY=YYYY-MM-DD`).

Use `when` with `==` or `!=` to skip a step conditionally:

```json
[
  {
    "tap": "Previous Month",
    "when": "{{today.month}} != {{ago.7.month}}"
  }
]
```

## Related Documentation

- Selector syntax, keys, and step kinds: [Reference Index](../reference/index.md#selectors-keys-and-buttons)
- Full script and batch contract: [`spec/scripting.md`](../../spec/scripting.md)
- Built-in example sources: [`src/script/examples/`](../../src/script/examples/)
