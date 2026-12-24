//! Names of keys and the codes a PC keyboard sends for them.

use anyhow::{Result, bail};
use emupilot_tools_proto::KeyStroke;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub scancode: u8,
    pub extended: bool,
}

/// The rows of a US keyboard with the code of their first key: without and with shift.
const ROWS: [(u8, &str, &str); 4] = [
    (0x02, "1234567890-=", "!@#$%^&*()_+"),
    (0x10, "qwertyuiop[]", "QWERTYUIOP{}"),
    (0x1E, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
    (0x2B, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
];

const NAMES: [(&[&str], u8, bool); 53] = [
    (&["enter", "return"], 0x1C, false),
    (&["esc", "escape"], 0x01, false),
    (&["tab"], 0x0F, false),
    (&["space", "spacebar"], 0x39, false),
    (&["backspace"], 0x0E, false),
    (&["delete", "del"], 0x53, true),
    (&["insert", "ins"], 0x52, true),
    (&["home"], 0x47, true),
    (&["end"], 0x4F, true),
    (&["pageup", "pgup", "prior"], 0x49, true),
    (&["pagedown", "pgdn", "pgdown", "next"], 0x51, true),
    (&["up", "arrowup", "uparrow"], 0x48, true),
    (&["down", "arrowdown", "downarrow"], 0x50, true),
    (&["left", "arrowleft", "leftarrow"], 0x4B, true),
    (&["right", "arrowright", "rightarrow"], 0x4D, true),
    (&["ctrl", "control", "controll", "ctrll", "leftctrl"], 0x1D, false),
    (&["controlr", "ctrlr", "rightctrl"], 0x1D, true),
    (&["shift", "shiftl", "leftshift"], 0x2A, false),
    (&["shiftr", "rightshift"], 0x36, false),
    (&["alt", "altl", "option", "leftalt"], 0x38, false),
    (&["altr", "altgr", "isolevel3shift", "rightalt"], 0x38, true),
    (&["win", "windows", "super", "superl", "meta", "metal", "cmd", "command"], 0x5B, true),
    (&["superr", "metar"], 0x5C, true),
    (&["menu", "apps", "contextmenu"], 0x5D, true),
    (&["capslock"], 0x3A, false),
    (&["numlock"], 0x45, false),
    (&["scrolllock"], 0x46, false),
    (&["printscreen", "print", "prtsc", "sysrq"], 0x37, true),
    // Shares its code with Num Lock on real keyboards; virtual ones know it as this.
    (&["pause", "break"], 0x46, true),
    (&["kpenter"], 0x1C, true),
    (&["kpadd", "kpplus"], 0x4E, false),
    (&["kpsubtract", "kpminus"], 0x4A, false),
    (&["kpmultiply"], 0x37, false),
    (&["kpdivide"], 0x35, true),
    (&["kpdecimal", "kpdelete"], 0x53, false),
    (&["kp0"], 0x52, false),
    (&["kp1"], 0x4F, false),
    (&["kp2"], 0x50, false),
    (&["kp3"], 0x51, false),
    (&["kp4"], 0x4B, false),
    (&["kp5"], 0x4C, false),
    (&["kp6"], 0x4D, false),
    (&["kp7"], 0x47, false),
    (&["kp8"], 0x48, false),
    (&["kp9"], 0x49, false),
    (&["plus"], 0x0D, false),
    (&["minus", "dash"], 0x0C, false),
    (&["comma"], 0x33, false),
    (&["period", "dot"], 0x34, false),
    (&["slash"], 0x35, false),
    (&["backslash"], 0x2B, false),
    (&["semicolon"], 0x27, false),
    (&["grave", "backtick"], 0x29, false),
];

/// Where a character is on a US keyboard, and whether it needs shift.
fn position(c: char) -> Option<(u8, bool)> {
    if c == ' ' {
        return Some((0x39, false));
    }
    ROWS.iter().find_map(|(first, plain, shifted)| {
        let find = |row: &str| row.chars().position(|k| k == c).map(|i| first + i as u8);
        find(plain).map(|code| (code, false)).or_else(|| find(shifted).map(|code| (code, true)))
    })
}

/// Understands the names that browsers, X11 and people use: `Page_Down`, `ArrowLeft`, `F5`, `a`.
pub fn find(name: &str) -> Option<Key> {
    let plain = |scancode| Some(Key { scancode, extended: false });
    let mut letters = name.chars();
    if let (Some(c), None) = (letters.next(), letters.next()) {
        return position(c.to_ascii_lowercase()).and_then(|(code, _)| plain(code));
    }
    let name: String = name.chars().filter(|c| !matches!(c, '_' | '-' | ' ')).collect::<String>().to_lowercase();
    if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return match number {
            1..=10 => plain(0x3A + number),
            11 | 12 => plain(0x57 + number - 11),
            13..=23 => plain(0x64 + number - 13),
            24 => plain(0x76),
            _ => None,
        };
    }
    let known = NAMES.iter().find(|(names, ..)| names.contains(&name.as_str()));
    known.map(|(_, scancode, extended)| Key { scancode: *scancode, extended: *extended })
}

/// Keys to press together, in that order, such as `ctrl+shift+t`.
pub fn chord(text: &str) -> Result<Vec<Key>> {
    let text = text.trim();
    let mut names: Vec<&str> = text.split('+').map(str::trim).collect();
    if let Some(rest) = text.strip_suffix('+') {
        // The plus itself is one of the keys.
        names = rest.trim_end_matches('+').split('+').map(str::trim).filter(|n| !n.is_empty()).collect();
        names.push("plus");
    }
    let mut keys = Vec::new();
    for name in names {
        let Some(key) = find(name) else {
            bail!(
                "There is no key named '{name}'. Use names such as enter, page_down, f5, ctrl, alt, shift, win, or a."
            );
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// The keys to press for a text, if the guest uses a US keyboard.
pub fn us_layout(text: &str) -> Result<Vec<KeyStroke>> {
    let stroke = |c: char| {
        let (scancode, shift) = match c {
            '\n' => (0x1C, false),
            '\t' => (0x0F, false),
            '\u{8}' => (0x0E, false),
            _ => position(c)?,
        };
        Some(KeyStroke { scancode, extended: false, shift, ctrl: false, alt: false })
    };
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| match stroke(c) {
            Some(stroke) => Ok(stroke),
            None => bail!("'{c}' is not on a US keyboard, and without EmuPilot Tools the guest gets nothing else."),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(name: &str) -> (u8, bool) {
        let key = find(name).unwrap_or_else(|| panic!("{name}"));
        (key.scancode, key.extended)
    }

    #[test]
    fn knows_keys_by_many_names() {
        assert_eq!(code("a"), (0x1E, false));
        assert_eq!(code("A"), (0x1E, false));
        assert_eq!(code("/"), (0x35, false));
        assert_eq!(code("Return"), (0x1C, false));
        assert_eq!(code("Page_Down"), (0x51, true));
        assert_eq!(code("ArrowLeft"), (0x4B, true));
        assert_eq!(code("Super_L"), (0x5B, true));
        assert_eq!([code("F1"), code("f10"), code("F11"), code("F12")].map(|k| k.0), [0x3B, 0x44, 0x57, 0x58]);
        assert!(find("F25").is_none() && find("hyper").is_none() && find("").is_none());
    }

    #[test]
    fn understands_combinations() {
        let codes = |text| chord(text).unwrap().iter().map(|k| k.scancode).collect::<Vec<_>>();
        assert_eq!(codes("ctrl+shift+Escape"), [0x1D, 0x2A, 0x01]);
        assert_eq!(codes("ctrl++"), [0x1D, 0x0D]);
        assert_eq!(codes("+"), [0x0D]);
        assert_eq!(codes(" alt + F4 "), [0x38, 0x3E]);
        assert!(chord("ctrl+nothing").is_err() && chord("").is_err());
    }

    #[test]
    fn types_on_a_us_keyboard() {
        let strokes = us_layout("aB \"\r\n").unwrap();
        let expected = [(0x1E, false), (0x30, true), (0x39, false), (0x28, true), (0x1C, false)];
        assert_eq!(strokes.iter().map(|s| (s.scancode, s.shift)).collect::<Vec<_>>(), expected);
        assert!(us_layout("ß").is_err());
        // Every printable character is somewhere.
        assert!((' '..='~').all(|c| position(c).is_some()));
    }
}
