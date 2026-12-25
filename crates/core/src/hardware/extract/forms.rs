//! Bytes in the forms that other tools and people want them in.

use std::fmt::Write;

use crate::base64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// A program again as the file it was loaded from.
    Program,
    /// What is in compressed data.
    Unpacked,
    Raw,
    Dump,
    Hex,
    C,
    Rust,
    Python,
    Base64,
    Strings,
    Code,
}

pub struct About {
    pub form: Form,
    /// As agents write it.
    pub name: &'static str,
    /// As people read it.
    pub label: &'static str,
    pub about: &'static str,
    pub extension: &'static str,
}

const fn about(
    form: Form,
    name: &'static str,
    label: &'static str,
    extension: &'static str,
    about: &'static str,
) -> About {
    About { form, name, label, about, extension }
}

pub static FORMS: [About; 11] = [
    about(
        Form::Program,
        "program",
        "Program",
        "exe",
        "A file that other tools open, with headers and imports repaired",
    ),
    about(Form::Unpacked, "unpacked", "Unpacked", "bin", "What is inside of compressed data"),
    about(Form::Raw, "raw", "Raw Bytes", "bin", "Exactly these bytes"),
    about(Form::Dump, "dump", "Hex Dump", "txt", "Addresses, bytes and characters in rows"),
    about(Form::Hex, "hex", "Hex", "txt", "Only the digits"),
    about(Form::C, "c", "C Array", "h", "Source code for C and C++"),
    about(Form::Rust, "rust", "Rust Array", "rs", "Source code for Rust"),
    about(Form::Python, "python", "Python Bytes", "py", "Source code for Python"),
    about(Form::Base64, "base64", "Base64", "txt", "Text that survives everywhere"),
    about(Form::Strings, "strings", "Strings", "txt", "All readable text, with its addresses"),
    about(Form::Code, "code", "Instructions", "asm", "What a processor would do with them"),
];

impl Form {
    pub fn about(self) -> &'static About {
        FORMS.iter().find(|f| f.form == self).unwrap()
    }

    pub fn is_text(self) -> bool {
        !matches!(self, Form::Program | Form::Unpacked | Form::Raw)
    }
}

/// Rows of 16 bytes with their addresses.
pub fn dump(bytes: &[u8], address: u64) -> String {
    let mut text = String::with_capacity(bytes.len() * 5);
    for (index, row) in bytes.chunks(16).enumerate() {
        let _ = write!(text, "{:016x} ", address.wrapping_add(index as u64 * 16));
        for i in 0..16 {
            text += if i == 8 { "  " } else { " " };
            match row.get(i) {
                Some(byte) => _ = write!(text, "{byte:02x}"),
                None => text += "  ",
            }
        }
        let letters = row.iter().map(|b| if (0x20..0x7F).contains(b) { *b as char } else { '.' });
        text += "  ";
        text.extend(letters);
        text.push('\n');
    }
    text
}

fn rows(bytes: &[u8], each: impl Fn(&u8) -> String, between: &str) -> String {
    let rows = bytes.chunks(16).map(|row| format!("    {}", row.iter().map(&each).collect::<Vec<_>>().join(between)));
    rows.collect::<Vec<_>>().join("\n")
}

/// Text of at least 5 characters, in one byte each or in two as Windows has it.
pub fn strings(bytes: &[u8], address: u64) -> String {
    const LEAST: usize = 5;
    let is_letter = |b: u8| (0x20..0x7F).contains(&b) || b == b'\t';
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let narrow = bytes[at..].iter().take_while(|b| is_letter(**b)).count();
        let wide = bytes[at..].as_chunks::<2>().0.iter().take_while(|c| is_letter(c[0]) && c[1] == 0).count();
        // A short text of one kind can be the beginning of a long one of the other.
        let (count, step) = if wide >= LEAST { (wide, 2) } else { (narrow, 1) };
        if count >= LEAST {
            found.push((at, (0..count).map(|i| bytes[at + i * step] as char).collect()));
            at += count * step;
        } else {
            at += narrow.max(1);
        }
    }
    let lines = found.iter().map(|(at, text)| format!("{:#x}  {text}\n", address.wrapping_add(*at as u64)));
    lines.collect()
}

/// `None` for the forms that need more than the bytes.
pub fn written(form: Form, bytes: &[u8], address: u64) -> Option<Vec<u8>> {
    let hex = |b: &u8| format!("{b:#04x}");
    let count = bytes.len();
    let text = match form {
        Form::Raw => return Some(bytes.to_vec()),
        Form::Dump => dump(bytes, address),
        Form::Hex => {
            bytes.chunks(32).map(|r| r.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n").collect()
        }
        Form::C => format!(
            "// {count} bytes from {address:#x}\nstatic const unsigned char memory_{address:x}[{count}] = {{\n{},\n}};\n",
            rows(bytes, hex, ", ").replace('\n', ",\n")
        ),
        Form::Rust => format!(
            "/// {count} bytes from {address:#x}\npub static MEMORY_{address:X}: [u8; {count}] = [\n{},\n];\n",
            rows(bytes, hex, ", ").replace('\n', ",\n")
        ),
        Form::Python => {
            let rows = bytes.chunks(16).map(|r| r.iter().map(|b| format!("\\x{b:02x}")).collect::<String>());
            let rows: Vec<_> = rows.map(|r| format!("    b\"{r}\"")).collect();
            format!("# {count} bytes from {address:#x}\nmemory_{address:x} = (\n{}\n)\n", rows.join("\n"))
        }
        Form::Base64 => base64::encode(bytes),
        Form::Strings => strings(bytes, address),
        Form::Program | Form::Unpacked | Form::Code => return None,
    };
    Some(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(form: Form, bytes: &[u8]) -> String {
        String::from_utf8(written(form, bytes, 0x1000).unwrap()).unwrap()
    }

    #[test]
    fn bytes_become_source_code() {
        let bytes: Vec<u8> = (0..18).collect();
        let c = text(Form::C, &bytes);
        assert!(
            c.contains("memory_1000[18] = {\n    0x00, 0x01,") && c.ends_with("0x0f,\n    0x10, 0x11,\n};\n"),
            "{c}"
        );
        assert!(text(Form::Rust, &bytes).contains("pub static MEMORY_1000: [u8; 18] = [\n    0x00"));
        let python = text(Form::Python, &bytes);
        assert!(python.contains("memory_1000 = (\n    b\"\\x00\\x01") && python.ends_with("\\x11\"\n)\n"), "{python}");
        assert_eq!((text(Form::Hex, &bytes[..3]), text(Form::Base64, b"abc")), ("000102\n".into(), "YWJj".into()));
        assert_eq!(written(Form::Raw, &bytes, 0).unwrap(), bytes);
    }

    #[test]
    fn a_dump_has_addresses_and_letters() {
        let text = text(Form::Dump, b"0123456789abcdef\x00Z");
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[0].starts_with("0000000000001000  30 31") && lines[0].ends_with("65 66  0123456789abcdef"));
        assert!(lines[1].starts_with("0000000000001010  00 5a") && lines[1].ends_with("  .Z"));
        assert_eq!(lines[0].find("0123456789"), lines[1].find(".Z"), "the letters are below each other");
    }

    #[test]
    fn strings_of_both_kinds_are_found_where_they_are() {
        let mut bytes = vec![0, 1, 2];
        bytes.extend(b"hello world\0abc\0");
        let wide = bytes.len();
        bytes.extend("C:\\Windows".encode_utf16().flat_map(u16::to_le_bytes));
        bytes.extend([0, 0, 0xFF]);
        assert_eq!(text(Form::Strings, &bytes), format!("0x1003  hello world\n{:#x}  C:\\Windows\n", 0x1000 + wide));
    }

    #[test]
    fn every_form_is_described_once() {
        let mut names: Vec<_> = FORMS.iter().map(|f| f.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), FORMS.len());
        assert!(FORMS.iter().all(|f| f.form.about().name == f.name));
    }
}
