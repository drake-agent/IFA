# Accessibility: reading the screen

How `ifa` reads what is on the phone's screen through the accessibility service, how the replies decode, and the
element form every command prints. The tunnel, RSD and error envelope are in `device-protocol.md`; selectors, tap
settling and readList are in `scripting.md`; human output of `read` in `cli.md` (summarised in §8 here).

Attribute numbers and timings below were found by experiment on iOS 27.0.1–27.2.1 (Settings, Calculator, Notes).
REAL-PHONE: they may move between iOS versions; re-check each new major iOS with `ifa read --raw`.

## 1. Service and messages

- Service `com.apple.accessibility.axAuditDaemon.remoteAXService` from RSD, spoken over **DTX**
  (`idevice::dvt::remote_server::RemoteServerClient`), channel 0, no reply expected for our calls.
- Not offered by RSD → `the phone does not offer com.apple.accessibility.axAuditDaemon.remoteAXService`.
- One connection is kept per phone and reused for every reading.

| Direction | DTX selector | Argument | Meaning |
|---|---|---|---|
| host → phone | `clientNeedsAccessibility:` | one archived boolean `true` (`AuxValue::archived_value(true)`) | "dump the whole screen" (subscribe / request). Failure: `clientNeedsAccessibility: failed: <e>` |
| host → phone | `processDataFromHost:` | one aux **byte array**: the attribute question archive (§3) | ask one attribute of one element |
| phone → host | `processDataFromRemoteDevice:` (as the message's data string) | first aux value is a byte array: the payload (§2) | a dump, an answer or a notification |

Messages with any other data, or without a byte-array first aux value, are ignored. Payload parsing runs off the async
threads (a large payload must not stall the tunnel or timers). The connection counts as closed when a read or write
fails; then every waiter is woken.

### 1.1 What the phone does (measured)

- A request is answered in **two passes**: the first (`AXPTreeDumpTypeInitialDump`: labels, frames, roles, traits,
  values, hints, children) about 1.1 s after the request on a still screen (several seconds while something animates;
  up to 5.8 s while a list settled); the second (`AXPTreeDumpTypeAdditionalData`: identifiers and the rest) about
  0.5 s later.
- Each new request **resets** that 1.1 s quiet window. A client that re-asks once a second therefore never hears back:
  send one request and wait for it.
- The phone never answers a request sooner than **700 ms**.
- Unrequested dumps also arrive for some apps (for example on each Calculator key press, or when the Notes keyboard
  appears or hides). They
  lag behind what triggered them and can arrive after a later request, looking like its answer. After a navigation in
  Settings nothing comes unasked.
- Dumps with no element or no application arrive during animations; they are counted as **empty** and never used.
- Attribute questions are answered in tens of milliseconds and do not wait for the screen to be still.

## 2. Payload decoding (format contract)

### 2.1 Keyed archives

Every payload is a binary plist (`bplist00`) written by NSKeyedArchiver: a dictionary with `$archiver`
(`NSKeyedArchiver`), `$version` (100000), `$top` and `$objects`. Decoding rules:

- Root = `$top.root`, or the first value of `$top`. Missing `$objects` → `archive has no $objects`; missing root →
  `archive has no $top root`; not a dictionary → `archive is not a dictionary`; not a plist → `not a plist: <e>`.
- A UID points into `$objects`. UID 0 (`$null`) is null. An out-of-range UID → `archive points at missing object <i>`.
- An `$objects` entry that is a dictionary with `$class` is an instance; its class name is `$classname` of the object
  that `$class` points at. Other entries are plain values.
- Classes: `NSArray`, `NSMutableArray`, `NSSet`, `NSMutableSet`, `NSOrderedSet`, `NSMutableOrderedSet` → list of
  `NS.objects`; `NSDictionary`, `NSMutableDictionary` → ordered pairs `NS.keys[i]` → `NS.objects[i]` (keys may be
  integers); `NSString`, `NSMutableString` → `NS.string`, else UTF-8 (lossy) of `NS.bytes`, else empty;
  `NSData`, `NSMutableData` → bytes of `NS.data`; any other class → a generic object `{class, fields}` keeping every
  field except `$class` (nothing is dropped while the format is explored).
- Plain plist values map one to one (booleans, signed/unsigned integers, reals, strings, data, arrays, dictionaries);
  a date becomes its XML string form.
- **Cycles:** an object already being expanded on the current path decodes as null. Depth over **200** decodes as
  null.
- **Budget:** at most **400 000** instance expansions per archive; beyond that → `archive unfolds into too many
  objects`. (Twelve objects that all point at each other must fail on the budget within 5 s, not run 12! steps.)
- An attributed string's plain text is its `NSString` field (class name containing `AttributedString`).

### 2.2 Layers

The DTX argument is an archived `NSMutableData` whose bytes are another archive. Decode, and while the result is bytes
that start with `bplist00`, decode those; at most 4 layers, then `too many nested archive layers`. The innermost root
is an `AXPTranslatorResponse` object.

### 2.3 The translator response

| Field | Meaning |
|---|---|
| `resultData` | required (`payload is not a translator response` without it) |
| `resultData.treeDump` | present → a **dump** (§2.4) |
| `notification` (non-zero integer) | no `treeDump` → a **notification** (an announcement or screen-change notice), not a reading |
| `associatedTranslationObject`, `attribute` | no `treeDump`, notification 0 → an **answer**: element key (§2.5), attribute number, value = `resultData` (null when the element has no such attribute or is gone) |

Empty, truncated (e.g. the first half of a real payload) or non-archive bytes are errors, never panics. A payload that
cannot be understood is counted ("not understood"), logged to stderr as
`[<utc time>] accessibility payload of <n> bytes not understood: <e>`, and never stops the connection.

### 2.4 Dumps

`resultData.treeDumpType`: `AXPTreeDumpTypeInitialDump` (first pass), `AXPTreeDumpTypeAdditionalData` (second pass),
anything else ignored. `resultData.treeDump` is a list of `AXPTranslatorResponse` entries:

| `associatedRequestType` | Entry means | Use |
|---|---|---|
| 4 | the application element | `resultData` is the application's element key; mark it an application and add it to the applications list (in order, once) |
| 5 | a batch of attributes of one element | subject = `associatedTranslationObject`; `resultData` is a dictionary keyed by attribute number → value; integer keys only |
| 3 | one attribute of one element | subject's attribute `attribute` = `resultData`; kept **apart** from batch attributes (the same number does not always carry the same kind of value there) |
| 2 | one global value (attribute 129 so far) | ignored |
| other | — | ignored |

Elements are remembered in the order their first entry appeared. A dump with no elements or no applications is
**empty**.

**Merging passes.** The second pass belongs to the newest first pass only if it describes exactly the same set of
element keys; then every attribute (batch and single) it has that the first pass lacks is copied in. Elements not in
the first pass are ignored. A second pass for an older reading is dropped.

### 2.5 Element keys

An element is named by `(pid, objectID)`, read from an `AXPTranslationObject` (`pid` signed, `objectID` unsigned
64-bit). Any other class is not an element key.

## 3. Asking one attribute (`processDataFromHost:`)

The argument is built exactly like the Mac's own host cache manager's request (macOS 27): an outer archive whose root
(UID 1) is `{NS.data: <inner archive bytes>, $class: UID 2}` with object 2 the class
`{$classname: "NSMutableData", $classes: ["NSMutableData", "NSData", "NSObject"]}`; object 0 `$null`.

Inner archive `$objects`:
0. `$null`
1. request `{requestType: 2, attributeType: <attribute>, actionType: 0, clientType: 0, translation: UID 2,
   parameters: UID 0, $class: UID 5}`
2. element `{pid: <pid>, objectID: UID 3, isApplicationElement: false, didPopuldateAppInfo: true, rawElementData: UID 0,
   bridgeDelegateToken: UID 0, $class: UID 4}` (the key `didPopuldateAppInfo` is spelled as Apple spells it)
3. the integer objectID
4. `{$classname: "AXPTranslationObject", $classes: ["AXPTranslationObject", "NSObject"]}`
5. `{$classname: "AXPTranslatorRequest", $classes: ["AXPTranslatorRequest", "NSObject"]}`

Both archives: `$version` 100000, `$archiver` `NSKeyedArchiver`, `$top {root: UID 1}`, binary plist.
Acceptance: decoding the request for key `(2383, 13597625945791341321)` and attribute 21 gives an outer data layer
whose inner root is an `AXPTranslatorRequest` with `requestType` 2, `attributeType` 21 and a `translation` that is that
key.

The answer is matched by: arrived after the question, same attribute, same element key. Up to 32 unclaimed answers
are kept (oldest dropped). No answer within the caller's limit → "no answer"; a null value → "no such attribute or
element gone". Uses: the visible-children list of each application and the frame of each target (to confirm a recent
reading, `scripting.md`), and a text field's value after typing (`device-protocol.md` §11).

## 4. Taking a reading

### 4.1 Request and wait

- Opening the connection sends the first request; that moment counts as "asked".
- A **forced** reading: if the connection has delivered nothing yet and was opened less than 6.5 s ago, do not ask
  again (its answer is on the way); otherwise send a request. Then wait for a first-pass dump that arrived **at least
  700 ms after the request** (anything sooner belongs to an earlier request or is unasked). No such dump within
  **6.5 s** → ask again (unless closed or the 14 s total passed). The whole reading gives up after **14 s**.
- A reading with a **maximum age** returns the latest first-pass dump if it is that young and not older than the last
  "something changed the screen" mark (every gesture, launch and type sets the mark); else it is a forced reading.
- Defaults: commands that follow closely (scripts, batches) accept a reading up to **1500 ms** old
  (`IFA_REUSE_MS` overrides); `ifa read --max-age-ms <n>` accepts `n`; `ifa read` without it forces.
- An arriving first pass is **answered** when a request was due and it came ≥ 700 ms after that request; otherwise it
  is recorded as **unasked** (time kept; commands use it to double-check readings in apps that send unasked dumps).
- A dump being parsed or stored never blocks readers; the newest 32 arrival times are kept.

### 4.2 Second pass (`--full`, `--raw`)

After the first pass, wait up to **2.5 s** for its second pass. If a newer first pass replaced it (and time is left),
take that newer reading (max age 5 s) instead. If the second pass stays away (seen right after input), force one more
reading, once; then go on without identifiers.

### 4.3 Failures and the axauditd restart

If the connection closed during the wait, reconnect and retry, at most 2 times. Otherwise classify what came during
**this** reading on the connection that is up:

| Seen during the reading | Stall |
|---|---|
| nothing at all | silent |
| only empty dumps (≥ 1), nothing not-understood | empty-only (also what a locked phone might send) |
| any not-understood payload | none: the parser, not the daemon |

On empty-only, ask lockdown `PasswordProtected` (`device-protocol.md` §8). The phone's accessibility daemon `axauditd`
is ended so the phone starts a fresh one when there is a stall, the phone is not known to be locked, and none of these
holds (first that applies is the reason, reported as `ax_restart_skipped`):

| Reason (exact) | When |
|---|---|
| `it was already ended once during this reading` | already restarted in this reading |
| `the home screen or a system panel was in front` | the last complete reading showed the home screen, Control Center or another system panel (`scripting.md` defines "system UI") — Control Center during a screen recording gets no answer from a new daemon either |
| `ending it last time did not help` | a previous restart was followed by no successful reading (cleared by the next successful reading) |
| `it was ended less than 2 minutes ago` | last restart < 120 s ago |
| `[daemon] restart_accessibility = false` | config (default true) |
| `ending it failed` | the restart itself failed |

Restart: find the process whose executable path (normalised, `device-protocol.md` §12) ends with `/axauditd`
(none → `axauditd is not among the phone's processes`); send **SIGABRT (6)** (so the phone writes a crash report with
every thread's backtrace, Settings → Privacy & Security → Analytics & Improvements → Analytics Data, `axauditd-…`),
wait 1.5 s, send **SIGKILL (9)** (errors ignored); drop the accessibility connection, wait 500 ms, restart the 14 s
clock and read again. stderr: `[<utc>] the phone's accessibility daemon <how> for <s> s; ended it (pid <pid>) so the
phone starts a new one` where `<how>` is `gave no answer` or `sent only empty answers (<n>)`; on failure
`[<utc>] the phone's accessibility daemon <how> for <s> s and could not be restarted: <e>`. A restart that did not
help marks it unhelpful (after about six ends in ten minutes the phone stopped starting it until locked and unlocked).
The daemon was seen silent for 25 minutes (three empty answers per reading) on an unlocked phone showing Settings; a
new daemon answered at once.

The final failure is `ax_timeout` (`not_sent`), message
`no accessibility tree within <ms> ms (<empty> empty, <unparsed> not understood)`, field `phone_locked`
(`true`/`false`/`null`), and hint:

| Case | English hint | Korean hint |
|---|---|---|
| locked | `The phone is locked. Unlock it.` | `폰이 잠겨 있습니다. 잠금을 풀어 주세요.` |
| stall, system UI in front | ``The phone's screen-reading service is not answering, and the home screen or a system panel such as Control Center is in front. Control Center cannot be read while the screen is being recorded. Close it with `ifa button home` or bring an app up with `ifa launch`, then read again; both go out without a reading.`` | ``폰의 화면 읽기 서비스가 응답하지 않습니다. 홈 화면이나 제어 센터 같은 시스템 화면이 앞에 있습니다. 화면 기록 중에는 제어 센터가 읽히지 않습니다. `ifa button home`으로 닫거나 `ifa launch`로 앱을 띄운 뒤 다시 읽으세요. 이 두 명령은 화면을 못 읽어도 나갑니다.`` |
| stall, restart unhelpful | `The phone's screen-reading service did not answer after a restart either. Lock the phone and unlock it again.` | `폰의 화면 읽기 서비스를 다시 띄워도 응답이 없습니다. 폰을 잠갔다가 다시 풀어 주세요.` |
| other stall | `The phone's screen-reading service (axauditd) is not answering. The phone is not locked. Try again shortly; ifa restarts that service at most every 2 minutes.` | `폰의 화면 읽기 서비스(axauditd)가 응답하지 않습니다. 폰이 잠긴 것은 아닙니다. 잠시 뒤 다시 시도하세요. ifa가 2분에 한 번까지 그 서비스를 다시 띄웁니다.` |
| no stall (not understood) | ``The screen-reading answers were not understood. Look with `ifa read --raw`.`` | ``화면 읽기 응답을 이해하지 못했습니다. `ifa read --raw`로 확인하세요.`` |

The three stall cases also carry `ax_restart_skipped` (empty string when a restart was tried).

### 4.4 Screen size retries

A reading taken while an app comes to the front can lack the application frame (size 0). Up to 3 readings are taken
(forced after the first); if all have no size, the last one gets the size of the last reading that had one. On a phone
with several displays, the display in use is asked after each reading (`media.md`); when it cannot be told the reading
still succeeds, without a display, and `ifa read` adds `warning` `{code: "display_unknown", message: "the display in use
could not be told (<why>); the screen size may be that of the other display", hint}` with hint EN `If the phone is
folding or unfolding, wait a moment and read again with `ifa read`. Gestures check the display again before they are
sent, and points from this reading are not sent until the screen is read again.`

## 5. Building the element list

### 5.1 Attributes

| Number | Meaning | Output |
|---|---|---|
| 3 | label (string or attributed string) | `label` |
| 33 | label as plain string | `label` when 3 has no text |
| 8 | every child (on screen or not) | tree |
| 9 | children the phone considers visible | tree |
| 21 | frame, an `NSValue` whose `NS.rectval` is `{{x, y}, {w, h}}` in logical points | `frame` |
| 23 | hint | `hint` |
| 25 | accessibilityIdentifier (second pass only) | `identifier` |
| 26 | is an accessibility element | not used |
| 45 | role number | `role` (refines) |
| 46 | role description text | not used |
| 53 | value (field text, `1`/`0` of a switch, slider percent) | `value` |
| 77 | UIAccessibilityTraits bits | `traits`, `enabled`, `selected`, `focused`, `role` |

Observed and ignored: 1 (activation point), 13 (custom actions), 43 and 48 (further frames), 61 (another role-like
number), 73 (language), 78 (trait descriptions), 87 and 88 (alternative labels), 128 (a pointer string). All numbers, known or not, appear in
`--raw`.

Attributes are read from the **batch** attributes; single answers only appear in `--raw` as `single_<n>`.

### 5.2 Text rules

- **Label, identifier, hint:** a string (or attributed string's text) trimmed of whitespace; empty after trimming →
  absent.
- **Value:** kept exactly, including `""` and whitespace-only strings (an empty field is distinct from a missing
  value); integers and reals print as their decimal text (`0` → `"0"`); null, booleans and unknown objects → absent.
- **Frame:** the four numbers parsed from the rect string (separators `{ } ,` and whitespace), each rounded to one
  decimal (`168.66666666666669` → `168.7`); not exactly four finite numbers → no frame
  (`{{nan, 0}, {1, 1}}` and `{1, 2}` have none).

### 5.3 Traits

| Bit | Name | Bit | Name |
|---|---|---|---|
| 0 | `button` | 12 | `adjustable` |
| 1 | `link` | 13 | `direct_interaction` |
| 2 | `image` | 14 | `causes_page_turn` |
| 3 | `selected` | 15 | `tab_bar` |
| 4 | `plays_sound` | 16 | `header` |
| 5 | `keyboard_key` | 18 | `text_entry` |
| 6 | `static_text` | 21 | `editing` |
| 7 | `summary` | 24 | `secure_text` |
| 8 | `not_enabled` | 27 | `back_button` |
| 9 | `updates_frequently` | 28 | `tab_button` |
| 10 | `search_field` | 53 | `toggle` |
| 11 | `starts_media` | | |

`traits` lists the names of set bits in this table's order; other bits are dropped. `enabled` = not `not_enabled`;
`selected` = `selected` bit; `focused` = `editing` bit (the text element that has the keyboard). Seen on device:
`text_entry`/`editing` (Notes body while typing), `search_field` (Settings), `back_button`, `toggle` (Settings
switches), `not_enabled` (Notes share on an empty note), `keyboard_key` (keyboard, Calculator); not yet seen:
`secure_text`, `tab_button`. Example: 8724152321 → `["button", "back_button"]`; 9007207844675649 →
`["button", "static_text", "toggle"]`.

### 5.4 Role

First rule that matches:

1. application element, or role number 1 → `application`
2. `secure_text` → `secure_text_field`
3. `search_field` → `search_field`
4. `text_entry` → `text_field`
5. `toggle`, or role number 3 → `switch`
6. `keyboard_key` → `key`
7. `tab_button` → `tab`
8. `adjustable` → `adjustable`
9. `link` → `link`
10. `button`, or role number 2 → `button`
11. `header` → `header`
12. `image` → `image`
13. `static_text` → `text`
14. `tab_bar` → `tab_bar`
15. has a label or a non-blank value → `text`, else `other`

Examples: (1, 0, application) → `application`; (3, 9007207844675649) → `switch`; (15, 146029151232) → `search_field`;
(2, 8589934657) → `button`; (6, 8590000192) → `header`; (14, 146028888064, with text) → `text`; (none, 0, no text) →
`other`.

### 5.5 Tree walk

- **Screen size** = the largest `x + w` and `y + h` over the applications' frames (on a multi-display phone the active
  display's size instead, `media.md`).
- Walk depth-first from each application in the phone's order, children in the phone's order. Children = attribute 9
  (visible) if non-empty, else 8; with `--all`, 8 first, else 9. Each element is visited once. Elements the phone
  described but no application reaches are visited afterwards, in arrival order, at depth 1 with no parent.
- `depth`: 0 for an application, parent + 1 below. `parent`: the parent's `id`; absent for an application or an orphan.
- **On screen:** with a known size, the frame must overlap the screen rectangle (an edge-touching frame does not); with
  size 0, a frame of positive area; no frame → only applications. Off-screen non-application elements are left out
  unless `--all` (`on_screen: false`). Children of a skipped element are still walked.
- **Handle (`id`):** stable for the element's life and identical between the two passes. 8 lower-case hex digits:
  `h = objectID XOR (objectID >> 32) XOR (pid << 17)` (64-bit, wrapping), `h = h × 0x9E3779B97F4A7C15` (wrapping),
  `id = top 32 bits of h` as `%08x`. A collision within one reading appends `x` until unique.
- **Apps:** one entry per application element: `{pid, name}`; `name` = its label (absent for the system's own surfaces,
  e.g. the home screen); `bundle_id` is never filled from the reading (absent).

### 5.6 Element JSON (output contract)

Keys in this order; optional keys are omitted when absent/false as noted:

| Key | Type | Omitted when |
|---|---|---|
| `id` | string | never |
| `role` | string | never |
| `label` | string | absent |
| `value` | string | absent (an empty string is printed) |
| `identifier` | string | absent |
| `hint` | string | absent |
| `frame` | `{x, y, w, h}` numbers | no frame |
| `traits` | list of names | never (may be `[]`) |
| `enabled` | bool | never |
| `selected` | bool | false |
| `focused` | bool | false |
| `parent` | string | application / orphan |
| `depth` | integer | never |
| `pid` | integer | never |
| `on_screen` | bool | never |
| `raw` | object | without `--raw` |

`raw`: every batch attribute as `"<n>": <json>` and every single answer as `"single_<n>": <json>`. JSON of decoded
values: null, bool, integers, reals (non-finite → null), strings; data → `{"$data": <byte count>}`; lists; dictionaries
with keys as strings (integer keys as decimal text); objects → `{"$class": <name>, <fields>…}`.

### 5.7 Helpers commands rely on

- **Point lookup:** the smallest-area non-application element whose frame contains the point (edges inclusive).
- **Signature** (to tell whether the screen changed): per element `(role, label, value, frame rounded to whole
  points)`, handles ignored. An element whose value went from missing to `""` changes the signature.
- **Summary** (for error reports): `{apps: [names], element_count, labels: first n non-application labels}`.

## 6. Focus and navigation

There is no VoiceOver-style cursor or focus navigation: nothing is moved on the phone to read it. "Focused" means the
`editing` trait. The field for typing is the single element with `focused`; zero or several → `no_focused_field`
(`device-protocol.md` §11). Elements below the visible part of a list are reachable only by scrolling
(`scroll --until`, `scripting.md`), because many apps leave off-screen rows out of the tree. Some elements carry their
value in the identifier (Calculator's display: `StandardInputView;value:408`, no label).

## 7. `ifa read` result

Fields: `screen` `{width, height}`, `apps`, `count`, `pass` (`full` when `--full` or `--raw` was asked or any element
has an identifier, else `initial`), `seq` (number of first-pass dumps received on this connection), `elements`, and
`warning` (§4.4) when the display could not be told. `--app` keeps only the front application (the first listed) and
its elements. `--all` includes off-screen elements; `--raw` adds `raw`; `--full` waits for the second pass;
`--max-age-ms` accepts a cached reading.

## 8. Human tree format

`ifa read` without JSON prints a header line `<app names joined by ", ">  <width>x<height>  <count> elements`, then one
line per element indented two spaces per depth:

`<role padded to 13>[ "<label>"][ = "<value>"][ #<identifier>][  @<x>,<y> <w>x<h>][  (disabled)][  (selected)][  (focused)][  (off screen)]  [<id>]`

Numbers print as JSON numbers (`16`, `93.7`, `430`). Owned by `cli.md`; repeated here because the tree dump is the
main thing users read.

## 9. Debug aids

- `IFA_TRACE=1`: every request, dump, answer and notification with a millisecond clock to the daemon log.
- `IFA_DUMP_DIR=<dir>`: keep the last 8 raw payloads as `payload-<n mod 8>.raw.bin` and each payload that failed to
  parse as `failed-<n>.raw.bin`. They hold whatever is on screen: test screens only, delete afterwards.

## Acceptance tests

Data: `acceptance-data/calculator-initial.bin` (first pass) and `acceptance-data/calculator-additional.bin` (second
pass), one real reading of Calculator showing 408 (iOS 27.0.1, Korean UI). Each file is the raw byte array from one
`processDataFromRemoteDevice:` message.

1. Initial file → a dump of kind initial pass with exactly one application `(37894, 11947042753945729747)` and 25
   elements. Additional file → kind second pass, same 25 keys (`same elements` true).
2. Building the initial pass (default options) → screen 430 × 932, `apps[0].name` `계산기`, 25 elements, the first
   `application`, and no element has an identifier.
3. The full expected list (initial pass merged with the second pass; `id` by §5.5; every non-application element has
   `depth` 1 and `parent` `b005ab59`; every element `enabled: true`, `on_screen: true`, `pid` 37894). Identifiers
   appear only after merging; hints are already in the initial pass.

| id | role | label | identifier | frame x, y, w, h | traits |
|---|---|---|---|---|---|
| b005ab59 | application | 계산기 | — | 0, 0, 430, 932 | [] |
| 808012d5 | button | 기록 | SidebarButton | 24, 63, 36, 36 | button |
| 8e205a7e | button | 모드 변경 | Mode: basic; unitConversion: false | 370, 63, 36, 36 | button |
| f523cd12 | other | — | StandardResultView | 16, 251.3, 398, 42 | [] |
| 7380a6d4 | other | — | StandardInputView;value:408 | 16, 289, 398, 97 | [] |
| 935beddd | key | 삭제 | Delete | 16, 388, 93.7, 90 | keyboard_key |
| e12d794e | key | 모두 지우기 | AllClear | 117.7, 388, 93.7, 90 | keyboard_key |
| 0fed5f6c | key | 퍼센트 | Percent | 219, 388, 93.7, 90 | keyboard_key |
| 68e24886 | key | 나누기 | Divide | 320.7, 388, 93.7, 90 | keyboard_key |
| d4947228 | key | 7 | Seven | 16, 486, 93.7, 90 | keyboard_key |
| 64cdf285 | key | 8 | Eight | 117.7, 486, 93.7, 90 | keyboard_key |
| d4c9f4ab | key | 9 | Nine | 219, 486, 93.7, 90 | keyboard_key |
| 7c7dd816 | key | 곱하기 | Multiply | 320.7, 486, 93.7, 90 | keyboard_key |
| 0da33e56 | key | 4 | Four | 16, 584, 93.7, 90 | keyboard_key |
| 5100ca0b | key | 5 | Five | 117.7, 584, 93.7, 90 | keyboard_key |
| a040794c | key | 6 | Six | 219, 584, 93.7, 90 | keyboard_key |
| a5072594 | key | 빼기 | Subtract | 320.7, 584, 93.7, 90 | keyboard_key |
| 620b91b4 | key | 1 | One | 16, 682, 93.7, 90 | keyboard_key |
| 5ce0272b | key | 2 | Two | 117.7, 682, 93.7, 90 | keyboard_key |
| ccfb884d | key | 3 | Three | 219, 682, 93.7, 90 | keyboard_key |
| 79530a8c | key | 더하기 | Add | 320.7, 682, 93.7, 90 | keyboard_key |
| 1fd05a3b | key | 부호 변경 | Negate | 16, 780, 93.7, 90 | keyboard_key |
| b0d6bdd9 | key | 0 | Zero | 117.7, 780, 93.7, 90 | keyboard_key |
| 71520f29 | key | 점 | Decimal | 219, 780, 93.7, 90 | keyboard_key |
| 6d274eaa | key | 등호 | Equals | 320.7, 780, 93.7, 90 | keyboard_key |

   Hints: `삭제` → `마지막 자리 또는 마지막에 입력된 연산을 삭제합니다(또는 길게 눌러서 모두 삭제합니다).`;
   `부호 변경` → `특정 값의 부호를 변경합니다.`; all others none. No element has a `value`. Role numbers: application 1,
   the two views 4, all others 2.
4. Selector `7` (`scripting.md`) on the initial pass → one element, role `key`, frame (16, 486, 93.7, 90), enabled,
   parent = the application's `id`, depth 1. Selector `부호 변경` → hint as above.
5. Merged: `id=Equals` → one element labelled `등호`; `id/^StandardInputView/` → one element, identifier
   `StandardInputView;value:408`, no label.
6. Handles are identical in the initial and merged builds, unique, and `id=<handle of element 5>` finds that element
   with the same label. The hex values in item 3 come from the §5.5 formula; keep the formula so handles stay
   comparable across versions.
7. `--raw` on the initial pass: element 1's `raw` has keys `"21"` and `"77"`.
8. Point (367, 825) → the element labelled `등호`; point (215, 20) → none (only the application covers it).
9. `""`, `b"bplist00"` and the first half of `calculator-initial.bin` → parse errors, no panic.
10. Archive unit cases: an NSDictionary `{3: "설정", 21: NSValue{NS.rectval: "{{0, 0}, {430, 932}}"}}` decodes to
    ordered pairs with integer key 3 → `설정` and key 21 → object of class `NSValue` with that rect string; an object
    pointing at itself and at UID 0 decodes both fields as null; 12 mutually linked objects with a budget of 50 000 fail
    with `too many objects` in under 5 s; `hello` is not an archive.
11. Value text: `""` → `""`, `" \n "` → `" \n "`, `"  hello  "` → `"  hello  "`, integer 0 → `"0"`, null / false /
    unknown object → absent; label text of `"  hello  "` → `hello`. An application element with value `""` prints
    `value: ""` and its signature differs from the same element with no value.
12. Rects: `{{20, 59}, {44, 44}}` → (20, 59, 44, 44); `{{168.66666666666669, 70.666666666666657}, {92.3, 20.67}}` →
    x 168.7; a frame at y 1000 on a 430 × 932 screen is off screen, one at y 900 with height 50 is on screen.
13. Attribute question archive (§3) for key `(2383, 13597625945791341321)`, attribute 21, round-trips as stated.
14. Stall classification: (0 empty, 0 not understood) → silent; (3, 0) → empty-only; (0, 1) and (2, 1) → no stall.
15. Fake DTX peer: a first pass arriving 300 ms after a request is not taken as its answer (recorded unasked); one
    arriving 1.1 s after is; a peer that answers only when no request came in the last 1.1 s still answers when the
    client waits 6.5 s between requests.
16. REAL-PHONE: `ifa read` on Settings answers within about 1–2 s; `ifa read --full` includes identifiers; a reading
    after Calculator keys shows them. Calculator sent unasked dumps on each key on earlier iOS; iOS 27.2 sent none.
17. REAL-PHONE: with `axauditd` stopped answering (rare; seen after long Wi-Fi sessions), one reading ends it and the
    next reading succeeds; a second stall within 2 minutes is reported with
    `ax_restart_skipped: "it was ended less than 2 minutes ago"`.
