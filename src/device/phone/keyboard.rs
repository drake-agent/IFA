//! Key combos as timed keyboard steps, and sending them (device-protocol.md
//! §10.6), independent of how the keys reach the phone.

use std::time::Duration;

use async_trait::async_trait;

use super::input::{may_have_sent, sleep_checked};
use crate::reply::{Fail, Res};

/// Keyboard steps of one combo, after validation.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyStep {
    Down(u8),
    AllUp,
    Wait(u64),
}

/// The steps of a list of combos (§10.6): each modifier down with 20 ms
/// after it, the key down, 40 ms, everything up, 80 ms.
pub fn key_steps(combos: &[crate::model::gesture::KeyCombo]) -> Result<Vec<KeyStep>, String> {
    let mut steps = Vec::new();
    for c in combos {
        for u in c.mods().into_iter().chain([c.usage]) {
            idevice::core_device::KeyboardUsage::new(u16::from(u)).map_err(|e| format!("key usage {u:#04x}: {e}"))?;
        }
        for m in c.mods() {
            steps.push(KeyStep::Down(m));
            steps.push(KeyStep::Wait(20));
        }
        steps.push(KeyStep::Down(c.usage));
        steps.push(KeyStep::Wait(40));
        steps.push(KeyStep::AllUp);
        steps.push(KeyStep::Wait(80));
    }
    Ok(steps)
}

/// The keyboard transport behind [`press_steps`].
#[async_trait]
pub trait KeyWire: Send {
    async fn key_down(&mut self, usage: u8) -> Result<(), String>;
    async fn all_up(&mut self) -> Result<(), String>;
}

/// Send keyboard steps, running `before_input` before every key press.
/// If paused while any key is held, release all keys first.
pub async fn press_steps(
    wire: &mut dyn KeyWire,
    steps: &[KeyStep],
    before_input: &(dyn Fn() -> Res<()> + Sync),
) -> Res<()> {
    let mut sent = false;
    let mut held = false;
    for step in steps {
        let r = match step {
            KeyStep::Down(u) => {
                if let Err(f) = before_input() {
                    if held {
                        let _ = wire.all_up().await;
                    }
                    return Err(if sent { f.after_input() } else { f });
                }
                wire.key_down(*u).await
            }
            KeyStep::AllUp => wire.all_up().await,
            KeyStep::Wait(ms) => {
                if let Err(f) = sleep_checked(Duration::from_millis(*ms), before_input).await {
                    if held {
                        let _ = wire.all_up().await;
                    }
                    return Err(if sent { f.after_input() } else { f });
                }
                Ok(())
            }
        };
        if let Err(e) = r {
            if matches!(step, KeyStep::Down(_) | KeyStep::AllUp) && may_have_sent(&e) {
                sent = true;
            }
            let f = Fail::new(
                if sent { crate::reply::Outcome::Unknown } else { crate::reply::Outcome::NotSent },
                crate::codes::INPUT_FAILED,
                format!("key: {e}"),
            );
            return Err(f);
        }
        match step {
            KeyStep::Down(_) => {
                sent = true;
                held = true;
            }
            KeyStep::AllUp => {
                sent = true;
                held = false;
            }
            KeyStep::Wait(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::gesture::KeyCombo;

    #[test]
    fn key_combos_become_timed_steps() {
        let cmd_v = KeyCombo { usage: 0x19, modifiers: [Some(0xE3), None, None, None] };
        let steps = key_steps(&[cmd_v, KeyCombo::plain(0x28)]).unwrap();
        assert_eq!(
            steps,
            vec![
                KeyStep::Down(0xE3),
                KeyStep::Wait(20),
                KeyStep::Down(0x19),
                KeyStep::Wait(40),
                KeyStep::AllUp,
                KeyStep::Wait(80),
                KeyStep::Down(0x28),
                KeyStep::Wait(40),
                KeyStep::AllUp,
                KeyStep::Wait(80),
            ]
        );
        assert!(key_steps(&[KeyCombo::plain(0x00)]).unwrap_err().starts_with("key usage 0x00: "));
    }
}
