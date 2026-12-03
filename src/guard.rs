//! The money guard: ifa refuses to press a control that moves money (send,
//! transfer, pay, buy, order) and, inside a finance app, anything that
//! confirms, submits or enters a number. An agent may read a banking app;
//! the person presses the button that spends.
//!
//! The check runs in the input gate (`gate`), where every touch leaves, before
//! Return, Enter and Space, and before typing, so taps by selector or by
//! point, drags, batches and scripts all pass through it. Nothing an agent
//! sends can turn it off: only `[guard]` in config.toml does.

use crate::config::GuardConfig;
use crate::model::display::Canvas;
use crate::{
    i18n::t,
    model::tree::{Element, Screen},
    reply::Fail,
};

/// Korean money verbs. A label holding one is a money action unless a view
/// noun follows it: "결제 내역", "결제수단" name a thing; "송금", "결제하기",
/// "결제(10,000원)", "이체 실행" act.
const KO_MONEY: &[&str] = &[
    "송금",
    "이체",
    "결제",
    "구매",
    "주문",
    "충전",
    "출금",
    "환전",
    "매수",
    "매도",
    "납부",
    "후원",
    "기부",
    "대출신청",
    "보내기",
    "보낼게요",
    "보내요",
    "선물하기",
    "구독",
];
const KO_VIEW: &[&str] = &[
    "내역",
    "기록",
    "목록",
    "수단",
    "방법",
    "정보",
    "상세",
    "일시",
    "날짜",
    "번호",
    "영수증",
    "한도",
    "현황",
    "조회",
    "관리",
    "설정",
    "금액",
    "합계",
    "명세",
    "예정일",
];

/// English money verbs, as whole words: "Pay ₩30,000", "Buy now",
/// "Pay $1 to Alice". Followed by a view word they name a thing: "Order history".
const EN_MONEY: &[&str] = &[
    "pay",
    "send",
    "transfer",
    "purchase",
    "buy",
    "order",
    "checkout",
    "withdraw",
    "donate",
    "subscribe",
    "tip",
    "reorder",
];
const EN_VIEW: &[&str] = &[
    "history",
    "list",
    "activity",
    "receipt",
    "receipts",
    "details",
    "statement",
    "statements",
    "status",
    "method",
    "methods",
    "settings",
];

/// Inside a finance app these, as the whole label or its end, confirm what
/// the screen set up.
const CONFIRM_EXACT: &[&str] = &[
    "확인", "다음", "완료", "동의", "승인", "계속", "인증", "진행", "등록", "입력", "이동", "검색", "엔터", "ok",
    "confirm", "next", "continue", "done", "agree", "approve", "proceed", "submit", "return", "go", "join", "search",
    "enter", "send",
];
const CONFIRM_ENDINGS: &[&str] = &["확인", "승인", "동의", "완료", "동의하기", "인증하기", "confirm", "approve"];

/// Banks, cards, brokers, exchanges and pay apps, by bundle id prefix.
const FINANCE_BUNDLES: &[&str] = &[
    "viva.republica.toss",
    "com.kakaobank",
    "com.kakaopay",
    "com.kbstar",
    "com.kbcard",
    "com.shinhan",
    "com.wooribank",
    "com.wooricard",
    "com.hanabank",
    "com.hanacard",
    "com.ibk",
    "com.nonghyup",
    "com.nh",
    "com.kbank",
    "com.samsungcard",
    "com.hyundaicard",
    "com.lottecard",
    "com.bccard",
    "com.miraeasset",
    "com.kiwoom",
    "com.samsungpop",
    "com.truefriend",
    "com.naverfin",
    "com.nhn.payco",
    "com.paypal",
    "com.venmo",
    "com.squareup.cash",
    "com.robinhood",
    "com.coinbase",
    "com.upbit",
    "com.bithumb",
    "com.apple.passbook",
];

/// …and by the name the phone shows, matched inside it ("토스증권" too).
const FINANCE_NAMES: &[&str] = &[
    "토스",
    "toss",
    "카카오뱅크",
    "kakaobank",
    "카카오페이",
    "kakaopay",
    "스타뱅킹",
    "kbpay",
    "쏠뱅크",
    "solbank",
    "sol페이",
    "우리won",
    "하나원큐",
    "하나머니",
    "nh스마트뱅킹",
    "nh올원",
    "케이뱅크",
    "kbank",
    "ibk",
    "네이버페이",
    "naverpay",
    "페이코",
    "payco",
    "삼성카드",
    "현대카드",
    "신한카드",
    "롯데카드",
    "kb국민카드",
    "업비트",
    "upbit",
    "빗썸",
    "bithumb",
    "키움",
    "영웅문",
    "미래에셋",
    "삼성증권",
    "한국투자",
    "paypal",
    "venmo",
    "cashapp",
    "robinhood",
    "coinbase",
    "지갑",
    "wallet",
];

/// Keys of the on-screen keyboard that submit the form.
const SUBMIT_KEYS: &[&str] = &[
    "return",
    "go",
    "send",
    "done",
    "search",
    "join",
    "next",
    "enter",
    "완료",
    "이동",
    "검색",
    "보내기",
    "확인",
    "다음",
];

pub(crate) fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Whether a Korean money verb in `text` (already squashed) is used as an action.
fn ko_action(text: &str, verbs: &[String]) -> Option<String> {
    for verb in verbs {
        let mut from = 0;
        while let Some(at) = text[from..].find(verb.as_str()) {
            let end = from + at + verb.len();
            let rest = &text[end..];
            if !KO_VIEW.iter().any(|v| rest.starts_with(v)) {
                return Some(verb.clone());
            }
            from = end;
        }
    }
    None
}

fn en_action(label: &str) -> Option<String> {
    let ws = words(label);
    ws.iter().enumerate().find_map(|(i, w)| {
        let next = ws.get(i + 1).map(String::as_str);
        (EN_MONEY.contains(&w.as_str()) && !next.is_some_and(|n| EN_VIEW.contains(&n))).then(|| w.clone())
    })
}

impl GuardConfig {
    /// Whether the app in front, by bundle id or shown name, is a finance app.
    pub fn is_finance_app(&self, bundle: Option<&str>, name: Option<&str>) -> bool {
        let extra: Vec<String> = self.extra_finance_apps.iter().map(|s| s.to_lowercase()).collect();
        let by_bundle = bundle.is_some_and(|b| {
            let b = b.to_lowercase();
            FINANCE_BUNDLES
                .iter()
                .map(|p| p.to_string())
                .chain(extra.iter().cloned())
                .any(|p| !p.is_empty() && (b == p || b.starts_with(&format!("{p}."))))
        });
        let by_name = name.is_some_and(|n| {
            let n = squash(n);
            FINANCE_NAMES
                .iter()
                .map(|p| p.to_string())
                .chain(extra.iter().map(|e| squash(e)))
                .any(|p| !p.is_empty() && n.contains(&p))
        });
        by_bundle || by_name
    }

    /// Why pressing a control with this name is refused, if it is.
    pub fn refuses_label(&self, label: &str, finance: bool) -> Option<String> {
        let text = squash(label);
        if text.is_empty() {
            return None;
        }
        let mut verbs: Vec<String> = KO_MONEY.iter().map(|w| w.to_string()).collect();
        verbs.extend(self.extra_words.iter().map(|w| squash(w)).filter(|w| !w.is_empty()));
        if let Some(word) = ko_action(&text, &verbs).or_else(|| en_action(label)) {
            return Some(format!("money action `{word}`"));
        }
        if finance {
            if CONFIRM_EXACT.contains(&text.as_str()) || CONFIRM_ENDINGS.iter().any(|e| text.ends_with(e)) {
                return Some(format!("confirming `{label}` in a finance app"));
            }
            // Amounts and PINs are entered digit by digit on a keypad.
            if text.chars().all(|c| c.is_ascii_digit()) && text.chars().count() <= 3 {
                return Some(format!("keypad `{label}` in a finance app"));
            }
        }
        None
    }
}

/// The app in front: bundle id when known, and the name the phone shows.
pub fn front_app(screen: &Screen) -> (Option<&str>, Option<&str>) {
    screen.apps.first().map(|a| (a.bundle_id.as_deref(), a.name.as_deref())).unwrap_or((None, None))
}

/// Whether `el`'s frame on the panel holds the panel point (x, y).
pub(crate) fn holds(screen: &Screen, el: &Element, (x, y): (f64, f64)) -> bool {
    screen.panel_frame(el).is_some_and(|f| x >= f.x && y >= f.y && x <= f.x + f.w && y <= f.y + f.h)
}

/// How far the touch report's rounding may move a point, in points, with room
/// to spare.
const NUDGE: f64 = 1.0;

/// The point and the eight points `NUDGE` away from it, kept on the panel (the
/// touch report cannot leave it). The touch report rounds the point, so each
/// of these is judged on its own: a touch is refused when any of them would be.
pub(crate) fn around(screen: &Screen, (x, y): (f64, f64)) -> Vec<(f64, f64)> {
    let (w, h) = screen.size(crate::model::display::Space::Panel);
    let mut points: Vec<(f64, f64)> = Vec::with_capacity(9);
    for dx in [0.0, -NUDGE, NUDGE] {
        for dy in [0.0, -NUDGE, NUDGE] {
            let p = ((x + dx).clamp(0.0, w.max(0.0)), (y + dy).clamp(0.0, h.max(0.0)));
            if !points.contains(&p) {
                points.push(p);
            }
        }
    }
    points
}

/// The elements under a panel point, smallest first: what a touch there
/// presses. Points given to the checks below are on the panel
/// ([`Screen::panel_point`]); without a known display that is the reading's
/// own space.
pub(crate) fn hits(screen: &Screen, x: f64, y: f64) -> Vec<&Element> {
    let mut hits: Vec<&Element> = screen
        .elements
        .iter()
        .filter(|e| e.on_screen && e.role != "application")
        .filter(|e| holds(screen, e, (x, y)))
        .collect();
    hits.sort_by(|a, b| {
        let area = |e: &Element| e.frame.as_ref().map(|f| f.w * f.h).unwrap_or(f64::MAX);
        area(a).total_cmp(&area(b))
    });
    hits
}

pub(crate) fn names(el: &Element) -> impl Iterator<Item = &String> {
    [&el.label, &el.value, &el.hint].into_iter().flatten().filter(|n| !n.trim().is_empty())
}

/// Why an element's names (label, value, hint) make pressing it refused.
fn money_in(cfg: &GuardConfig, el: &Element, finance: bool) -> Option<String> {
    names(el).find_map(|n| cfg.refuses_label(n, finance))
}

/// What a touch at (x, y) on `screen` would press, judged at the point and
/// at each point the rounding could move it to ([`around`]).
pub fn check_point(cfg: &GuardConfig, screen: &Screen, finance: bool, x: f64, y: f64) -> Result<(), Fail> {
    if !cfg.enabled {
        return Ok(());
    }
    around(screen, (x, y)).into_iter().try_for_each(|(x, y)| check_exact(cfg, screen, finance, x, y))
}

/// What a touch exactly at (x, y) would press, judged. The smallest element
/// under the point and every control around it count: a tap on a button's
/// text presses the button.
fn check_exact(cfg: &GuardConfig, screen: &Screen, finance: bool, x: f64, y: f64) -> Result<(), Fail> {
    let hits = hits(screen, x, y);
    let pressed: Vec<&Element> =
        hits.iter().enumerate().filter(|(i, e)| *i == 0 || is_control(e)).map(|(_, e)| *e).collect();
    for el in &pressed {
        if let Some(why) = money_in(cfg, el, finance) {
            return Err(refusal(&why, Some(el)));
        }
        // The keyboard's Go or Return submits like the Return key.
        if is_submit_key(el) {
            check_submit(cfg, screen, finance)?;
        }
    }
    // In a finance app the control pressed must name itself; a hint, or the
    // row around it, does not say what it does.
    if finance {
        let target = pressed.iter().find(|e| is_control(e)).or(pressed.first());
        let named = target.is_some_and(|e| [&e.label, &e.value].into_iter().flatten().any(|n| !n.trim().is_empty()));
        if !named {
            return Err(refusal("an unnamed control in a finance app", target.copied()));
        }
    }
    Ok(())
}

/// A double tap's second touch lands on whatever the first one opened, and
/// there is no time to read the screen between the two, so it is refused
/// while the guard is on.
pub fn check_double(cfg: &GuardConfig) -> Result<(), Fail> {
    if cfg.enabled {
        return Err(refusal("a double tap (its second touch cannot be checked)", None));
    }
    Ok(())
}

/// A drag. A scroll starting on a list is fine; a drag that starts on a
/// slider or on a money control is how slide-to-pay works, and a sideways
/// drag in a finance app is refused outright.
pub fn check_drag(
    cfg: &GuardConfig,
    screen: &Screen,
    finance: bool,
    from: (f64, f64),
    to: (f64, f64),
) -> Result<(), Fail> {
    if !cfg.enabled {
        return Ok(());
    }
    // A drag that does not leave a control lifts inside it, and a control
    // pressed and released inside fires: judge it as a tap there.
    let (dx, dy) = ((to.0 - from.0).abs(), (to.1 - from.1).abs());
    // Sideways as the person sees it: a quarter turn swaps the panel's axes.
    use crate::model::display::Rotation;
    let turned = screen.display.as_ref().is_some_and(|d| matches!(d.rotation, Rotation::R90 | Rotation::R270));
    let (seen_dx, seen_dy) = if turned { (dy, dx) } else { (dx, dy) };
    let stays_in = |e: &&Element| around(screen, to).into_iter().any(|p| holds(screen, e, p));
    let starts: Vec<Vec<&Element>> = around(screen, from).into_iter().map(|(x, y)| hits(screen, x, y)).collect();
    if dx.hypot(dy) < 10.0 || starts.iter().flatten().filter(|e| is_control(e)).any(stays_in) {
        check_point(cfg, screen, finance, from.0, from.1)?;
    }
    for start in &starts {
        check_drag_start(cfg, screen, finance, start)?;
    }
    if finance && seen_dx > seen_dy * 0.25 {
        return Err(refusal("a sideways drag in a finance app", None));
    }
    Ok(())
}

/// What a drag starting on `start` (the elements under its first touch,
/// smallest first) takes hold of, judged.
fn check_drag_start(cfg: &GuardConfig, screen: &Screen, finance: bool, start: &[&Element]) -> Result<(), Fail> {
    for (i, el) in start.iter().enumerate() {
        if (i == 0 || is_control(el))
            && let Some(why) = money_in(cfg, el, false)
        {
            return Err(refusal(&why, Some(el)));
        }
        if el.role == "adjustable" {
            if finance {
                return Err(refusal("a slider in a finance app", Some(el)));
            }
            // A slider's money words may sit on its children.
            if let Some(f) = screen.panel_frame(el).as_ref() {
                let inside = screen.elements.iter().filter(|c| {
                    screen
                        .panel_frame(c)
                        .as_ref()
                        .is_some_and(|g| g.x >= f.x && g.y >= f.y && g.x + g.w <= f.x + f.w && g.y + g.h <= f.y + f.h)
                });
                for c in inside {
                    if let Some(why) = money_in(cfg, c, false) {
                        return Err(refusal(&why, Some(c)));
                    }
                }
            }
        }
    }
    Ok(())
}

/// The on-screen keyboard's Go, Return or Send key.
pub(crate) fn is_submit_key(el: &Element) -> bool {
    el.role == "key" && el.label.as_deref().is_some_and(|l| SUBMIT_KEYS.contains(&squash(l).as_str()))
}

pub(crate) fn is_control(e: &Element) -> bool {
    matches!(e.role.as_str(), "button" | "link" | "switch" | "adjustable" | "key" | "tab" | "cell")
        || e.traits.iter().any(|t| {
            let t = t.to_ascii_lowercase();
            t.contains("button") || t.contains("link") || t.contains("adjustable")
        })
}

/// Return, Enter or Space submit what is on screen: refuse them in a finance
/// app, and anywhere a money control is showing (a web checkout form).
pub fn check_submit(cfg: &GuardConfig, screen: &Screen, finance: bool) -> Result<(), Fail> {
    if !cfg.enabled {
        return Ok(());
    }
    if finance {
        return Err(refusal("submitting in a finance app", None));
    }
    for el in screen.elements.iter().filter(|e| e.on_screen && is_control(e)) {
        for name in names(el) {
            if let Some(why) = cfg.refuses_label(name, false) {
                return Err(refusal(&format!("submitting while {why} is on screen"), Some(el)));
            }
        }
    }
    Ok(())
}

/// Typing in a finance app enters amounts, account numbers and PINs.
pub fn check_typing(cfg: &GuardConfig, finance: bool) -> Result<(), Fail> {
    if cfg.enabled && finance {
        return Err(refusal("typing in a finance app", None));
    }
    Ok(())
}

/// A touch while the screen cannot be read. ifa does this only to close a
/// system panel (Control Center during a screen recording), so it is allowed
/// only when a recent reading showed one and nothing was touched since.
pub fn check_blind(cfg: &GuardConfig, system_seen_just_now: bool) -> Result<(), Fail> {
    if cfg.enabled && !system_seen_just_now {
        return Err(refusal("a touch on a screen ifa cannot read", None));
    }
    Ok(())
}

/// Points that are not numbers turn into a touch at an edge: refused before
/// anything else, also when the screen cannot be read.
pub fn check_numbers(cfg: &GuardConfig, points: &[(f64, f64)]) -> Result<(), Fail> {
    if cfg.enabled && points.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return Err(refusal("a touch at a point that is not a number", None));
    }
    Ok(())
}

/// Whether the reading the guard judges on is the canvas the touch is aimed
/// on: the same display, turned the same way, and points that are numbers.
/// Otherwise the touch could land somewhere the check did not look.
pub fn check_aim(cfg: &GuardConfig, screen: &Screen, on: &Canvas, points: &[(f64, f64)]) -> Result<(), Fail> {
    check_numbers(cfg, points)?;
    if !cfg.enabled {
        return Ok(());
    }
    if !aimed_on(screen, on) {
        return Err(refusal("a touch aimed on a display other than the one checked", None));
    }
    Ok(())
}

/// Whether `screen` is the display, turned the same way, that `on` is.
pub(crate) fn aimed_on(screen: &Screen, on: &Canvas) -> bool {
    match (&on.display, &screen.display) {
        (None, None) => true,
        (Some(_), Some(now)) => on.is_on(now),
        _ => false,
    }
}

fn refusal(why: &str, el: Option<&Element>) -> Fail {
    let mut fail = Fail::not_sent(crate::codes::GUARDED_ACTION, format!("ifa does not press this: {why}"))
        .hint(t(
            "돈이 나가는 버튼은 사람이 직접 누릅니다. 화면을 그대로 두고 사용자에게 넘기세요. 끄려면 사용자가 config.toml의 [guard] enabled = false를 직접 적어야 합니다.",
            "A person presses buttons that spend money. Leave the screen as it is and hand over to the user. Only the user can turn this off, with [guard] enabled = false in config.toml.",
        ));
    if let Some(el) = el {
        fail = fail.with("element", crate::model::tree::brief(el));
    }
    fail
}

#[cfg(test)]
mod tests;
