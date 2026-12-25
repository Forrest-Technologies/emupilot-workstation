//! What is at an address and where it ends, for things that say so themselves.

use super::programs::{self, Program};
use super::source::Source;
use super::streams::{self, Packing};

/// Something in memory that has a beginning and an end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thing {
    pub start: u64,
    pub length: u64,
    pub what: String,
    pub nature: Nature,
    /// Other things inside of it that are worth a look, and where they are.
    pub inside: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Nature {
    Program(Program),
    Packed(Packing),
    Other { extension: &'static str },
}

const MOST: u64 = 1 << 30;

fn other(start: u64, length: u64, what: impl Into<String>, extension: &'static str) -> Option<Thing> {
    let nature = Nature::Other { extension };
    (length > 0 && length <= MOST).then(|| Thing { start, length, what: what.into(), nature, inside: Vec::new() })
}

pub fn of_program(program: Program) -> Thing {
    let how = if program.is_loaded { "as it was loaded" } else { "as a file" };
    Thing {
        start: program.start,
        length: program.length,
        what: format!("{}, {how}", program.what),
        inside: vec![("Entry point".into(), program.entry)],
        nature: Nature::Program(program),
    }
}

/// Only what starts right here. `thorough` also unpacks data to find its end.
pub fn recognize(source: &Source, at: u64, thorough: bool) -> Option<Thing> {
    let (head, holes) = source.known(at, 64);
    if holes.first().is_some_and(|h| h.0 == at) {
        return None;
    }
    if let Some(program) = programs::recognize(source, at) {
        let boot = linux(source, at);
        return boot.or_else(|| Some(of_program(program)));
    }
    if let Some(packing) = Packing::of(&head).filter(|_| thorough)
        && let Ok(found) = streams::unpack(source, at, packing)
        // Two bytes that look like this are everywhere.
        && !(packing == Packing::Zlib && found.is_cut)
    {
        let damaged = if found.is_cut { ", damaged" } else { "" };
        let what = format!("{} data, {} bytes when unpacked{damaged}", packing.name(), found.bytes.len());
        let nature = Nature::Packed(packing);
        return Some(Thing { start: at, length: found.length, what, nature, inside: Vec::new() });
    }
    let little = |offset: usize, width: usize| super::source::get(&head, offset, width).unwrap_or(0);
    let big = |offset: usize| u32::from_be_bytes(head[offset..offset + 4].try_into().unwrap()) as u64;
    match head.as_slice() {
        [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => other(at, png(source, at)?, "PNG picture", "png"),
        [b'B', b'M', ..] if little(6, 4) == 0 && little(14, 4) == 40 => other(at, little(2, 4), "BMP picture", "bmp"),
        [0xD0, 0x0D, 0xFE, 0xED, ..] => other(at, big(4), "Device tree", "dtb"),
        [b'0', b'7', b'0', b'7', b'0', b'1' | b'2', ..] => other(at, cpio(source, at)?, "RAM disk (cpio)", "cpio"),
        [b'h', b's', b'q', b's', ..] => other(at, little(40, 8), "SquashFS file system", "squashfs"),
        [b'R', b'S', b'D', b' ', b'P', b'T', b'R', b' ', ..] => {
            let length = if head[15] >= 2 { little(20, 4) } else { 20 };
            let mut found = other(at, length, "Pointer to the ACPI tables (RSDP)", "bin")?;
            let table = if head[15] >= 2 { little(24, 8) } else { little(16, 4) };
            found.inside.push(("Table of tables".into(), table));
            Some(found)
        }
        // What the compiler of TempleOS makes.
        _ if head[4..8] == *b"TOSB" => other(at, little(24, 8), "TempleOS program", "bin"),
        _ if head[40..44] == *b"_FVH" => other(at, little(32, 8), "UEFI firmware volume", "fv"),
        _ if head[56..60] == *b"ARM\x64" => other(at, little(16, 8), "Linux kernel (ARM64)", "bin"),
        _ => linux(source, at).or_else(|| acpi(source, at, &head)),
    }
}

/// A kernel for PCs with its unpacker in front, which is also a UEFI application.
fn linux(source: &Source, at: u64) -> Option<Thing> {
    let head = source.bytes(at, 0x260)?;
    if head[0x202..0x206] != *b"HdrS" || head[0x1FE..0x200] != [0x55, 0xAA] {
        return None;
    }
    let number = |offset: usize| super::source::get(&head, offset, 4).unwrap_or(0);
    let setup = (head[0x1F1].max(1) as u64 + 1) * 512;
    let mut found = other(at, setup + number(0x1F4) * 16, "Linux kernel to boot (x86)", "bzImage")?;
    if super::source::get(&head, 0x206, 2)? >= 0x208 {
        found.inside.push(("Packed kernel".into(), at + setup + number(0x248)));
    }
    Some(found)
}

fn acpi(source: &Source, at: u64, head: &[u8]) -> Option<Thing> {
    let is_name = |b: &u8| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_';
    let length = super::source::get(head, 4, 4)?;
    if !head[..4].iter().all(is_name) || !(36..=1 << 20).contains(&length) {
        return None;
    }
    let sum = source.bytes(at, length as usize)?.iter().fold(0u8, |sum, b| sum.wrapping_add(*b));
    let name = String::from_utf8_lossy(&head[..4]).into_owned();
    (sum == 0).then(|| other(at, length, format!("ACPI table {name}"), "aml"))?
}

fn png(source: &Source, at: u64) -> Option<u64> {
    let mut length = 8;
    for _ in 0..100_000 {
        let head = source.bytes(at + length, 8)?;
        length += 12 + u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        if head[4..] == *b"IEND" {
            return Some(length);
        }
    }
    None
}

fn cpio(source: &Source, at: u64) -> Option<u64> {
    let mut length = 0u64;
    for _ in 0..1_000_000 {
        let head = source.bytes(at + length, 110)?;
        if head[..5] != *b"07070" {
            return None;
        }
        let number = |index: usize| {
            u64::from_str_radix(std::str::from_utf8(&head[6 + index * 8..14 + index * 8]).ok()?, 16).ok()
        };
        let (size, name) = (number(6)?, number(11)?);
        let is_last = source.bytes(at + length + 110, 11)? == *b"TRAILER!!!\0";
        length = (length + 110 + name).next_multiple_of(4) + size.next_multiple_of(4);
        if is_last {
            return Some(length);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::source::tests::of;
    use super::*;

    fn found(bytes: Vec<u8>) -> Option<Thing> {
        recognize(&of(vec![(0x10_0000, bytes)]), 0x10_0000, true)
    }

    #[test]
    fn things_that_say_how_long_they_are() {
        let mut table = b"TEST\x30\0\0\0\x01".to_vec();
        table.resize(0x30, 0x11);
        let sum = table.iter().fold(0u8, |sum, b| sum.wrapping_add(*b));
        table[9] = table[9].wrapping_sub(sum);
        table.extend([9; 100]);
        let thing = found(table.clone()).unwrap();
        assert_eq!((thing.what.as_str(), thing.length), ("ACPI table TEST", 0x30));
        table[20] ^= 1;
        assert!(found(table).is_none(), "its checksum is wrong");

        let mut tree = vec![0xD0, 0x0D, 0xFE, 0xED, 0, 0, 0x12, 0x34];
        tree.resize(0x2000, 1);
        assert_eq!(found(tree).unwrap().length, 0x1234);

        let mut volume = vec![0; 0x100];
        volume[32..40].copy_from_slice(&0x8_4000u64.to_le_bytes());
        volume[40..44].copy_from_slice(b"_FVH");
        assert_eq!(found(volume).unwrap().what, "UEFI firmware volume");
        assert!(found(vec![0; 64]).is_none());
        assert!(recognize(&of(Vec::new()), 0x5000, true).is_none());
    }

    #[test]
    fn archives_and_pictures_end_after_their_last_part() {
        let entry = |name: &str, content: &[u8]| {
            let mut fields = [0; 13];
            (fields[6], fields[11]) = (content.len(), name.len() + 1);
            let mut bytes = b"070701".to_vec();
            bytes.extend(fields.iter().flat_map(|f| format!("{f:08x}").into_bytes()));
            bytes.extend(name.bytes().chain([0]));
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            bytes.extend(content);
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            bytes
        };
        let mut archive = [entry("init", b"#!/bin/sh"), entry("TRAILER!!!", b"")].concat();
        let length = archive.len() as u64;
        archive.extend([0xEE; 500]);
        assert_eq!(found(archive).unwrap().length, length);

        let mut picture = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
        picture.extend([0, 0, 0, 5, b'I', b'D', b'A', b'T', 1, 2, 3, 4, 5, 0, 0, 0, 0]);
        picture.extend([0, 0, 0, 0, b'I', b'E', b'N', b'D', 0, 0, 0, 0]);
        let length = picture.len() as u64;
        picture.extend([1; 64]);
        assert_eq!(found(picture).unwrap().length, length);
    }
}
