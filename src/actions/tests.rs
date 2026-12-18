//! Actions, the gate and typing against the fake phone. Test names carry
//! the spec file and item they check: `guard` (guard.md through actions
//! and the gate), `rules` (guard.md app rules), `commands` (mcp.md and scripting.md §4, §6), `typing`
//! (scripting.md §5).

use std::sync::Arc;

use crate::config::Config;
use crate::ctx::Ctx;
use crate::device::fake::{Fake, el, screen};
use crate::device::session::Session;
use crate::model::display::{ActiveDisplay, Canvas, Rotation};
use crate::model::gesture::Gesture;
use crate::model::tree::{Element, Screen};
use crate::reply::{Fields, Res};

mod commands;
mod guard;
mod rules;
mod typing;

fn ctx_with(fake: &Fake, config: Config) -> Ctx {
    let config = Arc::new(config);
    Ctx::new("FAKE".into(), config.clone(), Session::new(fake.link(), config))
}

fn ctx(fake: &Fake) -> Ctx {
    ctx_with(fake, Config::default())
}

fn plain() -> Canvas {
    Canvas::plain(400.0, 800.0)
}

fn tap_at(x: f64, y: f64) -> Gesture {
    Gesture::Tap { on: plain(), at: (x, y), hold_ms: 50 }
}

fn drag(from: (f64, f64), to: (f64, f64)) -> Gesture {
    Gesture::Drag { on: plain(), from, to, duration_ms: 300, flick: false }
}

fn guarded(r: Res<Fields>) -> String {
    let e = r.unwrap_err();
    assert_eq!(e.code, "guarded_action", "{e:?}");
    e.message
}

fn system(mut s: Screen) -> Screen {
    s.apps[0].name = None;
    s
}

fn duo(rotation: Rotation) -> ActiveDisplay {
    ActiveDisplay { unique_id: "1".into(), display_id: Some(2), panel: (669.0, 951.0), rotation }
}

fn field_screen(value: Option<&str>) -> Screen {
    let mut f = el("f", "text_field", Some("검색"), (0.0, 100.0, 400.0, 40.0));
    f.focused = true;
    f.value = value.map(String::from);
    f.key = Some((1, 42));
    screen("Safari", 400.0, 800.0, vec![f])
}

#[test]
fn element_default_is_on_screen_and_enabled() {
    let e = Element::default();
    assert!(e.on_screen && e.enabled);
}
