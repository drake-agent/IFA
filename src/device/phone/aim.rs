//! Which touchscreen service belongs to the display in use, and the refusals
//! when that display is unknown or has changed (device-protocol.md §10.7).

use idevice::core_device::DIGITIZER_SURFACE_MAIN_TOUCHSCREEN;

use crate::i18n::t;
use crate::model::display::{ActiveDisplay, Canvas, Space};
use crate::reply::{Fail, Res};

/// The touchscreen a HID product string names: `Some(uniqueId)` for
/// `CoreDevice touchscreen(<uniqueId>)` (`nil` stays as written).
pub fn touchscreen_of(product: &str) -> Option<String> {
    product.strip_prefix("CoreDevice touchscreen(")?.strip_suffix(')').map(str::to_string)
}

/// Whether the phone has several displays: the connection's own list when
/// it named touchscreens, else the saved count.
pub fn several(listed: Option<usize>, saved: usize) -> bool {
    match listed {
        Some(n) if n > 0 => n > 1,
        _ => saved > 1,
    }
}

pub(crate) fn display_unknown(why: &str) -> Fail {
    Fail::not_sent(crate::codes::DISPLAY_UNKNOWN, format!("the display in use is not known: {why}")).hint(t(
        "화면이 두 개인 이 폰에서 IFA가 활성 화면을 구분하지 못했습니다. 폰을 접거나 펴는 중일 수 있으니 잠깐 기다렸다가 다시 시도하세요.",
        "The active screen could not be identified on this two-display phone. It might be in the middle of folding or unfolding. Wait briefly, then retry.",
    ))
}

fn display_changed(read: &Canvas, now: &Canvas) -> Fail {
    Fail::not_sent(
        crate::codes::DISPLAY_CHANGED,
        format!("the screen was read as {} and is {} now", read.describe(), now.describe()),
    )
    .hint(t(
        "화면을 읽은 후 폰이 접혔거나 펴졌거나 회전했거나, 해당 읽기에서 사용 중인 화면을 확인하지 못해 아무것도 전송하지 않았습니다. `ifa read`로 새로 읽은 다음 다시 시도해 주세요.",
        "Nothing was sent because the phone was folded, unfolded or turned after the screen reading, or that reading could not determine which display was in use. Take a fresh reading with `ifa read`, then retry.",
    ))
}

/// On a phone with several displays: the touchscreen service of the display
/// in use, if the canvas the points came from is still that display
/// (device-protocol.md §10.7).
pub fn aim(touchscreens: &[(String, u64)], active: Result<ActiveDisplay, String>, on: &Canvas) -> Res<u64> {
    let active = active.map_err(|why| display_unknown(&why))?;
    let service = touchscreens
        .iter()
        .find(|(id, _)| *id == active.unique_id)
        .map(|(_, s)| *s)
        .ok_or_else(|| display_unknown(&format!("no touchscreen belongs to display {}", active.unique_id)))?;
    if !on.is_on(&active) {
        let size = if on.space == Space::Panel { active.panel } else { active.screen_size() };
        let now = Canvas { display: Some(active), size, space: on.space };
        return Err(display_changed(on, &now));
    }
    Ok(service)
}

/// The service of a one-display phone.
pub const MAIN_TOUCHSCREEN: u64 = DIGITIZER_SURFACE_MAIN_TOUCHSCREEN;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::display::Rotation;

    const INNER_ID: &str = "123-456-789";
    const COVER_ID: &str = "987-654-321";

    fn display(id: &str, number: u8, panel: (f64, f64), rotation: Rotation) -> ActiveDisplay {
        ActiveDisplay { unique_id: id.into(), display_id: Some(number.into()), panel, rotation }
    }
    fn inner(rot: Rotation) -> ActiveDisplay {
        display(INNER_ID, 2, (669.0, 951.0), rot)
    }
    fn cover() -> ActiveDisplay {
        display(COVER_ID, 1, (466.0, 678.0), Rotation::R0)
    }
    fn canvas(d: ActiveDisplay) -> Canvas {
        Canvas { size: d.screen_size(), display: Some(d), space: Space::Screen }
    }

    // device-protocol.md acceptance 19 and 20.
    #[test]
    fn gestures_aim_at_the_display_in_use() {
        let services = [
            ("CoreDevice keyboard", 512),
            ("CoreDevice touchscreen(123-456-789)", 258),
            ("CoreDevice buttons", 1026),
            ("CoreDevice touchscreenGesture", 1281),
            ("CoreDevice touchscreen(987-654-321)", 257),
            ("CoreDevice avpCustom", 1280),
        ];
        let screens: Vec<(String, u64)> =
            services.iter().filter_map(|(product, service)| touchscreen_of(product).map(|id| (id, *service))).collect();
        assert_eq!(screens, [(INNER_ID.to_string(), 258), (COVER_ID.to_string(), 257)]);
        assert_eq!(touchscreen_of("CoreDevice touchscreen(nil)").as_deref(), Some("nil"));

        for (touchscreen_count, fallback_count, expected) in
            [(Some(screens.len()), 0, true), (Some(1), 2, false), (None, 0, false), (None, 2, true)]
        {
            assert_eq!(
                several(touchscreen_count, fallback_count),
                expected,
                "touchscreens={touchscreen_count:?}, fallback={fallback_count}"
            );
        }

        for (active, service) in [(inner(Rotation::R0), 258), (cover(), 257)] {
            let read = canvas(active.clone());
            assert_eq!(aim(&screens, Ok(active), &read).unwrap(), service);
        }

        let mut unlisted = cover();
        unlisted.unique_id = "000".into();
        let error = aim(&screens, Ok(unlisted.clone()), &canvas(unlisted)).unwrap_err();
        assert_eq!(error.code, "display_unknown");
        assert!(error.message.starts_with("the display in use is not known: "));
        assert!(!error.hint.unwrap().contains("doctor"));
        assert_eq!(aim(&[], Ok(cover()), &canvas(cover())).unwrap_err().code, "display_unknown");
        let error = aim(&screens, Err("folding".into()), &canvas(cover())).unwrap_err();
        assert_eq!(error.message, "the display in use is not known: folding");

        let changed = |read: Canvas, now: ActiveDisplay| aim(&screens, Ok(now), &read).unwrap_err();
        let unfolded = changed(canvas(cover()), inner(Rotation::R270));
        assert_eq!(unfolded.code, "display_changed");
        assert_eq!(unfolded.outcome, crate::reply::Outcome::NotSent);
        assert_eq!(
            unfolded.message,
            "the screen was read as 466x678 on display 987-654-321 turned rot0 and is 951x669 on display 123-456-789 turned rot270 now"
        );
        assert!(unfolded.hint.unwrap().contains("ifa read"));

        for earlier in [Rotation::R0, Rotation::R90] {
            let error = changed(canvas(inner(earlier)), inner(Rotation::R270));
            assert_eq!(error.code, "display_changed");
        }

        let mut same_id_other_geometry = inner(Rotation::R0);
        same_id_other_geometry.unique_id = COVER_ID.into();
        assert_eq!(changed(canvas(same_id_other_geometry), cover()).code, "display_changed");

        let unidentified = changed(Canvas::plain(466.0, 678.0), cover());
        assert!(unidentified.message.contains("on a display that was not known"));
    }
}
