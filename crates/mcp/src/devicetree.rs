//! Device trees, which describe ARM machines to their firmware and system, in the notation people write them in.

use std::fmt::Write;

const BEGIN: u32 = 1;
const END: u32 = 2;
const PROPERTY: u32 = 3;
const NOTHING: u32 = 4;
const DEEPEST: usize = 64;
/// Longer values are data and of little use in a listing.
const MOST_CELLS: usize = 64;

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn text(bytes: &[u8], at: usize) -> Option<&str> {
    let rest = bytes.get(at..)?;
    std::str::from_utf8(&rest[..rest.iter().position(|b| *b == 0)?]).ok()
}

/// Lists the nodes whose path contains `filter`, with what is below them. Nothing if this is no device tree.
pub fn listing(blob: &[u8], filter: &str) -> Option<String> {
    if word(blob, 0)? != 0xD00D_FEED {
        return None;
    }
    let (structure, strings) = (word(blob, 8)? as usize, word(blob, 12)? as usize);
    let filter = filter.to_lowercase();
    let mut out = String::new();
    // The path of every node around, and whether it is listed.
    let mut around: Vec<(String, bool)> = Vec::new();
    let mut at = structure;
    loop {
        let token = word(blob, at)?;
        at += 4;
        match token {
            BEGIN => {
                let name = text(blob, at)?;
                at += (name.len() + 1).next_multiple_of(4);
                let (parent, listed) = around.last().map_or(("", false), |(path, listed)| (path.as_str(), *listed));
                let path =
                    if name.is_empty() { "/".into() } else { format!("{}/{name}", parent.trim_end_matches('/')) };
                let listed = listed || path.to_lowercase().contains(&filter);
                if listed {
                    let shown = if name.is_empty() { "/" } else { name };
                    let _ = writeln!(out, "{}{shown} {{", indent(&around));
                }
                if around.len() == DEEPEST {
                    return None;
                }
                around.push((path, listed));
            }
            END => {
                let (_, listed) = around.pop()?;
                if listed {
                    let _ = writeln!(out, "{}}};", indent(&around));
                }
                if around.is_empty() {
                    return Some(out);
                }
            }
            PROPERTY => {
                let (length, name) = (word(blob, at)? as usize, word(blob, at + 4)? as usize);
                let value = blob.get(at + 8..at + 8 + length)?;
                at += 8 + length.next_multiple_of(4);
                if around.last().is_some_and(|(_, listed)| *listed) {
                    let name = text(blob, strings + name)?;
                    let _ = writeln!(out, "{}{name}{};", indent(&around), describe(value));
                }
            }
            NOTHING => {}
            _ => return None,
        }
    }
}

fn indent(around: &[(String, bool)]) -> String {
    "  ".repeat(around.iter().filter(|(_, listed)| *listed).count())
}

/// ` = "text"`, ` = <0x1 0x2>` or ` = [01 02 03]`, by what the value looks like.
fn describe(value: &[u8]) -> String {
    if value.is_empty() {
        return String::new();
    }
    let texts: Vec<_> = value.strip_suffix(&[0]).unwrap_or(&[]).split(|b| *b == 0).collect();
    let readable = |t: &&[u8]| !t.is_empty() && t.iter().all(|b| (b' '..=b'~').contains(b));
    if !texts.is_empty() && texts.iter().all(readable) {
        let texts: Vec<_> = texts.iter().map(|t| format!("\"{}\"", String::from_utf8_lossy(t))).collect();
        return format!(" = {}", texts.join(", "));
    }
    let more = |all: usize, unit: &str| match all > MOST_CELLS {
        true => format!(" /* {} more {unit} */", all - MOST_CELLS),
        false => String::new(),
    };
    if value.len().is_multiple_of(4) {
        let cells = value.as_chunks::<4>().0;
        let shown: Vec<_> = cells.iter().take(MOST_CELLS).map(|c| format!("{:#x}", u32::from_be_bytes(*c))).collect();
        return format!(" = <{}{}>", shown.join(" "), more(cells.len(), "cells"));
    }
    let shown: Vec<_> = value.iter().take(MOST_CELLS).map(|b| format!("{b:02x}")).collect();
    format!(" = [{}{}]", shown.join(" "), more(value.len(), "bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<u8> {
        let strings = b"compatible\0reg\0";
        let mut body = Vec::new();
        let mut put = |words: &[u32]| words.iter().for_each(|w| body.extend(w.to_be_bytes()));
        put(&[BEGIN, 0, PROPERTY, 4, 11, 2, BEGIN]);
        body.extend(b"pl011@9000000\0\0\0");
        let mut put = |words: &[u32]| words.iter().for_each(|w| body.extend(w.to_be_bytes()));
        put(&[PROPERTY, 6, 0]);
        body.extend(b"a\0b,c\0\0\0");
        let mut put = |words: &[u32]| words.iter().for_each(|w| body.extend(w.to_be_bytes()));
        put(&[PROPERTY, 8, 11, 0, 0x900_0000, NOTHING, END, END, 9]);
        let mut blob: Vec<u8> = [0xD00D_FEED, 0, 40, 40 + body.len() as u32, 0, 17, 16, 0, 0, 0u32]
            .iter()
            .flat_map(|w| w.to_be_bytes())
            .collect();
        blob.extend(body);
        blob.extend(strings);
        blob
    }

    #[test]
    fn trees_are_written_like_their_source() {
        let blob = tree();
        let all = "/ {\n  reg = <0x2>;\n  pl011@9000000 {\n    compatible = \"a\", \"b,c\";\n    reg = <0x0 0x9000000>;\n  };\n};\n";
        assert_eq!(listing(&blob, "").unwrap(), all);
        let part = listing(&blob, "PL011").unwrap();
        assert!(part.starts_with("pl011@9000000 {\n  compatible") && part.ends_with("\n};\n"), "{part}");
        assert_eq!(listing(&blob, "uart").unwrap(), "");
    }

    #[test]
    fn damaged_trees_are_refused() {
        let blob = tree();
        assert!(listing(b"", "").is_none() && listing(&blob[4..], "").is_none());
        for end in 0..blob.len() - 15 {
            assert!(listing(&blob[..end], "").is_none(), "{end}");
        }
    }

    #[test]
    fn values_look_like_what_they_are() {
        assert_eq!(describe(&[]), "");
        assert_eq!(describe(&[1, 2, 3]), " = [01 02 03]");
        assert_eq!(describe(&[0, 0, 0, 0]), " = <0x0>");
        assert!(describe(&[1; 400]).ends_with("0x1010101 /* 36 more cells */>"));
    }
}
