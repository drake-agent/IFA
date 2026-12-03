//! The element list a reading builds into, and what commands print.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::model::display::{ActiveDisplay, Canvas, Space};

/// A frame in logical points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        (self.x..=self.x + self.w).contains(&x) && (self.y..=self.y + self.h).contains(&y)
    }
    pub fn area(&self) -> f64 {
        self.w * self.h
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// One element as a screen signature sees it: role, label, value and the
/// frame rounded to whole points.
pub type Mark = (String, Option<String>, Option<String>, Option<[i64; 4]>);

fn is_false(b: &bool) -> bool {
    !*b
}

/// One element, keys in output order (accessibility.md §5.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Element {
    pub id: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<Rect>,
    pub traits: Vec<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub selected: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub focused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub depth: u32,
    pub pid: i64,
    pub on_screen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
    /// The phone's key for this element: (pid, objectID). Not printed.
    #[serde(skip)]
    pub key: Option<(i64, u64)>,
}

impl Default for Element {
    /// An enabled, on-screen element with nothing else known.
    fn default() -> Self {
        Element {
            id: String::new(),
            role: String::new(),
            label: None,
            value: None,
            identifier: None,
            hint: None,
            frame: None,
            traits: Vec::new(),
            enabled: true,
            selected: false,
            focused: false,
            parent: None,
            depth: 0,
            pid: 0,
            on_screen: true,
            raw: None,
            key: None,
        }
    }
}

impl Element {
    /// `{id, role, label?, value?, identifier?, frame?}`.
    pub fn brief(&self) -> Value {
        brief(self)
    }
}

/// The brief form of an element used in results and errors.
pub fn brief(el: &Element) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(el.id));
    m.insert("role".into(), json!(el.role));
    if let Some(l) = &el.label {
        m.insert("label".into(), json!(l));
    }
    if let Some(v) = &el.value {
        m.insert("value".into(), json!(v));
    }
    if let Some(i) = &el.identifier {
        m.insert("identifier".into(), json!(i));
    }
    if let Some(f) = &el.frame {
        m.insert("frame".into(), json!(f));
    }
    Value::Object(m)
}

/// One application in a reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AppInfo {
    pub pid: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

/// What a reading shows: size, apps, elements, and the display it is on.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Screen {
    /// Size of the screen space in points (the screen as turned).
    pub width: f64,
    pub height: f64,
    pub apps: Vec<AppInfo>,
    pub elements: Vec<Element>,
    /// The display in use on a multi-display phone; `None` elsewhere or when unknown.
    pub display: Option<ActiveDisplay>,
    /// Why the display in use could not be told, on a multi-display phone.
    pub display_unknown: Option<String>,
}

/// Options for building the element list from a dump.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BuildOptions {
    /// Include off-screen elements; walk every child first.
    pub all: bool,
    /// Attach `raw` attributes.
    pub raw: bool,
}

impl Screen {
    /// Size of a space: the panel (unrotated) or the screen as turned.
    pub fn size(&self, space: Space) -> (f64, f64) {
        match (space, &self.display) {
            (Space::Panel, Some(d)) => d.panel,
            _ => (self.width, self.height),
        }
    }

    pub fn canvas(&self, space: Space) -> Canvas {
        Canvas { display: self.display.clone(), size: self.size(space), space }
    }

    /// Whether the first listed application exists and is one of the
    /// system's own surfaces (no name).
    pub(crate) fn system_front(&self) -> bool {
        matches!(self.apps.first(), Some(AppInfo { name: None, .. }))
    }

    /// Whether this application is one of the system's own surfaces (no
    /// name: home screen, Control Center), whose frames are in panel space.
    fn system_pid(&self, pid: i64) -> bool {
        self.apps.iter().any(|a| a.pid == pid && a.name.is_none())
    }

    /// The space an element's frame is in.
    pub fn space_of(&self, el: &Element) -> Space {
        if self.display.is_some() && self.system_pid(el.pid) { Space::Panel } else { Space::Screen }
    }

    /// An element's frame mapped onto the panel.
    pub fn panel_frame(&self, el: &Element) -> Option<Rect> {
        let f = el.frame?;
        if self.space_of(el) == Space::Panel || self.display.is_none() {
            return Some(f);
        }
        let canvas = self.canvas(Space::Screen);
        let a = self.panel_point(&canvas, (f.x, f.y));
        let b = self.panel_point(&canvas, (f.x + f.w, f.y + f.h));
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        Some(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
    }

    /// A point aimed on `on` mapped onto the panel (the reading's own space
    /// when no display is known).
    pub fn panel_point(&self, on: &Canvas, p: (f64, f64)) -> (f64, f64) {
        on.to_panel(p)
    }

    /// The smallest non-application element whose frame holds the point.
    pub fn element_at(&self, p: (f64, f64)) -> Option<&Element> {
        self.elements
            .iter()
            .filter(|e| e.role != "application")
            .filter(|e| e.frame.is_some_and(|f| f.contains(p)))
            .min_by(|a, b| a.frame.unwrap().area().total_cmp(&b.frame.unwrap().area()))
    }

    /// Per element `(role, label, value, frame rounded)`: whether the screen changed.
    pub fn signature(&self) -> Vec<Mark> {
        self.elements
            .iter()
            .map(|e| {
                let f =
                    e.frame.map(|f| [f.x.round() as i64, f.y.round() as i64, f.w.round() as i64, f.h.round() as i64]);
                (e.role.clone(), e.label.clone(), e.value.clone(), f)
            })
            .collect()
    }

    /// `{apps, element_count, labels}` with the first `n` non-application labels.
    pub fn summary(&self, n: usize) -> Value {
        let apps: Vec<&str> = self.apps.iter().filter_map(|a| a.name.as_deref()).collect();
        let labels: Vec<&str> = self
            .elements
            .iter()
            .filter_map(|e| e.label.as_deref().filter(|_| e.role != "application"))
            .take(n)
            .collect();
        json!({"apps": apps, "element_count": self.elements.len(), "labels": labels})
    }

    /// Names of the apps, for headers and messages.
    pub fn app_names(&self) -> Vec<String> {
        self.apps.iter().filter_map(|a| a.name.clone()).collect()
    }

    /// `{width, height}`.
    pub fn size_json(&self) -> Value {
        json!({"width": self.width, "height": self.height})
    }
}
