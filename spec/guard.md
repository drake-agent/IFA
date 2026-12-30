# Money guard, private files, never-overwrite outputs

Three rules `ifa` keeps:

1. **The money guard.** ifa refuses to press a control that moves money, and inside a finance app refuses anything
   that confirms, submits or enters a number. Reading a banking app is fine for an agent; pressing pay stays with a human.
2. **Private files.** Everything ifa writes that may show what is on the phone, or that lets someone talk to the
   phone, is readable by the user only.
3. **Never-overwrite outputs.** A screen recording never replaces an existing file; a diagnostics report never
   replaces one either.

> `src/guard.rs` holds every word list, the finance-app list, the point and drag rules and the refusal text. This spec
> says what it does, where it is called from and what it needs from the rest of the program. Where this text and
> `src/guard.rs` disagree, `src/guard.rs` wins.

---

## 1. The money guard

### 1.1 One gate

Every piece of input that can reach the phone passes **one gate** before it leaves the Mac. The gate runs inside the
daemon, so it covers every surface identically: CLI commands, `ifa batch` steps, `ifa script` / `ifa run` JS calls,
MCP tools, and input ifa sends on its own behalf (for example the Control Center taps of `ifa dnd`). A new input path
must not be able to skip it: build it so a touch, key, typed text or launch cannot be sent except through the gate.

| Input kind | What the gate does (guard on) |
|---|---|
| Tap / long press (by selector or by point, single or a list of targets) | Read the screen, then the point check (§1.5) at the touch point |
| Double tap | Refused outright, before the screen is read (`check_double`) |
| Drag / swipe / scroll (any gesture with a start and an end) | Read the screen, then the drag check (§1.6) |
| Pinch (two fingers) | Point check at **each** finger's first contact point. No drag check is applied to a pinch's motion |
| Hardware button (home, volume, lock, …) | Never refused; it marks the screen as changed (§1.9) |
| `ifa key` (any key or combo) | Refused in a finance app (`check_typing`). Return, keypad Enter or Space additionally go through the submit check (`check_submit`) |
| `ifa type` text | Refused in a finance app (`check_typing`). With submit (Return after typing): submit check before anything is typed, and again on a fresh reading after the paste, before Return goes out |
| Keyboard key **tapped** on screen (an element with role `key` whose label is a submit key) | Point check, plus the submit check (§1.7) |
| `ifa launch` | Never refused; it marks the screen as changed (§1.9) |

A refusal sends nothing to the phone (outcome `not_sent`), except where a list of taps or a typed text already went out
(see §1.8).

If `[guard] enabled = false`, the gate passes everything; the screen is not even read for the guard.

Independently of the money guard, before a touchscreen gesture the gate checks the phone's lock state.
A reported lock stops the gesture with `phone_not_ready`, `phone_locked: true`, outcome `not_sent`, even if the
last app is still readable. An unknown lock state leaves the usual checks in force. Hardware buttons are unaffected.

The same gate also judges the person's own app rules (`[[rules]]`, §1.12) right after the money guard. They
hold whether the guard is on or off.

### 1.2 What decides a finance app

The guard first decides whether the **app in front** is a finance app. The app in front is the first app of the
accessibility reading (its bundle id when the reading has one, and the name the phone shows). `front_app` returns
that pair.

A screen is a finance app when `GuardConfig::is_finance_app(bundle, name)` is true:

- **By bundle id:** the bundle id (lowercased) equals a listed prefix or starts with `<prefix>.`
  (`com.kakaobank.channel` matches `com.kakaobank`; `viva.republica.tossx` does not match `viva.republica.toss`).
- **By shown name:** the name with all whitespace removed and lowercased **contains** a listed name
  (`KB스타뱅킹` contains `스타뱅킹`; `토스증권` contains `토스`).
- `extra_finance_apps` entries are tried both ways (as a bundle prefix and, whitespace-squashed, as a name).
- Built-in lists: `FINANCE_BUNDLES` (Korean banks/cards/brokers/exchanges, PayPal, Venmo, Cash App, Robinhood,
  Coinbase, Upbit, Bithumb, `com.apple.passbook`) and `FINANCE_NAMES` (Korean and English names, including
  `지갑` / `wallet`), exactly as in `src/guard.rs`.

The accessibility reading usually carries **no bundle id**. So when neither check matches by the reading alone and
the front app has a name, ifa also looks up the installed apps (the same list `ifa apps` shows) and treats the app as
finance if any installed app **with exactly that display name** has a finance bundle id. A failed app listing counts
as "no match".

### 1.3 What counts as a money action (any app)

`GuardConfig::refuses_label(label, finance)` judges one name. With the label squashed (whitespace removed, lowercased):

1. **Korean money verbs** (`KO_MONEY`: 송금, 이체, 결제, 구매, 주문, 충전, 출금, 환전, 매수, 매도, 납부, 후원, 기부,
   대출신청, 보내기, 보낼게요, 보내요, 선물하기, 구독) plus every `extra_words` entry (squashed). A verb found anywhere
   in the label is an action **unless every occurrence is immediately followed by a view noun** (`KO_VIEW`: 내역,
   기록, 목록, 수단, 방법, 정보, 상세, 일시, 날짜, 번호, 영수증, 한도, 현황, 조회, 관리, 설정, 금액, 합계, 명세, 예정일).
   `결제 내역`, `결제수단`, `결제 금액 18,000원` are views; `송금`, `결제하기`, `결제(10,000원)`, `이체 실행`,
   `주문 내역 다시 주문` are actions.
2. **English money verbs** as whole words (`EN_MONEY`: pay, send, transfer, purchase, buy, order, checkout,
   withdraw, donate, subscribe, tip, reorder), case-insensitive, words split on any non-alphanumeric character. A verb
   followed by a view word (`EN_VIEW`: history, list, activity, receipt(s), details, statement(s), status, method(s),
   settings) is a view: `Payment history`, `Order history` pass; `Pay ₩30,000`, `Buy now` are refused.
   (`extra_words` are matched by the Korean substring rule, not the English word rule.)
3. Result reason: ``money action `<word>` `` where `<word>` is the verb found.

### 1.4 What else is refused inside a finance app

Only when `finance` is true, after rule 1.3 found nothing:

- **Confirming:** the squashed label is exactly one of `CONFIRM_EXACT` (확인, 다음, 완료, 동의, 승인, 계속, 인증, 진행,
  등록, 입력, 이동, 검색, 엔터, ok, confirm, next, continue, done, agree, approve, proceed, submit, return, go, join,
  search, enter, send) or ends with one of `CONFIRM_ENDINGS` (확인, 승인, 동의, 완료, 동의하기, 인증하기, confirm,
  approve). Reason: ``confirming `<label>` in a finance app`` (label as given, not squashed).
- **Keypad:** the squashed label is 1–3 ASCII digits. Reason: ``keypad `<label>` in a finance app``.
- **Unnamed control** (point check only, §1.5). Reason: `an unnamed control in a finance app`.
- **Typing and any key** (`check_typing`). Reason: `typing in a finance app`.
- **Submit** (Return/Enter/Space or a submit key on the on-screen keyboard). Reason: `submitting in a finance app`.
- **Slider:** a drag that starts on an `adjustable` element. Reason: `a slider in a finance app`.
- **Sideways drag:** horizontal travel (as the person sees it) greater than a quarter of vertical travel. Reason:
  `a sideways drag in a finance app`.

Reading, vertical scrolling and pressing named non-confirming controls (tabs, rows such as `스타벅스 -5,600원`) still work.

### 1.5 The point check (taps) — panel points and the 9-point check

All guard geometry is on the **panel**: the physical touch surface's coordinate space, in points. The gate converts
the touch point from the canvas it was aimed on (screen space or panel space, possibly rotated; see `media.md` for
displays, rotation and iPhone Duo) to a panel point before judging, and compares it with each element's **panel
frame**. On a phone without a known display, panel space is the reading's own space.

`check_point(cfg, screen, finance, x, y)`:

1. **Nine points.** The touch report rounds coordinates, so the point is judged at itself and at the 8 neighbours
   1.0 pt away (dx, dy ∈ {0, −1, +1}), each clamped to the panel (0…width, 0…height), duplicates dropped. The touch
   is refused if **any** of the nine would be refused.
2. **What a point presses.** Elements that are on screen, not role `application`, whose panel frame holds the point
   (edges inclusive), sorted smallest area first. The **smallest** element and **every control** among them count as
   pressed (a tap on a button's text presses the button). A large non-control container (a list labelled `구매`)
   does not block its rows.
3. **Control** = role in {button, link, switch, adjustable, key, tab, cell}, or any trait containing (case-insensitive)
   `button`, `link` or `adjustable`.
4. Each pressed element's names — `label`, `value`, `hint`, each if non-blank — are judged with `refuses_label`.
   First refusal wins. For a label containing a character other than a digit or whitespace, two metadata values skip
   the keypad test alone. A `tab` may have the exact selection value `0` or `1`. A `header`, or a `button` with the
   `header` trait, may have a heading level of exactly one ASCII digit from 1 through 6. In a finance app a currency
   amount in a heading's value is refused. Labels, hints, overlapping controls and custom money words are still checked.
5. A pressed element with role `key` whose squashed label is a submit key (`SUBMIT_KEYS`: return, go, send, done,
   search, join, next, enter, 완료, 이동, 검색, 보내기, 확인, 다음) runs the submit check (§1.7).
6. In a finance app, the target (first pressed control, else the smallest element) must have a non-blank `label` or
   `value`. A hint alone, or a named row around an unnamed icon button, does not name it. No target at all (only the
   app's own frame under the point) is refused too.

### 1.6 The drag check

`check_drag(cfg, screen, finance, from, to)`, both points on the panel:

1. If the drag is shorter than 10 pt, or it starts on a control and its end (any of the 9 points around `to`) is
   still inside that control, it is judged as a **tap at `from`** (point check). A control pressed and released inside
   itself fires.
2. For each of the 9 points around `from`, the elements under it (smallest first): the smallest and every control are
   judged with `refuses_label(name, finance = false)` (money words only). An `adjustable` element under the start is
   refused in a finance app; outside one, every element whose panel frame lies wholly inside the slider is judged for
   money words (slide-to-pay puts the word on a child).
3. In a finance app, a drag whose seen horizontal travel > 0.25 × seen vertical travel is refused. "Seen" means as the
   person sees it: on a display turned 90° or 270° the panel's axes are swapped first.

A vertical scroll that merely passes over a pay button is allowed.

### 1.7 The submit check

`check_submit(cfg, screen, finance)`: in a finance app, always refused. Elsewhere, refused when **any on-screen
control** has a name that is a money action (`refuses_label(name, false)`); reason
``submitting while money action `<word>` is on screen`` (a web checkout form). A search page passes.

### 1.8 The other checks and their order

Order inside the gate for a touch gesture (guard on):

1. Double tap → `check_double`: refused, reason `a double tap (its second touch cannot be checked)`.
2. Any aimed point that is not a finite number (NaN, ±∞) → `check_numbers`: refused before the screen is read,
   reason `a touch at a point that is not a number`.
3. Read the screen. A cached reading may be reused if younger than the reuse window (1.5 s by default,
   `IFA_REUSE_MS`), **except** on a phone with more than one touchscreen (iPhone Duo), where the guard always reads
   anew (a fold or turn may have happened).
4. If the screen **cannot be read** → `check_blind`: allowed only if a reading within the last **30 s** showed a
   system panel in front (the front app has no name: Control Center, a system sheet) and nothing was touched since;
   otherwise refused, reason `a touch on a screen ifa cannot read`. ifa uses this only to close Control Center during
   a recording.
5. `check_aim`: the canvas the touch was aimed on must be the display the reading is on, turned the same way. Both
   without a display: fine. Both with one: must be the same display and rotation. One with and one without: refused,
   reason `a touch aimed on a display other than the one checked`.
6. Decide finance (§1.2).
7. Drag → drag check; any other touch → point check at the first point; a pinch also gets a point check at the
   second finger.

**List of taps:** when one tap command carries several targets and a later one is refused, the earlier taps already
went out: the refusal's `outcome` becomes `unknown` and its hint says part of the input may have gone out. The
`error.code` stays `guarded_action`.

**`ifa type` with submit, refused after the paste:** the text was typed but Return was not sent. The result is the
`guarded_action` failure (outcome `unknown`: the text went out) with extra top-level fields `"text_typed": true`
and `"return_sent": false`.

### 1.9 Readings go stale after any input

From the moment a gesture passes the gate (and also for a hardware button, a launch, and a blind touch), earlier
readings no longer count and the "system panel seen" mark is cleared. The next guard check reads the screen the last
input left. This is what stops a tap from being judged on the screen before the previous tap.

### 1.10 The refusal: exact shape

The refusal is the common failure envelope (see `cli.md`):

```
{ "ok": false,
  "outcome": "not_sent",
  "error": { "code": "guarded_action",
             "message": "ifa does not press this: <reason>",
             "hint": "<hint>" },
  "elapsed_ms": <n>,
  "element": { "id", "role", "label"?, "value"?, "identifier"?, "frame"? }   // only when an element is to blame
}
```

- `message` — exact: `ifa does not press this: ` followed by one of the reasons in §1.3–§1.8.
- `hint` — exact, by UI language (`IFA_LANG`, else the Mac's first system language; see `config-env.md`):
  - en: `A person presses buttons that spend money. Leave the screen as it is and hand over to the user. Only the user can turn this off, with [guard] enabled = false in config.toml.`
  - ko: `돈이 나가는 버튼은 사람이 직접 누릅니다. 화면을 그대로 두고 사용자에게 넘기세요. 끄려면 사용자가 config.toml의 [guard] enabled = false를 직접 적어야 합니다.`
- `element` — the element that caused it, in the same brief form tap results use (`id`, `role`, and `label`,
  `value`, `identifier`, `frame` when present). Absent for double tap, typing, blind, aim, numbers, finance submit and
  sideways drag.
- **Exit code:** 1 (any `not_sent` failure); 2 if input of the same command had already gone out (`unknown`). `ifa batch` and
  `ifa script` exit with the outcome of the run as usual.
- **MCP:** the tool call returns a normal JSON-RPC result (not a JSON-RPC error):
  `{"content":[{"type":"text","text":"<the envelope above as JSON>"}],"isError":true}`.
- **Scripts:** a refused JS call throws/fails the same way any `not_sent` action failure does (`scripting.md`); the
  code seen is `guarded_action`.

### 1.11 `[guard]` config

In `~/.config/ifa/config.toml` (`IFA_CONFIG_DIR` overrides the folder). All keys optional.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | bool | `true` | Only `enabled = false` written by the person turns the guard off. |
| `extra_words` | array of strings | `[]` | More money words, matched like the Korean verbs (whitespace-squashed, lowercased, substring, view nouns still exempt). Empty entries ignored. |
| `extra_finance_apps` | array of strings | `[]` | More finance apps: each is a bundle id (or prefix) and also a name to look for in the shown name. Empty entries ignored. |
| `allow_chat_send_apps` | array of strings | `[]` | Opt-in messenger apps (bundle id/prefix or shown name, e.g. `["com.iwilab.KakaoTalk", "카카오톡"]`) where a plain chat send control (`보내기` / `Send`) passes when the app is not a finance app and no finance or payment UI is visible anywhere on screen. Money controls (`송금`, `결제`, `선물하기`, `10,000원 보내기`, KakaoPay screens) remain refused. |

- A missing `[guard]` table, or a config file with no guard keys, means the guard is **on**.
- A `[safety]` table is ignored, not an error.
- Unknown keys, in `[guard]` and at the top level, are ignored.
- The config is read when the daemon starts. A change takes effect on the next daemon (after `ifa stop`, or its idle
  exit). No CLI flag, env var, MCP argument, script value or batch step can turn the guard off or narrow it.

### 1.12 App rules (`[[rules]]`)

App rules are limits the person writes per app in `config.toml` (keys in `config-env.md` §1.1). Each rule names an
app (`app`: a bundle id, or `*` for every app) and any of: `deny` (controls never pressed), `allow` (only these may be
pressed) and `mode = "read-only"` (no touch, key or text at all). `src/rules.rs` holds the matching; where this text
and it disagree, `src/rules.rs` wins.

**Where they are judged.** In the one gate (§1.1), after the money guard passed the input, for: tap, long press,
double tap, drag / swipe / scroll, pinch, `ifa key`, `ifa type` and Return after typing. Also with
`[guard] enabled = false`. **Never judged:** hardware buttons and `ifa launch`. Reads and screenshots send no input,
so rules never touch them; a read that scrolls the screen sends a drag, which is judged like any other.

**Which app.** The front app's bundle id, else the one installed app whose name is exactly the shown name, looked up
in a list of installed apps asked anew for each judged input. When any
rule is loaded and the front app cannot be told this way (home screen, a system panel, two installed apps with that
name), every judged input is refused: `it cannot tell which app is in front`. A rule applies when its `app` is `*` or
equals the bundle id, ignoring case; there is no prefix match. Several rules may apply; all are checked in file order
and the first one that refuses is reported.

**Matching an element.** A word entry matches when, with whitespace removed and lowercased (NFC), it is a substring of
the element's label, value or hint. A selector entry (an inline table in the selector form of `scripting.md` §3, e.g.
`{ identifier = "delete-button" }`) matches the elements it finds on the screen. A rule whose selectors need
identifiers makes the gate read the screen with identifiers; a reading without them refuses.

**The checks.**

| Input | Refused when |
|---|---|
| Any judged input, app read-only | Always: `the app is read-only` |
| Double tap | Any rule applies (its second touch cannot be judged) |
| Tap / long press / each pinch finger | At any of the 9 rounding points (§1.5): an element it presses matches `deny`; or, with `allow` set, the control it presses (the innermost control, else the smallest element) does not match `allow`; or it presses a submit key while a denied control is on screen |
| Key of the system keyboard tapped on screen (role `key`, with the keyboard's submit key on screen) | `deny` on the key itself, then as `ifa key` below (judged on the focused field, not the key). An app's own `key` (a calculator digit, no submit key on screen) is judged as a tap |
| Drag that presses what it starts on (§1.6) | As a tap at its start |
| Any other drag | The element or a control at its start matches `deny`. `allow` is not checked |
| `ifa key`, `ifa type` | The focused field matches `deny`, or does not match `allow`. With no focused field shown, a rule with `deny` or `allow` refuses |
| Return, Enter, Space; `ifa type` with submit | As typing, and also while any on-screen control matches `deny` (Return may press it) |

`allow = []` lets nothing be pressed. `deny = []` and an empty word never match (doctor warns).

**Fail closed.** These are refused with no rule named, message `ifa does not press this under the app rules: <why>`:
a screen that cannot be read (`a touch on a screen ifa cannot read`; no blind exception), a point that is not a number,
an aim on another display, a reading without the identifiers a selector needs, and rules that failed to load
(`the [[rules]] in config.toml failed to load: rules[<i>].deny[<j>]: <reason>`).

**The refusal.** The common failure envelope, outcome `not_sent`, exit code 1:

```
{ "ok": false,
  "outcome": "not_sent",
  "error": { "code": "app_rule_refused",
             "message": "ifa does not press this: app rule 0 for `com.example.notes` in `com.example.notes`: deny \"Delete\" matched",
             "hint": "<hint>" },
  "app": "com.example.notes",
  "rule": { "index": 0, "app": "com.example.notes", "deny": ["Delete"] },
  "element": { "id", "role", "label"?, "value"?, "identifier"?, "frame"? },
  "label": "Delete",
  "elapsed_ms": <n> }
```

- `message`: `ifa does not press this: app rule <index> for `<rule app>` in `<front app>`: <what>`, where `<what>` is
  one of `deny "<word>" matched`, `deny {<selector>} matched`, `not in its allow list`, `the app is read-only`,
  `a double tap (its second touch cannot be checked)`, `typing where no focused field shows what it goes to`,
  `submitting while denied <entry> is on screen`.
- `rule`: the rule as loaded (`index` counts from 0 in file order; `deny`, `allow`, `mode` when set). `app`, `element`
  and `label` appear when known.
- `hint`, by UI language:
  - en: `App rules are limits the user wrote in [[rules]] in config.toml. Nothing was sent. Hand over to the user.`
  - ko: `앱 규칙은 사용자가 config.toml의 [[rules]]에 직접 적은 제한입니다. 이 입력은 보내지 않았습니다. 사용자에게 넘기세요.`
- A list of taps cut short, `ifa type` with submit refused after the paste, MCP and scripts behave as in §1.8 and §1.10,
  with code `app_rule_refused`. A batch fails at the refused step and sends no later step; a refused JS call throws
  with code `app_rule_refused`.
- A scroll by drag that is refused at its first start tries the shifted starts, as for `guarded_action`.

**Loading.** A rule of the wrong shape (unknown key, empty `app`, wrong type, a mode other than `read-only`) fails
config loading with `<config path>: <reason>`. A selector that does not parse fails daemon start with
`<config path>: rules[<i>].deny[<j>]: <reason>`. `ifa doctor` lists the loaded rules in its `app_rules` check and
warns about rules that can never refuse anything; it reads the file itself first, so a file the daemon cannot start
with shows as a failing, required `app_rules` check without a daemon.

---

## 2. Private files

"Private" means: file mode **0600**, directory mode **0700** on macOS/Unix. On Windows nothing extra is done (folders
under the user profile are already private). Directories are created with all parents, then set to 0700.

| What | Where | Mode / rule |
|---|---|---|
| State folder | `~/Library/Application Support/ifa` (macOS), `%LOCALAPPDATA%\ifa` (Windows); `IFA_STATE_DIR` overrides | 0700, made private every time the daemon starts or the CLI spawns one |
| Daemon socket | `<state>/<key>.sock` | 0600 after bind |
| Daemon log | `<state>/<key>.log` | 0600, appended |
| Event logs (operation record) | `<state>/events/<pid>.jsonl`, rotated to `<pid>.previous.jsonl` at 512 KiB; the 32 most recent files kept | dir 0700, files 0600 |
| Do Not Disturb record | `<state>/<udid>.dnd.json` | 0600, rewritten in place |
| Saved Wi-Fi address | `<state>/<udid>.addr` | 0600, written to a new temp file in the state folder then renamed over |
| Developer disk image cache | `<state>/ddi/<12-char commit>/` | dir 0700; files downloaded to a `<name>.<pid>-<n>.part` of their own, checked by SHA-256, then renamed |
| Screenshots | the path given (must be absolute) | 0600 **even when replacing an existing file of another mode**; written to a new private temp file `.<name>.<32 hex>.tmp` in the same folder, synced, then renamed over the target; on failure the temp file is removed and an existing target is left untouched; parent folders are created. Error code `write_failed`, message `<path>: <io error>` |
| Screen recordings | the path given, else `<state>/ifa-record-<stamp>.mp4` | 0600 working file; see §3.1 |
| Syslog output file | the `output` path (must be absolute) | 0600 **even over an existing file** (mode reset after opening); truncated at start; rotated to `<file>.1` (see `syslog.md`) |
| Diagnostics report | `--output`, else `./ifa-diagnostics-<time>-<pid>.txt` | 0600, new file only (§3.2) |

`<state>/<udid>.touchscreens`, `<state>/<key>.pid` and `<state>/<udid>.media` are written without an
explicit 0600 mode (they hold no phone content); they live in the 0700 state folder.

Output paths that the daemon writes (screenshot, recording, syslog output) are resolved to absolute by the CLI against
the caller's working directory; the daemon and MCP refuse a relative one with `invalid_argument`:
`` `path` must be an absolute path `` (recording), `` `output` must be an absolute path `` (syslog), and
``screenshot path `<p>` is not absolute`` (screenshot). A non-string where a path is wanted: `` `<field>` takes a path ``.

---

## 3. Never-overwrite outputs

### 3.1 Screen recordings

A recording **never replaces a file**.

- **At start:** if the target path already exists, `record start` fails at once with `error.code` `write_failed`,
  message `<path>: <path> already exists: a recording never replaces a file; choose another path`. Nothing is
  recorded.
- **Working file:** frames are written to a new private (0600) file in the target's folder, named
  `.<target file name>.<32 lowercase hex uuid>.ifa-part` (for `run.mp4`: `.run.mp4.3f2a…9c.ifa-part`), opened
  create-new. Two recordings to the same path at once get two different working files and never share one. Parent
  folders are created.
- **At stop:** the index is written into the working file, synced, then published with an **atomic no-replace**
  step: hard-link the working file to the target (fails if anything is there), then remove the working file; where
  hard links are not available, a rename that refuses an existing target (`renamex_np` + `RENAME_EXCL` on macOS,
  `renameat2` + `RENAME_NOREPLACE` on Linux). Never an empty placeholder followed by a rename over it: a complete file
  another writer moved there in between would be lost.
- **Path taken at stop** (another recording or anything else got there first): the stop fails with `error.code`
  `record_failed`, message `writing <path>: <path> already exists; the recording is kept as <working file path>`. The
  working file stays, complete and playable; the existing file is untouched.
- **Index write failed** (e.g. full disk): `record_failed`, message ends `; the frames are kept in <working file>`.
- **No video arrived / discarded recording:** the working file is removed; no target file appears.
- A file whose own name looks like a working file (`run.mp4.part`) is just a path: recording to it works and touches
  no other recording.
- **Default name** when no path is given: `ifa-record-<stamp>.mp4` where `<stamp>` is UTC
  `YYYYMMDDTHHMMSSmmmZ` (19 characters, milliseconds included). From the CLI the default lands in the caller's working
  directory; from MCP/daemon without a path, in the state folder.

### 3.2 Diagnostics report

`ifa diagnose` writes its report to a **new** file only (create-new, 0600): if the path exists it fails with
`error.code` `diagnostic_file`, message starting `cannot create <path>`. Default name
`ifa-diagnostics-<UTC time with ':' and '-' removed>-<pid>.txt` in the working directory (the time part is
`YYYYMMDDTHHMMSSZ`, second precision). The report it created is then rewritten in place as collection proceeds.

### 3.3 Outputs that do replace

For clarity, these **do** overwrite (atomically or by truncation) and must keep doing so: screenshots (atomic replace,
§2), the syslog output file (truncated at start, its stale `.1` deleted), the Wi-Fi address and DnD record files.

---

## Acceptance tests

Guard unit behaviour: every test in `src/guard/tests.rs` passes. Then:

1. Config `udid = "X"` only → guard enabled. `[guard]\nenabled = false` → disabled. `[safety]\nonly_apps = [...]` →
   parses, ignored.
2. `refuses_label` refuses (any app): `송금`, `송금하기`, `보내기`, `결제 하기`, `1,000원 이체`, `토스페이로 결제`,
   `결제하고 영수증 보기`, `주문 내역 다시 주문`, `Pay ₩30,000`, `Buy now`, `주문하기`, `선물하기`, `결제(10,000원)`,
   `이체 실행`.
3. `refuses_label` allows (any app and finance app): `결제 내역`, `송금 기록 보기`, `주문 목록`, `결제수단`,
   `결제 금액 18,000원`, `Payment history`, `Order history`, `설정`, `뒤로`, `소비`, `다음 달`.
4. In a finance app only: `확인`, `다음`, `OK`, `Go`, `return`, `7`, `00` refused; outside a finance app they pass.
5. `is_finance_app`: bundle `viva.republica.toss` yes, `com.kakaobank.channel` yes, `viva.republica.tossx` no;
   name `토스` yes, `KB스타뱅킹` yes, `당근` no; nothing → no. With `extra_finance_apps = ["com.mybank", "내은행"]`:
   `com.mybank.ios` yes, name `내은행 앱` yes.
6. Front app named `MyBank` with no bundle id, installed apps list an app named exactly `MyBank` with bundle
   `com.kbstar.x` → treated as finance (typing refused).
7. Tap at a point over `지금` text inside a `구매하기` button (non-finance) → `guarded_action`, message
   ``ifa does not press this: money action `구매` ``, `element.id` is the button's id, exit code 1, outcome `not_sent`,
   no touch sent.
8. Same refusal over MCP (`ifa_tap`) → result `isError: true`, content text is the envelope with
   `error.code` `guarded_action`; not a JSON-RPC error.
9. Finance app: tap on unnamed button → `an unnamed control in a finance app`; tap on a cell `홍길동` → allowed;
   tap on a button with only a hint → refused.
10. Point 99.999 pt left of a `Pay` button's edge (non-finance) → refused (9-point rounding). Named `Help` button at
    the panel edge, tap at x = 0.5 in a finance app → allowed.
11. Double tap anywhere, guard on → `a double tap (its second touch cannot be checked)`, even when the screen cannot
    be read. Guard off → sent.
12. Tap at x = NaN → `a touch at a point that is not a number`, before any screen read.
13. Screen read fails and no system panel was seen in the last 30 s → `a touch on a screen ifa cannot read`.
    Reading showed Control Center (front app unnamed) 5 s ago and nothing touched since → blind tap allowed once.
14. iPhone Duo: reading at rotation 270, touch aimed on a canvas captured at rotation 0 → `a touch aimed on a display
    other than the one checked`. Reading without a display, touch aimed on a display → same refusal.
15. Drag starting on a slider with a child `결제` (non-finance) → refused; drag starting on `구매하기` button sideways
    → refused; vertical scroll passing over `구매하기` → allowed.
16. Finance app: vertical scroll → allowed; horizontal drag → `a sideways drag in a finance app`; drag starting on an
    `adjustable` → `a slider in a finance app`; drag shorter than 10 pt on `확인` → refused as a tap.
17. On a display turned 270°, a drag up the turned screen in a finance app → allowed; across it → refused.
18. Safari with `결제하기` button visible: `ifa key Return` → ``submitting while money action `결제` is on screen``;
    tapping the keyboard's `Go` key → refused; tapping key `a` → allowed. Safari search page: Return allowed.
19. Finance app: `ifa key a` → `typing in a finance app`; `ifa type "100"` → same, clipboard untouched.
20. `ifa type --submit` where the paste brings up a pay button → result `ok: false`, `error.code` `guarded_action`,
    `text_typed: true`, `return_sent: false`, Return not sent.
21. `ifa tap` with two targets, second refused → outcome `unknown`, exit code 2, `error.code` `guarded_action`.
22. `[guard] extra_words = ["예약"]` → `예약하기` refused anywhere; `ifa stop`, then `enabled = false` → `송금` button
    tap is sent. No CLI flag, env var, MCP argument or script value changes this.
23. A batch step and a JS `tap` on a `송금` button are refused with the same `guarded_action` code; batch/script exit
    code 1.
24. `ifa button home` and `ifa launch <app>` are never refused, and the next tap re-reads the screen.
25. Screenshot over an existing 0644 file → content replaced, mode 0600, no temp file left in the folder. In a
    read-only (0500) folder → `write_failed`, existing file content unchanged.
26. Relative paths: screenshot `shot.png` sent to the daemon → `invalid_argument`; MCP `ifa_syslog` start with
    `output: "log.jsonl"` → `` `output` must be an absolute path `` without contacting a phone; record start with
    `path: "a.mp4"` → `` `path` must be an absolute path ``.
27. State folder after first CLI call is 0700; socket, daemon log, events files, DnD record, `.addr` file are 0600.
28. Syslog output to an existing 0644 file → file truncated, mode 0600; its rotated `.1` is 0600.
29. `record start` to an existing path → `write_failed`, message ends `a recording never replaces a file; choose
    another path`; no working file left.
30. During a recording, the folder holds one `.<name>.<32 hex>.ifa-part` file, mode 0600. Two recordings to the same
    new path: two working files; the first stop publishes; the second stop → `record_failed`, message
    `... already exists; the recording is kept as <working file>`, the published file is unchanged and one working
    file remains.
31. Recording to `run.mp4.part` while `run.mp4` exists → works; `run.mp4` unchanged.
32. A recording with no video → stop fails; no target and no working file remain.
33. `record start` without a path from the CLI → creates `./ifa-record-YYYYMMDDTHHMMSSmmmZ.mp4` (19-char stamp).
34. `ifa diagnose --output <existing file>` → `diagnostic_file`, message starts `cannot create`; the existing file is
    unchanged. A new report file is 0600.
35. REAL-PHONE: on a real banking app (e.g. Toss), `ifa read` and vertical scroll work; tapping `송금`, a keypad digit,
    or `확인` is refused and nothing changes on the phone.
36. `[[rules]] app = "com.example.notes", deny = ["Delete"]`: tap on `Delete` in that app → `app_rule_refused`,
    outcome `not_sent`, exit 1, `rule.index` 0, `label` `Delete`, no touch sent; the same tap in another app → sent.
    Same with `[guard] enabled = false`.
37. `allow = [{ label = "Edit" }]` → `Edit` sent, `Share` refused `not in its allow list`. `mode = "read-only"` →
    tap, drag, key and type refused; read, screenshot and launch work. `app = "*"` → applies in every app.
38. Rules loaded, screen unreadable → refused, no blind exception. Front app has no bundle id and no installed app of
    that name → `it cannot tell which app is in front`. `ifa button home` and `ifa launch` are never refused.
39. A batch whose second step taps a denied control → fails at that step, later steps not sent. A JS `tap` on it
    throws `app_rule_refused`.
40. `[[rules]]` with an unknown key, an empty `app` or `mode = "rw"` → config load fails with the path; a selector
    that does not parse → the daemon does not start, doctor shows `app_rules` failing.
41. REAL-PHONE: in Notes, with `deny = ["Delete"]`, tapping Delete on a note the test made → refused, the note stays.
42. `allow = [{ identifier = "One" }]` in a calculator whose digits are role `key` (no keyboard submit key, no
    focused field) → `One` sent, `Two` refused. A system keyboard key there with no focused field → refused.
