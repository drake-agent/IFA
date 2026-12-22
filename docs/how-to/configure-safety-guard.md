# Configure the Safety Guard and Private Outputs

IFA includes a built-in **money guard** enabled by default. Every touch, key, typed string, and submit from the CLI, MCP, batches, scripts, and internal helpers (`ifa dnd`) passes one input gate inside the daemon before reaching the iPhone.

No CLI flag, environment variable, MCP argument, batch step, or script call can disable or weaken the guard. Only the human editing `config.toml` can change it.

## 1. Understand what the money guard blocks

### In any app

- **Money action labels:** Taps or drags starting on controls whose label, value, or hint contains a money verb (Korean verbs such as `송금`, `이체`, `결제`, `구매`, `주문`, `충전`, `출금`, `구독`; English whole words such as `pay`, `send`, `transfer`, `purchase`, `buy`, `order`, `checkout`, `withdraw`, `donate`, `subscribe`, `tip`, `reorder`).
- **View-only labels stay allowed:** Money verbs followed by a view noun pass (for example, `결제 내역`, `결제수단`, `Payment history`, `Order history`).
- **Submit near money buttons:** Pressing `Return`, keypad `Enter`, `Space`, or an on-screen submit key fails if any on-screen control has a money action label.
- **Double taps:** Refused outright while the guard is on, because the second touch cannot be re-checked on the resulting screen.
- **9-point boundary check:** Every tap checks the target point and its 8 neighbors 1.0 pt away on the physical touch panel. If any of the 9 points hits a guarded control, the tap is refused.
- **Slide-to-pay sliders:** A drag starting on an `adjustable` slider checks every child element inside the slider for money words.

### Inside a finance app

IFA detects finance apps by built-in bundle ID prefixes (Korean banks/cards/brokers, PayPal, Venmo, Cash App, Robinhood, Coinbase, Upbit, Bithumb, Apple Wallet `com.apple.passbook`), displayed app names, and installed-app display-name lookup.

Inside a finance app, IFA allows reading, vertical scrolling, and tapping named non-confirming controls (such as transaction rows). It additionally refuses:

- **Confirming labels:** Exact labels such as `확인`, `다음`, `완료`, `동의`, `승인`, `OK`, `Confirm`, `Next`, `Continue`, `Submit`, `Send`, or labels ending with confirming words.
- **Numeric keypads:** Controls whose label is 1–3 ASCII digits.
- **Unnamed controls:** Any tap target without a non-blank `label` or `value` (a `hint` alone is not enough).
- **All typing and keys:** `ifa type` and `ifa key` fail before touching the clipboard or keyboard.
- **Sliders and sideways drags:** Any drag starting on an `adjustable` element, or any drag where horizontal travel exceeds 25% of vertical travel (in the user's current screen orientation).

## 2. Add custom words or finance apps

1. Open or create `~/.config/ifa/config.toml` (Windows: `%APPDATA%\ifa\config.toml`, or `$IFA_CONFIG_DIR/config.toml`).
2. Add a `[guard]` table with `extra_words` or `extra_finance_apps`:

```toml
[guard]
enabled = true
extra_words = ["예약", "book"]
extra_finance_apps = ["com.mybank", "MyBank"]
```

- `extra_words` uses substring matching after removing whitespace and lowercasing (view-noun exemptions still apply).
- `extra_finance_apps` matches both as a bundle ID prefix (`com.mybank` matches `com.mybank.ios`) and as a substring of the displayed app name.

3. Restart the phone's daemon so the new config loads:

```bash
ifa stop
```

The daemon reads `config.toml` once at startup. The next `ifa` command starts a fresh daemon with your updated rules.

## 3. Turn the guard off (when explicitly needed)

> [!WARNING]
> Disabling the guard lets any connected agent press payment, transfer, and purchase buttons without confirmation. Only turn it off on dedicated test devices with no real payment accounts.

1. Edit `config.toml`:

```toml
[guard]
enabled = false
```

2. Stop the running daemon so the setting takes effect:

```bash
ifa stop
```

3. Re-enable the guard by removing the line or setting `enabled = true`, then running `ifa stop` again.

## 4. Handle a `guarded_action` refusal

When the guard refuses an action, nothing reaches the iPhone (`outcome: "not_sent"`, exit code `1`):

```json
{
  "ok": false,
  "outcome": "not_sent",
  "error": {
    "code": "guarded_action",
    "message": "ifa does not press this: money action `pay`",
    "hint": "A person presses buttons that spend money. Leave the screen as it is and hand over to the user. Only the user can turn this off, with [guard] enabled = false in config.toml."
  },
  "elapsed_ms": 1140,
  "element": { "id": "e12", "role": "button", "label": "Pay $25" }
}
```

> [!IMPORTANT]
> Two partial-send cases exist:
> - If a **tap list** (`tap([...])`) is refused on a later target after earlier taps ran, `outcome` becomes `"unknown"` and exit code is `2`.
> - If `ifa type --submit` pastes text that reveals a payment button, Return is withheld. The `guarded_action` refusal then has `outcome` `"unknown"`, `"text_typed": true` and `"return_sent": false`, and the exit code is `2`.

## 5. Private files and never-overwrite outputs

IFA enforces two additional file-safety guarantees automatically:

- **Private file permissions (macOS/Unix):** The state directory (`~/Library/Application Support/ifa`) and `events/` / `ddi/` subdirectories are set to mode `0700`. Daemon sockets, logs, event logs, saved Wi-Fi addresses, DND state, screenshots, screen recordings, syslog files, and diagnostic reports are created with mode `0600`.
- **Never-overwrite outputs:**
  - `ifa record start` refuses an existing output path (`write_failed`). While recording, frames write to `.<name>.<uuid>.ifa-part` (`0600`) and publish atomically without replacing any existing file.
  - `ifa diagnose` creates its report exclusively (`create_new`, `0600`) and fails with `diagnostic_file` if the path already exists.

## Related Documentation

- Exact word lists and rules: [`src/guard.rs`](../../src/guard.rs) and [`spec/guard.md`](../../spec/guard.md)
- All `config.toml` keys: [Reference Index — Configuration](../reference/index.md#configuration-configtoml)
