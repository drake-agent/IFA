//! What an input is, before it is turned into HID reports.

use idevice::core_device::TouchscreenContact;

use crate::model::display::Canvas;

/// One pinch frame: both contacts, normalized on the canvas, at a time.
#[derive(Debug, Clone, PartialEq)]
pub struct PinchFrame {
    pub at_ms: f64,
    pub contacts: [TouchscreenContact; 2],
}

/// A planned two-finger motion (scripting.md §4.7, device-protocol.md §10.5).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PinchPlan {
    pub frames: Vec<PinchFrame>,
    /// When both fingers lift.
    pub lift_ms: f64,
}

/// An input that reaches the phone through the gate.
#[derive(Debug, Clone, PartialEq)]
pub enum Gesture {
    /// One finger down for `hold_ms`.
    Tap {
        on: Canvas,
        at: (f64, f64),
        hold_ms: u64,
    },
    DoubleTap {
        on: Canvas,
        at: (f64, f64),
    },
    /// `flick`: constant speed, lifted while moving; else ease to a stop.
    Drag {
        on: Canvas,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
        flick: bool,
    },
    Pinch {
        on: Canvas,
        plan: PinchPlan,
    },
    /// A hardware button: usage page, usage, hold.
    Button {
        page: u16,
        usage: u16,
        hold_ms: u64,
    },
}

/// A key press: HID keyboard usage plus modifier usages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCombo {
    pub usage: u8,
    /// Modifier usages (0xE0..=0xE3), in order.
    pub modifiers: [Option<u8>; 4],
}

impl KeyCombo {
    pub fn plain(usage: u8) -> Self {
        KeyCombo { usage, modifiers: [None; 4] }
    }
    pub fn mods(&self) -> Vec<u8> {
        self.modifiers.iter().flatten().copied().collect()
    }
}
