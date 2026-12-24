//! The part of the D-Bus wire protocol that two programs need to talk to each other without a bus.

use std::io::{self, Read, Write};

/// What the specification allows, which is also more than any screen needs.
const MAX_BODY: usize = 128 << 20;
const MAX_FIELDS: usize = 64 << 10;
const NO_REPLY: u8 = 1;

pub const CALL: u8 = 1;
pub const RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

pub const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

#[derive(Debug, Clone, Default)]
pub struct Message {
    pub kind: u8,
    pub flags: u8,
    pub serial: u32,
    /// The call this message answers.
    pub answers: u32,
    pub path: String,
    pub interface: String,
    pub member: String,
    pub signature: String,
    pub body: Vec<u8>,
}

impl Message {
    pub fn call(path: &str, interface: &str, member: &str, signature: &str, body: Body) -> Self {
        Self {
            kind: CALL,
            path: path.into(),
            interface: interface.into(),
            member: member.into(),
            signature: signature.into(),
            body: body.0,
            ..Self::default()
        }
    }

    /// A call whose outcome does not matter.
    pub fn post(path: &str, interface: &str, member: &str, signature: &str, body: Body) -> Self {
        Self { flags: NO_REPLY, ..Self::call(path, interface, member, signature, body) }
    }

    pub fn answer(to: &Message, signature: &str, body: Body) -> Self {
        Self { kind: RETURN, answers: to.serial, signature: signature.into(), body: body.0, ..Self::default() }
    }

    pub fn wants_reply(&self) -> bool {
        self.kind == CALL && self.flags & NO_REPLY == 0
    }

    pub fn args(&self) -> Args<'_> {
        Args { data: &self.body, at: 0 }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut m = Body(vec![b'l', self.kind, self.flags, 1]);
        m.put(&(self.body.len() as u32).to_le_bytes());
        m.put(&self.serial.to_le_bytes());
        m.put(&[0; 4]);
        let start = m.0.len();
        for (code, kind, text) in
            [(1, "o", &self.path), (2, "s", &self.interface), (3, "s", &self.member), (8, "g", &self.signature)]
        {
            if !text.is_empty() {
                m.align(8);
                m.put(&[code]);
                m = m.signature(kind);
                m = if kind == "g" { m.signature(text) } else { m.str(text) };
            }
        }
        if self.answers != 0 {
            m.align(8);
            m.put(&[5]);
            m = m.signature("u").u32(self.answers);
        }
        let length = (m.0.len() - start) as u32;
        m.0[start - 4..start].copy_from_slice(&length.to_le_bytes());
        m.align(8);
        m.put(&self.body);
        m.0
    }

    /// Reads the next message into this one, whose memory is used again.
    pub fn read(&mut self, r: &mut impl Read) -> io::Result<()> {
        let mut fixed = [0u8; 16];
        r.read_exact(&mut fixed)?;
        let number = |at: usize| u32::from_le_bytes(fixed[at..at + 4].try_into().unwrap());
        let (body, fields) = (number(4) as usize, number(12) as usize);
        if fixed[0] != b'l' || fixed[3] != 1 || body > MAX_BODY || fields > MAX_FIELDS {
            return Err(invalid("a D-Bus message is malformed"));
        }
        (self.kind, self.flags, self.serial, self.answers) = (fixed[1], fixed[2], number(8), 0);
        [&mut self.path, &mut self.interface, &mut self.member, &mut self.signature]
            .into_iter()
            .for_each(String::clear);

        fill(r, &mut self.body, fields.next_multiple_of(8))?;
        let mut args = Args { data: &self.body[..fields], at: 0 };
        while args.at < fields {
            args.align(8);
            let code = args.u8()?;
            let value = args.variant()?;
            match (code, value) {
                (1, Value::Text(text)) => self.path = text,
                (2, Value::Text(text)) => self.interface = text,
                (3, Value::Text(text)) => self.member = text,
                (5, Value::Number(serial)) => self.answers = serial as u32,
                (8, Value::Text(text)) => self.signature = text,
                _ => {}
            }
        }
        fill(r, &mut self.body, body)
    }
}

fn fill(r: &mut impl Read, buffer: &mut Vec<u8>, length: usize) -> io::Result<()> {
    buffer.clear();
    // Does not touch the memory twice, unlike filling it with zeros first.
    match r.take(length as u64).read_to_end(buffer)? {
        n if n == length => Ok(()),
        _ => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Arguments being written.
#[derive(Debug, Clone, Default)]
pub struct Body(Vec<u8>);

impl Body {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    fn put(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    pub fn u16(mut self, v: u16) -> Self {
        self.align(2);
        self.put(&v.to_le_bytes());
        self
    }

    pub fn u32(mut self, v: u32) -> Self {
        self.align(4);
        self.put(&v.to_le_bytes());
        self
    }

    pub fn i32(self, v: i32) -> Self {
        self.u32(v as u32)
    }

    pub fn str(mut self, text: &str) -> Self {
        self = self.u32(text.len() as u32);
        self.put(text.as_bytes());
        self.put(&[0]);
        self
    }

    fn signature(mut self, text: &str) -> Self {
        self.put(&[text.len() as u8]);
        self.put(text.as_bytes());
        self.put(&[0]);
        self
    }

    pub fn bytes(mut self, bytes: &[u8]) -> Self {
        self = self.u32(bytes.len() as u32);
        self.put(bytes);
        self
    }

    /// The answer to "which properties do you have": at most one, a list of texts.
    pub fn properties(mut self, list: Option<(&str, &[&str])>) -> Self {
        self = self.u32(0);
        self.align(8);
        let start = self.0.len();
        if let Some((name, texts)) = list {
            self = self.str(name).signature("as").u32(0);
            let inner = self.0.len();
            for text in texts {
                self = self.str(text);
            }
            let length = (self.0.len() - inner) as u32;
            self.0[inner - 4..inner].copy_from_slice(&length.to_le_bytes());
        }
        // The padding in front of the first entry does not count.
        let length = (self.0.len() - start) as u32;
        self.0[..4].copy_from_slice(&length.to_le_bytes());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Number(u64),
    Text(String),
    /// Something nobody here asks for.
    Other,
}

/// Arguments being read.
pub struct Args<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Args<'a> {
    fn align(&mut self, to: usize) {
        self.at = self.at.next_multiple_of(to);
    }

    fn take(&mut self, length: usize) -> io::Result<&'a [u8]> {
        let end = self.at.checked_add(length).filter(|end| *end <= self.data.len());
        let end = end.ok_or_else(|| invalid("a D-Bus message ends early"))?;
        let part = &self.data[self.at..end];
        self.at = end;
        Ok(part)
    }

    fn number(&mut self, size: usize) -> io::Result<u64> {
        self.align(size);
        let mut bytes = [0u8; 8];
        bytes[..size].copy_from_slice(self.take(size)?);
        Ok(u64::from_le_bytes(bytes))
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.number(1)? as u8)
    }

    pub fn u32(&mut self) -> io::Result<u32> {
        Ok(self.number(4)? as u32)
    }

    pub fn i32(&mut self) -> io::Result<i32> {
        Ok(self.u32()? as i32)
    }

    pub fn u64(&mut self) -> io::Result<u64> {
        self.number(8)
    }

    pub fn str(&mut self) -> io::Result<String> {
        let length = self.u32()? as usize;
        self.text(length)
    }

    fn text(&mut self, length: usize) -> io::Result<String> {
        let text = String::from_utf8_lossy(self.take(length)?).into_owned();
        self.take(1)?;
        Ok(text)
    }

    pub fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let length = self.u32()? as usize;
        self.take(length)
    }

    fn variant(&mut self) -> io::Result<Value> {
        let length = self.u8()? as usize;
        let signature = self.text(length)?;
        self.value(&mut signature.as_str(), 0)
    }

    /// Reads one value and takes its type off the front of `signature`.
    fn value(&mut self, signature: &mut &str, depth: u8) -> io::Result<Value> {
        let Some(kind) = signature.chars().next().filter(|c| c.is_ascii() && depth < 16) else {
            return Err(invalid("a D-Bus value has no type"));
        };
        *signature = &signature[1..];
        Ok(match kind {
            'y' => Value::Number(self.number(1)?),
            'n' | 'q' => Value::Number(self.number(2)?),
            'b' | 'i' | 'u' | 'h' => Value::Number(self.number(4)?),
            'x' | 't' | 'd' => Value::Number(self.number(8)?),
            's' | 'o' => Value::Text(self.str()?),
            'g' => {
                let length = self.u8()? as usize;
                Value::Text(self.text(length)?)
            }
            'v' => {
                let length = self.u8()? as usize;
                let inner = self.text(length)?;
                self.value(&mut inner.as_str(), depth + 1)?
            }
            'a' => {
                let length = self.u32()? as usize;
                self.align(match signature.chars().next() {
                    Some('x' | 't' | 'd' | '(' | '{') => 8,
                    Some('n' | 'q') => 2,
                    Some('y' | 'g' | 'v') => 1,
                    _ => 4,
                });
                self.take(length)?;
                skip_type(signature)?;
                Value::Other
            }
            '(' | '{' => {
                self.align(8);
                while !signature.starts_with([')', '}']) {
                    self.value(signature, depth + 1)?;
                }
                *signature = &signature[1..];
                Value::Other
            }
            _ => return Err(invalid("a D-Bus value has an unknown type")),
        })
    }

    /// The entries of a dictionary from names to values, as in every message about properties.
    pub fn properties(&mut self) -> io::Result<Vec<(String, Value)>> {
        let length = self.u32()? as usize;
        self.align(8);
        let end = self.at + length;
        if end > self.data.len() {
            return Err(invalid("a D-Bus message ends early"));
        }
        let mut list = Vec::new();
        while self.at < end {
            self.align(8);
            list.push((self.str()?, self.variant()?));
        }
        Ok(list)
    }
}

fn skip_type(signature: &mut &str) -> io::Result<()> {
    let mut depth = 0;
    for (i, c) in signature.char_indices() {
        match c {
            '(' | '{' => depth += 1,
            ')' | '}' => depth -= 1,
            'a' => continue,
            _ => {}
        }
        if depth == 0 {
            *signature = &signature[i + 1..];
            return Ok(());
        }
    }
    Err(invalid("a D-Bus type is incomplete"))
}

/// Takes our end of a connection into use. The other program was handed its end, which is all the proof there
/// needs to be, so it does not ask who we are.
pub fn sign_in(s: &mut (impl Read + Write)) -> io::Result<()> {
    // Anonymous callers may leave a note, and QEMU waits for one that does not come. This one says "app".
    s.write_all(b"\0AUTH ANONYMOUS 617070\r\n")?;
    let answer = read_line(s)?;
    if !answer.starts_with("OK") {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("D-Bus sign-in failed: {answer}")));
    }
    s.write_all(b"BEGIN\r\n")
}

/// Byte by byte, because messages follow without a gap.
fn read_line(r: &mut impl Read) -> io::Result<String> {
    let (mut line, mut byte) = (Vec::new(), [0u8; 1]);
    while !line.ends_with(b"\r\n") {
        if line.len() > 4096 {
            return Err(invalid("a D-Bus sign-in line is too long"));
        }
        r.read_exact(&mut byte)?;
        line.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&line[..line.len() - 2]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_wire() {
        let body = Body::default().u16(7).i32(-3).str("héllo").bytes(&[1, 2, 3]).u32(9);
        let sent = Message { serial: 5, ..Message::call("/a/b", "org.x.Y", "Do", "qisayu", body) };
        let mut wire = sent.encode();
        // The second one starts right behind the first.
        wire.extend(Message { serial: 6, ..Message::answer(&sent, "", Body::default()) }.encode());
        let (mut r, mut got) = (wire.as_slice(), Message::default());
        got.read(&mut r).unwrap();
        assert_eq!((got.kind, got.serial, got.path.as_str(), got.member.as_str()), (CALL, 5, "/a/b", "Do"));
        assert_eq!((got.interface.as_str(), got.signature.as_str()), ("org.x.Y", "qisayu"));
        assert!(got.wants_reply());
        let mut args = got.args();
        assert_eq!(args.number(2).unwrap(), 7);
        assert_eq!(args.i32().unwrap(), -3);
        assert_eq!(args.str().unwrap(), "héllo");
        assert_eq!(args.bytes().unwrap(), [1, 2, 3]);
        assert_eq!(args.u32().unwrap(), 9);
        assert!(args.u32().is_err());
        got.read(&mut r).unwrap();
        assert_eq!((got.kind, got.answers, got.path.as_str(), got.body.len()), (RETURN, 5, "", 0));
        assert!(r.is_empty());
    }

    #[test]
    fn property_lists() {
        let body = Body::default().properties(Some(("Interfaces", &["one", "three"])));
        let m = Message { body: body.0, ..Message::default() };
        assert_eq!(m.args().properties().unwrap(), [("Interfaces".to_owned(), Value::Other)]);
        let none = Message { body: Body::default().properties(None).0, ..Message::default() };
        assert!(none.args().properties().unwrap().is_empty());

        // a{sv} with a boolean, a nested variant, an array of structures and a text behind it.
        let mut body = Body::default().u32(0);
        body.align(8);
        body = body.str("Flag").signature("b").u32(1);
        body.align(8);
        body = body.str("Nested").signature("v").signature("u").u32(42);
        body.align(8);
        body = body.str("List").signature("a(ii)").u32(16);
        body.align(8);
        body = body.i32(1).i32(2).i32(3).i32(4);
        body.align(8);
        body = body.str("Name").signature("s").str("VGA");
        let length = body.0.len() as u32 - 8;
        body.0[..4].copy_from_slice(&length.to_le_bytes());
        let m = Message { body: body.0, ..Message::default() };
        let expected = [
            ("Flag", Value::Number(1)),
            ("Nested", Value::Number(42)),
            ("List", Value::Other),
            ("Name", Value::Text("VGA".into())),
        ]
        .map(|(name, value)| (name.to_owned(), value));
        assert_eq!(m.args().properties().unwrap(), expected);
    }

    #[test]
    fn damaged_messages_are_refused() {
        let good = Message { serial: 1, ..Message::call("/a", "b.c", "D", "s", Body::default().str("text")) }.encode();
        assert!(Message::default().read(&mut &good[..good.len() - 1]).is_err());
        let mut long = good.clone();
        long[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Message::default().read(&mut long.as_slice()).is_err());
        let lies = Message { body: Body::default().u32(500).0, ..Message::default() };
        assert!(lies.args().str().is_err() && lies.args().properties().is_err() && lies.args().bytes().is_err());
    }
}
