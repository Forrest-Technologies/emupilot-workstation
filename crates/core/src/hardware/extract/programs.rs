//! Programs and libraries in memory: how large they are there, and files made from them that other tools open.
//!
//! A loader spreads a file out over memory. Making a file again takes more than copying the bytes: the headers
//! still describe the old file, in which a packed program had little more than its unpacker.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};

use super::calls;
use super::dos::{self, Segments};
use super::imports::{Detours, Exports, Functions, Imports};
use super::macho;
use super::source::{Hole, Source, get, put};

/// Larger ones are not programs, but damaged headers.
const MOST: u64 = 1 << 30;
const HEAD: usize = 4096;
/// Headers can come after a gap, which is so for the firmware of ARM machines.
const MOST_HEAD: u64 = 1 << 20;

/// A program for Windows or UEFI (PE), for Linux, BSD and others (ELF), for Darwin (Mach-O), or for DOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub start: u64,
    pub length: u64,
    /// Spread out by a loader, and not as in a file.
    pub is_loaded: bool,
    pub what: String,
    /// What it calls itself, such as `kernel32.dll`. Libraries do, and most programs do not.
    pub name: String,
    /// Address of its first instruction.
    pub entry: u64,
    /// Name, address and length of its parts, if it is loaded.
    pub sections: Vec<(String, u64, u64)>,
    /// Whether other programs use it, and it is not one to start.
    pub is_library: bool,
    /// Bytes of an address, if it has instructions for PCs.
    pub pointer: Option<usize>,
    /// Whether it has functions from libraries that can be told by their addresses.
    has_libraries: bool,
    format: Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Pe,
    Elf,
    MachO,
    Dos,
}

impl Program {
    /// One without parts, of a kind that does not come here for its functions.
    pub fn plain(format: Format, start: u64, length: u64, is_loaded: bool, what: String, entry: u64) -> Self {
        Self {
            start,
            length,
            is_loaded,
            what,
            name: String::new(),
            entry,
            sections: Vec::new(),
            is_library: false,
            pointer: None,
            has_libraries: false,
            format,
        }
    }

    /// What it needs to know to be made into a file, besides memory.
    pub fn needs_segments(&self) -> bool {
        self.is_loaded && self.format == Format::Dos
    }

    pub fn needs_libraries(&self) -> bool {
        self.is_loaded && self.has_libraries
    }
}

/// A file made from memory.
#[derive(Debug, Default)]
pub struct Rebuilt {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    pub notes: Vec<String>,
    pub holes: Vec<Hole>,
}

pub fn machine(number: u64) -> &'static str {
    match number {
        0x8664 | 62 => "x64",
        0xAA64 | 183 => "ARM64",
        0x14C | 3 => "x86",
        0x1C4 | 40 => "ARM",
        0x5064 | 243 => "RISC-V",
        0xEBC => "UEFI byte code",
        _ => "another processor",
    }
}

fn pointer(machine: u64) -> Option<usize> {
    match machine {
        0x8664 | 62 => Some(8),
        0x14C | 3 => Some(4),
        _ => None,
    }
}

fn aligned(value: u64, to: u64) -> u64 {
    value.next_multiple_of(to.max(1))
}

pub fn recognize(source: &Source, address: u64) -> Option<Program> {
    match source.bytes(address, 4)?.as_slice() {
        [b'M', b'Z', ..] => of_pe(source, address).or_else(|| dos::recognize(source, address)),
        [0x7F, b'E', b'L', b'F'] => of_elf(source, address),
        [0xCF, 0xFA, 0xED, 0xFE] => macho::recognize(source, address),
        [0xCD, 0x20, ..] => dos::recognize(source, address),
        _ => None,
    }
}

/// Which pages of the program at `start` its system fills from the file, if that can be told. All others are empty
/// until the program itself puts something there.
pub fn from_file(source: &Source, start: u64) -> Vec<Hole> {
    let head = head(source, start);
    let Some(elf) = (head[..4] == *b"\x7FELF").then(|| Elf::read(&head)).flatten() else { return Vec::new() };
    let moved = start.wrapping_sub(elf.first());
    let filled = elf.segments.iter().filter(|s| s.in_file > 0).map(|s| {
        let last = s.at.saturating_add(s.in_file - 1) | 0xFFF;
        ((s.at & !0xFFF).wrapping_add(moved), last.wrapping_add(moved))
    });
    filled.collect()
}

/// Where a program begins if `page` is the first one of its file. Its system says that this page is at `image`, and
/// that it begins to run at `entry`. A file can have the same page in several places, and the first one counts.
pub fn start_of(page: &[u8], image: u64, entry: u64) -> Option<u64> {
    let elf = Elf::read(page)?;
    let moved = entry.wrapping_sub(elf.entry);
    let is_it = elf.segments.iter().any(|s| s.offset < 0x1000 && (s.at & !0xFFF).wrapping_add(moved) == image);
    is_it.then(|| elf.first().wrapping_add(moved))
}

/// The program that `address` is in the middle of.
pub fn around(source: &Source, address: u64) -> Option<Program> {
    let mut page = address & !0xFFF;
    for _ in 0..(256 << 20) / 0x1000 {
        // Between the pieces of a program can be holes, but headers are never far from what is there.
        if let Some(program) = recognize(source, page).filter(|p| p.is_loaded) {
            return (address - page < program.length).then_some(program);
        }
        page = page.checked_sub(0x1000)?;
    }
    None
}

// ---- Windows and UEFI ----------------------------------------------------------------------------------

struct Section {
    name: String,
    at: u64,
    size: u64,
    raw: u64,
    raw_size: u64,
    /// Where its header is in the file.
    header: usize,
}

struct Pe {
    /// Where the headers for this processor begin.
    at: usize,
    /// The same for the part that every program calls optional.
    optional: usize,
    is_wide: bool,
    sections: Vec<Section>,
    file_alignment: u64,
    alignment: u64,
    size: u64,
    headers: u64,
}

const DIRECTORIES: usize = 16;

impl Pe {
    fn read(head: &[u8]) -> Option<Self> {
        let at = get(head, 0x3C, 4)? as usize;
        if head.get(at..at.checked_add(4)?)? != b"PE\0\0" {
            return None;
        }
        let optional = at + 24;
        let is_wide = match get(head, optional, 2)? {
            0x20B => true,
            0x10B => false,
            _ => return None,
        };
        let count = get(head, at + 6, 2)? as usize;
        let table = optional + get(head, at + 20, 2)? as usize;
        let sections = (0..count.min(96)).map(|i| {
            let header = table + i * 40;
            let name = head.get(header..header + 8)?;
            let number = |at: usize| get(head, header + at, 4);
            Some(Section {
                name: String::from_utf8_lossy(name).trim_end_matches('\0').to_owned(),
                size: number(8)?,
                at: number(12)?,
                raw_size: number(16)?,
                raw: number(20)?,
                header,
            })
        });
        let number = |at: usize| get(head, optional + at, 4);
        Some(Self {
            at,
            optional,
            is_wide,
            sections: sections.collect::<Option<_>>()?,
            alignment: number(32)?,
            file_alignment: number(36)?,
            size: number(56)?,
            headers: number(60)?,
        })
    }

    fn directory_at(&self, index: usize) -> usize {
        self.optional + if self.is_wide { 112 } else { 96 } + index * 8
    }

    /// Where something is and how long it is, both from the start of the program.
    fn directory(&self, head: &[u8], index: usize) -> Option<(u64, u64)> {
        let count = get(head, self.directory_at(0) - 4, 4)? as usize;
        let at = self.directory_at(index);
        let found = (get(head, at, 4)?, get(head, at + 4, 4)?);
        (index < count.min(DIRECTORIES) && found.0 != 0).then_some(found)
    }
}

/// Headers can be cut off by the end of memory, but not in the middle of what is needed of them.
fn head(source: &Source, address: u64) -> Vec<u8> {
    let gap = source.number(address + 0x3C, 4).filter(|gap| *gap < MOST_HEAD).unwrap_or(0) as usize;
    let is_pe = source.number(address, 2) == Some(0x5A4D);
    source.known(address, HEAD + if is_pe { gap & !7 } else { 0 }).0
}

fn of_pe(source: &Source, start: u64) -> Option<Program> {
    let head = head(source, start);
    let pe = Pe::read(&head)?;
    let first = pe.sections.iter().filter(|s| s.raw_size > 0).min_by_key(|s| s.at);
    let end = pe.sections.iter().map(|s| s.raw + s.raw_size).max().unwrap_or(0).max(pe.headers);
    // In a file the first section comes right after the headers. A loader leaves room before it.
    let is_loaded = pe.sections.iter().filter(|s| s.raw_size > 0).all(|s| s.raw == s.at)
        || first.is_none_or(|s| {
            let gap = s.at.saturating_sub(pe.headers).min(512);
            s.raw >= s.at || source.run(start + pe.headers, gap, |b| b == 0) == gap
        });
    // The signature at the end of a file is not loaded, and its place is one in the file.
    let signature = pe.directory(&head, 4).map_or(0, |(at, size)| at + size);
    let length = if is_loaded { pe.size } else { end.max(signature) };
    if length == 0 || length > MOST {
        return None;
    }
    let characteristics = get(&head, pe.at + 22, 2)?;
    let subsystem = get(&head, pe.optional + 68, 2)?;
    let kind = match (subsystem, characteristics & 0x2000 != 0) {
        (1, _) => "driver for Windows",
        (10, _) => "UEFI application",
        (11, _) => "UEFI boot driver",
        (12, _) => "UEFI runtime driver",
        (13, _) => "UEFI image",
        (_, true) => "library for Windows",
        _ => "program for Windows",
    };
    let name = pe.directory(&head, 0).filter(|_| is_loaded);
    let name = name.and_then(|(at, _)| source.number(start + at + 12, 4)).filter(|n| *n != 0);
    let name = name.and_then(|n| source.text(start + n, 128)).unwrap_or_default();
    let called = if name.is_empty() { String::new() } else { format!("{name}, ") };
    Some(Program {
        start,
        length,
        is_loaded,
        what: format!("{called}{kind} ({})", machine(get(&head, pe.at + 4, 2)?)),
        name,
        entry: start + get(&head, pe.optional + 16, 4)?,
        sections: match is_loaded {
            true => pe.sections.iter().map(|s| (s.name.clone(), start + s.at, s.size.max(s.raw_size))).collect(),
            false => Vec::new(),
        },
        is_library: subsystem == 1 || characteristics & 0x2000 != 0,
        pointer: pointer(get(&head, pe.at + 4, 2)?),
        has_libraries: !(10..=13).contains(&subsystem),
        format: Format::Pe,
    })
}

/// What a loaded program or library of any kind offers to others by name.
pub fn offered(source: &Source, start: u64) -> Option<Exports> {
    if source.number(start, 2) == Some(0x5A4D) {
        return exports(source, start);
    }
    let head = head(source, start);
    Elf::read(&head)?.exports(source, start)
}

/// The functions that a loaded library offers.
pub fn exports(source: &Source, start: u64) -> Option<Exports> {
    let head = head(source, start);
    let pe = Pe::read(&head)?;
    let (at, size) = pe.directory(&head, 0)?;
    let table = start + at;
    let number = |at: u64| source.number(table + at, 4);
    let name = source.text(start + number(12)?, 128)?;
    let (base, count, named) = (number(16)?, number(20)?.min(65536), number(24)?.min(65536));
    let (functions, names, ordinals) = (number(28)?, number(32)?, number(36)?);
    let list = |at: u64, count: u64, width: u64| source.known(start + at, (count * width) as usize).0;
    let (functions, names) = (list(functions, count, 4), list(names, named, 4));
    let ordinals = list(ordinals, named, 2);
    let mut by_index = BTreeMap::new();
    for i in 0..named as usize {
        let (Some(index), Some(name)) = (get(&ordinals, i * 2, 2), get(&names, i * 4, 4)) else { continue };
        if let Some(name) = source.text(start + name, 512) {
            by_index.insert(index, name);
        }
    }
    let mut found = Exports { library: name, ..Exports::default() };
    for index in 0..count {
        let Some(function) = get(&functions, index as usize * 4, 4).filter(|f| *f != 0) else { continue };
        let (name, number) = (by_index.get(&index).cloned(), (base + index) as u16);
        // Some only lead to a function of another library, which is found there.
        if function >= at && function < at + size {
            if let Some(to) = source.text(start + function, 256) {
                found.forwards.push((name, number, to));
            }
            continue;
        }
        found.add(start + function, name, number);
    }
    Some(found)
}

fn rebuild_pe(source: &Source, program: &Program, entry: Option<u64>, libraries: &[Exports]) -> Result<Rebuilt> {
    let start = program.start;
    let mut head = head(source, start);
    let pe = Pe::read(&head).context("The headers are damaged.")?;
    let mut made = Rebuilt { extension: "exe", ..Rebuilt::default() };
    let characteristics = get(&head, pe.at + 22, 2).unwrap_or(0);
    made.extension = match get(&head, pe.optional + 68, 2) {
        Some(1) => "sys",
        Some(10..=13) => "efi",
        _ if characteristics & 0x2000 != 0 => "dll",
        _ => "exe",
    };
    let (mut image, holes) = source.known(start, pe.size as usize);
    made.holes = holes;

    let pointer = if pe.is_wide { 8 } else { 4 };
    let known = pe.directory(&head, 1);
    let mut imports = Imports::read(&image, known.map(|(at, _)| at), pointer);
    let functions = Functions::new(libraries, start..start + image.len() as u64, imports.named_libraries());
    let lost = imports.find_lost(&image, pointer, &functions);
    let mut added = None;
    let at = aligned(pe.size, pe.alignment);
    let detours = match program.pointer.is_some() && entry.is_some() {
        true => imports.undo_detours(&mut image, source, start, pointer, &functions, at)?,
        false => Detours::default(),
    };
    let (followed, has_jumps) = (detours.slots + detours.calls, !detours.jumps.is_empty());
    let lost = lost + detours.plain + followed;
    if lost > 0 {
        let mut table = detours.jumps;
        table.resize(table.len().next_multiple_of(16), 0);
        let from = at + table.len() as u64;
        let (rest, list) = imports.table(from, pointer)?;
        // The new slots begin with names as well.
        imports.restore_new(&mut table, at, pointer)?;
        table.extend(rest);
        added = Some((at, table, from, list));
        made.notes.push(format!(
            "Made a new import table for {} functions of {} libraries. {lost} of them were not in the old one.",
            imports.count(),
            imports.libraries()
        ));
        if let Some((count, example)) = imports.twins() {
            made.notes.push(format!(
                "{count} of its functions have more than one name, such as {example}. Memory does not say which one \
                 the program asked for. They are the same code, so any of them works."
            ));
        }
    }
    if followed > 0 {
        made.notes.push(format!("{followed} calls to libraries were disguised. They lead there directly now."));
    }
    let left: usize = detours.unknown.values().sum();
    if let Some((most, _)) = detours.unknown.iter().max_by_key(|u| u.1) {
        made.notes.push(format!(
            "{left} calls lead to code outside of the program that is not in this file, most of them to {most:#x}. No \
             library function was found behind them, so the file may not run."
        ));
    }
    let begins = entry.and_then(|e| program.sections.iter().find(|s| (s.1..s.1 + s.2).contains(&e)));
    if let Some((_, at, size)) = begins.filter(|_| program.pointer.is_some()) {
        let from = (at - start) as usize;
        let code = image.get(from..(from + *size as usize).min(image.len())).unwrap_or_default();
        let gone = calls::replaced(code, *at, pointer == 8, &program.sections);
        if let Some((first, section)) = gone.first() {
            made.notes.push(format!(
                "{} of its functions only lead into {section}, the first one at {first:#x}. The protector has turned \
                 them into something else before, and their original instructions are not in memory at all. What they \
                 became is in the file.",
                gone.len()
            ));
        }
    }
    // The addresses that a loader has put in are of no use to anybody else.
    imports.restore(&mut image, pointer)?;

    // How much of each section is worth keeping. A packed program has sections that are empty in its file.
    let used: Vec<u64> = pe
        .sections
        .iter()
        .map(|s| {
            let end = (s.at + s.size.max(s.raw_size)).min(image.len() as u64) as usize;
            let content = image.get(s.at as usize..end).unwrap_or_default();
            content.iter().rposition(|b| *b != 0).map_or(0, |last| last as u64 + 1)
        })
        .collect();
    let file_alignment = if (16..=0x1_0000).contains(&pe.file_alignment) { pe.file_alignment } else { 512 };
    let fits = pe.sections.iter().zip(&used).all(|(s, used)| *used <= s.raw_size);
    let table_end = pe.sections.last().map_or(0, |s| s.header + 40);
    let first = pe.sections.iter().map(|s| s.at).min().unwrap_or(pe.size);
    let mut headers = pe.headers;
    if added.is_some() {
        let end = table_end as u64 + 40;
        ensure!(end <= first && end <= head.len() as u64, "The headers have no room for another section.");
        headers = headers.max(aligned(end, file_alignment));
    }
    let mut file = image[..(headers.min(first) as usize).min(image.len())].to_vec();
    file.resize(headers as usize, 0);
    head.resize(head.len().max(file.len()), 0);
    let keeps_places = fits && headers == pe.headers;
    let mut end = aligned(headers, file_alignment);
    for (section, used) in pe.sections.iter().zip(&used) {
        let (raw, size) = match keeps_places {
            true => (section.raw, section.raw_size),
            false => (end, aligned(*used, file_alignment)),
        };
        let raw = if size == 0 { 0 } else { raw };
        put(&mut file, section.header + 16, 4, size)?;
        put(&mut file, section.header + 20, 4, raw)?;
        let from = (section.at as usize).min(image.len());
        let content = &image[from..(from + size as usize).min(image.len())];
        ensure!(raw + size <= MOST, "The headers are damaged.");
        if size > 0 {
            file.resize(file.len().max((raw + size) as usize), 0);
            file[raw as usize..raw as usize + content.len()].copy_from_slice(content);
            end = end.max(raw + size);
        }
    }
    if !fits {
        let grown: Vec<_> =
            pe.sections.iter().zip(&used).filter(|(s, used)| **used > s.raw_size).map(|g| g.0).collect();
        for section in &grown {
            // The program has filled them itself, so it could write there. Some unpackers take that right from the
            // headers in the end. Nothing says which part of them is code.
            let flags = get(&file, section.header + 36, 4).unwrap_or(0) & !0x80;
            put(&mut file, section.header + 36, 4, flags | 0xE000_0060)?;
        }
        let names: Vec<_> = grown.iter().map(|s| s.name.as_str()).collect();
        made.notes
            .push(format!("More is in memory than was in the file, so it was made larger: {}.", names.join(", ")));
    }

    if let Some((at, table, from, list)) = added {
        end = aligned(end, file_alignment);
        let size = aligned(table.len() as u64, file_alignment);
        let count = pe.sections.len() as u64 + 1;
        file[table_end..table_end + 40].fill(0);
        file[table_end..table_end + 8].copy_from_slice(b".imports");
        let flags = if has_jumps { 0xE000_0060 } else { 0xC000_0040 };
        for (field, value) in [(8, table.len() as u64), (12, at), (16, size), (20, end), (36, flags)] {
            put(&mut file, table_end + field, 4, value)?;
        }
        put(&mut file, pe.at + 6, 2, count)?;
        put(&mut file, pe.optional + 56, 4, aligned(at + table.len() as u64, pe.alignment))?;
        put(&mut file, pe.optional + 60, 4, headers)?;
        put(&mut file, pe.directory_at(1), 4, from)?;
        put(&mut file, pe.directory_at(1) + 4, 4, list)?;
        // Without this one the loader only opens the sections for writing that say so.
        put(&mut file, pe.directory_at(12), 8, 0)?;
        for section in &pe.sections {
            if imports.touches(section.at, section.at + section.size.max(section.raw_size)) {
                let flags = get(&file, section.header + 36, 4).unwrap_or(0);
                put(&mut file, section.header + 36, 4, flags | 0x8000_0000)?;
            }
        }
        file.resize(end as usize, 0);
        file.extend(&table);
        file.resize((end + size) as usize, 0);
    }

    // What is not in memory, or was only true for the old file.
    put(&mut file, pe.optional + 64, 4, 0)?;
    for index in [4, 11] {
        if pe.directory(&head, index).is_some() {
            put(&mut file, pe.directory_at(index), 8, 0)?;
        }
    }
    let (base, width) = if pe.is_wide { (pe.optional + 24, 8) } else { (pe.optional + 28, 4) };
    if get(&file, base, width) != Some(start) {
        put(&mut file, base, width, start)?;
        made.notes.push(format!("Its base is {start:#x} now, which is where it was loaded."));
    }
    let gone = pe.directory(&head, 5).is_some_and(|(at, size)| {
        let (from, to) = (start + at, start + at + size.max(1) - 1);
        made.holes.iter().any(|h| h.0 <= to && from <= h.1)
    });
    if let Some(entry) = entry {
        let offset = entry.checked_sub(start).filter(|o| *o < pe.size);
        let offset = offset.with_context(|| format!("The entry {entry:#x} is not inside of the program."))?;
        put(&mut file, pe.optional + 16, 4, offset)?;
        made.notes.push(format!("It begins at {entry:#x} now."));
    }
    // What an unpacker has made is not in the list of what to change when it is loaded elsewhere.
    let stays = gone || entry.is_some() || lost > 0;
    if stays && matches!(made.extension, "exe" | "dll") {
        put(&mut file, pe.directory_at(5), 8, 0)?;
        put(&mut file, pe.at + 22, 2, characteristics | 1)?;
        let flags = get(&file, pe.optional + 70, 2).unwrap_or(0);
        put(&mut file, pe.optional + 70, 2, flags & !0x40)?;
        made.notes.push("It can only be loaded at this base.".into());
    }
    made.bytes = file;
    Ok(made)
}

// ---- Linux and others ----------------------------------------------------------------------------------

struct Segment {
    header: usize,
    offset: u64,
    at: u64,
    in_file: u64,
    size: u64,
}

struct Elf {
    is_wide: bool,
    kind: u64,
    entry: u64,
    segments: Vec<Segment>,
    /// Where the list is that a loader needs to put a program and its libraries together.
    links: Option<u64>,
    /// Where the list of sections begins, how long each is, and how many there are.
    sections: (u64, u64, u64),
}

impl Elf {
    fn read(head: &[u8]) -> Option<Self> {
        let is_wide = match head.get(4..6)? {
            [2, 1] => true,
            [1, 1] => false,
            _ => return None,
        };
        let of = |wide: usize, narrow: usize, width: usize| match is_wide {
            true => get(head, wide, width),
            false => get(head, narrow, width.min(4)),
        };
        let (table, size, count) = (of(32, 28, 8)?, of(54, 42, 2)?, of(56, 44, 2)?);
        let (mut segments, mut links) = (Vec::new(), None);
        for i in 0..count.min(64) {
            let header = (table + i * size) as usize;
            let kind = get(head, header, 4)?;
            let of = |wide: usize, narrow: usize| match is_wide {
                true => get(head, header + wide, 8),
                false => get(head, header + narrow, 4),
            };
            if kind == 2 {
                links = of(16, 8);
            }
            if kind != 1 {
                continue;
            }
            segments.push(Segment {
                header,
                offset: of(8, 4)?,
                at: of(16, 8)?,
                in_file: of(32, 16)?,
                size: of(40, 20)?,
            });
        }
        Some(Self {
            is_wide,
            kind: get(head, 16, 2)?,
            entry: of(24, 24, 8)?,
            segments,
            links,
            sections: (of(40, 32, 8)?, of(58, 46, 2)?, of(60, 48, 2)?),
        })
    }

    /// What the list for the loader of a loaded program says under each of `wanted`.
    fn links<const N: usize>(&self, source: &Source, start: u64, wanted: [u64; N]) -> Option<[Option<u64>; N]> {
        const MOST_LINKS: u64 = 256;
        let (width, moved) = (if self.is_wide { 8 } else { 4 }, start.wrapping_sub(self.first()));
        let list = self.links?.wrapping_add(moved);
        let mut found = [None; N];
        for i in 0..MOST_LINKS {
            let at = list.checked_add(i * width as u64 * 2)?;
            let value = source.number(at + width as u64, width)?;
            match source.number(at, width)? {
                0 => break,
                kind => {
                    if let Some(index) = wanted.iter().position(|w| *w == kind) {
                        found[index] = Some(value);
                    }
                }
            }
        }
        Some(found)
    }

    /// Where something is that the list for the loader points to. Some loaders have turned that into an address
    /// already.
    fn linked(&self, start: u64, value: u64) -> u64 {
        let moved = start.wrapping_sub(self.first());
        if value >= start && moved != 0 { value } else { value.wrapping_add(moved) }
    }

    /// What a loaded library calls itself.
    fn name(&self, source: &Source, start: u64) -> Option<String> {
        let [names, name] = self.links(source, start, [5, 14])?;
        source.text(self.linked(start, names?).checked_add(name?)?, 128)
    }

    /// How many functions and variables a loaded program has in its list for other programs. Nothing says so
    /// directly: the tables for finding one by its name do, and without them the names that follow the list.
    fn count(&self, source: &Source, start: u64, list: u64, names: u64) -> u64 {
        const OLD_TABLE: u64 = 4;
        const NEW_TABLE: u64 = 0x6FFF_FEF5;
        let number = |at: u64| source.number(at, 4);
        let tables = self.links(source, start, [OLD_TABLE, NEW_TABLE]).unwrap_or_default();
        if let Some(count) = tables[0].and_then(|at| number(self.linked(start, at) + 4)) {
            return count;
        }
        let new = || {
            let at = self.linked(start, tables[1]?);
            let (buckets, first, filters) = (number(at)?, number(at + 4)?, number(at + 8)?);
            let buckets_at = at + 16 + filters * if self.is_wide { 8 } else { 4 };
            let chains = buckets_at + buckets * 4;
            let mut last = (0..buckets.min(1 << 20)).filter_map(|i| number(buckets_at + i * 4)).max()?;
            if last < first {
                return Some(first);
            }
            // Every chain ends with a number whose lowest bit is set.
            while number(chains + (last - first) * 4)? & 1 == 0 {
                last += 1;
            }
            Some(last + 1)
        };
        new().unwrap_or_else(|| names.saturating_sub(list) / if self.is_wide { 24 } else { 16 })
    }

    /// The functions and variables that a loaded program offers to others, by where they are.
    fn exports(&self, source: &Source, start: u64) -> Option<Exports> {
        const MOST: u64 = 1 << 18;
        let [names, list] = self.links(source, start, [5, 6])?;
        let (names, list) = (self.linked(start, names?), self.linked(start, list?));
        let (size, moved) = (if self.is_wide { 24 } else { 16 }, start.wrapping_sub(self.first()));
        let count = self.count(source, start, list, names).min(MOST);
        let entries = source.known(list, (count * size) as usize).0;
        let mut found = Exports { library: self.name(source, start).unwrap_or_default(), ..Exports::default() };
        for entry in entries.chunks_exact(size as usize).skip(1) {
            let (kind, section, value) = match self.is_wide {
                true => (get(entry, 4, 1)?, get(entry, 6, 2)?, get(entry, 8, 8)?),
                false => (get(entry, 12, 1)?, get(entry, 14, 2)?, get(entry, 4, 4)?),
            };
            // Things it has itself, which are no names for a section or a file.
            if section == 0 || value == 0 || !matches!(kind & 15, 0 | 1 | 2 | 10) {
                continue;
            }
            let Some(name) = source.text(names + get(entry, 0, 4)?, 512).filter(|n| !n.is_empty()) else { continue };
            found.add(value.wrapping_add(moved), Some(name), 0);
        }
        Some(found)
    }

    /// The first address that the program wants, at the start of a page.
    fn first(&self) -> u64 {
        self.segments.iter().map(|s| s.at).min().unwrap_or(0) & !0xFFF
    }

    fn end(&self) -> u64 {
        self.segments.iter().map(|s| s.at.saturating_add(s.size)).max().unwrap_or(0)
    }
}

fn of_elf(source: &Source, start: u64) -> Option<Program> {
    let head = head(source, start);
    let elf = Elf::read(&head)?;
    let (table, size, count) = elf.sections;
    // The first section is always empty, and the second one is not.
    let has_sections = count > 1
        && size >= 40
        && source.run(start.checked_add(table)?, size, |b| b == 0) == size
        && source.number(start + table + size + 4, 4).is_some_and(|kind| kind != 0);
    let is_same = elf.segments.iter().all(|s| s.at - elf.first() == s.offset && s.in_file == s.size);
    let is_loaded = !elf.segments.is_empty() && (is_same || !has_sections);
    let in_file = elf.segments.iter().map(|s| s.offset.saturating_add(s.in_file)).max().unwrap_or(0);
    let length = match is_loaded {
        true => elf.end().checked_sub(elf.first())?,
        false => in_file.max(table.saturating_add(size * count)),
    };
    if length == 0 || length > MOST {
        return None;
    }
    let kind = match elf.kind {
        1 => "object file or kernel module",
        2 => "program",
        3 => "library or movable program",
        4 => "core dump",
        _ => "file",
    };
    let entry = if is_loaded { start.wrapping_add(elf.entry.wrapping_sub(elf.first())) } else { elf.entry };
    let name = is_loaded.then(|| elf.name(source, start)).flatten().unwrap_or_default();
    let called = if name.is_empty() { String::new() } else { format!("{name}, ") };
    let what = format!("{called}ELF {kind} ({})", machine(get(&head, 18, 2)?));
    // Those that can be loaded anywhere and need a loader are programs, and those without one are libraries.
    let has_loader = (0..get(&head, if elf.is_wide { 56 } else { 44 }, 2)?.min(64)).any(|i| {
        let (table, size) = if elf.is_wide { (get(&head, 32, 8), 54) } else { (get(&head, 28, 4), 42) };
        let size = get(&head, size, 2).unwrap_or(0);
        table.and_then(|t| get(&head, (t + i * size) as usize, 4)) == Some(3)
    });
    let is_library = elf.kind != 2 && !(elf.kind == 3 && has_loader);
    let mut program = Program::plain(Format::Elf, start, length, is_loaded, what, entry);
    (program.is_library, program.pointer, program.name) = (is_library, pointer(get(&head, 18, 2)?), name);
    Some(program)
}

fn rebuild_elf(source: &Source, program: &Program, entry: Option<u64>) -> Result<Rebuilt> {
    let start = program.start;
    let head = head(source, start);
    let elf = Elf::read(&head).context("The headers are damaged.")?;
    let first = elf.first();
    let moved = start.wrapping_sub(first);
    let mut made = Rebuilt { extension: "elf", ..Rebuilt::default() };
    let (image, holes) = source.known(start, program.length as usize);
    // Between the segments is nothing, and what is not in the file begins as zero anyway.
    let missing = holes.into_iter().flat_map(|(first, last)| {
        let parts = elf.segments.iter().filter(|s| s.in_file > 0).filter_map(|s| {
            let from = s.at.wrapping_add(moved);
            let (first, last) = (first.max(from), last.min(from + (s.in_file - 1)));
            (first <= last).then_some((first, last))
        });
        parts.collect::<Vec<_>>()
    });
    made.holes = missing.collect();
    let part = |s: &Segment, length: u64| {
        let from = (s.at - first) as usize;
        &image[from..(from + length as usize).min(image.len())]
    };
    // Variables that begin as zero are not in a file, unless they have become something else.
    let is_grown = elf.segments.iter().any(|s| part(s, s.size).iter().skip(s.in_file as usize).any(|b| *b != 0));
    let mut file = head[..64].to_vec();
    for segment in &elf.segments {
        // Memory as it is also makes a file, only a larger one.
        let (offset, length) =
            if is_grown { (segment.at - first, segment.size) } else { (segment.offset, segment.in_file) };
        let content = part(segment, length);
        ensure!(offset.saturating_add(length) <= MOST, "The headers are damaged.");
        file.resize(file.len().max(offset as usize + content.len()), 0);
        file[offset as usize..offset as usize + content.len()].copy_from_slice(content);
    }
    if is_grown {
        for segment in &elf.segments {
            let (offset, in_file, width) = if elf.is_wide { (8, 32, 8) } else { (4, 16, 4) };
            put(&mut file, segment.header + offset, width, segment.at - first)?;
            put(&mut file, segment.header + in_file, width, segment.size)?;
        }
        made.notes.push("More is in memory than was in the file, so it was made larger.".into());
    }
    // The list of sections is not loaded. Nothing that runs a program needs it.
    let (table, count, names) = if elf.is_wide { (40, 60, 62) } else { (32, 48, 50) };
    put(&mut file, table, if elf.is_wide { 8 } else { 4 }, 0)?;
    put(&mut file, count, 2, 0)?;
    put(&mut file, names, 2, 0)?;
    if let Some(entry) = entry {
        ensure!(entry.wrapping_sub(start) < program.length, "The entry {entry:#x} is not inside of the program.");
        put(&mut file, 24, if elf.is_wide { 8 } else { 4 }, entry.wrapping_sub(moved))?;
        if entry != program.entry {
            made.notes.push(format!("It begins at {entry:#x} now."));
        }
    }
    if moved != 0 {
        made.notes
            .push(format!("It was loaded {moved:#x} higher than its headers say, and addresses in it are those."));
    }
    made.bytes = file;
    Ok(made)
}

/// The file for a program. `entry` is where it should begin, if the headers are wrong about that, and `libraries`
/// are those that it can have functions from. A program for DOS is given all memory there is, of which `used` is the
/// part it has filled, if that is known.
pub fn rebuild(
    source: &Source,
    program: &Program,
    entry: Option<u64>,
    used: Option<u64>,
    libraries: &[Exports],
    segments: Option<Segments>,
) -> Result<Rebuilt> {
    if !program.is_loaded {
        let (bytes, holes) = source.known(program.start, program.length as usize);
        let extension = if program.format == Format::Elf { "elf" } else { "exe" };
        return Ok(Rebuilt { bytes, extension, holes, notes: vec!["It is a file already.".into()] });
    }
    match program.format {
        Format::Pe => rebuild_pe(source, program, entry, libraries),
        Format::Elf => rebuild_elf(source, program, entry),
        Format::MachO => macho::rebuild(source, program, entry),
        Format::Dos => dos::rebuild(source, program, entry, used, segments),
    }
}

#[cfg(test)]
pub mod tests {
    use super::super::source::tests::of;
    use super::*;

    fn number(bytes: &mut [u8], at: usize, width: usize, value: u64) {
        put(bytes, at, width, value).unwrap();
    }

    /// A program for x64 with code at 0x1000 and data at 0x2000, of which the file has 0x200 bytes each.
    fn pe() -> Vec<u8> {
        let mut head = vec![0; 0x400];
        head[..2].copy_from_slice(b"MZ");
        number(&mut head, 0x3C, 4, 0x80);
        head[0x80..0x84].copy_from_slice(b"PE\0\0");
        let optional = 0x98;
        for (at, width, value) in [
            (0x84, 2, 0x8664),
            (0x86, 2, 2),
            (0x94, 2, 240),
            (0x96, 2, 0x22),
            (optional, 2, 0x20B),
            (optional + 16, 4, 0x1000),
            (optional + 24, 8, 0x1_4000_0000),
            (optional + 32, 4, 0x1000),
            (optional + 36, 4, 0x200),
            (optional + 56, 4, 0x5000),
            (optional + 60, 4, 0x400),
            (optional + 64, 4, 0x1234),
            (optional + 68, 2, 3),
            (optional + 70, 2, 0x8160),
            (optional + 108, 4, 16),
        ] {
            number(&mut head, at, width, value);
        }
        for (index, (name, at, raw)) in [(".text", 0x1000, 0x400), (".data", 0x2000, 0x600)].into_iter().enumerate() {
            let section = optional + 240 + index * 40;
            head[section..section + 5].copy_from_slice(name.as_bytes());
            for (field, value) in [(8, 0x1000), (12, at), (16, 0x200), (20, raw), (36, 0x4000_0040)] {
                number(&mut head, section + field, 4, value);
            }
        }
        head
    }

    /// The same as a loader spreads it out, and as a file.
    fn both() -> (Vec<u8>, Vec<u8>) {
        let mut file = pe();
        file.extend([0x90; 0x200]);
        file.extend([0x55; 0x200]);
        let mut image = pe();
        image.resize(0x5000, 0);
        image[0x1000..0x1200].fill(0x90);
        image[0x2000..0x2200].fill(0x55);
        (image, file)
    }

    const BASE: u64 = 0x7FF6_0000_0000;

    fn made(image: Vec<u8>, entry: Option<u64>, libraries: &[Exports]) -> Rebuilt {
        let source = of(vec![(BASE, image)]);
        let program = recognize(&source, BASE).unwrap();
        assert!(program.is_loaded && program.length == 0x5000);
        rebuild(&source, &program, entry, None, libraries, None).unwrap()
    }

    #[test]
    fn a_loaded_program_becomes_its_file_again() {
        let (image, file) = both();
        let found = recognize(&of(vec![(0x1000, file.clone())]), 0x1000).unwrap();
        assert!(!found.is_loaded && found.length == file.len() as u64, "{found:?}");
        assert_eq!(found.what, "program for Windows (x64)");

        let rebuilt = made(image, None, &[]);
        let mut expected = file;
        number(&mut expected, 0x98 + 24, 8, BASE);
        number(&mut expected, 0x98 + 64, 4, 0);
        assert!(rebuilt.bytes == expected, "only the base and the checksum are different");
        assert_eq!((rebuilt.extension, rebuilt.holes.len()), ("exe", 0));
    }

    #[test]
    fn the_program_around_an_address_is_found() {
        let source = of(vec![(BASE, both().0)]);
        assert_eq!(around(&source, BASE + 0x2345).unwrap().start, BASE);
        assert!(around(&source, BASE + 0x5000).is_none());
        let sections = recognize(&source, BASE).unwrap().sections;
        assert_eq!(sections[1], (".data".to_owned(), BASE + 0x2000, 0x1000));
    }

    #[test]
    fn what_was_unpacked_is_kept_with_its_functions() {
        let (mut image, _) = both();
        // Code that was not in the file, and the address of a function that only the unpacker has looked up.
        image[0x1800..0x1900].fill(0xCC);
        number(&mut image, 0x2100, 8, 0x7FFA_1234_5670);
        // Like every list that a loader fills, it ends with nothing.
        number(&mut image, 0x2108, 8, 0);
        let library = Exports {
            library: "KERNEL32.dll".into(),
            addresses: BTreeMap::from([(0x7FFA_1234_5670, (Some("ExitProcess".to_owned()), 7))]),
            ..Exports::default()
        };
        let rebuilt = made(image, Some(BASE + 0x1800), &[library]);
        let bytes = &rebuilt.bytes;
        let pe = Pe::read(bytes).unwrap();
        assert_eq!(get(bytes, 0x98 + 16, 4), Some(0x1800));
        let names: Vec<_> = pe.sections.iter().map(|s| (s.name.as_str(), s.raw_size)).collect();
        assert_eq!(names, [(".text", 0xA00), (".data", 0x200), (".imports", 0x200)]);
        assert_eq!(bytes[pe.sections[0].raw as usize + 0x800], 0xCC);
        // As a loader sees it.
        let mut loaded = vec![0; pe.size as usize];
        for s in &pe.sections {
            let (at, raw, size) = (s.at as usize, s.raw as usize, s.raw_size as usize);
            loaded[at..at + size].copy_from_slice(&bytes[raw..raw + size]);
        }
        let imports = Imports::read(&loaded, pe.directory(bytes, 1).map(|d| d.0), 8);
        assert!(imports.count() == 1 && imports.touches(0x2100, 0x2101));
        assert_ne!(get(&loaded, 0x2100, 8), Some(0), "a loader skips lists that begin with nothing");
        assert_eq!(get(bytes, pe.optional + 70, 2), Some(0x8120), "it stays where it is");
        assert!(rebuilt.notes.iter().any(|n| n.contains("1 functions of 1 libraries")), "{:?}", rebuilt.notes);
    }

    /// Puts a file where it wants to be, with the addresses of the functions it needs, and says what each of `calls`
    /// in there leads to and where that returns to.
    fn started(bytes: &[u8], functions: &[(&str, u64)], calls: &[u64]) -> Vec<Option<(u64, u64)>> {
        let pe = Pe::read(bytes).unwrap();
        let mut loaded = vec![0; pe.size as usize];
        for s in &pe.sections {
            let (at, raw, size) = (s.at as usize, s.raw as usize, s.raw_size as usize);
            loaded[at..at + size].copy_from_slice(&bytes[raw..raw + size]);
        }
        let list = pe.directory(bytes, 1).unwrap().0 as usize;
        let file = loaded.clone();
        for library in (list..).step_by(20).take_while(|at| get(&file, *at, 4) != Some(0)) {
            let (names, slots) = (get(&loaded, library, 4).unwrap(), get(&loaded, library + 16, 4).unwrap());
            for index in 0.. {
                let Some(name) = get(&loaded, (names + index * 8) as usize, 8).filter(|n| *n != 0) else { break };
                let name: Vec<u8> = loaded[name as usize + 2..].iter().copied().take_while(|b| *b != 0).collect();
                let function = functions.iter().find(|f| f.0.as_bytes() == name).unwrap().1;
                number(&mut loaded, (slots + index * 8) as usize, 8, function);
            }
        }
        let source = of(vec![(BASE, loaded)]);
        let known = |at: u64| functions.iter().map(|f| f.1).find(|f| *f == at);
        let lead = |at: &u64| {
            // The call itself is walked too, and leaves another place to return to.
            let site = calls::sites(&source.bytes(*at, 6)?, *at, true).next()?;
            let to = match site.way {
                calls::Way::Slot(slot) => source.number(slot, 8)?,
                calls::Way::Direct(to) => to,
            };
            calls::follow(&source, to, site.next(), true, known).map(|a| (a.function, a.returns))
        };
        calls.iter().map(lead).collect()
    }

    #[test]
    fn disguised_calls_lead_to_their_functions_again() {
        let functions = [("CreateFileW", 0x7FFA_1234_0000), ("ReadFile", 0x7FFA_1234_1000)];
        let (mut image, _) = both();
        let detours = BASE + 0x10_0000;
        // Each of them: mov rax, the function with all bits turned over / not rax / jmp rax. One comes back later.
        let detour =
            |function: u64| [&[0x48, 0xB8][..], &(!function).to_le_bytes(), &[0x48, 0xF7, 0xD0, 0xFF, 0xE0]].concat();
        let mut outside = vec![0xCC; 0x300];
        for (at, code) in [
            (0, detour(functions[0].1)),
            (0x40, detour(functions[1].1)),
            (0x80, [&[0x48, 0xFF, 0x04, 0x24][..], &detour(functions[1].1)].concat()),
            (0xC0, vec![0xF4]),
        ] {
            outside[at..at + code.len()].copy_from_slice(&code);
        }
        // A call by way of a slot, a call right there, one that comes back a byte later, and one that is lost.
        image[0x1010..0x1012].copy_from_slice(&[0xFF, 0x15]);
        number(&mut image, 0x1012, 4, 0x2100 - 0x1016);
        number(&mut image, 0x2100, 8, detours);
        for (at, to) in [(0x1020, 0x40), (0x1030, 0x80), (0x1040, 0xC0)] {
            image[at] = 0xE8;
            number(&mut image, at + 1, 4, 0x10_0000 + to - (at as u64 + 5));
        }
        let library = Exports {
            library: "KERNEL32.dll".into(),
            addresses: functions.iter().map(|(n, at)| (*at, (Some((*n).to_owned()), 1))).collect(),
            ..Exports::default()
        };
        let source = of(vec![(BASE, image), (detours, outside)]);
        let program = recognize(&source, BASE).unwrap();
        let made = rebuild(&source, &program, Some(BASE + 0x1000), None, &[library], None).unwrap();
        let led = started(&made.bytes, &functions, &[0x1010, 0x1020, 0x1030, 0x1040].map(|at| BASE + at));
        let to = |index: usize, returns: u64| Some((functions[index].1, BASE + returns));
        assert_eq!(led, [to(0, 0x1016), to(1, 0x1025), to(1, 0x1036), None]);
        let notes = made.notes.join(" ");
        assert!(notes.contains("3 calls to libraries were disguised") && notes.contains("1 calls lead to"), "{notes}");
    }

    /// The loader of the Windows this runs on is the judge: it has to accept a library that was made from memory
    /// after its import table was lost.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn windows_loads_a_library_that_was_made_from_memory() {
        use windows::Win32::Foundation::{FreeLibrary, HMODULE};
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
        use windows::Win32::System::Threading::GetCurrentProcessId;
        use windows::core::{HSTRING, s};

        const ELSEWHERE: u64 = 0x2_4680_0000;
        let process = crate::process::Memory::of(unsafe { GetCurrentProcessId() }).unwrap();
        let source = Source::new(move |at, page| process.read(at, page).is_ok());
        // Nothing else in this process uses it.
        let library = unsafe { LoadLibraryW(&HSTRING::from("version.dll")) }.unwrap();
        let start = library.0 as u64;
        let libraries: Vec<Exports> = ["ntdll.dll", "kernel32.dll", "kernelbase.dll", "msvcrt.dll", "ucrtbase.dll"]
            .iter()
            .filter_map(|name| unsafe { GetModuleHandleW(&HSTRING::from(*name)) }.ok())
            .map(|HMODULE(at)| exports(&source, at as u64).unwrap())
            .collect();
        assert!(libraries.iter().any(|l| l.addresses.values().any(|(n, _)| n.as_deref() == Some("GetLastError"))));

        let found = recognize(&source, start).unwrap();
        assert!(found.is_loaded && found.what.to_lowercase().starts_with("version.dll, library"), "{found:?}");
        let mut image = source.known(start, found.length as usize).0;
        let _ = unsafe { FreeLibrary(library) };
        let pe = Pe::read(&image).unwrap();
        // The place it was at can be taken again before the file is loaded, so it moves to one that nobody uses.
        let (mut at, size) = pe.directory(&image, 5).unwrap();
        let end = at + size;
        while at < end {
            let (page, length) = (get(&image, at as usize, 4).unwrap(), get(&image, at as usize + 4, 4).unwrap());
            for entry in (at + 8..at + length).step_by(2) {
                let entry = get(&image, entry as usize, 2).unwrap();
                if entry >> 12 == 10 {
                    let place = (page + (entry & 0xFFF)) as usize;
                    let moved = get(&image, place, 8).unwrap() - start + ELSEWHERE;
                    number(&mut image, place, 8, moved);
                }
            }
            at += length;
        }
        let table = pe.directory(&image, 1).unwrap().0;
        let known = Imports::read(&image, Some(table), 8);
        number(&mut image, pe.directory_at(1), 8, 0);
        // It remembers that it was started once and does not want to be again, which has nothing to do with this.
        number(&mut image, pe.optional + 16, 4, 0);
        let lost = of(vec![(ELSEWHERE, image)]);
        let made = rebuild(&lost, &recognize(&lost, ELSEWHERE).unwrap(), None, None, &libraries, None).unwrap();
        assert!(made.notes[0].contains("import table") && made.extension == "dll", "{:?}", made.notes);
        assert!(known.count() > 0);

        let file = std::env::temp_dir().join(format!("emupilot-rebuilt-{}.dll", std::process::id()));
        std::fs::write(&file, &made.bytes).unwrap();
        let loaded = unsafe { LoadLibraryW(&HSTRING::from(file.as_path())) };
        let works = loaded.as_ref().map(|l| {
            unsafe { GetProcAddress(*l, s!("GetFileVersionInfoSizeW")) }.map(|f| {
                let f: extern "system" fn(*const u16, *mut u32) -> u32 = unsafe { std::mem::transmute(f) };
                let (path, mut handle) = (HSTRING::from("kernel32.dll"), 0);
                f(path.as_ptr(), &mut handle)
            })
        });
        if let Ok(library) = &loaded {
            let _ = unsafe { FreeLibrary(*library) };
        }
        let _ = std::fs::remove_file(&file);
        assert!(works.as_ref().is_ok_and(|size| size.is_some_and(|s| s > 0)), "{works:?} {:?}", made.notes);
    }

    #[test]
    fn an_elf_program_becomes_a_file_again() {
        let mut image = vec![0; 0x2000];
        image[..6].copy_from_slice(&[0x7F, b'E', b'L', b'F', 2, 1]);
        for (at, width, value) in [
            (16, 2, 2),
            (18, 2, 62),
            (24, 8, 0x40_1000),
            (32, 8, 64),
            (40, 8, 0x9999),
            (54, 2, 56),
            (56, 2, 2),
            (60, 2, 9),
            // Headers and code, and then variables of which half are not in the file.
            (64, 4, 1),
            (72, 8, 0),
            (80, 8, 0x40_0000),
            (96, 8, 0x1100),
            (104, 8, 0x1100),
            (120, 4, 1),
            (128, 8, 0x1100),
            (136, 8, 0x40_1100),
            (152, 8, 0x100),
            (160, 8, 0x800),
        ] {
            number(&mut image, at, width, value);
        }
        image[0x1000..0x1200].fill(0x90);
        let source = of(vec![(0x40_0000, image.clone())]);
        let program = recognize(&source, 0x40_0000).unwrap();
        assert_eq!((program.is_loaded, program.length, program.entry), (true, 0x1900, 0x40_1000));
        assert_eq!(program.what, "ELF program (x64)");
        let rebuilt = rebuild(&source, &program, None, None, &[], None).unwrap();
        assert_eq!((rebuilt.bytes.len(), rebuilt.bytes[0x11FF]), (0x1200, 0x90));
        assert_eq!((get(&rebuilt.bytes, 40, 8), get(&rebuilt.bytes, 60, 2)), (Some(0), Some(0)));

        image[0x1700] = 0xCC;
        let source = of(vec![(0x40_0000, image)]);
        let rebuilt = rebuild(&source, &program, Some(0x40_1700), None, &[], None).unwrap();
        assert_eq!((rebuilt.bytes[0x1700], get(&rebuilt.bytes, 152, 8)), (0xCC, Some(0x800)));
        assert_eq!(get(&rebuilt.bytes, 24, 8), Some(0x40_1700));
        assert!(rebuild(&source, &program, Some(0x50_0000), None, &[], None).is_err());
    }
}
