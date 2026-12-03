//! Key names and buttons (scripting.md §7).

use crate::model::gesture::KeyCombo;

const LONG_LIST: &str = "return, esc, tab, space, backspace, delete, up, down, left, right, home, end, pageup, pagedown, a letter, a digit, or 0xNN";

fn modifier(m: &str) -> Result<u8, String> {
    match m {
        "cmd" | "command" => Ok(0xE3),
        "ctrl" | "control" => Ok(0xE0),
        "opt" | "option" | "alt" => Ok(0xE2),
        "shift" => Ok(0xE1),
        _ => Err(format!("unknown modifier `{m}` (cmd, ctrl, opt, shift)")),
    }
}

/// Alternative spellings, mapped to the canonical key name.
fn canonical(k: &str) -> &str {
    match k {
        "enter" => "return",
        "escape" => "esc",
        "forward_delete" => "delete",
        other => other,
    }
}

/// Consecutive HID keyboard usages (page 0x07) named in order from `first`;
/// an empty name is a usage with no key name of its own.
struct UsageRun {
    first: u32,
    names: &'static [&'static str],
}

impl UsageRun {
    fn usage_of(&self, name: &str) -> Option<u32> {
        let index = self.names.iter().position(|n| !n.is_empty() && *n == name)?;
        Some(self.first + index as u32)
    }
}

/// The named (non-alphanumeric) keys, by category.
const USAGE_RUNS: &[UsageRun] = &[
    // Whitespace and editing: 0x28 ..= 0x2C.
    UsageRun { first: 0x28, names: &["return", "esc", "backspace", "tab", "space"] },
    // US punctuation: 0x2D ..= 0x38; 0x32 is the non-US `#`, left unnamed.
    UsageRun { first: 0x2D, names: &["-", "=", "[", "]", "\\", "", ";", "'", "`", ",", ".", "/"] },
    // Navigation cluster: 0x4A ..= 0x52.
    UsageRun { first: 0x4A, names: &["home", "pageup", "delete", "end", "pagedown", "right", "left", "down", "up"] },
];

/// A single letter or digit: letters run from 0x04, digits from 0x1E with `0` last.
fn alphanumeric(c: char) -> Option<u32> {
    if c.is_ascii_lowercase() {
        Some(0x04 + (c as u32 - 'a' as u32))
    } else {
        match c {
            '1'..='9' => Some(0x1E + (c as u32 - '1' as u32)),
            '0' => Some(0x27),
            _ => None,
        }
    }
}

fn named(k: &str) -> Option<u32> {
    let k = canonical(k);
    if let Some(usage) = USAGE_RUNS.iter().find_map(|run| run.usage_of(k)) {
        return Some(usage);
    }
    let mut chars = k.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => alphanumeric(c),
        _ => None,
    }
}

fn key_usage(k: &str) -> Result<u8, String> {
    if k.is_empty() {
        return Err("empty key".into());
    }
    let usage = if let Some(hex) = k.strip_prefix("0x") {
        u32::from_str_radix(hex, 16).map_err(|_| format!("bad key usage `{k}`"))?
    } else if let Some(u) = named(k) {
        u
    } else if k.chars().count() == 1 {
        return Err(format!("unknown key `{k}`"));
    } else {
        return Err(format!("unknown key `{k}` ({LONG_LIST})"));
    };
    if usage == 0 || usage > 0xE7 {
        return Err(format!("key usage 0x{usage:02X} is out of range"));
    }
    Ok(usage as u8)
}

/// A key name or combo (`cmd+shift+z`, `return`, `0x28`).
pub fn parse_key(s: &str) -> Result<KeyCombo, String> {
    let s = s.trim().to_lowercase();
    if s.is_empty() {
        return Err("empty key".into());
    }
    let (mods, key): (Vec<&str>, &str) = if s == "+" {
        (Vec::new(), "+")
    } else if let Some(head) = s.strip_suffix("++") {
        (head.split('+').collect(), "+")
    } else {
        let mut parts: Vec<&str> = s.split('+').collect();
        let key = parts.pop().unwrap_or_default();
        (parts, key)
    };
    let mut combo = KeyCombo::plain(0);
    let mut n = 0;
    for m in mods {
        let u = modifier(m)?;
        if !combo.modifiers.contains(&Some(u)) && n < 4 {
            combo.modifiers[n] = Some(u);
            n += 1;
        }
    }
    combo.usage = key_usage(key)?;
    Ok(combo)
}

/// A hardware button: (usage page, usage, hold ms).
pub fn parse_button(s: &str) -> Result<(u16, u16, u64), String> {
    let name = s.trim().to_lowercase().replace('-', "_");
    match name.as_str() {
        "home" => Ok((0x0C, 0x40, 80)),
        "lock" | "power" => Ok((0x0C, 0x30, 200)),
        "volume_up" => Ok((0x0C, 0xE9, 80)),
        "volume_down" => Ok((0x0C, 0xEA, 80)),
        _ => Err(format!("unknown button `{}` (home, lock, volume_up, volume_down)", s.trim())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> (u8, Vec<u8>) {
        let c = parse_key(s).unwrap();
        (c.usage, c.mods())
    }

    #[test]
    fn scripting_t33_keys() {
        assert_eq!(k("return"), (0x28, vec![]));
        assert_eq!(k("Cmd+V"), (0x19, vec![0xE3]));
        assert_eq!(k("cmd+shift+z"), (0x1D, vec![0xE3, 0xE1]));
        assert_eq!(k("0x28"), (0x28, vec![]));
        assert_eq!(k("a"), (0x04, vec![]));
        assert_eq!(parse_key("hyper+a").unwrap_err(), "unknown modifier `hyper` (cmd, ctrl, opt, shift)");
        assert_eq!(parse_key("nope").unwrap_err(), format!("unknown key `nope` ({LONG_LIST})"));
        assert_eq!(parse_key("").unwrap_err(), "empty key");
    }

    #[test]
    fn scripting_s7_1_key_table() {
        assert_eq!(k(" Enter "), (0x28, vec![]));
        assert_eq!(k("0"), (0x27, vec![]));
        assert_eq!(k("1"), (0x1E, vec![]));
        assert_eq!(k("9"), (0x26, vec![]));
        assert_eq!(k("z"), (0x1D, vec![]));
        assert_eq!(k("/"), (0x38, vec![]));
        assert_eq!(k("ctrl+opt+tab"), (0x2B, vec![0xE0, 0xE2]));
        assert_eq!(k("pagedown"), (0x4E, vec![]));
        assert_eq!(parse_key("+").unwrap_err(), "unknown key `+`");
        assert_eq!(parse_key("cmd++").unwrap_err(), "unknown key `+`");
        assert_eq!(parse_key("0xzz").unwrap_err(), "bad key usage `0xzz`");
        assert_eq!(parse_key("0x0").unwrap_err(), "key usage 0x00 is out of range");
        assert_eq!(parse_key("0xE8").unwrap_err(), "key usage 0xE8 is out of range");
        assert_eq!(parse_key("cmd+").unwrap_err(), "empty key");
        assert_eq!(parse_key("é").unwrap_err(), "unknown key `é`");
    }

    #[test]
    fn scripting_t34_buttons() {
        assert_eq!(parse_button("home").unwrap(), (0x0C, 0x40, 80));
        assert_eq!(parse_button("volume-up").unwrap().1, 0xE9);
        assert_eq!(parse_button(" Power ").unwrap(), (0x0C, 0x30, 200));
        assert_eq!(parse_button("volume_down").unwrap(), (0x0C, 0xEA, 80));
        assert_eq!(parse_button("siri").unwrap_err(), "unknown button `siri` (home, lock, volume_up, volume_down)");
    }
}
