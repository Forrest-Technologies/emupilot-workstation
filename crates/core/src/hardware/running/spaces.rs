//! For any other system: BSD, Darwin, and whatever else has programs. Their address spaces all have the same kernel in
//! them, so the page tables of one show what those of the others look like. What runs in each can be told from its
//! stack, on which the kernel leaves a note about the program it has started.

use std::collections::HashSet;

use anyhow::{Result, ensure};

use super::super::atlas::{Atlas, Scheme};
use super::super::extract::{Eyes, Source, recognize_quickly};
use super::super::paging::PAGE;
use super::super::{Hardware, Kind, Space};
use super::{Running, file_name};
use crate::model::Arch;

pub const NAME: &str = "a system of its own kind";
/// How much of the end of a stack is looked at. The note comes before the arguments and variables.
const STACK: u64 = 1 << 20;
const MOST: usize = 4096;
const PIECE: usize = 4 << 20;

pub fn programs(hardware: &Hardware, atlas: &Atlas) -> Result<Vec<Running>> {
    let mut found = of_tables(hardware, tables(hardware, atlas)?);
    if found.is_empty() {
        // One program that is all there is, such as a game that starts without a system, or firmware.
        let registers = hardware.registers(0)?;
        let mut whole = Running::new("Everything in memory", Space::Virtual { cpu: 0, table: None });
        whole.cpu = Some(0);
        whole.record = Some(registers.position());
        found.push(whole);
    }
    Ok(found)
}

/// Only those that the processors run right now. Looking through all of memory for the others takes longer than some
/// programs live.
pub fn programs_now(hardware: &Hardware, atlas: &Atlas) -> Vec<Running> {
    of_tables(hardware, super::tables(atlas).into_iter().flatten().map(|s| s.root).collect())
}

fn of_tables(hardware: &Hardware, tables: Vec<u64>) -> Vec<Running> {
    let mut found: Vec<Running> = Vec::new();
    let mut seen = Vec::new();
    for table in tables {
        let space = Space::Virtual { cpu: 0, table: Some(table) };
        let Ok(eyes) = Eyes::new(hardware, space, 0) else { continue };
        let source = eyes.source();
        let Some(note) = note(&eyes, &source) else { continue };
        // Some systems have two tables for each program, one of them without the kernel.
        let stack = eyes.way(note.at).map(|w| w.0);
        if seen.contains(&stack) {
            continue;
        }
        seen.push(stack);
        found.push(Running {
            image: note.image,
            entry: note.entry,
            command: note.command,
            ..Running::new(note.name, space)
        });
    }
    found
}

/// Physical addresses of pages that look like top page tables with the kernel in them.
fn tables(hardware: &Hardware, atlas: &Atlas) -> Result<Vec<u64>> {
    let schemes: Vec<Scheme> = super::tables(atlas).into_iter().flatten().collect();
    ensure!(!schemes.is_empty(), "Paging is off, so there are no programs with an address space of their own.");
    let mut found: Vec<u64> = schemes.iter().map(|s| s.root).collect();
    found.dedup();
    if hardware.arch == Arch::Aarch64 {
        // The kernel has tables of its own there, so there is nothing to compare with.
        let mut all = Loose::default();
        let regions = atlas.view()?.regions();
        let is_memory = |at: u64| regions.iter().any(|r| r.kind == Kind::Ram && (r.start..=r.last).contains(&at));
        each_page(atlas, |page, at| all.add(page, at, is_memory))?;
        found.extend(all.tops().into_iter().filter(|t| !schemes.iter().any(|s| s.root == *t)).take(MOST));
        return Ok(found);
    }
    let Some(shape) = Shape::of(&schemes[0]) else { return Ok(found) };
    let patterns: Vec<_> = schemes.iter().filter_map(|s| shape.kernel(|at| atlas.entry(at, s.width), s.root)).collect();
    each_page(atlas, |page, at| {
        if !found.contains(&at) && patterns.iter().any(|p| shape.fits(page, p)) && found.len() < MOST {
            found.push(at);
        }
    })?;
    Ok(found)
}

fn each_page(atlas: &Atlas, mut look: impl FnMut(&[u8; PAGE as usize], u64)) -> Result<()> {
    let mut buffer = vec![0; PIECE];
    for region in atlas.view()?.regions().iter().filter(|r| r.kind == Kind::Ram) {
        for start in (region.start..region.last).step_by(PIECE) {
            let length = (region.last - start).saturating_add(1).min(PIECE as u64) as usize & !(PAGE as usize - 1);
            atlas.view()?.read_content(region, start, &mut buffer[..length])?;
            for (page, at) in
                buffer[..length].as_chunks::<{ PAGE as usize }>().0.iter().zip((start..).step_by(PAGE as usize))
            {
                look(page, at);
            }
        }
    }
    Ok(())
}

/// Pages in which all entries lead to another table, as in the upper ones of an ARM processor. The top one of a program
/// is one that no other leads to.
#[derive(Default)]
struct Loose {
    found: Vec<u64>,
    inside: HashSet<u64>,
}

impl Loose {
    fn add(&mut self, page: &[u8; PAGE as usize], at: u64, is_memory: impl Fn(u64) -> bool) {
        // Everything but the address, and what a table can narrow for all that is below it.
        const OTHER: u64 = 0x07FF_0000_0000_0FFF;
        const TABLE: u64 = 3;
        let mut next = Vec::new();
        for entry in page.as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).filter(|e| *e != 0) {
            let table = entry & 0x0000_FFFF_FFFF_F000;
            if entry & OTHER != TABLE || !is_memory(table) {
                return;
            }
            next.push(table);
        }
        if !next.is_empty() {
            self.found.push(at);
            self.inside.extend(next);
        }
    }

    fn tops(self) -> Vec<u64> {
        self.found.into_iter().filter(|t| !self.inside.contains(t)).collect()
    }
}

/// How a top page table of a PC is divided.
struct Shape {
    width: usize,
    count: usize,
    /// The first entry that is the kernel's.
    kernel: usize,
}

impl Shape {
    fn of(scheme: &Scheme) -> Option<Self> {
        match (scheme.width, scheme.is_long()) {
            (8, true) => Some(Self { width: 8, count: 512, kernel: 256 }),
            (4, _) => Some(Self { width: 4, count: 1024, kernel: 768 }),
            // Those with three levels have too few entries at the top to be recognized.
            _ => None,
        }
    }

    /// Without the bits that processors change.
    fn plain(entry: u64) -> u64 {
        if entry & 1 == 0 { 0 } else { entry & 0x000F_FFFF_FFFF_F087 }
    }

    /// What the kernel's part of a table says: which entry, and what it is.
    fn kernel(&self, entry: impl Fn(u64) -> Option<u64>, root: u64) -> Option<Vec<(usize, u64)>> {
        let entries =
            (self.kernel..self.count).filter_map(|i| Some((i, Self::plain(entry(root + (i * self.width) as u64)?))));
        // One that leads to the table itself is another one in every table.
        let is_own = |e: u64| e & !0xFFF == root & !0xFFF;
        let found: Vec<_> = entries.filter(|(_, e)| *e != 0 && !is_own(*e)).collect();
        (!found.is_empty()).then_some(found)
    }

    fn fits(&self, page: &[u8], kernel: &[(usize, u64)]) -> bool {
        let entry =
            |i: usize| page[i * self.width..(i + 1) * self.width].iter().rev().fold(0, |s, b| s << 8 | *b as u64);
        // Programs may use what is below.
        kernel.iter().all(|(i, e)| Self::plain(entry(*i)) == *e) && (0..self.kernel).any(|i| entry(i) & 5 == 5)
    }
}

/// What a kernel has left on the stack of a program for its loader.
struct Note {
    at: u64,
    name: String,
    command: String,
    image: Option<u64>,
    entry: Option<u64>,
}

fn note(eyes: &Eyes, source: &Source) -> Option<Note> {
    let mut ranges = eyes.mapped(false, |r| r.user);
    ranges.retain(|r| r.rights.user && r.rights.write);
    // The stack of the program is above all else that it can write to, or close to that.
    for range in ranges.iter().rev().take(64) {
        let start = range.start.max((range.last + 1).saturating_sub(STACK));
        let bytes = source.known(start, (range.last - start + 1) as usize).0;
        if let Some(note) = elf(source, start, &bytes).or_else(|| darwin(source, start, &bytes)) {
            return Some(note);
        }
    }
    None
}

/// Numbers in the list that comes with every ELF program.
const HEADERS: u64 = 3;
const HEADER_SIZE: u64 = 4;
const ENTRY: u64 = 9;
/// Both mean the path of the program, the first one on Linux and the other one on FreeBSD.
const PATHS: [u64; 2] = [31, 15];

fn elf(source: &Source, start: u64, bytes: &[u8]) -> Option<Note> {
    // Programs of 64 bits, and those of 32.
    for (width, header) in [(8, 56), (4, 32)] {
        let number = |i: usize| super::super::extract::number(bytes, i * width, width);
        for i in 0..bytes.len() / width {
            if number(i) != Some(HEADERS) || number(i + 2) != Some(HEADER_SIZE) || number(i + 3) != Some(header) {
                continue;
            }
            let Some(headers) = number(i + 1) else { continue };
            // They follow right after the first 64 or 52 bytes of the program.
            let image = headers & !0xFFF;
            if source.bytes(image, 4).is_none_or(|b| b != *b"\x7FELF") {
                continue;
            }
            let mut first = i;
            while first >= 2 && number(first - 2).is_some_and(|kind| kind != 0 && kind < 64) {
                first -= 2;
            }
            let pairs = (first..).step_by(2).map_while(|i| Some((number(i)?, number(i + 1)?))).take_while(|p| p.0 != 0);
            let pairs: Vec<_> = pairs.take(64).collect();
            let path = PATHS.iter().find_map(|kind| {
                let (_, at) = pairs.iter().find(|p| p.0 == *kind)?;
                source.text(*at, 1024).filter(|t| t.contains('/'))
            });
            let words = arguments(source, first, width, number).unwrap_or_default();
            let name = path.as_deref().or(words.first().map(String::as_str)).map(file_name);
            // A shell for a login begins with a dash.
            let name = name.map_or_else(|| "A program".into(), |n| n.trim_start_matches('-').to_owned());
            let entry = pairs.iter().find(|p| p.0 == ENTRY).map(|p| p.1);
            return Some(Note {
                at: start + (i * width) as u64,
                name,
                command: words.join(" "),
                image: Some(image),
                entry,
            });
        }
    }
    None
}

/// The arguments end two zeros before the list, and begin with their count.
fn arguments(source: &Source, list: usize, width: usize, number: impl Fn(usize) -> Option<u64>) -> Option<Vec<String>> {
    // The variables are in between.
    let end = (0..list.checked_sub(1)?).rev().find(|i| number(*i) == Some(0))?;
    for count in 0..end.min(4096) {
        if number(end - count - 1) == Some(count as u64) {
            let texts = (end - count..end).filter_map(|i| source.text(number(i)?, 4096));
            return Some(texts.collect::<Vec<_>>()).filter(|t| t.len() == count && width > 0);
        }
    }
    None
}

/// Darwin gives its loader texts, and one of them is the path.
fn darwin(source: &Source, start: u64, bytes: &[u8]) -> Option<Note> {
    const PATH: &[u8] = b"executable_path=";
    let at = memchr::memmem::rfind(bytes, PATH)?;
    let path = bytes[at + PATH.len()..].split(|b| *b == 0).next()?;
    let path = std::str::from_utf8(path).ok().filter(|p| !p.is_empty())?;
    // After it come the arguments, and there may be zeros between them to have the first one at a multiple of 8.
    let texts = bytes[at + PATH.len() + path.len()..].split(|b| *b == 0).filter(|t| !t.is_empty());
    let words: Vec<_> =
        texts.map_while(|t| std::str::from_utf8(t).ok()).take_while(|t| !t.contains('=')).take(32).collect();
    let _ = source;
    Some(Note {
        at: start + at as u64,
        name: file_name(path).to_owned(),
        command: words.join(" "),
        image: None,
        entry: None,
    })
}

/// Where the program of an address space begins, if its system does not say.
pub fn main_image(eyes: &Eyes, source: &Source) -> Option<u64> {
    let ranges = eyes.mapped(false, |r| r.user);
    ranges.iter().find(|r| recognize_quickly(source, r.start).is_some_and(|p| !p.is_library)).map(|r| r.start)
}

#[cfg(test)]
mod tests {
    use super::super::super::extract::memory_of;
    use super::*;

    const STACK: u64 = 0x7FFF_FFFF_0000;
    const IMAGE: u64 = 0x20_0000;

    fn stack(numbers: &[u64], texts: &[(u64, &str)]) -> (Vec<u8>, Source<'static>) {
        let mut bytes = vec![0; 0x2000];
        for (i, number) in numbers.iter().enumerate() {
            bytes[0x100 + i * 8..0x108 + i * 8].copy_from_slice(&number.to_le_bytes());
        }
        for (at, text) in texts {
            let at = (at - STACK) as usize;
            bytes[at..at + text.len()].copy_from_slice(text.as_bytes());
        }
        let source = memory_of(vec![(STACK, bytes.clone()), (IMAGE, b"\x7FELF\x02\x01".to_vec())]);
        (bytes, source)
    }

    #[test]
    fn a_program_is_known_by_what_its_kernel_left_on_the_stack() {
        let (name, option, path) = (STACK + 0x1000, STACK + 0x1010, STACK + 0x1020);
        let texts = [(name, "-sh"), (option, "-i"), (path, "/bin/sh")];
        // OpenBSD, which does not say the path: two arguments, one variable, and then the list.
        let list = [HEADERS, IMAGE + 64, HEADER_SIZE, 56, 5, 9, 6, 4096, 0, 0];
        let (bytes, source) = stack(&[&[2, name, option, 0, path, 0][..], &list].concat(), &texts);
        let note = elf(&source, STACK, &bytes).unwrap();
        assert_eq!((note.name.as_str(), note.command.as_str(), note.image), ("sh", "-sh -i", Some(IMAGE)));
        // FreeBSD does.
        let list = [HEADERS, IMAGE + 64, HEADER_SIZE, 56, 15, path, 0, 0];
        let (bytes, source) = stack(&[&[0, 0][..], &list].concat(), &texts);
        assert_eq!(elf(&source, STACK, &bytes).unwrap().name, "sh");
        // The same numbers without a program are only numbers.
        let (bytes, source) = stack(&[HEADERS, 0x5000, HEADER_SIZE, 56, 0, 0], &[]);
        assert!(elf(&source, STACK, &bytes).is_none());
    }

    #[test]
    fn a_program_of_darwin_is_known_by_its_path() {
        let mut bytes = b"\0\0executable_path=/sbin/launchd\0\0\0\0launchd\0-v\0PATH=/bin\0".to_vec();
        bytes.resize(0x1000, 0);
        let source = memory_of(Vec::new());
        let note = darwin(&source, STACK, &bytes).unwrap();
        assert_eq!((note.name.as_str(), note.command.as_str()), ("launchd", "launchd -v"));
    }

    #[test]
    fn a_top_table_of_an_arm_processor_is_one_that_no_other_leads_to() {
        let mut all = Loose::default();
        let mut add = |at: u64, entries: &[u64]| {
            let mut page = [0; PAGE as usize];
            for (i, entry) in entries.iter().enumerate() {
                page[i * 16..i * 16 + 8].copy_from_slice(&entry.to_le_bytes());
            }
            all.add(&page, at, |at| at >> 30 == 1);
        };
        add(0x4000_1000, &[0x4000_2003, 1 << 59 | 0x4000_3003]);
        add(0x4000_2000, &[0x4000_4003]);
        add(0x4000_4000, &[0x4000_5743, 0x4000_6743]);
        add(0x4000_7000, &[3, 0x4000_2003]);
        add(0x4000_8000, &[]);
        assert_eq!(all.tops(), [0x4000_1000], "pages, small numbers and empty pages are no tables");
    }

    #[test]
    fn address_spaces_are_known_by_the_kernel_in_them() {
        let shape = Shape { width: 8, count: 512, kernel: 256 };
        let table = |own: u64, program: u64| {
            let mut page = vec![0u8; 4096];
            for (i, entry) in [(0, program), (300, own | 0x63), (400, 0x9063), (511, 0xA063)] {
                page[i * 8..i * 8 + 8].copy_from_slice(&entry.to_le_bytes());
            }
            page
        };
        let current = table(0x1000, 0x5067);
        let entry = |at: u64| super::super::super::extract::number(&current, (at - 0x1000) as usize, 8);
        let kernel = shape.kernel(entry, 0x1000).unwrap();
        assert_eq!(kernel.len(), 2, "the entry for the table itself says nothing about others");
        assert!(shape.fits(&table(0x2000, 0x7067), &kernel));
        assert!(!shape.fits(&table(0x2000, 0), &kernel), "no program has anything in there");
        assert!(!shape.fits(&[0; 4096], &kernel));
    }
}
