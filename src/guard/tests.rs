use super::*;
use crate::model::tree::{AppInfo, Rect};

fn cfg() -> GuardConfig {
    GuardConfig::default()
}

fn el(id: &str, role: &str, label: Option<&str>, frame: (f64, f64, f64, f64)) -> Element {
    let mut e: Element = serde_json::from_value(serde_json::json!({"id": id, "role": role})).unwrap();
    e.label = label.map(String::from);
    e.frame = Some(Rect { x: frame.0, y: frame.1, w: frame.2, h: frame.3 });
    e
}

fn screen(name: &str, elements: Vec<Element>) -> Screen {
    let mut all = vec![el("app", "application", Some(name), (0.0, 0.0, 400.0, 800.0))];
    all.extend(elements);
    Screen {
        width: 400.0,
        height: 800.0,
        apps: vec![AppInfo { pid: 1, name: Some(name.into()), bundle_id: None }],
        elements: all,
        display: None,
        display_unknown: None,
    }
}

#[test]
fn money_actions_are_refused() {
    let c = cfg();
    for bad in [
        "송금",
        "송금하기",
        "보내기",
        "결제 하기",
        "1,000원 이체",
        "토스페이로 결제",
        "결제하고 영수증 보기",
        "주문 내역 다시 주문",
        "Pay ₩30,000",
        "Pay $123.45 to Alice using saved card",
        "Buy now",
        "주문하기",
        "선물하기",
        "결제(10,000원)",
        "이체 실행",
        "Pay $123.45 to Alice using your saved payment card ending in 1234 and accept all the terms and conditions of this service",
    ] {
        assert!(c.refuses_label(bad, false).is_some(), "{bad}");
    }
}

#[test]
fn spending_history_is_not() {
    let c = cfg();
    for ok in [
        "결제 내역",
        "송금 기록 보기",
        "주문 목록",
        "구매했던 상품",
        "주문했던 상품",
        "결제수단",
        "결제 금액 18,000원",
        "Payment history",
        "Order history",
        "설정",
        "뒤로",
        "소비",
        "다음 달",
    ] {
        assert!(c.refuses_label(ok, false).is_none(), "{ok}");
        assert!(c.refuses_label(ok, true).is_none(), "{ok} in a finance app");
    }
}

#[test]
fn confirming_and_keypads_are_refused_only_in_a_finance_app() {
    let c = cfg();
    for bad in ["확인", "다음", "OK", "Go", "return", "송금 확인", "7", "00"] {
        assert!(c.refuses_label(bad, true).is_some(), "{bad}");
        assert!(bad.contains("송금") || c.refuses_label(bad, false).is_none(), "{bad} outside");
    }
}

#[test]
fn only_the_selection_value_of_a_named_tab_is_exempt_from_keypad_checks() {
    let control = |role, label, value: &str, hint: Option<&str>| {
        let mut e = el("item", role, label, (0.0, 100.0, 100.0, 44.0));
        e.value = Some(value.into());
        e.hint = hint.map(str::to_string);
        e
    };
    let press = |cfg: &GuardConfig, elements| check_point(cfg, &screen("Toss", elements), true, 50.0, 120.0);
    for bit in ["0", "1"] {
        let tab = control("tab", Some("홈"), bit, None);
        press(&cfg(), vec![tab.clone()]).unwrap();
        let custom = GuardConfig { extra_words: vec![bit.into()], ..cfg() };
        assert!(press(&custom, vec![tab.clone()]).is_err());
        for denied in [
            control("key", Some("Digit"), bit, None),
            control("button", Some("홈"), bit, None),
            control("tab", Some(bit), bit, None),
            control("tab", Some("1234"), bit, None),
            control("tab", None, bit, None),
            control("tab", Some(" "), bit, Some("홈")),
            control("tab", Some("홈"), "00", None),
            control("tab", Some("홈"), "2", None),
            control("tab", Some("확인"), bit, None),
            control("tab", Some("송금"), bit, None),
            control("tab", Some("홈"), "결제", None),
            control("tab", Some("홈"), bit, Some(bit)),
            control("tab", Some("홈"), bit, Some("승인")),
        ] {
            assert!(press(&cfg(), vec![denied]).is_err());
        }
        let slider = control("adjustable", Some("Amount"), bit, None);
        let s = screen("Toss", vec![tab, slider]);
        assert!(check_drag(&cfg(), &s, true, (50.0, 120.0), (50.0, 400.0)).is_err());
        assert!(check_typing(&cfg(), true).is_err());
    }
}

#[test]
fn only_a_named_headings_level_is_metadata() {
    let heading = |role, label, value: &str| {
        let mut e = el("h", role, label, (0.0, 100.0, 100.0, 44.0));
        e.traits.push("header".into());
        e.value = Some(value.into());
        e
    };
    let press = |c: &GuardConfig, finance, elements| check_point(c, &screen("Wallet", elements), finance, 50.0, 120.0);
    for role in ["header", "button"] {
        for level in ["1", "2", "3", "4", "5", "6"] {
            let h = heading(role, Some("이전 월 조회"), level);
            press(&cfg(), true, vec![h.clone()]).unwrap();
            let custom = GuardConfig { extra_words: vec![level.into()], ..cfg() };
            assert!(press(&custom, true, vec![h]).is_err());
        }
        for value in ["0", "7", "12", " 1", "1,000원"] {
            let h = heading(role, Some("내역"), value);
            assert!(press(&cfg(), true, vec![h.clone()]).is_err());
            press(&cfg(), false, vec![h]).unwrap();
        }
        for label in [None, Some(" "), Some("1"), Some("12 34"), Some("확인"), Some("결제하기"), Some("송금")] {
            assert!(press(&cfg(), true, vec![heading(role, label, "3")]).is_err());
        }
        let mut h = heading(role, Some("내역"), "4");
        let key = el("k", "key", Some("1"), (0.0, 100.0, 100.0, 44.0));
        assert!(press(&cfg(), true, vec![h.clone(), key]).is_err());
        h.hint = Some("확인".into());
        assert!(press(&cfg(), true, vec![h]).is_err());
    }
    let mut button = heading("button", Some("내역"), "3");
    button.traits.clear();
    assert!(press(&cfg(), true, vec![button]).is_err());
    assert!(press(&cfg(), true, vec![heading("key", Some("내역"), "3")]).is_err());
}

#[test]
fn finance_apps_are_known_by_bundle_or_by_name() {
    let c = cfg();
    assert!(c.is_finance_app(Some("viva.republica.toss"), None));
    assert!(c.is_finance_app(Some("com.vivarepublica.cash"), None));
    assert!(c.is_finance_app(Some("com.kakaobank.channel"), None));
    assert!(!c.is_finance_app(Some("viva.republica.tossx"), None));
    // The reader gives no bundle id; the name is what there is.
    assert!(c.is_finance_app(None, Some("토스")));
    assert!(c.is_finance_app(None, Some("KB스타뱅킹")));
    assert!(!c.is_finance_app(None, Some("당근")));
    assert!(!c.is_finance_app(None, None));
}

#[test]
fn a_tap_on_a_buttons_text_presses_the_button() {
    let s = screen(
        "당근",
        vec![
            el("b", "button", Some("구매하기"), (0.0, 700.0, 400.0, 60.0)),
            el("t", "text", Some("지금"), (150.0, 710.0, 40.0, 20.0)),
        ],
    );
    let fail = check_point(&cfg(), &s, false, 160.0, 715.0).unwrap_err();
    assert_eq!(fail.code, "guarded_action");
    assert!(check_point(&cfg(), &s, false, 10.0, 10.0).is_ok());
}

#[test]
fn a_list_container_does_not_block_its_rows() {
    let s = screen(
        "당근",
        vec![
            el("list", "other", Some("구매"), (0.0, 0.0, 400.0, 800.0)),
            el("row", "cell", Some("자전거 팝니다"), (0.0, 100.0, 400.0, 80.0)),
        ],
    );
    assert!(check_point(&cfg(), &s, false, 50.0, 120.0).is_ok());
}

#[test]
fn a_finance_app_needs_a_named_harmless_control() {
    let mut empty = el("e", "button", None, (300.0, 0.0, 100.0, 50.0));
    empty.value = Some(" ".into());
    let s = screen(
        "토스",
        vec![
            el("tab", "button", Some("소비"), (0.0, 740.0, 100.0, 60.0)),
            el("ok", "button", Some("확인"), (0.0, 600.0, 400.0, 60.0)),
            el("row", "cell", Some("네이버페이 -18,000원"), (0.0, 100.0, 400.0, 60.0)),
            empty,
        ],
    );
    assert!(check_point(&cfg(), &s, true, 50.0, 760.0).is_ok());
    assert!(check_point(&cfg(), &s, true, 50.0, 120.0).is_ok());
    assert!(check_point(&cfg(), &s, true, 50.0, 620.0).is_err());
    // Only the app's own frame, or a blank name, under the point.
    assert!(check_point(&cfg(), &s, true, 200.0, 400.0).is_err());
    assert!(check_point(&cfg(), &s, true, 350.0, 20.0).is_err());
}

#[test]
fn a_slider_to_pay_is_refused_and_a_scroll_is_not() {
    let s = screen(
        "당근",
        vec![
            el("slider", "adjustable", Some("슬라이더"), (0.0, 80.0, 400.0, 40.0)),
            el("pay", "text", Some("결제"), (70.0, 90.0, 15.0, 20.0)),
            el("buy", "button", Some("구매하기"), (0.0, 700.0, 400.0, 60.0)),
        ],
    );
    assert!(check_drag(&cfg(), &s, false, (0.0, 100.0), (400.0, 100.0)).is_err());
    // Starting on a pay button.
    assert!(check_drag(&cfg(), &s, false, (20.0, 720.0), (380.0, 720.0)).is_err());
    // A scroll that passes over the buy button is a scroll.
    assert!(check_drag(&cfg(), &s, false, (200.0, 600.0), (200.0, 200.0)).is_ok());
    assert!(check_drag(&cfg(), &s, false, (200.0, 200.0), (200.0, 780.0)).is_ok());
}

#[test]
fn a_finance_app_scrolls_up_and_down_only() {
    let s = screen(
        "토스",
        vec![
            el("r1", "button", Some("스타벅스 -5,600원"), (0.0, 500.0, 400.0, 60.0)),
            el("r2", "button", Some("쿠팡 -18,000원"), (0.0, 240.0, 400.0, 60.0)),
            el("s", "adjustable", Some("금액"), (0.0, 650.0, 400.0, 40.0)),
        ],
    );
    assert!(check_drag(&cfg(), &s, true, (200.0, 544.0), (200.0, 256.0)).is_ok());
    assert!(check_drag(&cfg(), &s, true, (200.0, 400.0), (200.0, 600.0)).is_ok());
    assert!(check_drag(&cfg(), &s, true, (20.0, 400.0), (380.0, 400.0)).is_err());
    assert!(check_drag(&cfg(), &s, true, (200.0, 670.0), (200.0, 300.0)).is_err());
}

#[test]
fn keyboard_go_and_double_taps_are_judged() {
    let s = screen(
        "Safari",
        vec![
            el("pay", "button", Some("결제하기"), (0.0, 100.0, 400.0, 60.0)),
            el("go", "key", Some("Go"), (300.0, 750.0, 100.0, 50.0)),
            el("a", "key", Some("a"), (0.0, 750.0, 40.0, 50.0)),
        ],
    );
    assert!(check_point(&cfg(), &s, false, 350.0, 770.0).is_err());
    assert!(check_point(&cfg(), &s, false, 20.0, 770.0).is_ok());
    assert!(check_double(&cfg()).is_err());
    assert!(check_double(&GuardConfig { enabled: false, ..cfg() }).is_ok());
}

#[test]
fn a_drag_that_stays_on_a_control_is_a_tap() {
    let s = screen(
        "토스",
        vec![
            el("ok", "button", Some("확인"), (0.0, 600.0, 400.0, 60.0)),
            el("r", "button", Some("스타벅스 -5,600원"), (0.0, 100.0, 400.0, 400.0)),
        ],
    );
    assert!(check_drag(&cfg(), &s, true, (200.0, 620.0), (200.0, 620.0)).is_err());
    assert!(check_drag(&cfg(), &s, true, (200.0, 610.0), (210.0, 650.0)).is_err());
    let web = screen(
        "Safari",
        vec![
            el("pay", "button", Some("결제하기"), (0.0, 100.0, 400.0, 60.0)),
            el("go", "key", Some("Go"), (300.0, 750.0, 100.0, 50.0)),
        ],
    );
    assert!(check_drag(&cfg(), &web, false, (350.0, 770.0), (350.0, 770.0)).is_err());
    // A long scroll in the history is still a scroll.
    assert!(check_drag(&cfg(), &s, true, (200.0, 450.0), (200.0, 150.0)).is_ok());
}

#[test]
fn a_hint_or_the_row_around_it_does_not_name_a_control() {
    let mut hinted = el("h", "button", None, (300.0, 0.0, 50.0, 50.0));
    hinted.hint = Some("두 번 탭하여 활성화".into());
    let s = screen(
        "토스",
        vec![
            hinted,
            el("row", "cell", Some("홍길동"), (0.0, 100.0, 400.0, 60.0)),
            el("icon", "button", None, (350.0, 110.0, 40.0, 40.0)),
        ],
    );
    assert!(check_point(&cfg(), &s, true, 320.0, 20.0).is_err());
    assert!(check_point(&cfg(), &s, true, 360.0, 120.0).is_err());
    assert!(check_point(&cfg(), &s, true, 50.0, 120.0).is_ok());
}

#[test]
fn submitting_is_refused_in_finance_apps_and_beside_a_pay_button() {
    let checkout = screen("Safari", vec![el("pay", "button", Some("결제하기"), (0.0, 700.0, 400.0, 60.0))]);
    let search = screen("Safari", vec![el("go", "button", Some("검색"), (0.0, 700.0, 400.0, 60.0))]);
    assert!(check_submit(&cfg(), &checkout, false).is_err());
    assert!(check_submit(&cfg(), &search, false).is_ok());
    assert!(check_submit(&cfg(), &search, true).is_err());
    assert!(check_typing(&cfg(), true).is_err());
    assert!(check_typing(&cfg(), false).is_ok());
}

#[test]
fn a_blind_touch_is_only_for_a_system_panel() {
    assert!(check_blind(&cfg(), false).is_err());
    assert!(check_blind(&cfg(), true).is_ok());
}

#[test]
fn only_the_config_turns_it_off_or_widens_it() {
    let off: GuardConfig = toml::from_str("enabled = false").unwrap();
    let s = screen("x", vec![el("b", "button", Some("송금"), (0.0, 0.0, 100.0, 100.0))]);
    assert!(check_point(&off, &s, false, 10.0, 10.0).is_ok());
    assert!(check_blind(&off, false).is_ok());
    let wide: GuardConfig =
        toml::from_str("extra_words = [\"예약\"]\nextra_finance_apps = [\"com.mybank\", \"내은행\"]").unwrap();
    assert!(wide.enabled);
    assert!(wide.refuses_label("예약하기", false).is_some());
    assert!(wide.is_finance_app(Some("com.mybank.ios"), None));
    assert!(wide.is_finance_app(None, Some("내은행 앱")));
}

/// An iPhone Duo unfolded at rot270: the home screen (no name, panel
/// points) and an app (turned screen points).
fn turned_duo(elements: Vec<Element>) -> Screen {
    use crate::model::display::{ActiveDisplay, Rotation};
    let display =
        ActiveDisplay { unique_id: "1".into(), display_id: Some(2), panel: (669.0, 951.0), rotation: Rotation::R270 };
    Screen {
        width: 951.0,
        height: 669.0,
        apps: vec![
            AppInfo { pid: 50, name: None, bundle_id: None },
            AppInfo { pid: 60, name: Some("Settings".into()), bundle_id: None },
        ],
        elements,
        display: Some(display),
        display_unknown: None,
    }
}

fn on(pid: i64, mut e: Element) -> Element {
    e.pid = pid;
    e
}

#[test]
fn on_a_turned_display_the_check_looks_where_the_touch_lands() {
    let s = turned_duo(vec![
        on(50, el("p", "button", Some("Pay"), (600.0, 900.0, 60.0, 60.0))),
        on(60, el("b", "button", Some("Buy now"), (700.0, 500.0, 200.0, 40.0))),
    ]);
    let panel = s.canvas(crate::model::display::Space::Panel);
    let screen = s.canvas(crate::model::display::Space::Screen);
    // A panel point aimed at the home screen's button.
    let (x, y) = s.panel_point(&panel, (630.0, 930.0));
    assert!(check_point(&cfg(), &s, false, x, y).is_err());
    // A turned-screen point aimed at the app's button.
    let (x, y) = s.panel_point(&screen, (800.0, 520.0));
    assert!(check_point(&cfg(), &s, false, x, y).is_err());
    // Somewhere else is fine.
    let (x, y) = s.panel_point(&screen, (100.0, 100.0));
    assert!(check_point(&cfg(), &s, false, x, y).is_ok());
}

#[test]
fn sideways_is_judged_as_the_person_sees_it() {
    let s = turned_duo(vec![on(60, el("r", "cell", Some("Account"), (0.0, 0.0, 951.0, 669.0)))]);
    let screen = s.canvas(crate::model::display::Space::Screen);
    let p = |x, y| s.panel_point(&screen, (x, y));
    // Up the turned screen: a scroll. Across it: sideways.
    assert!(check_drag(&cfg(), &s, true, p(400.0, 500.0), p(400.0, 150.0)).is_ok());
    assert!(check_drag(&cfg(), &s, true, p(100.0, 300.0), p(800.0, 300.0)).is_err());
}

#[test]
fn a_touch_off_the_checked_display_or_at_no_number_is_refused() {
    use crate::model::display::{Rotation, Space};
    let s = turned_duo(vec![]);
    let on = s.canvas(Space::Screen);
    assert!(check_aim(&cfg(), &s, &on, &[(10.0, 10.0)]).is_ok());
    assert!(check_aim(&cfg(), &s, &on, &[(f64::NAN, 10.0)]).is_err());
    // Read before a turn: the same display, turned another way.
    let mut before = on.clone();
    before.display.as_mut().unwrap().rotation = Rotation::R0;
    assert!(check_aim(&cfg(), &s, &before, &[(10.0, 10.0)]).is_err());
    // The check could not tell the display.
    let mut unknown = s.clone();
    unknown.display = None;
    assert!(check_aim(&cfg(), &unknown, &on, &[(10.0, 10.0)]).is_err());
    let single = screen("Notes", vec![]);
    assert!(check_aim(&cfg(), &single, &single.canvas(Space::Screen), &[(1.0, 1.0)]).is_ok());
}

#[test]
fn a_neighbour_near_the_edge_does_not_stand_in_for_the_control_pressed() {
    let s = screen(
        "Toss",
        vec![
            el("u", "button", None, (100.0, 100.0, 100.0, 50.0)),
            el("h", "button", Some("Help"), (200.0, 100.0, 44.0, 50.0)),
        ],
    );
    assert!(check_point(&cfg(), &s, true, 199.1, 120.0).is_err());
    // Checked just outside the unnamed button; the rounded touch lands in it.
    let s = screen(
        "Toss",
        vec![
            el("h", "button", Some("Help"), (0.0, 100.0, 100.0, 50.0)),
            el("u", "button", None, (100.0, 100.0, 44.0, 50.0)),
        ],
    );
    assert!(check_point(&cfg(), &s, true, 99.999, 120.0).is_err());
    // A pay word on a child text just past the point.
    let s = screen(
        "Shop",
        vec![
            el("c", "button", Some("Continue"), (0.0, 100.0, 150.0, 50.0)),
            el("p", "text", Some("Pay"), (100.0, 100.0, 44.0, 50.0)),
        ],
    );
    assert!(check_point(&cfg(), &s, false, 99.999, 120.0).is_err());
    // Both axes rounded into a pay button.
    let s = screen("Shop", vec![el("p", "button", Some("Pay"), (100.0, 120.0, 44.0, 50.0))]);
    assert!(check_point(&cfg(), &s, false, 99.999, 119.999).is_err());
    // A named button at the screen's edge stays allowed in a finance app.
    let s = screen("Toss", vec![el("h", "button", Some("Help"), (0.0, 100.0, 44.0, 50.0))]);
    assert!(check_point(&cfg(), &s, true, 0.5, 120.0).is_ok());
}

#[test]
fn chat_send_allowance_is_opt_in_and_blocks_money_screens() {
    let kakao_cfg: GuardConfig =
        toml::from_str(r#"allow_chat_send_apps = ["com.iwilab.KakaoTalk", "카카오톡"]"#).unwrap();
    let default_cfg = cfg();

    // Plain KakaoTalk chat room with a "보내기" button.
    let chat = screen(
        "카카오톡",
        vec![
            el("hdr", "text", Some("엄마"), (100.0, 50.0, 200.0, 30.0)),
            el("msg", "text", Some("집에 도착했어?"), (20.0, 200.0, 220.0, 40.0)),
            el("inp", "text_view", Some("메시지 입력"), (20.0, 720.0, 280.0, 44.0)),
            el("snd", "button", Some("보내기"), (310.0, 720.0, 70.0, 44.0)),
        ],
    );
    // Default config still refuses "보내기".
    assert!(check_point(&default_cfg, &chat, false, 345.0, 740.0).is_err());
    assert!(check_submit(&default_cfg, &chat, false).is_err());

    // Opt-in config allows plain "보내기" and submit in a clean chat room.
    assert!(check_point(&kakao_cfg, &chat, false, 345.0, 740.0).is_ok());
    assert!(check_submit(&kakao_cfg, &chat, false).is_ok());

    // Also works for English "Send" key/button in KakaoTalk.
    let chat_en = screen(
        "카카오톡",
        vec![
            el("hdr", "text", Some("Alex"), (100.0, 50.0, 200.0, 30.0)),
            el("snd", "key", Some("Send"), (310.0, 720.0, 70.0, 44.0)),
        ],
    );
    assert!(check_point(&kakao_cfg, &chat_en, false, 345.0, 740.0).is_ok());

    // KakaoPay transfer screen INSIDE KakaoTalk MUST still be refused!
    let kakaopay_in_kakao = screen(
        "카카오톡",
        vec![
            el("hdr", "text", Some("카카오페이 송금"), (100.0, 50.0, 200.0, 30.0)),
            el("amt", "text", Some("보낼 금액 50,000원"), (40.0, 200.0, 240.0, 40.0)),
            el("snd", "button", Some("보내기"), (310.0, 720.0, 70.0, 44.0)),
        ],
    );
    assert!(check_point(&kakao_cfg, &kakaopay_in_kakao, false, 345.0, 740.0).is_err());
    assert!(check_submit(&kakao_cfg, &kakaopay_in_kakao, false).is_err());

    // Minimal KakaoPay confirmation sheet with ONLY amount + "보낼까요?" + "보내기" MUST be refused!
    let kakaopay_minimal = screen(
        "카카오톡",
        vec![
            el("msg", "text", Some("홍길동님에게 50,000원을 보낼까요?"), (40.0, 200.0, 300.0, 40.0)),
            el("snd", "button", Some("보내기"), (310.0, 720.0, 70.0, 44.0)),
        ],
    );
    assert!(check_point(&kakao_cfg, &kakaopay_minimal, false, 345.0, 740.0).is_err());
    assert!(check_submit(&kakao_cfg, &kakaopay_minimal, false).is_err());

    // Amount-only sheet ("₩30,000" + "확인") refuses submit too.
    let amount_confirm = screen(
        "카카오톡",
        vec![
            el("amt", "text", Some("₩30,000"), (40.0, 200.0, 120.0, 30.0)),
            el("ok", "button", Some("확인"), (200.0, 720.0, 80.0, 44.0)),
        ],
    );
    assert!(check_submit(&kakao_cfg, &amount_confirm, false).is_err());

    // View-noun transfer phrase ("송금 금액") still blocks chat-send exemption.
    let transfer_view = screen(
        "카카오톡",
        vec![
            el("amt", "text", Some("송금 금액"), (40.0, 200.0, 120.0, 30.0)),
            el("snd", "button", Some("보내기"), (310.0, 720.0, 70.0, 44.0)),
        ],
    );
    assert!(check_point(&kakao_cfg, &transfer_view, false, 345.0, 740.0).is_err());

    // Short name in allow_chat_send_apps requires exact match (no substring over-matching).
    let short_cfg: GuardConfig = toml::from_str(r#"allow_chat_send_apps = ["톡"]"#).unwrap();
    assert!(!short_cfg.is_chat_send_app(None, Some("카카오톡")));
    assert!(!short_cfg.is_chat_send_app(None, Some("틱톡")));

    // Compound money button ("10,000원 보내기") or "송금" / "선물하기" is always refused.
    let gift_in_kakao = screen(
        "카카오톡",
        vec![
            el("b1", "button", Some("10,000원 보내기"), (20.0, 700.0, 160.0, 44.0)),
            el("b2", "button", Some("선물하기"), (200.0, 700.0, 160.0, 44.0)),
        ],
    );
    assert!(check_point(&kakao_cfg, &gift_in_kakao, false, 100.0, 720.0).is_err());
    assert!(check_point(&kakao_cfg, &gift_in_kakao, false, 280.0, 720.0).is_err());

    // Finance apps never get the chat-send exemption even if mistakenly listed.
    let bad_cfg: GuardConfig = toml::from_str(r#"allow_chat_send_apps = ["토스", "카카오페이"]"#).unwrap();
    assert!(!bad_cfg.is_chat_send_app(None, Some("토스")));
    assert!(!bad_cfg.is_chat_send_app(None, Some("카카오페이")));
    let toss = screen("토스", vec![el("snd", "button", Some("보내기"), (310.0, 720.0, 70.0, 44.0))]);
    assert!(check_point(&bad_cfg, &toss, true, 345.0, 740.0).is_err());

    // Unlisted apps (e.g. Coupang) stay refused.
    let coupang = screen("쿠팡", vec![el("snd", "button", Some("보내기"), (310.0, 720.0, 70.0, 44.0))]);
    assert!(check_point(&kakao_cfg, &coupang, false, 345.0, 740.0).is_err());
}
