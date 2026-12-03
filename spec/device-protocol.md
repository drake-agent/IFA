# Device protocol: discovery, pairing, tunnel, services, input

How `ifa` reaches one iPhone and talks to it. Everything here is behavior and wire contracts. Reading the accessibility tree is in `accessibility.md`; screenshots, screen
recording, the display-stream media session's own negotiation and the iPhone Duo geometry are in `media.md`; the
resident process, its IPC and command budgets are in `daemon.md`; the result envelope and exit codes are in `cli.md`.

All user-visible text in this file is a contract. Text has an English and a Korean form; the language is chosen as
`cli.md` / `config-env.md` say (`IFA_LANG`). Both forms are quoted where a user sees them.

## 1. Crates and features

`idevice = "=0.1.68"` with exactly these features:

`usbmuxd`, `tcp`, `core_device_proxy`, `rsd`, `xpc`, `core_device`, `display_stream`, `dvt`, `amfi`,
`mobile_image_mounter`, `cryptexd`, `tss`, `heartbeat`, `syslog_relay`.

Public `idevice` APIs the behavior below relies on (paths as the crate exports them):

| Purpose | API |
|---|---|
| usbmuxd address, connection, pair record | `idevice::usbmuxd::{UsbmuxdAddr::from_env_var, UsbmuxdAddr::connect, UsbmuxdConnection::get_pair_record, UsbmuxdDevice, Connection, RawPacket}`; `UsbmuxdDevice::to_provider` |
| Direct TCP to the phone's lockdown | `idevice::provider::TcpProvider { addr, scope_id, pairing_file, label }` |
| Lockdown | `idevice::lockdown::LockdownClient::{connect, start_session, get_value, set_value, stop_session}` |
| Heartbeat (Wi-Fi) | `idevice::heartbeat::HeartbeatClient::{connect, get_marco, send_polo}` |
| Tunnel | `idevice::core_device_proxy::CoreDeviceProxy::{connect, tunnel_info, into_tunnel}` |
| Service list | `idevice::rsd::RsdHandshake::new` (its `services` map: name → port, features) |
| DTX (accessibility) | `idevice::dvt::remote_server::RemoteServerClient::{call_method, read_message}`, `idevice::dvt::message::AuxValue` |
| XPC (CoreDevice services) | `idevice::RemoteXpcClient`, `idevice::xpc::Dictionary`, `idevice::RsdService` |
| HID | `idevice::core_device::{UniversalHidServiceClient, IndigoHidClient, HidSurface, TouchscreenContact, KeyboardUsage, MainKeyboardService, ButtonState, build_touchscreen_report, build_multitouch_report, TOUCHSCREEN_STATE_CONTACT, TOUCHSCREEN_STATE_RELEASE, DIGITIZER_SURFACE_MAIN_TOUCHSCREEN}` |
| Media gate for input | `idevice::core_device::{build_screen_audio_offer, build_start_audio_parameters}` (see `media.md`) |
| App service | `idevice::core_device::AppServiceClient::{list_processes, send_signal, list_apps, stream_apps}` |
| Clipboard | `idevice::core_device::{PasteboardServiceClient, GENERAL_PASTEBOARD, DataInclusionPolicy, PasteboardPayload}` |
| DDI | `idevice::services::cryptexd::{Cryptex1Assets::load, install_ddi, installed_ddi}`; `idevice::mobile_image_mounter::ImageMounter::{connect, query_developer_mode_status, mount_personalized}` |
| Developer Mode switch | `idevice::amfi::AmfiClient::reveal_developer_mode_option_in_ui` |

The media-stream bring-up for input follows the public `coredevice_stream` example of `idevice` (MIT).

### 1.1 The userspace TCP stack

Everything after the tunnel is opened runs over a software TCP/IP stack on top of the CoreDevice tunnel (no root, no
`utun` interface, no Xcode tunnel). `ifa` depends on the `jktcp` crate (0.1.8, MIT), vendored in `vendor/jktcp`. Facts the stack keeps:

- Retransmission: first retransmission timeout 200 ms, doubling up to a 6.4 s cap, at most **14** retransmissions:
  resends keep coming every 6.4 s through about 63.8 s and the connection is given up only at about 70.2 s without an
  acknowledgement, so a link that comes back at 60 s is resent to.
- MSS = tunnel MTU − 60 (room for IPv6 and TCP headers).
- The stack must also offer: connect to a port on the phone's tunnel address; bind a UDP socket and receive datagrams
  (the media stream, `media.md`); the host and peer tunnel addresses; a "task ended" signal visible to the owner;
  a stream that resets (RST) instead of closing when dropped (used by syslog, `syslog.md`); an orderly close of the
  whole stack.
- `IFA_PCAP=<folder>`: write every packet of each tunnel to `<folder>/tunnel-<unix ms>.pcap`. A failure to start the
  capture is a warning, never a failure of the tunnel.

## 2. Discovery

### 2.1 usbmuxd

- Address: `USBMUXD_SOCKET_ADDRESS` when set (a `host:port` TCP address or a socket path, as
  `UsbmuxdAddr::from_env_var` reads it), else the platform default. An unparsable value fails with
  `invalid USBMUXD_SOCKET_ADDRESS`.
- Every usbmuxd message uses the plist framing: a 16-byte header of four little-endian `u32`
  `[total length including header, version = 1, message type = 8 (plist), tag]`, then an XML plist.
- Client label everywhere (usbmuxd `ClientVersionString`, lockdown label, provider label): `ifa`.

**ListDevices.** Request body `{MessageType: "ListDevices", ClientVersionString: "ifa", kLibUSBMuxVersion: 3}`,
tag 0. The reply header must say version 1, type 8, tag 0, else the error is
`unexpected ListDevices response header`. A total length outside 16 … 16 MiB fails with
`invalid ListDevices frame length <n>` before any body is read or allocated. The whole exchange has a 4 s limit and is
recorded as the step `usbmuxd.ListDevices` (step errors read `usbmuxd.ListDevices: <error>` or
`usbmuxd.ListDevices: timed out after 4000 ms`; connecting to usbmuxd failing reads `usbmuxd.connect …`).

The library's own device listing is not used, because it drops IPv6 scope ids and malformed rows silently. Rows are
read from `DeviceList` as follows:

| Row field | Use |
|---|---|
| `DeviceID` (unsigned) | usbmuxd device id; missing → row error `missing DeviceID` |
| `Properties.SerialNumber` (non-empty string) | the UDID; missing/empty → `missing SerialNumber` |
| `Properties.ConnectionType` | `"USB"`, `"Network"`, anything else = unknown; missing → `missing ConnectionType` |
| `Properties.NetworkAddress` (data) | required when `Network`; missing → `missing NetworkAddress` |
| `Properties.InterfaceIndex` (unsigned) | fallback IPv6 scope, default 0 |

`NetworkAddress` is a raw socket address:
- Family: if byte 0 is 16 or 28 (BSD `sa_len`), the family is byte 1; otherwise bytes 0–1 little-endian.
- Family 2 (IPv4) with at least 16 bytes: the address is bytes 4–7.
- Family 30, 10 or 23 (IPv6 on Darwin, Linux, Windows) with at least 28 bytes: address bytes 8–23, scope id
  bytes 24–27 (native endian). A zero scope takes `InterfaceIndex`. For a link-local address whose bytes 2–3
  (big-endian) are non-zero and either the scope is 0 or equal to that value: the scope becomes that value and bytes
  2–3 are cleared (BSD embedded scope).
- Anything else: `unsupported or truncated network socket address (family <f>, <n> bytes)`; fewer than 2 bytes:
  `missing socket address family`.

A bad row becomes a warning `DeviceList[<i>]: <reason>` and does not hide good rows; warnings are recorded as a
`discovery` event. A reply with no `DeviceList` array fails with `ListDevices response has no DeviceList array`. A
non-empty list where every row is bad fails with `no usable DeviceList entries: <warnings joined by "; ">`.

A phone reachable both ways appears twice (once `USB`, once `Network`).

### 2.2 Wi-Fi address

A Wi-Fi address is an IP plus an IPv6 interface scope, written `192.0.2.1`, `2001:db8::1` or `fe80::1234%12`.
Rules (each failure text is exact):

| Input | Error |
|---|---|
| unspecified (`0.0.0.0`, `::`) or multicast | `use a unicast iPhone address` |
| IPv4 with `%scope` | `an IPv4 address cannot have an interface scope` |
| IPv6 link-local without a non-zero numeric scope (`fe80::1`, `fe80::1%0`) | `a link-local IPv6 address needs a numeric interface, e.g. fe80::1%12` |
| non-numeric scope (`fe80::1%name`), host names (`host.local`) | parse error |

Display form round-trips (`fe80::1234%12` stays `fe80::1234%12`); the socket address for port 62078 of
`fe80::1234%12` is `[fe80::1234%12]:62078`.

### 2.3 Saved address

- File `<state dir>/<UDID>.addr`, content = the display form of the address (whitespace trimmed on read).
- A UDID is valid when it is 1–128 ASCII letters, digits or `-`. An invalid UDID has no saved address and saving one
  fails (`invalid UDID`).
- Written atomically: a private temp file `<UDID>.addr.<uuid>.tmp` in the same folder, then rename; on any failure
  the temp file is removed and the previous content stays.
- Saved only after a Wi-Fi route was authenticated (paired session, matching UDID, heartbeat answered) **and** the
  command that used it finished its connection setup. An address that was only discovered is never saved.

### 2.4 Candidates and their order

For the selected UDID, connection candidates are built from the latest discovery and the saved address:

1. USB rows for the UDID.
2. `Network` rows for the UDID (source `usbmuxd`), duplicates removed, IPv4 before IPv6.
3. The saved address (source `cached_wifi_address`) unless it equals one already listed.

`IFA_PREFER=wifi` (case-insensitive) puts the Wi-Fi candidates first, then USB. Any other value or unset: USB first.

A failed discovery query does not block the saved address. With no candidates:
- discovery failed: `device <udid>: discovery failed (<error>); no cached Wi-Fi address`
- otherwise: `device <udid> is not connected (usbmuxd does not list it); no cached Wi-Fi address`

Candidates are tried in order. Only connection setup falls through to the next candidate; a user's command is never
run twice. When all fail: `no usable connection: <desc>: <error>; <desc>: <error>…` where `<desc>` is `USB` or
`TCP <address> (<source>)`, wrapped with `discovery unavailable: <error>` or
`connection candidates for <udid> failed`.

### 2.5 Opening a candidate

**USB:** the usbmuxd provider for that device (label `ifa`); usbmuxd `Connect` carries lockdown and services.

**Wi-Fi (any source):** never through usbmuxd `Connect` (a test fails if a `Connect` request is seen for a Wi-Fi
route).
1. Read the pairing record from usbmuxd (`ReadPairRecord` for the UDID, step `usbmuxd.ReadPairRecord`, 12 s). Failure:
   `no readable pairing record for device <udid>`.
2. Direct TCP provider to the address, with the IPv6 scope, the pairing record and label `ifa`.
3. Identity check, 25 s overall: lockdown connect (`wifi_connect_failed`: `cannot reach the iPhone's lockdown
   service: <e>`), pairing record (`not_paired`: `cannot read the pairing record: <e>`), `StartSession`
   (`wifi_session_failed`: `cannot start a paired Wi-Fi session: <e>`), then `GetValue UniqueDeviceID` (required;
   empty or missing → `wifi_identity_unavailable`: `the paired session did not return a device UDID`),
   `ProductVersion` and `ProductType` (optional). `StopSession` with a 2 s limit. Whole check over 25 s →
   `wifi_connect_failed`: `direct Wi-Fi identity check timed out`. Identity is never read through an unauthenticated
   `GetValue`.
4. The UDID must equal the selected one, compared case-insensitively, else
   `paired-session UDID does not match the selected iPhone`.
5. Start the heartbeat (§4). Record a `route` event `{udid, transport: "tcp", source, address}`.

### 2.6 Which phone

`--udid`, then `IFA_UDID`, then `udid` in `config.toml`, then the only phone usbmuxd lists (USB and Wi-Fi rows of one
UDID count once). None: `no_device` / `no iPhone is connected`. Several: `multiple_devices` / `<n> iPhones are
connected` with `devices` (the summarized list). usbmuxd unreachable: `usbmuxd_unreachable`. A `device_selection`
event is recorded. Hints:

| Code | English hint | Korean hint |
|---|---|---|
| `no_device` | `Plug the phone in, or put it on the same LAN and wake it. For a USB-paired phone missing from discovery, verify and save its address with `ifa --udid <UDID> connect --ip <phone IP>`. First time? Run `ifa setup`.` | `폰을 USB로 연결하거나 컴퓨터와 같은 LAN에 두고 화면을 켜 주세요. USB로 신뢰한 폰이 검색되지 않으면 `ifa --udid <UDID> connect --ip <폰 IP>`로 주소를 검증·저장하세요. 처음이라면 `ifa setup`을 실행하세요.` |
| `multiple_devices` | ``Pick one with `--udid <UDID>` or put `udid = "…"` in ~/.config/ifa/config.toml.`` | ``--udid <UDID>`로 하나를 고르거나 ~/.config/ifa/config.toml에 `udid = "…"`를 적으세요.`` |

### 2.7 `ifa devices`

Summary: one entry per UDID; `connection` is `usb` if any USB row exists, else `wifi` (`Network`), else `unknown`.
The saved address of the **selected** UDID (flag, `IFA_UDID`, config) is added as a `wifi` entry when discovery does
not list it; saved addresses of other UDIDs are never shown or contacted.

Each entry: `udid`, `connection`, `source` (`usbmuxd` | `cached_wifi_address`), `transport` (`tcp` for Wi-Fi,
`usbmuxd` for USB), `listed_by_usbmuxd`, `ip` (cached entries and Wi-Fi routes). Entries that may be contacted (all
when nothing is selected, else only the selected one) also get: `paired` (pair record readable within 4 s),
`ios_version`, `model` (from the route: Wi-Fi identity, or lockdown `ProductVersion`/`ProductType` with 8 s connect and
5 s per value), `ready` (= paired and version known), `state` (`not paired` | `unreachable` | `ready`), and on route
failure `connection_error`. When paired, the route is opened and `connection`, `transport`, `source`, `ip` reflect it.
Other entries: `state: "not selected"`, `ready: false`. Top level: `count`, `selected`, `devices`,
`discovery_error` (string or null), `discovery_warnings`. Empty list and discovery failed → `usbmuxd_unreachable`.

### 2.8 `ifa connect --ip <address>`

Registers a paired phone's address when discovery is empty.
1. Validate the UDID (`invalid_argument`: `UDID must contain only ASCII letters, digits and hyphens`) before touching
   anything; no file is created.
2. Read the pairing record (failure → `not_paired`: `cannot get this phone's pairing record: <e>`), run the identity
   check (§2.5 step 3; its failures carry the hint below).
3. Mismatching UDID → `wifi_device_mismatch`: `the address belongs to a different iPhone` with `expected_udid`,
   `observed_udid`.
4. Save atomically (§2.3); failure → `connection_save_failed`: `cannot save the verified address: <e>`.
5. Stop a running daemon for that UDID (it may hold a tunnel to the old address).

Success fields: `udid`, `connection: "wifi"`, `source: "direct_ip"`, `ip`, `paired: true`, `udid_verified: true`,
`address_saved: true`, `ios_version`, `model`, `hint`, `daemon_stopped` (bool). Any failure keeps the previous saved
address byte for byte. All failures are `outcome: "not_sent"`, exit code 1.

Identity-failure hint: EN `Wake and unlock the iPhone, confirm its IP address, and pair by USB first if needed.` /
KO `아이폰을 깨워 잠금을 풀고 IP 주소를 확인하세요. 처음 연결한다면 USB로 연결해 이 컴퓨터를 신뢰해야 합니다.`
Success hint: EN `Address saved. Use the same UDID for read, doctor, MCP and scripts. Check developer-service readiness
with doctor.` / KO `주소를 저장했습니다. 이후 같은 UDID로 read·doctor·MCP·스크립트를 실행할 수 있습니다. 개발자 서비스 준비 상태는 doctor로 확인하세요.`

## 3. Pairing records

Pairing records always come from Apple's store through usbmuxd `ReadPairRecord`; `ifa` never pairs a phone and never
writes a pairing record. "Paired" means the record is readable. Pairing a new phone is done by the user (USB, "Trust
This Computer").

## 4. Heartbeat (Wi-Fi only)

On a Wi-Fi route, service connections (CoreDeviceProxy, AMFI, the image mounter) are dropped by the phone when no
client replies to its heartbeat. `ifa` owns the heartbeat for every Wi-Fi route.

- Service `com.apple.mobile.heartbeat` over lockdown.
- Start: connect (step `Heartbeat`), wait for the first Marco up to **10 s** (`Heartbeat Marco`), send Polo
  (`Heartbeat Polo`); each step 12 s. Only then are other services asked for.
- Then in the background: wait for a Marco up to `interval + 5 s` (the interval is the one the last Marco gave),
  answer Polo, repeat. A timeout, EOF, a write error or `SleepyTime` ends the loop and records a `heartbeat` /
  `closed` event with the error. The heartbeat's end is observable (§15).
- Wire: lockdown-style frames, a 4-byte big-endian length then an XML plist. Marco carries `Interval` (seconds);
  Polo is `{Command: "Polo"}`; `{Command: "SleepyTime"}` means the phone is going to sleep.
- Dropping the route stops the heartbeat and closes its connection.

## 5. Tunnel bring-up

In order; each numbered step has a 12 s limit and is recorded as an event step of that name:

1. Route (§2): USB provider, or authenticated Wi-Fi provider with its heartbeat.
2. `CoreDeviceProxy` (lockdown service `com.apple.internal.devicecompute.CoreDeviceProxy`): read the tunnel info
   (`client_address`, `server_address`, `mtu`, `server_rsd_port`). Unparsable addresses fail with
   `tunnel client address` / `tunnel server address`.
3. Build the TCP stack over the CDTunnel stream with our address = client address, peer = server address,
   MSS = mtu − 60; optional pcap (§1.1).
4. `RSD connect`: TCP connect to `server_rsd_port`.
5. `RSD handshake`: read the service list (name → port, plus each service's advertised features).
6. The heartbeat (Wi-Fi) is kept with the tunnel for as long as the tunnel lives. Record `open_ms` (time from step 2
   to the end of step 5).

One tunnel at a time per phone. Abandoned input sessions are stopped (§10.9) before a new tunnel is opened. A failed
tunnel is `tunnel_failed` (`not_sent`) with message = the full error chain and hint:
EN ``Check that the phone is on the same Wi-Fi or plugged in, and unlocked. Run `ifa doctor`.`` /
KO ``폰이 같은 Wi-Fi에 있거나 USB로 연결되어 있고 잠금이 풀려 있는지 확인하세요. `ifa doctor`로 점검할 수 있습니다.``

Closing the tunnel closes the TCP stack in the background; everything opened on it dies with it.

## 6. iOS services used

Through RSD (tunnel) unless marked lockdown:

| Service | Protocol | Used for |
|---|---|---|
| `com.apple.mobile.heartbeat` (lockdown) | plist | Wi-Fi keep-alive (§4) |
| `com.apple.internal.devicecompute.CoreDeviceProxy` (lockdown) | CDTunnel | the tunnel (§5) |
| lockdown itself | plist | identity, `PasswordProtected`, wireless flags, Developer Mode fallback, DDI identity |
| `com.apple.mobile.mobile_image_mounter` (lockdown) | plist | Developer Mode status; pre-17.4 DDI mount |
| `com.apple.amfi.lockdown` (lockdown) | plist | reveal the Developer Mode switch |
| `com.apple.accessibility.axAuditDaemon.remoteAXService` | DTX | accessibility tree (`accessibility.md`) |
| `com.apple.coredevice.displayservice` | XPC | media stream that opens the HID gate (§10.1; `media.md`) |
| `com.apple.coredevice.hid.universalhidservice` | XPC | touch reports, temporary keyboard |
| `com.apple.coredevice.hid.indigo` | XPC | hardware buttons |
| `com.apple.coredevice.deviceinfo` (feature `com.apple.coredevice.feature.getdisplayinfo`) | XPC | which display is in use (multi-display phones) |
| `com.apple.coredevice.appservice` | XPC | launch, app list (feature `com.apple.coredevice.feature.streamapplist`), processes, signals |
| `com.apple.coredevice.pasteboardservice` | XPC | clipboard for typing (§11) |
| `com.apple.coredevice.screencaptureservice` (as `idevice` names it) | XPC | screenshots (`media.md`) |
| os_trace relay | — | syslog (`syslog.md`) |
| cryptexd | XPC | DDI install (§7) |

Connecting to an RSD service by name: up to 2 attempts, each 12 s; a transport error (§15.2) on the first attempt
resets the connection and rebuilds the tunnel once. A service missing from RSD is `service_unavailable`:
`<name> is not on offer`; a failed connect is `service_unavailable`: `<service name>: <error>`.

### 6.1 CoreDevice invocation envelope (XPC)

CoreDevice feature calls (deviceinfo, displayservice) send one XPC dictionary:

| Key | Value |
|---|---|
| `CoreDevice.CoreDeviceDDIProtocolVersion` | int64 0 (2 when an action identifier is present) |
| `CoreDevice.action` | empty dictionary |
| `CoreDevice.coreDeviceVersion` | `{originalComponentsCount: 2, components: [629, 3] (uint64), stringValue: "629.3"}` |
| `CoreDevice.deviceIdentifier` | fresh UUID string |
| `CoreDevice.featureIdentifier` | the feature, e.g. `com.apple.coredevice.feature.getdisplayinfo` |
| `CoreDevice.input` | dictionary (empty for getdisplayinfo) |
| `CoreDevice.invocationIdentifier` | fresh UUID string |
| `CoreDevice.actionIdentifier` | only for actions |

The answer's `CoreDevice.output` is the result; without it, `CoreDevice.error` (or the whole answer) is the error.
The XPC connection does its handshake first. getdisplayinfo answers in about 15 ms median, up to 150 ms over Wi-Fi;
the limit for connecting and for each answer is 5 s. After any error that connection is not reused (a late answer
would be read as the next one's). Parsing the answer (`displays`, `active`, `bounds`, `pointScale`, `uniqueId`,
`displayId`, `currentOrientation`) is in `media.md`.

## 7. Developer disk image (DDI)

The accessibility, display and HID services come from the DDI, which the phone forgets on restart. `ifa doctor`
installs it when those services are missing (§16); normal commands do not.

1. If cryptexd says a DDI is installed (`installed_ddi` returns some): done, source `already installed`.
2. Sources, in order: Xcode's copy, then the fetched copy.
   - Xcode: the first of `/Library/Developer/DeveloperDiskImages/iOS_DDI/Restore` and
     `~/Library/Developer/DeveloperDiskImages/iOS_DDI/Restore` that contains `BuildManifest.plist` (macOS). Label
     `Xcode`.
   - Fetched: the Cryptex variant from the public repository `doronz88/DeveloperDiskImage`, pinned commit
     `a1020f81b6429f5ce40408cbe21c690512b613b5`, folder `PersonalizedImages/Xcode_iOS_DDI_Cryptex`, URL
     `https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/<commit>/<folder>/<file>`, downloaded with the
     system `curl -fsSL --retry 2 -o <file>.part <url>`, each file checked against its SHA-256, then renamed into
     place. Cache folder `<state dir>/ddi/a1020f81b642` (first 12 characters of the commit), private. Files already
     present with the right hash are not downloaded again; a wrong hash deletes the `.part` and fails with
     `<name>: checksum <got> does not match <want>`; curl failure: `download <name> failed (<status>)`. Label
     `DeveloperDiskImage repository`. About 18 MB.

     | File | SHA-256 |
     |---|---|
     | `BuildManifest.plist` | `537391eb2f37e604fc693f422c1568af97220067853e663391ba3e8258569d6e` |
     | `Image.dmg` | `500d4139f7963650e6c796d950267ed38909e7d183ad26bba073257529bfe173` |
     | `Image.dmg.cryptex_info` | `0180ee20ce5daa7978fe38f24c742361726789ea6af82c3c1d2afc480734a531` |
     | `Image.dmg.root_hash` | `5f3281961396be5fe008e11641ffc25c7db24c11d3789ff0c4ff0fa6d47b94ca` |
     | `Image.dmg.trustcache` | `2719aa3f1c99245432512116fb8a56d55ec224c706e545772d4c17c1233ac475` |
3. For each source: load it as Cryptex1 assets and install through cryptexd over the tunnel (Apple's signing server
   personalizes it for the phone). The first success returns its label. All failing: one error with every source's
   reason joined by `; ` (`fetch: …`, `Xcode: …`, `DeveloperDiskImage repository: …`). Whole install limit 300 s.
4. Fallback when cryptexd fails (phones before iOS 17.4): the image mounter, Xcode's copy only, 180 s limit: read
   `BuildManifest.plist`; read lockdown `BoardId`, `ChipID`, `UniqueChipID` (missing ECID →
   `the phone did not report its chip id`); pick the `BuildIdentities` entry whose `ApBoardID` and `ApChipID` (hex
   string `0x…` or integer) match (none → `no Xcode developer disk image on this computer matches this phone model`;
   no Xcode copy → `no Xcode developer disk image on this computer`); read the `PersonalizedDMG` and
   `LoadableTrustCache` paths from its `Manifest.<component>.Info.Path`; `mount_personalized`.
5. After a successful install: reset the connection, wait 2 s, list services again.

From iOS 17.4 the cryptexd route works, and for a phone model missing from the image's device list (the Xcode 27.1
image stops at iPhone18,5) it is the only route. ifa never ships Apple's image.

REAL-PHONE: the image-mounter fallback follows the documented flow and has not been run against a phone.

## 8. Lock state

"Locked" is only ever lockdown's `PasswordProtected` (true while the phone is locked with a passcode), read after a
best-effort paired session; connect, pairing record, session and the value each have an 8 s limit; any failure means
"not known" (never "locked"). An unreadable screen is never called a lock.

## 9. Accessibility connection

See `accessibility.md`. The accessibility connection is opened with a 12 s limit, 2 attempts (the first failure
resets the whole connection); final failure `ax_unavailable` (`not_sent`) with the error (default
`accessibility service unavailable`) and hint EN ``Developer Mode must be on and the developer disk image mounted.
Run `ifa doctor`.`` / KO ``개발자 모드가 켜져 있고 개발자 디스크 이미지가 연결되어 있어야 합니다. `ifa doctor`로 확인하세요.``

## 10. Input session (touch, buttons, keys)

### 10.1 The HID gate

The phone drops every synthetic HID report unless a `displayservice` screen-sharing media stream is active. An input
session therefore:

1. Connects to `com.apple.coredevice.displayservice`, binds a UDP socket on the tunnel, and writes a fresh session id
   (UUID) to the marker file `<state dir>/<UDID>.media` (one id per line) **before** asking for a stream, so a later
   process can stop leftover streams.
2. Starts the **audio** stream only (by default): the screen audio offer with a fresh upper-case UUID call id, the
   start parameters with receiver = our tunnel address and the bound port, sender = the phone's tunnel address and
   port 50000, client supported features 140, the session id. Received packets are thrown away; only arrival times
   are kept (first packet per stream, last packet overall).
3. If the phone refuses audio with CoreDevice error **9022** ("The device microphone or camera is currently in use":
   a call, a recording), the **video** stream alone is started instead. `[daemon] screen_video = true` starts video as
   well. Any other audio error: `start audio stream: <e>`. Stream details: `media.md`.
4. Opens **one** universal-HID connection (the touch connection). Every HID connection makes its own set of devices
   on the phone (touchscreen(s), keyboard, buttons …) one after another, and a touch waits until they are open, so the
   keyboard and button connections are opened only when first used. Failure: `hid service: <e>`.
5. Asks the touch connection for its connected services (5 s limit). The answer means the phone has made the
   devices. Touchscreens are the surfaces whose product is `CoreDevice touchscreen(<uniqueId>)`; a phone with one
   display lists exactly one, `CoreDevice touchscreen(nil)`. The count is learned and saved to
   `<state dir>/<UDID>.touchscreens` (kept across daemons; when this connection does not list them, the saved count
   decides whether the phone has several).
6. **Primer:** sends one "finger up" report (release at 65535, 65535) to the touchscreen. A release with nothing down
   does nothing on the phone, but the first report on a new connection is sometimes lost and takes a whole gesture
   with it (7 of 40 first drags lost without the primer, 0 of 60 with it, iOS 27.0.1). `IFA_INPUT_PRIME=0` turns the
   primer off. On a multi-display phone whose display cannot be told the primer is skipped (traced only).
7. **Warm-up:** waits **300 ms** (`IFA_INPUT_WARMUP_MS` overrides). Touches sent before the phone has opened its
   touchscreen are held and then delivered all at once, too fast for an edge swipe; with this wait 0 of 40 taps and
   0 of 40 back-swipes were lost on battery over Wi-Fi with a new session per command.
8. Waits for every started stream to have delivered a first packet, polling every 50 ms, up to **3 s** more.
9. Sends the primer release once more and waits 60 ms.

The whole open has a 20 s limit and 2 attempts; a transport error (§15.2) on the first attempt resets the connection
first, any other error stops. Final failure: `input_unavailable` (`not_sent`) with the error and hint
EN ``Touch input needs the display service from the developer disk image. Run `ifa doctor`.`` /
KO ``터치 입력에는 개발자 디스크 이미지의 display service가 필요합니다. `ifa doctor`로 확인하세요.``
Nothing has been written to the phone when opening fails.

REAL-PHONE: the 300 ms warm-up, the primer and the 3 s first-packet wait are measured on iOS 27.0.1–27.2.1; re-measure
on new iOS versions.

### 10.2 Session lifetime

| Rule | Value |
|---|---|
| Media stream silent for more than 2500 ms (or never delivered) | close and open a new session before the next gesture |
| A system panel came up over the app after the last tap (e.g. a Face ID prompt) | the next gesture opens a new session (scrolls on the old one moved nothing, without error) |
| Gap between the end of one session and the start of the next | at least **2000 ms** (`IFA_REOPEN_GAP_MS` overrides) |
| `[daemon] input_idle_secs` (default 120) | close the session after this long without input; `0` closes it after every command (the phone shows "screen sharing" only while input is sent; each input then pays 3–4 s for a new session) |
| Orderly close | lift any held pinch fingers, remove the temporary keyboard, wait until 300 ms after the last release, stop this session's streams (only its own; a recording's video goes on), strike its id from the marker once the phone runs none of its streams |
| Abandon (after an error) | lift held fingers (2 s limit), stop own streams, no orderly wait |

### 10.3 Touch reports

- Coordinates are logical points normalised per axis to `0…65535`: `round(v / extent × 65535)` clamped; an extent
  ≤ 0 gives 0.
- One finger: the `mainTouchscreen` report from `build_touchscreen_report(state, x, y, None)` (report id `0x09`, 58
  bytes; layout `[09 01 05 state][x u16 LE][y u16 LE][32×00][02 00 00 00][timestamp 6 bytes LE][8×00]`), state
  `TOUCHSCREEN_STATE_CONTACT` (`0xC2`, i.e. touching | identity 2) or `TOUCHSCREEN_STATE_RELEASE` (`0x02`).
- Two fingers (pinch): `build_multitouch_report` with contacts identity **0 and 1** (never 2, which the one-finger path
  uses); every frame carries both contacts; a lift repeats each with `touching = false`.
- Sent with `UniversalHidServiceClient::send_report(service id, bytes)` to `DIGITIZER_SURFACE_MAIN_TOUCHSCREEN` (257)
  on a one-display phone, or to the touchscreen service id of the display in use on a multi-display phone.
- A counter of reports written is kept per session; it decides whether a failed gesture may be resent (§10.8).

### 10.4 Gestures

| Gesture | Wire sequence |
|---|---|
| tap | wait for the touch gap; contact; hold (default 50 ms, longer for a long press); release |
| double tap | contact, 50 ms, release, 80 ms, contact, 50 ms, release |
| drag | `steps = clamp(duration_ms / 16, 4, 240)`; contact samples `i = 0…steps` at time `duration × i/steps` (sleeping only when ahead); position eased by `t` (**flick**, constant speed, lifts while moving so a list keeps coasting: `swipe`) or `1 − (1 − t)³` (**place**, slows to a stop: `scroll`, drag-and-drop); place then sends 4 more contacts at the end point 30 ms apart; then **always** a release at the last point sent, also after a failed sample |
| pinch / rotate | §10.5 |
| button | indigo `send_button(page, usage, Down)`, hold, `Up` |

- **Touch gap:** a new touch waits until at least **150 ms** after the previous release (so two taps are not read as
  a double tap or a drag). The wait happens before the next input, not after each one, so the caller can already ask
  for the next screen.
- Every gesture marks earlier screen readings stale.

Buttons (HID usage page `0x0C`): `home` usage `0x40` hold 80 ms; `lock` / `power` `0x30` hold 200 ms; `volume_up`
`0xE9` 80 ms; `volume_down` `0xEA` 80 ms. Names are case-insensitive, `-` equals `_`. Unknown:
`unknown button `<name>` (home, lock, volume_up, volume_down)`. The indigo connection
(`com.apple.coredevice.hid.indigo`) is opened on the first button; then the touch connection is asked for its
devices again (its answer comes once the new devices exist) and the 300 ms warm-up is waited. Failure:
`indigo HID service unavailable: <e>`.

### 10.5 Pinch and rotate

Input (logical points): screen size, centre, `scale` (end span / start span), `rotate` (degrees, positive clockwise),
`duration`.

| Check | Error (exact) |
|---|---|
| `scale` outside 0.25…4 | `scale must be 0.25..4` |
| `rotate` outside −180…180 | `rotate must be -180..180 degrees` |
| scale 1 and rotate 0 | `give a direction, a scale other than 1, or a rotation` |
| screen with no size | `the screen has no size` |
| centre closer than 24 pt to an edge | `<cx>,<cy> is too close to the edge of the <w>x<h> screen; both fingers need 24 pt of room` |
| shrunk span under 40 pt | `no room for a <scale>x pinch at <cx>,<cy>: the fingers would be <n> pt apart, under 40` (`<n>` rounded to 0 decimals) |

Plan:
- Base span = 0.6 × the shorter screen side. scale ≥ 1: start = base / scale, end = base; scale < 1: start = base,
  end = base × scale.
- `steps = clamp(duration_ms / 16, 4, 240)`, easing smoothstep `e = t²(3 − 2t)`.
- At ease `e` the half-span is `(start + (end − start)·e) / 2` and the angle is `rotate·e`; finger 0 at
  `centre + (r cos a, r sin a)`, finger 1 at `centre − (…)`.
- If any frame would leave the 24 pt margin, **both** spans are scaled down by the same factor (never clamped point by
  point), so the end/start ratio stays as asked; then the 40 pt minimum applies.
- Frames: down at 0; the same pose again at 40 ms (both fingers rest so the phone sees a two-finger touch begin);
  moving frames at `40 ms + duration·i/steps`; 4 rest frames at the end pose 30 ms apart; the lift at the time of the
  last rest frame. Each axis is normalised on its own (a circle stays round on a tall screen).
- Sending: once any frame may have gone out, the pair is lifted even if a later frame failed; until the lift went
  through the session remembers the pair and lifts it on close or abandon.
- Acceptance numbers on a 402 × 874 screen: end span = scale × start span within 1 pt; the midpoint stays on the
  target within 0.05 pt in every frame; the angle turns by exactly `rotate` within 0.1°.

### 10.6 Temporary keyboard

- Opened on first use: a **second** universal-HID connection (so keyboard request/response traffic stays off the touch
  connection), wait for its device list (5 s) and the 300 ms warm-up. Failure: `hid service (keyboard): <e>`.
- Register with `create_main_keyboard` (`register keyboard: <e>`), then wait **700 ms** before the first key (keys
  250 ms after registering were lost, 800 ms worked, iOS 27.0.1). While registered, iOS hides the on-screen keyboard.
- A combo is a HID keyboard usage plus modifier usages. All usages are validated (`key usage <0x..>: <e>`) before the
  first key goes out. Per combo: each modifier down with 20 ms after each, key down, 40 ms, set the pressed set to
  empty (everything up at once), 80 ms. No keyboard attached: `no keyboard attached`.
- Remove with `remove_main_keyboard` (`remove keyboard: <e>`); this releases any key still down and brings the
  on-screen keyboard back. A single key command attaches, presses and always detaches.

Usages: Return `0x28`, Escape `0x29`, Backspace `0x2A`, Tab `0x2B`, Space `0x2C`, forward Delete `0x4C`, Right `0x4F`,
Left `0x50`, Down `0x51`, Up `0x52`, Home `0x4A`, End `0x4D`, PageUp `0x4B`, PageDown `0x4E`, letters `a`–`z`
`0x04`–`0x1D`, digits `1`–`9` `0x1E`–`0x26`, `0` `0x27`, `-` `0x2D`, `=` `0x2E`, `[` `0x2F`, `]` `0x30`, `\` `0x31`,
`;` `0x33`, `'` `0x34`, `` ` `` `0x35`, `,` `0x36`, `.` `0x37`, `/` `0x38`. Modifiers: Control `0xE0`, Shift `0xE1`,
Option `0xE2`, Command `0xE3`. Key-name parsing for the CLI is in `scripting.md`.

### 10.7 Multi-display phones (iPhone Duo)

Only a phone with more than one touchscreen is asked which display is in use (getdisplayinfo, §6.1), once per gesture.
The gesture goes to the touchscreen whose `uniqueId` matches the active display. It is **not sent** when:
- the display cannot be told, or no touchscreen belongs to it → `display_unknown` (`not_sent`), message
  `the display in use is not known: <why>`, hint EN `This phone has two displays and ifa could not tell which one is
  in use. The phone may be folding or unfolding; wait a moment and try again.` / KO `이 폰은 화면이 둘인데 지금 쓰는 화면을
  알 수 없습니다. 폰을 접거나 펴는 중일 수 있으니 잠시 뒤 다시 시도하세요.` (this hint never mentions `doctor`);
- the reading the points came from was on another display, another rotation (rot90 vs rot270 included, though the
  size is the same), a size differing by more than 0.5 pt, or did not know its display → `display_changed`
  (`not_sent`), message `the screen was read as <read> and is <now> now` (each `<w>x<h> on display <id> turned
  <rotN>` or `<w>x<h> on a display that was not known`), hint EN ``The phone was folded, unfolded or turned after the
  screen was read, or the reading could not tell which display was in use, so nothing was sent. Read it again with
  `ifa read` and retry.`` / KO ``화면을 읽은 뒤 폰을 접거나 펴거나 돌렸거나, 읽을 때 지금 쓰는 화면을 알 수 없어서 보내지 않았습니다. `ifa read`로 다시 읽고 시도하세요.``

Mapping points to report coordinates on such phones (panel vs screen space, rotation): `media.md`.

### 10.8 Sending a gesture and failures

1. The money guard judges the gesture first (`guard.md`).
2. Ensure an input session (§10.1–10.2).
3. Send. Success marks readings stale.
4. On error: a `display_unknown`/`display_changed` refusal is returned as is. Otherwise the session is abandoned. If
   **no report** went out on this attempt, a new session is opened and the gesture is sent once more (the phone
   sometimes closes the input connections on its own and answers the next report with a reset; stderr line
   `[<utc time>] input connection was closed (<e>); sending again on a new session`). A gesture that failed after any
   report went out is never repeated: `input_failed` with `outcome: "unknown"`, hint EN ``The input may have gone out.
   Do not resend; check the screen with `ifa read`.`` / KO ``입력이 나갔을 수 있습니다. 다시 보내지 말고 `ifa read`로 화면을 확인하세요.``

### 10.9 Leftover streams

Sessions given up after an error (and the tunnel they ran on, if it was dropped) are stopped at the next quiet moment
and always before a new tunnel or input session. Streams named in the marker file that nothing live owns (a cut-off
start, a killed process) are stopped by housekeeping (details, limits and the 30 s back-off: `media.md` /
`daemon.md`). A stream nobody stops keeps the phone encoding (and, for a recording's video, until its one-hour RTCP
timeout).

## 11. Typing text (device side)

`ifa type` (fields and warnings: `cli.md`) talks to the phone like this:

1. Find the one focused text element (`accessibility.md` §6). None or several →
   `no_focused_field`: `no text field has the keyboard right now`, hint EN ``Tap the field first with `ifa tap` so the
   keyboard comes up.`` / KO ``먼저 입력할 칸을 `ifa tap`으로 눌러 키보드를 띄우세요.``, plus `screen_summary`.
2. Ensure the input session (nothing touched yet if this fails), find the pasteboard service port.
3. In parallel: save the clipboard (below) and register the temporary keyboard. Keyboard failure →
   `keyboard_failed` (`not_sent`), clipboard untouched.
4. Put the text on the general pasteboard (8 s limit; `set clipboard: <e>` / `set clipboard: no answer`) →
   `clipboard_failed` (`not_sent`), keyboard removed.
5. Keys: with `--clear` first ⌘A then Backspace; with text, ⌘V. A key failure → keyboard removed, session dropped,
   clipboard restored, `input_failed` (`unknown`) with `clipboard_restored`.
6. Restore the clipboard and, at the same time, wait 200 ms and read the field's value (accessibility attribute
   question, up to 1 s per answer, polling every 100 ms until the value differs from before or 1.5 s passed; else a
   new full reading, reporting only the original field by its handle).
7. `--submit` (and the observation allows it, and the guard allows it on a fresh reading): Return on the still
   attached keyboard.
8. Remove the keyboard (failure drops the session); readings become stale (the on-screen keyboard is back).

Clipboard (`com.apple.coredevice.pasteboardservice`, a **new connection per call**, 8 s connect limit so a late answer
is never read as the next one's):
- Peek with "all promised" policy, 8 s. Kinds the service holds itself: `public.utf8-plain-text`, `public.plain-text`,
  `public.text`, `public.png`, `public.jpeg`, `public.tiff`. Any item with another kind was copied in an app; its
  bytes are only promised and reading them waits on that app (from here: stalled past 8 s, then the service answered
  nothing, writes included, for about a minute) — such content is never read. Promised own kinds are resolved with a
  2 s limit (75–124 ms measured); a resolve timeout gives "unknown".
- Restore: skip for empty text; wait 150 ms; only if the clipboard still holds exactly the typed text (the user may
  have copied something meanwhile): put back text or the image (by its kind), then read back to confirm; when the
  original was empty, app content or unknown, set it to empty text. `clipboard_restored` is true only when the
  clipboard is known to hold what it held before. When it was not restorable the result carries `clipboard_note`
  (EN `The phone's clipboard held something copied in an app, which cannot be read from here (reading it stalls the
  phone's clipboard for about a minute), so it could not be put back. The typed text was cleared from the clipboard.`).

## 12. App service

`com.apple.coredevice.appservice`:
- App list: if the service advertises feature `com.apple.coredevice.feature.streamapplist`, use the streaming list
  (the plain `listapps` gets no answer on iOS 27), else the plain list; 30 s; failure `apps_failed`. Cached until a
  refresh is asked for.
- Process list (10 s) and signals (10 s; used to restart `axauditd`, `accessibility.md` §4). Executable paths compare
  after removing `file://`, percent-decoding, removing trailing `/` and a leading `/private`
  (`file:///private/var/containers/Bundle/Application/AB/My%20App.app/` → `/var/containers/Bundle/Application/AB/My App.app`).
- Launch: `cli.md` / `scripting.md`.

## 13. Wireless lockdown flags (`setup --fix-wifi`, `doctor --fix-wifi`)

Domain `com.apple.mobile.wireless_lockdown`, keys in this order: `SupportsWifi`, `SupportsWifiSyncing`,
`EnableWifiConnections`, `EnableWifiDebugging`. Always over the **USB** entry of the phone (even with
`IFA_PREFER=wifi`), after a paired session; each step 3 s (`wireless lockdown connect`, `wireless pairing record`,
`wireless lockdown session`).

- Read: `GetValue(<key>)` in the domain. Only a boolean counts; missing, error or non-boolean is **unknown**, never
  false (`GetValue(<key>): expected a boolean`). A timeout stops all further requests (a late reply must not be taken
  for the next request's): `GetValue(<key>): timed out`.
- Supported = either support flag true; not supported = both false; else unknown.
- Fix (only with `--fix-wifi`, only when supported is confirmed true, only flags that are false): `SetValue(<key>=true)`
  then read it back. Only a read-back true counts as changed; `SetValue(<key>=true): read back false`. A refused write
  is reported (`SetValue(<key>=true): <error>`) and the other flag is still tried. Unsupported or unknown support:
  nothing is written (`wireless support not confirmed; no flags were changed`).
- Detail line: `com.apple.mobile.wireless_lockdown: SupportsWifi=<true|false|unknown>; …; enabled and read back:
  <keys>; <errors>`.
- After a fix, wait up to 4 s (polling every 250 ms) for a usbmuxd `Network` row for the UDID; a stalled listing fails
  with `usbmuxd Network discovery timed out`.
- Without `--fix-wifi` nothing is ever written. `ifa setup` prints a line starting with `--fix-wifi:` only when the
  flag is given (EN `--fix-wifi: enabling supported wireless connection/debugging flags on the USB-connected phone.`).

## 14. Measured quirks (iOS 27.0.1–27.2.1)

| Quirk | Consequence |
|---|---|
| Synthetic HID is dropped without an active display-stream session | input session opens a media stream first; audio alone suffices (taps, drags, long presses, keys, buttons: 24/24 first drags either way) |
| A moving screen produces up to 6 Mbit/s of video, about seven times what the Wi-Fi tunnel moved | audio-only by default |
| First report on a new HID connection is sometimes lost | primer release |
| Touches before the touchscreen is open are delivered in a burst | 300 ms warm-up after the device list |
| Reusing/closing the touch connection right after a release drops taps | 300 ms settle before close |
| Error 9022 during a call or recording | video stream instead of audio |
| Keys within 250 ms of keyboard registration lost | 700 ms wait |
| Phone sometimes resets input connections on its own | one resend only if nothing went out |
| After a system panel (Face ID) came up, scrolls on the same session moved nothing | new session after such a panel |
| Over Wi-Fi the phone closes service connections without a heartbeat client | heartbeat before any service |
| Wi-Fi stalls of up to about 60 s | 14 retransmissions from 200 ms (§1.1) |
| Plain app list never answers on iOS 27 | streaming app list |
| Reading app-provided clipboard content stalls the pasteboard ~1 min | never read it |
| AMFI service closed the connection over Wi-Fi | Developer Mode read from the image mounter first |

REAL-PHONE: every value in this table needs a re-run on each new major iOS.

## 15. Connection loss

### 15.1 Detection

A tunnel is dead when its heartbeat ended (Wi-Fi: timeout, EOF, `SleepyTime`) — reason `heartbeat ended` — or the
TCP stack's packet task ended (any transport, USB included) — reason `tunnel task ended`. This is checked before
every use of the connection. On a dead tunnel a `connection` / `closed` event `{udid, reason}` is recorded and every
cached thing is dropped: tunnel, accessibility connection, display-info connection, input session (abandoned, its
streams stopped later), syslog capture (ended with `the connection to the phone was reset: <cause>`) and a recording
(`media.md`). The next request rebuilds them. **No input is ever replayed.** A closed accessibility connection during
a recording drops only the accessibility connection (the recording keeps the tunnel).

Acceptance (fake heartbeat peer): a live heartbeat keeps the tunnel; after `SleepyTime` or EOF the tunnel reports
`heartbeat ended` within 1 s and the next check removes it; with interval 1 s and no Marco, the heartbeat is closed
after 7 s (1 + 5 s grace).

### 15.2 Transport errors

An error counts as a transport error (reset and retry once) when its lower-cased text contains any of: `adapter
closed`, `broken pipe`, `channel recv timeout`, `connection reset`, `not connected`, `timed out`, `closed`,
`unreachable`, `eof`.

## 16. `ifa doctor` (device checks)

Result fields: `ready` (every required check `ok`), `udid`, `connection` (`usb` | `wifi` | null), `failing` (names of
required checks not `ok`), `checks` (ordered). Each check: `check`, `status` (`ok` | `fail` | `warn` | `skipped` |
`info`), `required`, `user_action` (only when present), `auto_fixed`, `detail` (only when present). Device calls in
doctor have a 15 s limit each.

| # | check | required | Behavior |
|---|---|---|---|
| 1 | `pairing` | yes | pair record readable via usbmuxd. Fail action EN `Connect the phone by USB and tap "Trust This Computer" on it.` / KO `USB로 연결하고 폰에서 '이 컴퓨터를 신뢰'를 누르세요.` |
| 2 | `connection` | yes | route (§2); detail = `usb`/`wifi`, or the error. Fail action EN ``Plug the phone in, or put it on the same LAN and wake its screen. If a USB-paired phone is not discovered, register its address with `ifa --udid <UDID> connect --ip <phone IP>`.`` / KO ``폰을 USB로 연결하거나 컴퓨터와 같은 LAN에 두고 화면을 켜 주세요. USB로 신뢰한 폰이 자동 검색되지 않으면 `ifa --udid <UDID> connect --ip <폰 IP>`로 직접 주소를 등록할 수 있습니다.`` |
| 3 | `developer_mode` | yes | image mounter `query_developer_mode_status`, else lockdown `DeveloperModeStatus` in `com.apple.security.mac.amfi`. Off: fail, and AMFI reveals the switch in Settings (`auto_fixed` true and detail `the Developer Mode switch was made visible in Settings` when that worked); action EN `Settings → Privacy & Security → Developer Mode → turn on → restart, then enter the passcode.` / KO `설정 → 개인정보 보호 및 보안 → 개발자 모드 → 켜기 → 재시동 후 비밀번호를 입력하세요.` Unknown with a route: `warn`, detail `could not ask the phone; judged by the services below`. No route: `skipped` `phone not reachable`. |
| 4 | `developer_disk_image` | yes | RSD must offer the accessibility service, `com.apple.coredevice.displayservice`, `com.apple.coredevice.hid.universalhidservice`, `com.apple.coredevice.appservice`. Missing → install (§7), then look again. ok (`auto_fixed` and detail `installed the developer disk image (<source>)` after an install); fail detail `missing services: <list>[; cryptex install failed: …; image mounter: …]` action EN ``Could not install the developer disk image. Check the internet connection (Apple's signing server, GitHub) and run `ifa doctor` again. On a Mac, selecting this phone once in Xcode → Window → Devices and Simulators also works.``; tunnel failure: fail with its message, action EN `Unlock the phone and try again. If it keeps failing, connect by USB.` / KO `폰 잠금을 풀고 다시 시도하세요. 계속 실패하면 USB로 연결하세요.` Skipped when Developer Mode is off or no route. |
| 5 | `wifi` | no | §16.1 (inspected before check 3 so a missing image never prevents wireless setup; listed here) |
| 6 | `screen_unlocked`, `settings_in_front` | yes | §16.2 |
| 7 | `accessibility_tree` | yes | a forced reading with more than one element → ok, detail `<n> elements`; else fail, action EN `Make sure the phone's screen is on and try again.` / KO `폰 화면이 켜져 있는지 확인하고 다시 시도하세요.`; skipped `Settings is not in front` |
| 8 | `touch_input` | yes | scroll Settings down; if the screen changed scroll back up → ok; else try up then down (detail `the first drag did not move the screen; the second did`). Fail detail `the drags were sent but the screen did not move` or the error, action EN `Turn on Settings → Developer → Enable UI Automation and try again. If it still fails, restart the phone.` / KO `설정 → 개발자 → 'UI 자동화 활성화'를 켜고 다시 시도하세요. 그래도 안 되면 폰을 재시동하세요.` Skipped with `--no-touch-test` (detail `--no-touch-test`) or `no accessibility tree`. |
| 9 | `auto_lock` | no | always `info`, action EN `For long sessions set Settings → Display & Brightness → Auto-Lock → Never. Reading and input stop when the phone locks.` |
| 10 | `do_not_disturb` | no | `info` only when `ifa dnd on` left DND on (`dnd` in `scripting.md`/`cli.md`) |

### 16.1 `wifi` check

ListDevices with 3 s (error/timeout → network unknown). With a USB entry, inspect (or fix) the wireless flags (§13).
- `connection` none, no flags read, no network entry: `skipped`, `phone not reachable`.
- Detail parts joined by `; `: `reachable over Wi-Fi as well as USB` (network + USB route) / `usbmuxd Network entry
  present` / `no usbmuxd Network entry` / `could not check usbmuxd Network entry: <e>`, then the flags detail.
  `auto_fixed` = some flag was changed.
- Both support flags false and no network: `warn`, action EN `The device reports SupportsWifi=false and
  SupportsWifiSyncing=false. Wireless settings were not changed automatically. Use USB.`
- Some enable flag false: `warn`, action EN ``The device's wireless debugging/Wi-Fi connection flags (<keys joined by
  " / ">) are off. With USB connected, run `ifa setup --fix-wifi` or `ifa doctor --fix-wifi`. For manual setup, check
  Finder's "Show this iPhone when on Wi-Fi" (Apple Devices on Windows) and Xcode's "Connect via network". Any automatic
  setup failure is in detail.`` (never mentions AP isolation or mDNS).
- Network entry present: `ok`.
- Wi-Fi route without network entry: `info`, detail adds `direct IP route selected; reachability is checked by the
  required checks`, no action, not `auto_fixed`.
- Listing failed: `warn`, action EN ``Could not query wireless connections from usbmuxd. Check the computer's Apple
  device service and USB connection, then run `ifa doctor` again.``
- Flags all on, no network: `warn`, action EN ``EnableWifiConnections and EnableWifiDebugging are both on, but usbmuxd
  has no Network connection. Check the same LAN, AP/client isolation, and whether mDNS/Bonjour
  (_apple-mobdev2._tcp.local.) is blocked. If the phone IP is known, register it with `ifa --udid <UDID> connect --ip
  <phone IP>`. If just enabled, run `ifa doctor` again shortly.``
- Otherwise: `warn`, action EN ``Could not confirm the device's wireless flags (see detail). Connect by USB, unlock and
  trust this computer, then run `ifa doctor` again. Wireless settings can also be checked in Finder/Apple Devices and
  Xcode's "Connect via network".``
- A fix does not pass the check until a network entry is observed.

Korean forms of these actions exist with the same content (`config-env.md` language rule); English is the exact contract.

### 16.2 Lock and Settings in front

Only lockdown's `PasswordProtected = true` makes it a lock. Settings is `com.apple.Preferences`.
- Locked: one check `screen_unlocked` fail, detail `the phone reports that it is locked`, action EN `Unlock the
  phone.` / KO `폰 잠금을 풀어 주세요.`; nothing launched.
- Else launch Settings (when the DDI check passed). Seen in front at launch, or on a forced reading afterwards (its
  pid among the reading's apps): `screen_unlocked` ok (detail `lockdown: not locked` or `lockdown did not say;
  Settings came to the front`).
- Reading failed: `screen_unlocked` ok (`lockdown: not locked`) or skipped (`lockdown did not say, and the screen
  cannot be read`), plus `accessibility_tree` fail with the reading's error, action EN ``No answer from the phone's
  screen reading (its axauditd service). ifa has restarted it or will within 2 minutes. Run `ifa doctor` again
  shortly; if it keeps failing, restart the phone.`` — never "unlock".
- Launch failed: `settings_in_front` fail with the error, action EN `Settings could not be opened. Check the phone's
  screen and try again.`
- Another screen in front: `settings_in_front` fail, detail `Settings was launched but another screen is in front`,
  action EN `Settings did not come to the front. Check the phone's screen for a window or alert in the way.`
- DDI check not passed and not locked: `screen_unlocked` skipped `developer services unavailable`.

Human rendering of doctor (marks `✓ ✗ ! - ·`, `required`/`recommended`, `→ action`, `ready`/`not ready`): `cli.md`.

## 17. `ifa diagnose` (connection evidence attachment)

Collects an issue attachment without needing a selected or reachable phone; never starts the daemon.

- Arguments: `-o/--output <path>` (default `ifa-diagnostics-<UTC time without : and ->-<pid>.txt` in the current
  folder), `--wifi`, `--duration <1..300>` (default 30), `--command-timeout <1..900>` (default 120), and an optional
  ifa command after `--`. A nested `diagnose`, `daemon`, `mcp` or `setup` after `--` is refused with exit 1 and
  `invalid_argument` whose message contains `cannot be nested`.
- The file is created with create-new (an existing file is never overwritten: exit 1, file untouched), private, JSON
  (pretty, trailing newline), saved after every stage so an interrupted run leaves a readable partial report. If a save fails (a full disk), collection still finishes and the run ends with `diagnostic_file`, its `outcome` the reproduced command's (`unknown` if it started without a readable reply, `not_sent` when no command ran).
- Report keys: `schema_version: 1`, `status` (`collecting` → `complete` | `partial` (with `collection_error`) |
  `interrupted` (Ctrl-C, with `interrupt`)), `started_at`, `started_unix_ms`, `finished_at`, `wifi_observation`,
  `observation_seconds` (`--duration` or 5), `environment` (`ifa_version`, `build`, `os`, `arch`, `variables` — the
  set ones of `IFA_UDID IFA_PREFER IFA_LOG IFA_TRACE IFA_STATE_DIR IFA_CONFIG_DIR IFA_INPUT_WARMUP_MS IFA_INPUT_PRIME
  IFA_REUSE_MS IFA_REOPEN_GAP_MS IFA_PCAP IFA_DUMP_DIR USBMUXD_SOCKET_ADDRESS`, `usbmuxd_address`, `host_commands`),
  `config` (`{path, values}` or `{error}`), `selected_udid`, `snapshots`, `discovery_timeline`, `bonjour`,
  `reproduction`, `system_logs`, `recent_events` (tails of the 8 newest `<state>/events/*.jsonl`), `daemon_logs`,
  `findings`.
- Selection: `--udid`, `IFA_UDID`, config `udid`, else the only listed UDID.
- `snapshots` is an array in run order; each snapshot has `phase` (`before`, then `after`) and: `raw_usbmuxd` (the raw ListDevices reply as JSON, request tag 1, accepted length
  16 B–1 MiB, 6 s), `listing` (`{ok, devices, warnings}` or `{ok: false, error}`; devices `{udid, device_id,
  connection, address}`), `selection` (`no_device` or `multiple_devices; choose --udid to probe one`), and `probes`
  for the selected UDID per listed transport: checks `pairing_record`, `lockdown.connect`, `lockdown.start_session`,
  `lockdown.GetValue.<key>` for `ProductType ProductVersion BuildVersion DeviceName WiFiAddress PasswordProtected
  EnableWifiConnections EnableWifiDebugging` (last two in the wireless domain), `image_mounter.connect`,
  `developer_mode`, `tunnel` (with `rsd_services` names), each `{stage, ok, elapsed_ms, error}` with 6 s each;
  `transport` (`tcp`/`usbmuxd`), `direct_tcp` (TCP connect to port 62078). When no listed transport was probed, the
  saved address route is probed (with `source`) or `route_error` records why not. Without `--wifi` and with a command,
  probes in `before` are deferred (`probe_note`) until after the command, preserving the original failure.
- `--wifi`: record the USB baseline first (stderr: `Recording the USB baseline. Keep the cable connected for now.`),
  then `Unplug the USB cable now. <n> seconds of discovery and Bonjour changes will be recorded.`; list devices every
  second into `discovery_timeline` `{at, unix_ms, listing}`; run the command after the window.
- Bonjour: `dns-sd -B _apple-mobdev2._tcp local.` for the window; instances from lines with the word `Add` (names
  may contain spaces); up to 8 resolved with `dns-sd -L <instance> _apple-mobdev2._tcp local.` (2 s), endpoint from
  `can be reached at <host>:<port> (interface <n>)`, up to 4 addresses TCP-probed (link-local gets the interface).
  `note`: `Advertisements may belong to other devices. Absence alone does not identify whether the phone, network, or
  host blocked discovery.`
- Every external command is captured with stdin closed, both outputs drained concurrently, the last 256 KiB kept
  (`stdout_truncated`), killed on timeout keeping partial output, pipes given 1 s after exit (`output_pipes_closed`).
  Host commands (6 s): macOS `sw_vers`, `uname -a`, `ifconfig`, `scutil --nwi`, `scutil --nc list`,
  `route -n get default`; Windows `cmd /C ver`, `ipconfig /all`, `route print`; else `uname -a`, `ip address`,
  `ip route`. macOS system log: `log show --last 10m --style compact --info --predicate "process == 'usbmuxd' OR
  process == 'mDNSResponder' OR process == 'AMPDevicesAgent'"` (10 s).
- Findings (exact sentences): `usbmuxd could not be reached or listed devices; inspect the original listing error.` ·
  `Raw and parsed usbmuxd device counts differ. Inspect NetworkAddress parsing and the discovery timeline for a device
  transition.` · `The phone reported EnableWifiConnections=false. The Wi-Fi setting is not enabled on the phone.` ·
  `A pairing/session handshake failed; inspect lockdown.start_session's original error.` · `No USB baseline was
  available for the selected phone. Run --wifi with USB connected to capture its wireless settings before unplugging.`
  · `USB was still listed after observation. The reproduction may have used USB; the wireless path was not isolated.`
  · `Bonjour could not be tested (dns-sd unavailable or failed). This is not evidence that the phone did not
  advertise.` · `usbmuxd has no Wi-Fi entry for the selected phone, while mobdev2 advertisements were seen. Verify their
  identity, then investigate host registration/pairing.` · `No Wi-Fi usbmuxd entry or mobdev2 advertisement was
  observed. Compare the phone's wireless setting, network multicast, and host discovery on another Wi-Fi network.` ·
  `The reproduction command timed out. It was run only once; its action may still have reached the phone. Inspect the
  output before retrying.`
- Result: `report` (absolute path), `interrupted`, `findings`, hint EN `Attach this file to your GitHub issue.`

## Acceptance tests

Fakes: a TCP usbmuxd fixture on `127.0.0.1:<port>` via `USBMUXD_SOCKET_ADDRESS`, with `IFA_STATE_DIR` and
`IFA_CONFIG_DIR` in a temp folder. No real phone unless marked REAL-PHONE.

1. ListDevices reply with header length 0, 15 or 16 MiB + 1 → error, no body read.
2. Rows `[USB PHONE (ok), Network OTHER without NetworkAddress]` → one device (USB), one warning; `{"DeviceList":"bad"}` → error.
3. NetworkAddress, families 10, 23 and 30, `fe80::1234` with scope 12 at bytes 24–27, with and without a leading
   `sa_len` byte 28 → `fe80::1234%12`; scope 0 with InterfaceIndex 7 → `%7`; scope 0 and no index → error; any
   input shorter than 28 bytes of an IPv6 family → error.
4. Wi-Fi addresses `0.0.0.0`, `::`, `224.0.0.251`, `ff02::fb%12`, `fe80::1`, `fe80::1%0`, `192.0.2.1%12`,
   `fe80::1%name`, `host.local` → rejected; `192.0.2.1`, `2001:db8::1`, `fe80::1234%12` round-trip.
5. Candidates for PHONE with rows [OTHER net 192.0.2.2, PHONE net fe80::1%7, PHONE net 192.0.2.1, PHONE USB, PHONE net
   192.0.2.1] and saved 192.0.2.2 → `usb`, `192.0.2.1:usbmuxd`, `fe80::1%7:usbmuxd`, `192.0.2.2:cached_wifi_address`;
   with `IFA_PREFER=wifi` and saved 192.0.2.1 → `192.0.2.1:usbmuxd`, `fe80::1%7:usbmuxd`, `usb`.
6. USB setup fails, saved address succeeds → USB tried then the saved address, success stops the loop; USB succeeds →
   only USB tried. Two Wi-Fi candidates failing → the error names both addresses and each error.
7. `ifa --udid TEST-PHONE devices` with empty listing and a saved address for it (and one for another UDID) →
   `count: 1`, entry `source: "cached_wifi_address"`, `listed_by_usbmuxd: false`, `ready: false`, `paired: false`;
   `ifa devices` with nothing selected → `count: 0`.
8. Listing reply `{"Number":1}` plus a saved address → `devices` count 1 with `discovery_error` containing
   `DeviceList`; `read` → exit 1, `not_sent`, message contains `pairing record`, a `ReadPairRecord` was sent, saved
   address unchanged.
9. `connect --ip 192.0.2.2` with no pair record → exit 1, `outcome: "not_sent"`, `error.code: "not_paired"`, saved
   address still `192.0.2.1`. Identity failures (`wifi_session_failed`, `wifi_identity_unavailable`, another UDID) leave
   the saved address unchanged; a matching identity replaces it and leaves exactly one file. UDID `../escape` →
   `invalid_argument`, no folder created. A directory in place of the `.addr` file → `connection_save_failed`, its
   content untouched, no temp file left.
10. A `Network` row for the phone and `read` → usbmuxd sees `ReadPairRecord` and never `Connect`; no address saved.
11. USB row plus saved address, `read` → `Connect` before `ReadPairRecord`; with `IFA_PREFER=wifi` → `ReadPairRecord`
    before `Connect`.
12. Heartbeat fake: two Marcos with `Interval` 1 → two `{Command: "Polo"}` replies; dropping the owner closes the
    stream (peer reads EOF). Interval 1 and silence → closed after 7 s of (paused) time.
13. Heartbeat fake sends `SleepyTime` (or closes) → the tunnel reports `heartbeat ended` within 1 s; the next
    connection check drops the tunnel and reports no connection.
14. Wireless flags fake lockdown (4-byte BE length + XML plist): read-only run with `[true,true,false,false]` → disabled
    `EnableWifiConnections`, `EnableWifiDebugging`, nothing written; fix run → `SetValue` + read-back for each, both
    changed; all true → nothing written; `[false,true,true,false]` fix → only `EnableWifiDebugging` changed;
    `[false,false,…]` or a `MissingValue` support flag → nothing written, detail contains `MissingValue`; non-boolean
    `"false"` → unknown; `SetProhibited` on one key → reported with `SetValue(EnableWifiConnections=true)`, other key
    fixed; read-back false → not changed, detail `read back false`; silent device → errors exactly
    `["GetValue(SupportsWifi): timed out"]`.
15. Network wait: probe true on 3rd try → true after 3 probes; always false → false after exactly 4 s; a probe that
    never returns → `usbmuxd Network discovery timed out`.
16. `setup` and `doctor`, each with and without `--fix-wifi`, against a fake daemon socket → request
    `{"cmd": "doctor", "args": {"fix_wifi": <flag>}}`; `setup` prints `--fix-wifi:` only with the flag.
17. Doctor `wifi` check: Wi-Fi route, no network → `info`, not auto-fixed, no action, detail contains
    `no usbmuxd Network entry` and `direct IP route selected`; disabled enable flags → `warn`, not required, action
    names each disabled key, `ifa setup --fix-wifi`, `ifa doctor --fix-wifi`, `Finder`, `Connect via network`, and not
    `AP/` or `mDNS`; all flags on, no network → action contains `AP/` and `_apple-mobdev2._tcp.local.`; listing
    timeout → detail contains `ListDevices timed out` and action has no `AP/`; unknown flags → detail contains
    `EnableWifiDebugging=unknown`; changed flag without network → `warn` + `auto_fixed`; with network → `ok` +
    `auto_fixed`, detail `reachable over Wi-Fi as well as USB`, human output has `✓`,
    `EnableWifiDebugging=true`, `enabled and read back: EnableWifiDebugging`.
18. Doctor lock logic: lockdown unlocked + launch not seen + reading error → `screen_unlocked ok`,
    `accessibility_tree fail`, no "Unlock"/"잠금을 풀"; lockdown silent + reading error → same, no unlock text;
    lockdown locked → exactly one check, `screen_unlocked fail` with an action; reading shows another app →
    `settings_in_front fail`; seen at launch, or only on the reading after → passes.
19. Gesture aim: one-display phone (one `CoreDevice touchscreen(nil)`, or no list and not known to have several) is
    never asked for the display. Duo list (`touchscreen(987-654-321)` = 257, `touchscreen(123-456-789)` = 258, keyboard
    512, buttons 1026, avpCustom 1280, touchscreenGesture 1281): inner display → 258, cover → 257; unknown display id
    or empty list → `display_unknown`; reading on cover then inner rot270, or inner rot0 then rot270, or rot90 then
    rot270 (same size), or a same-size other display, or a reading without a display → `display_changed`, nothing sent.
20. `display_unknown` hint has no `doctor`; `display_changed` hint contains `ifa read`.
21. Pinch plans on 402 × 874 (500 ms): scales 0.25, 0.5, 0.8, 1.5, 2, 4 keep end = scale × start (±1 pt); centre
    (120, 300) at scale 2 rotate 60 keeps every frame's midpoint within 0.05 pt; rotations 90, −45, 150, ±180, 10 turn
    by exactly that (±0.1°); out-of-range values give the exact errors of §10.5; a failing frame still sends a lift.
22. A gesture whose first write fails with no report sent is sent once more on a new session; one that fails after a
    report → `input_failed`, `outcome: "unknown"`, no resend.
23. Transport-error words: `"Broken pipe"`, `"adapter closed"`, `"EOF"` → reset and retry once; `"permission denied"` → no retry.
24. Diagnose fixtures (`PATH` = fake tools): no device + `-- read` → `ok: true`, `status: "complete"`, `selected_udid`
    null, reproduction exit 1 whose stdout is a result with `error.code: "no_device"`, `bonjour.error` set, report
    text contains `device_selection` and `could not be tested`, no daemon pid file. `--wifi --duration 2 -- devices`
    with a USB phone that disappears → baseline probe has `EnableWifiConnections: false`, second snapshot and the
    timeline list no devices, a resolved Bonjour service TCP-probes ok, findings mention
    `EnableWifiConnections=false` and `Verify their identity`, the report contains `no cached Wi-Fi address`, and the
    reproduction args contain the UDID. Malformed listing + invalid config → complete report, `config.error`, raw
    `DeviceList` kept verbatim, `listing.ok: false` with an error naming `usbmuxd.ListDevices`. Unreachable usbmuxd
    (`127.0.0.1:0`) → error contains `usbmuxd.connect`, finding `usbmuxd could not be reached`. SIGINT during
    `--wifi --duration 30` → exit 0, `status: "interrupted"`, `recent_events` is an array. Existing output file → exit 1,
    content kept. `-- --udid X diagnose` → exit 1, stdout contains `cannot be nested`. A captured command that times out
    keeps both partial outputs and returns within 3 s; 300000 bytes of output then `final-error` exit 7 → `exit_code 7`,
    `stdout_truncated: true`, stdout ends with `final-error`. Bonjour line `… Add 2 6 local. _apple-mobdev2._tcp.
    aa:bb@Phone with spaces` → instance `aa:bb@Phone with spaces`; `Rmv` lines ignored; `aa:bb can be reached at
    iPhone.local.:62078 (interface 6)` → host `iPhone.local`, port 62078, interface 6.
25. DDI fetch (network, opt-in): fetch into an empty state dir → all 5 hashes match, assets load, image > 1 MB; second
    call downloads nothing.
26. TCP stack (REAL-PHONE or a lossy-link fake): an open tunnel connection survives a 60 s stall with no
    acknowledgements and continues afterwards.
27. REAL-PHONE: over Wi-Fi, a new input session per command, 40 taps and 40 back-swipes → none lost; 40 first drags
    on new sessions → none lost; keys right after keyboard registration (700 ms) arrive; a call in progress → input
    still works (video fallback).
28. REAL-PHONE: put the phone to sleep over Wi-Fi → the next command rebuilds the tunnel, earlier input is not
    replayed, and the result says so if an input's fate is unknown.
