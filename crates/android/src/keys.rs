//! What the keys of Android mean to a guest: to its keyboard, or to the terminal on its serial line.

use emupilot_machine::keys::{self, Key};

/// A key as Android reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Press {
    pub down: bool,
    /// The key code of Android, such as 66 for Enter.
    pub code: u32,
    /// The code of the hardware. Zero when the key comes from a keyboard on the screen.
    pub scan: u32,
    /// The character Android makes of it with the modifiers that are held, if it writes one.
    pub letter: Option<char>,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// The name the engine has for a key that writes nothing.
pub fn name(code: u32) -> Option<&'static str> {
    Some(match code {
        19 => "up",
        20 => "down",
        21 => "left",
        22 => "right",
        57 => "alt",
        58 => "altr",
        59 => "shift",
        60 => "shiftr",
        61 => "tab",
        62 => "space",
        66 => "enter",
        67 => "backspace",
        82 => "menu",
        92 => "pageup",
        93 => "pagedown",
        111 => "esc",
        112 => "delete",
        113 => "ctrl",
        114 => "ctrlr",
        115 => "capslock",
        116 => "scrolllock",
        117 => "win",
        118 => "superr",
        120 => "printscreen",
        121 => "pause",
        122 => "home",
        123 => "end",
        124 => "insert",
        131 => "f1",
        132 => "f2",
        133 => "f3",
        134 => "f4",
        135 => "f5",
        136 => "f6",
        137 => "f7",
        138 => "f8",
        139 => "f9",
        140 => "f10",
        141 => "f11",
        142 => "f12",
        143 => "numlock",
        160 => "kpenter",
        _ => return None,
    })
}

/// The character of a key on a US keyboard, for devices that do not say it themselves.
pub fn letter(code: u32, shift: bool) -> Option<char> {
    let (plain, shifted) = match code {
        7..=16 => (b"0123456789"[code as usize - 7], b")!@#$%^&*("[code as usize - 7]),
        29..=54 => (b'a' + (code - 29) as u8, b'A' + (code - 29) as u8),
        55 => (b',', b'<'),
        56 => (b'.', b'>'),
        62 => (b' ', b' '),
        68 => (b'`', b'~'),
        69 => (b'-', b'_'),
        70 => (b'=', b'+'),
        71 => (b'[', b'{'),
        72 => (b']', b'}'),
        73 => (b'\\', b'|'),
        74 => (b';', b':'),
        75 => (b'\'', b'"'),
        76 => (b'/', b'?'),
        77 => (b'@', b'@'),
        81 => (b'+', b'+'),
        17 => (b'*', b'*'),
        18 => (b'#', b'#'),
        _ => return None,
    };
    Some(if shift { shifted } else { plain } as char)
}

/// The key of a PC keyboard for the code Linux has for a key of real hardware.
pub fn hardware(scan: u32) -> Option<Key> {
    let extended = |scancode| Some(Key { scancode, extended: true });
    match scan {
        1..=83 | 86..=88 => Some(Key { scancode: scan as u8, extended: false }),
        96 => extended(0x1C),
        97 => extended(0x1D),
        98 => extended(0x35),
        99 => extended(0x37),
        100 => extended(0x38),
        102 => extended(0x47),
        103 => extended(0x48),
        104 => extended(0x49),
        105 => extended(0x4B),
        106 => extended(0x4D),
        107 => extended(0x4F),
        108 => extended(0x50),
        109 => extended(0x51),
        110 => extended(0x52),
        111 => extended(0x53),
        119 => extended(0x46),
        125 => extended(0x5B),
        126 => extended(0x5C),
        127 => extended(0x5D),
        _ => None,
    }
}

/// The key that writes a character on a US keyboard, and whether shift is held for it.
pub fn stroke(letter: char) -> Option<(Key, bool)> {
    let text = if letter == '\r' { "\n".to_owned() } else { letter.to_string() };
    let stroke = keys::us_layout(&text).ok()?.pop()?;
    Some((Key { scancode: stroke.scancode, extended: stroke.extended }, stroke.shift))
}

/// What a terminal receives for a key that has a name.
pub fn bytes_of(name: &str) -> Option<Vec<u8>> {
    let plain: &[u8] = match name {
        "enter" | "kpenter" => b"\r",
        "tab" => b"\t",
        "esc" => b"\x1b",
        "backspace" => b"\x7f",
        "space" => b" ",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
        "insert" => b"\x1b[2~",
        "delete" => b"\x1b[3~",
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        _ => {
            let number: usize = name.strip_prefix('f')?.parse().ok()?;
            let code = [11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24].get(number.checked_sub(1)?)?;
            return Some(format!("\x1b[{code}~").into_bytes());
        }
    };
    Some(plain.to_vec())
}

/// What a terminal receives for a character while Ctrl or Alt is held.
pub fn bytes_for(letter: char, ctrl: bool, alt: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if alt {
        bytes.push(0x1b);
    }
    match letter {
        // Ctrl with a letter is the code of that letter in the alphabet, and a few signs have one too.
        '@'..='_' | 'a'..='z' if ctrl => bytes.push(letter.to_ascii_uppercase() as u8 & 0x1f),
        ' ' if ctrl => bytes.push(0),
        '?' if ctrl => bytes.push(0x7f),
        _ => bytes.extend(letter.encode_utf8(&mut [0; 4]).bytes()),
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_a_real_keyboard_keep_their_place() {
        assert_eq!(hardware(30), Some(Key { scancode: 0x1E, extended: false }), "A");
        assert_eq!(hardware(103), keys::find("up"));
        assert_eq!(hardware(111), keys::find("delete"));
        assert_eq!(hardware(125), keys::find("win"));
        assert_eq!(hardware(88), keys::find("f12"));
        assert_eq!(hardware(240), None);
    }

    #[test]
    fn every_named_key_is_one_the_engine_knows() {
        for code in 0..300 {
            if let Some(name) = name(code) {
                assert!(keys::find(name).is_some(), "{name}");
            }
        }
    }

    #[test]
    fn characters_find_their_key() {
        assert_eq!(stroke('a'), Some((Key { scancode: 0x1E, extended: false }, false)));
        assert_eq!(stroke('!'), Some((Key { scancode: 0x02, extended: false }, true)));
        assert_eq!(stroke('~').map(|s| s.1), Some(true));
        assert_eq!(stroke('é'), None);
        assert_eq!((letter(8, false), letter(8, true), letter(30, true)), (Some('1'), Some('!'), Some('B')));
    }

    #[test]
    fn a_terminal_gets_what_it_expects() {
        assert_eq!(bytes_for('c', true, false), [3]);
        assert_eq!(bytes_for('x', false, true), [0x1b, b'x']);
        assert_eq!(bytes_for('é', false, false), "é".as_bytes());
        assert_eq!(bytes_of("f5").unwrap(), b"\x1b[15~");
        assert_eq!(bytes_of("up").unwrap(), b"\x1b[A");
        assert_eq!(bytes_of("f13"), None);
    }
}
