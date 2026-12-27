//! What a desktop and we say about our clipboards, by the extension of the protocol for more than Latin letters. Both
//! only tell that there is something, and send it when the other one asks.

use std::io::{self, Read, Write};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};

const TEXT: u32 = 1;
const CAPS: u32 = 1 << 24;
const REQUEST: u32 = 1 << 25;
const PEEK: u32 = 1 << 26;
const NOTIFY: u32 = 1 << 27;
const PROVIDE: u32 = 1 << 28;
/// Longer texts are left out. The server is started with the same limit.
pub const MOST: usize = 4 << 20;

#[derive(Debug, PartialEq, Eq)]
pub enum Word {
    /// It knows the extension.
    Hello,
    /// Whether there is a text.
    Has(bool),
    Asks,
    Text(String),
}

/// Reads what follows the length of a message. None for what we have no use for.
pub fn read(body: &[u8]) -> Option<Word> {
    let (flags, rest) = body.split_first_chunk()?;
    let flags = u32::from_be_bytes(*flags);
    match flags {
        _ if flags & CAPS != 0 => Some(Word::Hello),
        _ if flags & NOTIFY != 0 => Some(Word::Has(flags & TEXT != 0)),
        _ if flags & TEXT == 0 => None,
        _ if flags & REQUEST != 0 => Some(Word::Asks),
        _ if flags & PROVIDE != 0 => {
            let mut unpacked = ZlibDecoder::new(rest);
            let mut length = [0; 4];
            unpacked.read_exact(&mut length).ok()?;
            let length = u32::from_be_bytes(length) as usize;
            if length > MOST {
                return None;
            }
            let mut text = vec![0; length];
            unpacked.read_exact(&mut text).ok()?;
            let text = String::from_utf8_lossy(&text).trim_end_matches('\0').replace("\r\n", "\n");
            Some(Word::Text(text))
        }
        _ => None,
    }
}

/// A whole message.
pub fn message(word: &Word) -> Vec<u8> {
    let mut body = match word {
        // Nobody may send us a text without being asked, which is what the length of 0 says.
        Word::Hello => vec![CAPS | REQUEST | PEEK | NOTIFY | PROVIDE | TEXT, 0],
        Word::Has(true) => vec![NOTIFY | TEXT],
        Word::Has(false) => vec![NOTIFY],
        Word::Asks => vec![REQUEST | TEXT],
        Word::Text(_) => vec![PROVIDE | TEXT],
    }
    .into_iter()
    .flat_map(u32::to_be_bytes)
    .collect::<Vec<u8>>();
    if let Word::Text(text) = word {
        body.extend(pack(text).unwrap_or_default());
    }
    // A length below zero is what tells the extension apart.
    let length = -(body.len() as i32);
    [&[6, 0, 0, 0][..], &length.to_be_bytes(), &body].concat()
}

fn pack(text: &str) -> io::Result<Vec<u8>> {
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n") + "\0";
    let mut packed = ZlibEncoder::new(Vec::new(), Compression::fast());
    packed.write_all(&(text.len() as u32).to_be_bytes())?;
    packed.write_all(text.as_bytes())?;
    packed.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_understand_each_other() {
        let words = [Word::Has(true), Word::Has(false), Word::Asks, Word::Text("Grüße\n日本\n".into()), Word::Hello];
        for word in words {
            let message = message(&word);
            let length = i32::from_be_bytes(message[4..8].try_into().unwrap());
            assert_eq!(length, -(message.len() as i32 - 8));
            assert_eq!(read(&message[8..]), Some(word));
        }
    }

    #[test]
    fn strange_messages_are_left_out() {
        assert_eq!(read(&[]), None);
        assert_eq!(read(&(REQUEST | 2).to_be_bytes()), None, "it asks for a picture");
        assert_eq!(read(&[&(PROVIDE | TEXT).to_be_bytes()[..], b"nonsense"].concat()), None);
        // Something small that would become very large.
        let mut packed = ZlibEncoder::new(Vec::new(), Compression::fast());
        packed.write_all(&u32::MAX.to_be_bytes()).unwrap();
        packed.write_all(&[b'a'; 999]).unwrap();
        assert_eq!(read(&[&(PROVIDE | TEXT).to_be_bytes()[..], &packed.finish().unwrap()].concat()), None);
    }
}
