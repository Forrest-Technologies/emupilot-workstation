//! Base64 as in RFC 4648, with padding.

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut text = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let n = u32::from_be_bytes([0, part[0], *part.get(1).unwrap_or(&0), *part.get(2).unwrap_or(&0)]);
        for i in 0..4 {
            let used = i <= part.len();
            text.push(if used { LETTERS[(n >> (18 - 6 * i)) as usize & 63] } else { b'=' });
        }
    }
    String::from_utf8(text).expect("only letters from the table")
}

const VALUES: [u8; 256] = {
    let mut values = [u8::MAX; 256];
    let mut i = 0;
    while i < LETTERS.len() {
        values[LETTERS[i] as usize] = i as u8;
        i += 1;
    }
    values
};

/// Line breaks and other white space are skipped.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    // QEMU returns large unwrapped blocks. Decode whole groups until padding,
    // whitespace or a partial group requires the general path.
    let mut input = text.as_bytes();
    while let Some((group, rest)) = input.split_first_chunk::<4>() {
        let [a, b, c, d] = group.map(|ch| VALUES[ch as usize]);
        if a | b | c | d == u8::MAX {
            break;
        }
        bytes.extend_from_slice(&[a << 2 | b >> 4, b << 4 | c >> 2, c << 6 | d]);
        input = rest;
    }
    let (mut bits, mut count) = (0u32, 0);
    let mut letters = input.iter().copied().filter(|c| !c.is_ascii_whitespace());
    for c in letters.by_ref() {
        if c == b'=' {
            break;
        }
        let value = VALUES[c as usize];
        if value == u8::MAX {
            return None;
        }
        bits = bits << 6 | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    letters.all(|c| c == b'=').then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_standard() {
        let pairs =
            [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE=")];
        for (plain, encoded) in pairs {
            assert_eq!(encode(plain.as_bytes()), encoded);
            assert_eq!(decode(encoded).unwrap(), plain.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode(&encode(&all)).unwrap(), all);
        for i in 0..=all.len() {
            let mut wrapped = encode(&all[..i]);
            wrapped.insert(i, ' ');
            assert_eq!(decode(&wrapped).unwrap(), all[..i]);
        }
        assert!(decode("Zm9v!AAA").is_none());
        assert_eq!(decode("Zm 9v\n").unwrap(), b"foo");
        assert!(decode("Zg==x").is_none() && decode("-").is_none());
    }
}
