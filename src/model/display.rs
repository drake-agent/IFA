//! Displays, rotation, and the two coordinate spaces (media.md §3).

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Rotation {
    R0,
    R90,
    R180,
    R270,
}

impl Rotation {
    pub fn parse(s: &str) -> Option<Rotation> {
        match s {
            "rot0" => Some(Rotation::R0),
            "rot90" => Some(Rotation::R90),
            "rot180" => Some(Rotation::R180),
            "rot270" => Some(Rotation::R270),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Rotation::R0 => "rot0",
            Rotation::R90 => "rot90",
            Rotation::R180 => "rot180",
            Rotation::R270 => "rot270",
        }
    }
    /// A quarter turn: width and height swap.
    pub fn quarter(self) -> bool {
        matches!(self, Rotation::R90 | Rotation::R270)
    }
    /// A size as this turn shows it: width and height swap on a quarter turn.
    pub fn turn_size(self, (w, h): (f64, f64)) -> (f64, f64) {
        if self.quarter() { (h, w) } else { (w, h) }
    }
    /// Screen-space shares (u, v) → panel shares.
    pub fn screen_to_panel(self, (u, v): (f64, f64)) -> (f64, f64) {
        match self {
            Rotation::R0 => (u, v),
            Rotation::R90 => (v, 1.0 - u),
            Rotation::R180 => (1.0 - u, 1.0 - v),
            Rotation::R270 => (1.0 - v, u),
        }
    }
}

/// Space a point or frame is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    /// The panel's own points however it is turned.
    Panel,
    /// The screen as turned.
    Screen,
}

/// The display in use on a multi-display phone.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveDisplay {
    pub unique_id: String,
    pub display_id: Option<i64>,
    /// Panel size in points, portrait, unrotated.
    pub panel: (f64, f64),
    pub rotation: Rotation,
}

impl ActiveDisplay {
    /// Screen size: the panel turned.
    pub fn screen_size(&self) -> (f64, f64) {
        self.rotation.turn_size(self.panel)
    }
}

/// Where a gesture was aimed: a space of a reading on some display.
#[derive(Debug, Clone, PartialEq)]
pub struct Canvas {
    pub display: Option<ActiveDisplay>,
    /// The space's size in points.
    pub size: (f64, f64),
    pub space: Space,
}

impl Canvas {
    /// A canvas with no known display (a one-display phone).
    pub fn plain(width: f64, height: f64) -> Canvas {
        Canvas { display: None, size: (width, height), space: Space::Screen }
    }

    /// Whether this canvas is the display `now`: same display, same turn, same size (±0.5 pt).
    pub fn is_on(&self, now: &ActiveDisplay) -> bool {
        let Some(d) = &self.display else { return false };
        d.unique_id == now.unique_id
            && d.rotation == now.rotation
            && (d.panel.0 - now.panel.0).abs() <= 0.5
            && (d.panel.1 - now.panel.1).abs() <= 0.5
    }

    /// A point of this canvas on the panel, in points.
    pub fn to_panel(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let Some(d) = &self.display else { return (x, y) };
        if self.space == Space::Panel {
            return (x, y);
        }
        let (w, h) = self.size;
        if w <= 0.0 || h <= 0.0 {
            return (x, y);
        }
        let (pu, pv) = d.rotation.screen_to_panel((x / w, y / h));
        (pu * d.panel.0, pv * d.panel.1)
    }

    /// A point of this canvas in touch report units (0..=65535 per panel axis).
    pub fn to_report(&self, p: (f64, f64)) -> (u16, u16) {
        let (px, py) = self.to_panel(p);
        let (pw, ph) = match &self.display {
            Some(d) => d.panel,
            None => self.size,
        };
        (norm(px, pw), norm(py, ph))
    }

    /// `<w>x<h> on display <id> turned <rot>` or `<w>x<h> on a display that was not known`.
    pub fn describe(&self) -> String {
        let (w, h) = self.size;
        match &self.display {
            Some(d) => format!("{}x{} on display {} turned {}", num(w), num(h), d.unique_id, d.rotation.name()),
            None => format!("{}x{} on a display that was not known", num(w), num(h)),
        }
    }
}

/// `round(v / extent × 65535)`, clamped; an extent ≤ 0 gives 0.
pub fn norm(v: f64, extent: f64) -> u16 {
    if extent <= 0.0 || !v.is_finite() {
        return 0;
    }
    (v / extent * 65535.0).round().clamp(0.0, 65535.0) as u16
}

/// Rounded to 0.1.
pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// A number in its shortest form: `500`, `402.5`.
pub fn num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inner(rot: Rotation) -> ActiveDisplay {
        ActiveDisplay { unique_id: "in".into(), display_id: Some(2), panel: (669.0, 951.0), rotation: rot }
    }

    #[test]
    fn shares_map_by_rotation() {
        assert_eq!(Rotation::R270.screen_to_panel((0.2, 0.6)), (0.4, 0.2));
        let r90 = Rotation::R90.screen_to_panel((0.2, 0.6));
        assert!((r90.0 - 0.6).abs() < 1e-9 && (r90.1 - 0.8).abs() < 1e-9);
        let r180 = Rotation::R180.screen_to_panel((0.2, 0.6));
        assert!((r180.0 - 0.8).abs() < 1e-9 && (r180.1 - 0.4).abs() < 1e-9);
        assert_eq!(Rotation::R0.screen_to_panel((0.2, 0.6)), (0.2, 0.6));
        let cover =
            ActiveDisplay { unique_id: "c".into(), display_id: Some(1), panel: (466.0, 678.0), rotation: Rotation::R0 };
        let c = Canvas { display: Some(cover), size: (466.0, 678.0), space: Space::Screen };
        assert_eq!(c.to_report((-5.0, 700.0)), (0, 65535));
        // Home screen points (panel space) map straight at any rotation.
        let home = Canvas { display: Some(inner(Rotation::R90)), size: (669.0, 951.0), space: Space::Panel };
        assert_eq!(home.to_panel((0.2 * 669.0, 0.6 * 951.0)), (0.2 * 669.0, 0.6 * 951.0));
    }

    #[test]
    fn a_canvas_is_valid_on_its_own_display_and_turn_only() {
        let r90 = Canvas { display: Some(inner(Rotation::R90)), size: (951.0, 669.0), space: Space::Screen };
        assert!(r90.is_on(&inner(Rotation::R90)));
        assert!(!r90.is_on(&inner(Rotation::R270)));
        assert!(!r90.is_on(&inner(Rotation::R0)));
        let mut other = inner(Rotation::R90);
        other.unique_id = "x".into();
        assert!(!r90.is_on(&other));
        let mut bigger = inner(Rotation::R90);
        bigger.panel.0 += 0.6;
        assert!(!r90.is_on(&bigger));
        assert!(!Canvas::plain(1.0, 1.0).is_on(&inner(Rotation::R0)));
        assert_eq!(r90.describe(), "951x669 on display in turned rot90");
        assert_eq!(Canvas::plain(402.0, 874.5).describe(), "402x874.5 on a display that was not known");
    }
}
