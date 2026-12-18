# Checks that need a real iPhone

Every item below is an `#[ignore]` test. Run them with a paired phone plugged in by USB, unlocked, Developer Mode on,
and `ifa doctor` reporting `ready`.

```bash
IFA_REAL_UDID=<udid> cargo test -- --ignored --test-threads=1
```

`IFA_REAL_UDID` names the phone (`ifa devices` lists it). Each check drives the `ifa` binary against it and fails at
once, saying why, when the variable is unset or `ifa devices` does not list that phone as ready. One file at a time:
`cargo test --test real_phone` (daemon, environment, guard, app rules, media, syslog, DND), `--test real_phone_reading` (reading,
axauditd restart, list stride), `--test real_phone_input` (gestures, stall, Wi-Fi input, sleep, a flow recorded by hand).

Every check refuses to start while the phone's usual daemon is running (stop it yourself with
`ifa --udid <udid> stop` when nothing of yours runs on it), then runs its own daemon in a temporary state folder
(`/tmp/ifa-phone*`) and stops it when the check ends, failed or not: your own `ifa` commands afterwards start a fresh
daemon with your settings and `[guard]`. The checks run on Unix only (macOS or Linux): on Windows the daemon's pipe
does not depend on the state folder, so a test daemon could not stay apart from yours.

Some checks need more than an unlocked phone: the Wi-Fi ones (`IFA_PREFER=wifi` is set for them) need the phone on the
same Wi-Fi; `guard_t35_banking_app` a banking app open on its transfer screen; `media_landscape_screenshot` an iPhone
Duo's inner display in landscape; `device_protocol_t28_sleep_rebuilds_without_replay` leaves the phone locked;
`ready_gate_refuses_a_locked_phone` starts by locking the phone, which needs a passcode, and leaves it locked;
`scripting_s1_7_record_by_hand_and_replay` a person at the phone to tap two rows (its script goes to a temporary
`IFA_CONFIG_DIR`, never your own scripts folder).

| What to confirm | Test | Spec |
|---|---|---|
| `ifa read` on Settings answers in about 1–2 s; `--full` brings identifiers; Calculator sends unasked dumps | `accessibility_t16_real_phone_reading` | accessibility.md 16 |
| A silent `axauditd` is ended once and the next reading works; a second stall within 2 min is skipped | `accessibility_t17_real_phone_restart` (freezes `axauditd` with SIGSTOP) | accessibility.md 17 |
| Dropping the tunnel (`IFA_DEBUG=1`), then `ifa read` reconnects; `connects` goes up by one | `daemon_t16_dropped_tunnel_reconnects` | daemon.md 16 |
| A command over its budget gives `timeout`/`unknown`; the next one reconnects (the daemon is frozen 95 s mid-read) | `daemon_t17_budget_overrun_resets` | daemon.md 17 |
| `IFA_PREFER=wifi` with USB and Wi-Fi → `ifa debug status` shows Wi-Fi | `config_env_t15_prefer_wifi` | config-env.md 15 |
| `IFA_PCAP` writes a `<udid>-tunnel-*.pcap` that Wireshark opens | `config_env_t16_pcap` | config-env.md 16 |
| Wireless lockdown flags read over USB | `device_protocol_t14_real_phone_flags` | device-protocol.md 14 |
| DDI fetch: five hashes match; a second run downloads nothing (network) | `device_protocol_t25_*` | device-protocol.md 25 |
| A tunnel connection survives a 60 s stall (the daemon is frozen 60 s; the lossy-link fake `device_protocol_t26_survives_60s_stall` runs without a phone) | `device_protocol_t26_real_phone_stall` | device-protocol.md 26 |
| 40 taps, back-swipes and first drags over Wi-Fi on new sessions, none lost; keys 700 ms after the keyboard (input during a call: by hand) | `device_protocol_t27_no_lost_input_over_wifi` | device-protocol.md 27 |
| Phone asleep over Wi-Fi: the next command rebuilds the tunnel, nothing replayed | `device_protocol_t28_sleep_rebuilds_without_replay` | device-protocol.md 28 |
| Two-finger contacts 0/1 and per-axis normalization pinch on the device | `device_protocol_s10_3_two_finger_on_phone` | device-protocol.md §10.3 |
| `read_list` stride constants: no Settings row skipped or repeated | `scripting_s6_3_stride_on_phone` | scripting.md §6.3 |
| Phone locked first (it needs a passcode): `ifa script --check-ready` answers `phone_not_ready` naming `unlocked`, nothing launched | `ready_gate_refuses_a_locked_phone` | scripting.md, check_ready |
| Video-only session, one keyframe, 24 kHz clock; a short recording plays | `media_real_phone_recording`, `media_short_recording` | media.md §2 |
| Inner display of an iPhone Duo in landscape gives a landscape PNG | `media_landscape_screenshot` | media.md §1.2 |
| Syslog capture round trip; `<private>` masked; a reset relay restarts without 20–30 s of silence | `syslog_capture_round_trip` | syslog.md |
| `ifa dnd on/status/off` through Control Center | `dnd_on_status_off` | mcp.md ifa_dnd |
| On a banking app: read and vertical scroll work; `송금`, a keypad digit, `확인` are refused | `guard_t35_banking_app` | guard.md 35 |
| `ifa record-script` while a person taps Settings › 일반 › 정보 by hand (Korean phone; the test waits up to 120 s), then `ifa run` of the saved script ends on 정보 | `scripting_s1_7_record_by_hand_and_replay` | scripting.md §1.7 |
| In Notes with `deny = ["Delete"]`: Delete on a note the test made is refused, the note stays; the test then deletes it without the rule | `guard_t41_app_rule_refuses_delete` | guard.md 41 |
