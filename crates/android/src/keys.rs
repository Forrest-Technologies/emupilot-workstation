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
    /// It is one that only the right Alt key gives, as on many keyboards outside of the US. That key then means nothing
    /// else.
    pub third: bool,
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

/// The keys that change what others mean.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Held {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

/// What a terminal receives for a key that has a name, as xterm has it. `own_arrows` is a mode that full screen programs
/// turn on.
pub fn bytes_of(name: &str, held: Held, own_arrows: bool) -> Option<Vec<u8>> {
    let with = 1 + held.shift as u8 + 2 * held.alt as u8 + 4 * held.ctrl as u8;
    let sign = |sign: char, lead: &str| match with {
        1 => format!("\x1b{lead}{sign}"),
        _ => format!("\x1b[1;{with}{sign}"),
    };
    let arrow = |letter: char| sign(letter, if own_arrows { "O" } else { "[" });
    let number = |code: u8| match with {
        1 => format!("\x1b[{code}~"),
        _ => format!("\x1b[{code};{with}~"),
    };
    let text = |text: &str| if held.alt { format!("\x1b{text}") } else { text.to_owned() };
    let bytes = match name {
        "enter" | "kpenter" => text("\r"),
        "tab" if held.shift => "\x1b[Z".into(),
        "tab" => text("\t"),
        "esc" => text("\x1b"),
        "backspace" => text(if held.ctrl { "\x08" } else { "\x7f" }),
        "space" => text(if held.ctrl { "\0" } else { " " }),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" => arrow('H'),
        "end" => arrow('F'),
        "insert" => number(2),
        "delete" => number(3),
        "pageup" => number(5),
        "pagedown" => number(6),
        _ => match name.strip_prefix('f')?.parse::<usize>().ok()? {
            n @ 1..=4 => sign(['P', 'Q', 'R', 'S'][n - 1], "O"),
            n @ 5..=12 => number([15, 17, 18, 19, 20, 21, 23, 24][n - 5]),
            _ => return None,
        },
    };
    Some(bytes.into_bytes())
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
        let bytes = |name: &str, held| String::from_utf8(bytes_of(name, held, false).unwrap()).unwrap();
        let (none, ctrl) = (Held::default(), Held { ctrl: true, ..Held::default() });
        assert_eq!((bytes("f5", none), bytes("f1", none)), ("\x1b[15~".into(), "\x1bOP".into()));
        assert_eq!((bytes("up", none), bytes("left", ctrl)), ("\x1b[A".into(), "\x1b[1;5D".into()));
        assert_eq!(bytes_of("up", none, true).unwrap(), b"\x1bOA");
        assert_eq!(bytes("tab", Held { shift: true, ..none }), "\x1b[Z");
        assert_eq!(bytes("backspace", Held { alt: true, ..none }), "\x1b\x7f");
        assert_eq!(bytes("delete", Held { shift: true, alt: true, ctrl: true }), "\x1b[3;8~");
        assert_eq!(bytes_of("f13", none, false), None);
    }
}
