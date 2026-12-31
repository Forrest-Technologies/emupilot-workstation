//! Taking things out of a guest's memory: what is at an address, where it ends, and a file of it that other tools
//! open. That includes programs which only unpack themselves when they run, see [`fresh`].

pub(super) mod calls;
mod dos;
mod forms;
mod fresh;
mod imports;
mod macho;
pub(super) mod programs;
mod source;
mod streams;
mod things;

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};

use super::atlas::{Atlas, Range, Rights, Scheme, Step, size};
use super::memory::Region;
use super::paging::PAGE;
use super::{Hardware, Instruction, Kind, Registers, Space, is_plain_name};
use crate::model::Arch;
use dos::Segments;
pub use dos::with_large_part;
pub use forms::{FORMS, Form, dump, written};
pub use fresh::{Chase, Fresh};
pub use imports::Exports;
pub use programs::Program;
pub(super) use programs::{from_file, offered, recognize as recognize_quickly, start_of};
#[cfg(test)]
pub(super) use source::tests::of as memory_of;
pub(super) use source::{Hole, Source, get as number};
pub use streams::Packing;
pub(super) use things::recognize as recognize_thing;
pub use things::{Nature, Thing};

/// The most that is taken out at once.
const MOST: u64 = 1 << 30;
/// The most that is written out as text, which is several times as long.
const MOST_TEXT: u64 = 64 << 20;
const MOST_CODE: u64 = 1 << 20;
/// So many zeros in a row are the end of something.
const GAP: u64 = 64;

/// A place to stop at when taking bytes from an address on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct End {
    /// `End of the text`.
    pub what: String,
    /// Before the address that was asked about if that is in the middle of something.
    pub start: u64,
    pub length: u64,
}

/// What is known about an address.
#[derive(Debug, Clone, Default)]
pub struct Examined {
    pub thing: Option<Thing>,
    /// The most telling ones first.
    pub ends: Vec<End>,
}

impl Examined {
    /// The form in which it is of the most use.
    pub fn form(&self) -> Form {
        match self.thing.as_ref().map(|t| &t.nature) {
            Some(Nature::Program(_)) => Form::Program,
            Some(Nature::Packed(_)) => Form::Unpacked,
            _ => Form::Raw,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Wanted {
    pub space: Space,
    pub start: u64,
    /// Not needed for things that say where they end. For a program of DOS, it is how much it has filled of the memory
    /// that it was given.
    pub length: Option<u64>,
    pub form: Form,
    /// Where a program begins, if its headers are wrong about that because it was packed.
    pub entry: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct Extracted {
    pub bytes: Vec<u8>,
    /// Of a file with this content.
    pub extension: &'static str,
    /// What of memory it was made from.
    pub start: u64,
    pub length: u64,
    /// What was changed or is missing.
    pub notes: Vec<String>,
}

/// A program or library in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub thing: Thing,
    /// Its code was written in memory, and not only loaded from its file.
    pub is_made: bool,
}

/// Memory through page tables that stay the same ones, or without any.
pub(super) struct Eyes<'a> {
    atlas: Atlas<'a>,
    scheme: Option<Scheme>,
    /// Pages that its system has ready for the program, but that are not in the page tables yet.
    unmapped: HashMap<u64, u64>,
}

impl<'a> Eyes<'a> {
    /// Sees all that a program has, and not only what it has touched already.
    pub fn whole(hardware: &'a Hardware, space: Space, address: u64) -> Result<Self> {
        Ok(Self { unmapped: super::running::unmapped(hardware, space), ..Self::new(hardware, space, address)? })
    }

    pub fn new(hardware: &'a Hardware, space: Space, address: u64) -> Result<Self> {
        Self::of(hardware.atlas(false)?, space, address)
    }

    fn of(atlas: Atlas<'a>, space: Space, address: u64) -> Result<Self> {
        let scheme = match space {
            Space::Physical => None,
            Space::Virtual { cpu, table: None } => atlas.scheme(cpu, address)?,
            Space::Virtual { cpu, table: Some(table) } => Some(atlas.scheme_of(cpu, table, address)?),
        };
        Ok(Self { atlas, scheme, unmapped: HashMap::new() })
    }

    /// Where a page is, and the entries that say so.
    pub fn way(&self, address: u64) -> Option<(u64, Vec<Step>)> {
        self.way_by(self.scheme.as_ref(), address)
    }

    fn way_by(&self, scheme: Option<&Scheme>, address: u64) -> Option<(u64, Vec<Step>)> {
        let Some(scheme) = scheme else { return Some((address, Vec::new())) };
        let steps = scheme.walk(address, |at| self.atlas.entry(at, scheme.width));
        Some((scheme.target(steps.last()?, address)?, steps))
    }

    pub fn rights(&self, address: u64) -> Option<Rights> {
        let (_, steps) = self.way(address)?;
        Some(self.scheme.as_ref()?.rights(&steps))
    }

    fn region(&self, address: u64) -> Option<&Region> {
        self.atlas.view().ok()?.region(self.way(address)?.0)
    }

    /// Devices are left alone. Reading them could change them.
    fn page(&self, address: u64, bytes: &mut [u8]) -> bool {
        self.page_by(self.scheme.as_ref(), address, bytes)
    }

    fn page_by(&self, scheme: Option<&Scheme>, address: u64, bytes: &mut [u8]) -> bool {
        let physical = self.way_by(scheme, address).map(|w| w.0);
        let Some(physical) = physical.or_else(|| self.unmapped.get(&address).copied()) else { return false };
        let Ok(view) = self.atlas.view() else { return false };
        let region = view.region(physical).filter(|r| r.kind != Kind::Device);
        let Some(region) = region else { return false };
        let room = (region.last - physical).saturating_add(1).min(bytes.len() as u64) as usize;
        view.read_content(region, physical, &mut bytes[..room]).is_ok()
    }

    /// What is mapped, in order. Without page tables, all memory is.
    pub fn mapped(&self, upper: bool, wanted: fn(Rights) -> bool) -> Vec<Range> {
        self.mapping(upper, wanted).0
    }

    /// Keep track of scan limits and missing page table entries for memory accounting.
    pub fn mapping(&self, upper: bool, wanted: fn(Rights) -> bool) -> (Vec<Range>, bool) {
        const MOST_RANGES: usize = 1 << 20;
        match &self.scheme {
            Some(scheme) => {
                let missing = std::cell::Cell::new(false);
                let (ranges, cut) = scheme.ranges(upper, MOST_RANGES, wanted, |at| {
                    let entry = self.atlas.entry(at, scheme.width);
                    if entry.is_none() {
                        missing.set(true);
                    }
                    entry
                });
                (ranges, cut || missing.get())
            }
            None => {
                let rights = Rights { write: true, user: true, run: true };
                let Ok(view) = self.atlas.view() else { return (Vec::new(), true) };
                let memory = view.regions().iter().filter(|r| r.kind != Kind::Device);
                (memory.map(|r| Range { start: r.start, last: r.last, rights }).collect(), false)
            }
        }
    }

    /// Whether addresses go through page tables, which say what can be done at them.
    pub fn has_tables(&self) -> bool {
        self.scheme.is_some()
    }

    pub fn source(&self) -> Source<'_> {
        let source = Source::new(|at, bytes| self.page(at, bytes));
        match self.scheme {
            // Pages that the system has ready but not mapped yet have no rights to tell.
            Some(_) => source.with_code(|at| self.rights(at).is_none_or(|r| r.run)),
            None => source,
        }
    }

    /// Where a page of another program is, whose top table is `table`.
    pub fn way_of(&self, table: u64, address: u64) -> Option<u64> {
        self.way_by(self.scheme.clone().map(|s| s.with_root(table)).as_ref(), address).map(|w| w.0)
    }

    /// The memory of another program, whose top table is `table`.
    pub fn source_of(&self, table: u64) -> Source<'_> {
        let scheme = self.scheme.clone().map(|s| s.with_root(table));
        Source::new(move |at, bytes| self.page_by(scheme.as_ref(), at, bytes))
    }

    fn need(&self, source: &Source, address: u64) -> Result<()> {
        if let Some(region) = self.region(address).filter(|r| r.kind == Kind::Device) {
            bail!("{address:#x} belongs to the device {}, whose registers are not memory.", region.name);
        }
        ensure!(source.is_there(address), "Nothing is at {address:#x}.");
        Ok(())
    }
}

impl Hardware {
    /// Finds out what is at an address and where one could stop that begins there.
    pub fn examine(&self, space: Space, address: u64) -> Result<Examined> {
        let eyes = Eyes::whole(self, space, address)?;
        let source = eyes.source();
        eyes.need(&source, address)?;
        let thing = things::recognize(&source, address, true);
        let mut ends = Vec::new();
        let mut end = |what: String, start: u64, length: u64| {
            if length > 0 && length <= MOST && !ends.iter().any(|e: &End| (e.start, e.length) == (start, length)) {
                ends.push(End { what, start, length });
            }
        };
        if let Some(thing) = &thing {
            end(thing.what.clone(), address, thing.length);
        }
        // Sections of programs often look like nothing in particular.
        let program = programs::around(&source, address);
        if let Some(program) = &program {
            if let Some((name, start, length)) =
                program.sections.iter().find(|(_, s, l)| (*s..s + l).contains(&address))
            {
                end(format!("End of the section {name}"), address, start + length - address);
            }
            end(format!("End of the program ({})", program.what), address, program.start + program.length - address);
            end(format!("The whole program ({})", program.what), program.start, program.length);
        }
        if let Some((name, last)) = eyes.atlas.taught.end_of_symbol(address) {
            end(format!("End of {name}"), address, last.saturating_sub(address));
        }
        let first = source.number(address, 1).unwrap_or(0) as u8;
        let is_letter = |b: u8| (0x20..0x7F).contains(&b) || matches!(b, 9 | 10 | 13) || b >= 0x80;
        let letters = source.run(address, 1 << 20, is_letter);
        let same = source.run(address, MOST, |b| b == first);
        if letters >= 4 && same < letters && source.number(address + letters, 1) == Some(0) {
            end("End of the text".into(), address, letters);
        }
        let wide = wide_text(&source, address);
        if wide >= 8 {
            end("End of the text (UTF-16)".into(), address, wide);
        }
        if same >= 16 {
            end(format!("End of the bytes {first:02x}"), address, same);
        } else {
            let (before, stops) = until_gap(&source, address);
            let what = if stops { format!("Until {GAP} zeros follow") } else { "End of what is mapped".into() };
            end(what, address, before);
        }
        if let Some(rights) = eyes.rights(address) {
            end(
                format!("End of the memory with the same rights ({})", rights.text()),
                address,
                mapped(&eyes, address, rights),
            );
        } else if let Some(region) = eyes.region(address) {
            end(format!("End of {}", region.name), address, (region.last - address).saturating_add(1));
        }
        let thing = thing.or_else(|| program.map(things::of_program));
        Ok(Examined { thing, ends })
    }

    /// Takes something out of memory without changing it.
    pub fn extract(&self, wanted: &Wanted) -> Result<Extracted> {
        let Wanted { space, start, form, .. } = *wanted;
        let eyes = Eyes::whole(self, space, start)?;
        let source = eyes.source();
        eyes.need(&source, start)?;
        let extension = form.about().extension;
        if form == Form::Program {
            let program = programs::recognize(&source, start).or_else(|| programs::around(&source, start));
            let program = program.context(
                "No program with headers is there. Some take their headers away. Extract it as raw bytes instead.",
            )?;
            let libraries =
                if program.needs_libraries() { self.libraries(&eyes, &source, &program) } else { Vec::new() };
            let segments = if program.needs_segments() { segments(&self.registers(0)?) } else { None };
            let made = programs::rebuild(&source, &program, wanted.entry, wanted.length, &libraries, segments)?;
            let mut notes = made.notes;
            notes.extend(missing(&made.holes));
            let (start, length) = (program.start, program.length);
            return Ok(Extracted { bytes: made.bytes, extension: made.extension, start, length, notes });
        }
        ensure!(wanted.entry.is_none(), "Only programs have an entry.");
        if form == Form::Unpacked {
            let head = source.known(start, 64).0;
            let packing = Packing::of(&head)
                .context("No compressed data starts there. Known are gzip, zlib, Zstandard, XZ, LZMA and LZ4.")?;
            let found = streams::unpack(&source, start, packing)?;
            let mut notes = vec![format!("{} of {} data.", size(found.length), packing.name())];
            if found.is_cut {
                notes.push("It ends early, because the rest is damaged, missing or too large.".into());
            }
            return Ok(Extracted { bytes: found.bytes, extension, start, length: found.length, notes });
        }
        let length = match wanted.length {
            Some(length) => length,
            None => things::recognize(&source, start, true).map(|t| t.length).with_context(|| {
                format!("Say how much to take, because it is not known what is at {start:#x} and where it ends.")
            })?,
        };
        ensure!(length > 0, "There is nothing to take.");
        let most = match form {
            Form::Raw => MOST,
            Form::Code => MOST_CODE,
            _ => MOST_TEXT,
        };
        ensure!(length <= most, "As {}, take at most {} at a time.", form.about().label.to_lowercase(), size(most));
        ensure!(start.checked_add(length - 1).is_some(), "This goes beyond the last address.");
        let (bytes, holes) = source.known(start, length as usize);
        let bytes = match forms::written(form, &bytes, start) {
            Some(bytes) => bytes,
            None => self.code(space, start, length)?.into_bytes(),
        };
        let extension = match things::recognize(&source, start, false) {
            Some(Thing { nature: Nature::Other { extension }, length: whole, .. })
                if form == Form::Raw && whole == length =>
            {
                extension
            }
            _ => extension,
        };
        Ok(Extracted { bytes, extension, start, length, notes: missing(&holes).into_iter().collect() })
    }

    /// Puts what was extracted into the VM's folder.
    pub fn keep(&self, name: Option<&str>, extracted: &Extracted) -> Result<PathBuf> {
        let folder = self.vm.capture_folder()?;
        let path = match name {
            Some(name) => {
                ensure!(is_plain_name(name), "Use a file name without a folder.");
                folder.join(name)
            }
            None => {
                let plain = format!("memory-{:x}", extracted.start);
                let names = std::iter::once(plain.clone()).chain((2..).map(|n| format!("{plain}-{n}")));
                let mut paths = names.map(|n| folder.join(format!("{n}.{}", extracted.extension)));
                paths.find(|p| !p.exists()).unwrap()
            }
        };
        std::fs::write(&path, &extracted.bytes).with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }

    /// Instructions up to the end of a range.
    fn code(&self, space: Space, start: u64, length: u64) -> Result<String> {
        const AT_ONCE: u32 = 2000;
        let end = start + length;
        let (mut text, mut at) = (String::new(), start);
        while at < end {
            let Ok(mut all) = self.instructions(space, at, AT_ONCE) else {
                // The notes say which pages are missing.
                at = (at | (PAGE - 1)).saturating_add(1);
                continue;
            };
            at = all.last().map_or(end, Instruction::end);
            all.retain(|instruction| instruction.address < end);
            text += &self.listing(&all);
        }
        ensure!(!text.is_empty(), "There are no instructions to show.");
        Ok(text)
    }

    /// All programs and libraries that begin at a page of an address space, or in a part of it. A program without
    /// memory of its own is the kernel, whose half is looked at then.
    pub(super) fn images_in(&self, space: Space, part: Option<(u64, u64)>) -> Result<Vec<Image>> {
        /// Pages looked at before giving up.
        const MOST_PAGES: usize = 4 << 20;
        const MOST_IMAGES: usize = 2000;
        let eyes = Eyes::whole(self, space, 0)?;
        let source = eyes.source();
        if let Some((start, _)) = part {
            let program = programs::recognize(&source, start);
            return Ok(program.map(|p| Image { thing: things::of_program(p), is_made: false }).into_iter().collect());
        }
        let mut ranges = eyes.mapped(false, |r| r.user);
        // The upper half belongs to the kernel and is the same in every address space, so nothing there is the
        // program's own, even where the kernel lets programs see it.
        ranges.retain(|r| r.start >> 63 == 0);
        if ranges.is_empty() && self.arch == Arch::X86_64 {
            ranges = eyes.mapped(false, |_| true);
        }
        let mut found: Vec<Image> = Vec::new();
        let mut inside = 0;
        let pages = ranges.iter().flat_map(|r| (r.start..=r.last).step_by(PAGE as usize));
        for at in pages.take(MOST_PAGES) {
            // What is inside of a program is a part of it, except for others that it carries with it.
            let Some(program) = programs::recognize(&source, at) else { continue };
            if at < inside && !program.is_loaded {
                continue;
            }
            inside = inside.max(at + program.length);
            let is_made = is_made(&eyes, &program);
            found.push(Image { thing: things::of_program(program), is_made });
            if found.len() == MOST_IMAGES {
                break;
            }
        }
        Ok(found)
    }

    /// The libraries in the same address space, for telling functions by their addresses.
    fn libraries(&self, eyes: &Eyes, source: &Source, program: &Program) -> Vec<Exports> {
        const MOST_PAGES: u64 = 4 << 20;
        if eyes.scheme.is_none() {
            return Vec::new();
        }
        let upper = program.start >> 63 == 1;
        let ranges = eyes.mapped(upper, |_| true);
        // Programs are loaded at multiples of 64 KB, and parts of a kernel at any page.
        let step = if upper { PAGE } else { 0x1_0000 };
        let mut found = Vec::new();
        let mut looked = 0;
        for range in ranges.iter().filter(|r| r.start >> 63 == program.start >> 63) {
            let Some(first) = range.start.checked_next_multiple_of(step) else { break };
            for at in (first..=range.last).step_by(step as usize) {
                looked += 1;
                if looked > MOST_PAGES {
                    return found;
                }
                if at != program.start && source.number(at, 2) == Some(0x5A4D) {
                    found.extend(programs::exports(source, at));
                }
            }
        }
        found
    }
}

/// Whether some of a program's code was written since it is in memory. Loaders leave code as it is in the file.
fn is_made(eyes: &Eyes, program: &Program) -> bool {
    let Some(scheme) = &eyes.scheme else { return false };
    let mut pages = (program.start..program.start + program.length).step_by(PAGE as usize);
    pages.any(|at| {
        let Some((_, steps)) = eyes.way(at) else { return false };
        scheme.rights(&steps).run && steps.last().is_some_and(|s| scheme.was_written(s))
    })
}

/// Code and stack of a processor that still counts in segments.
fn segments(registers: &Registers) -> Option<Segments> {
    let selector = |name: &str| {
        let line = registers.text.lines().find(|l| l.split('=').next().is_some_and(|n| n.trim_end() == name))?;
        u16::from_str_radix(line.split('=').nth(1)?.split_whitespace().next()?, 16).ok()
    };
    let is_protected = registers.get("CR0")? & 1 == 1 && registers.get("EFL").unwrap_or(0) & 1 << 17 == 0;
    let pointer = registers.get("ESP")? as u16;
    (!is_protected).then_some(Segments { code: selector("CS")?, stack: selector("SS")?, pointer })
}

/// Bytes of text with two bytes for each character, up to its zero.
fn wide_text(source: &Source, address: u64) -> u64 {
    let mut length = 0;
    while length < 1 << 20 {
        match source.number(address.wrapping_add(length), 2) {
            Some(0) => return length,
            Some(9 | 10 | 13 | 0x20..0x7F) => length += 2,
            _ => return 0,
        }
    }
    0
}

/// How far it is to a gap of zeros, or to where nothing is, and which of the two it was.
fn until_gap(source: &Source, address: u64) -> (u64, bool) {
    let mut at = address;
    while at - address < MOST {
        at += source.run(at, MOST, |b| b != 0);
        let zeros = source.run(at, GAP, |b| b == 0);
        if zeros == GAP {
            return (at - address, true);
        }
        if zeros == 0 {
            return (at - address, false);
        }
        at += zeros;
    }
    (0, true)
}

/// How far memory goes on with the same rights.
fn mapped(eyes: &Eyes, address: u64, rights: Rights) -> u64 {
    let mut at = address & !(PAGE - 1);
    while at - (address & !(PAGE - 1)) < MOST {
        let Some(next) = at.checked_add(PAGE) else { break };
        at = next;
        if eyes.rights(at) != Some(rights) {
            break;
        }
    }
    at - address
}

pub(super) fn missing(holes: &[Hole]) -> Option<String> {
    let all: u64 = holes.iter().map(|(first, last)| last - first + 1).sum();
    let places: Vec<_> = holes.iter().take(6).map(|(first, last)| format!("{first:#x} to {last:#x}")).collect();
    let more = if holes.len() > 6 { format!(" and {} more places", holes.len() - 6) } else { String::new() };
    (all > 0).then(|| format!("{} are not in memory and became zeros: {}{more}.", size(all), places.join(", ")))
}
