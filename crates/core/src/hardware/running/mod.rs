//! What runs in a guest, whatever system that is.
//!
//! Nothing in the guest has to help. Linux describes its own structures, Windows and DOS have kept the start of theirs
//! the same for decades, and for all others the page tables say which address spaces there are, and the memory in them
//! which programs these belong to.

pub mod dos;
mod extender;
mod files;
mod linux;
mod nt;
mod spaces;
mod temple;
mod unpack;

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use super::atlas::{Atlas, Entry, Place, Scheme, size};
use super::extract::{Eyes, Image, Source};
use super::{Hardware, Space, parse_address};
use crate::model::Arch;
pub use unpack::{Kept, Stage, Unpacked};

/// How often to look for the programs of a system that was there before, and how long to wait in between.
const TRIES: usize = 4;
const AGAIN: Duration = Duration::from_millis(5);

/// Where the pages are that belong to a program but are not in its page tables yet, if its system tells.
pub(super) fn unmapped(hardware: &Hardware, space: Space) -> HashMap<u64, u64> {
    let is_linux = *hardware.vm.knowledge.system.lock().unwrap() == Some(linux::NAME);
    let Space::Virtual { table: Some(table), .. } = space else { return HashMap::new() };
    if is_linux { linux::unmapped(hardware, table).unwrap_or_default() } else { HashMap::new() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub name: String,
    /// The number its system gave it, if that is known.
    pub id: Option<u32>,
    /// How it sees memory.
    pub space: Space,
    /// The processor that is running it right now.
    pub cpu: Option<u32>,
    /// With what it was started, as far as it can be told.
    pub command: String,
    /// Where its own program begins.
    pub image: Option<u64>,
    /// Where that begins to run, if its system says so.
    pub entry: Option<u64>,
    /// Its part of the memory, address and length, where all programs share the same addresses.
    pub part: Option<(u64, u64)>,
    /// Where its system keeps what it knows about it.
    pub record: Option<u64>,
}

impl Running {
    fn new(name: impl Into<String>, space: Space) -> Self {
        let name = name.into();
        let command = String::new();
        Self { name, id: None, space, cpu: None, command, image: None, entry: None, part: None, record: None }
    }

    /// What it is called where only one can have a name.
    pub fn key(&self) -> String {
        match (self.id, self.table(), self.part) {
            (Some(id), ..) => id.to_string(),
            (_, Some(table), _) => format!("{table:#x}"),
            (_, _, Some((start, _))) => format!("{start:#x}"),
            _ => self.record.map_or_else(|| self.name.clone(), |r| format!("{r:#x}")),
        }
    }

    pub fn table(&self) -> Option<u64> {
        match self.space {
            Space::Virtual { table, .. } => table,
            Space::Physical => None,
        }
    }

    /// Whether `text` means this program: its number, its name with or without what is behind the dot, or the start of
    /// it for as many letters as the system keeps.
    fn is_called(&self, text: &str) -> bool {
        const KEPT: usize = 14;
        let (name, text) = (self.name.to_lowercase(), text.trim().to_lowercase());
        let text = text.rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
        let stem = |t: &str| t.trim_end_matches(".exe").trim_end_matches(".com").trim_end_matches('.').to_owned();
        text == self.key()
            || name == text
            || stem(&name) == stem(&text)
            || (name.len() >= KEPT && text.starts_with(&name))
    }
}

/// Which system it is, and its programs.
#[derive(Debug, Clone, Default)]
pub struct System {
    /// `Windows or ReactOS`, for people.
    pub name: &'static str,
    pub programs: Vec<Running>,
}

impl System {
    /// Whether it is one of those that this knows by name.
    pub fn is_familiar(&self) -> bool {
        !self.name.is_empty() && self.name != spaces::NAME
    }

    pub fn pick(self, wanted: &str) -> Result<Running> {
        let mut found: Vec<_> = self.programs.into_iter().filter(|p| p.is_called(wanted)).collect();
        ensure!(!found.is_empty(), "No program '{wanted}' is running.");
        let keys: Vec<_> = found.iter().map(Running::key).collect();
        ensure!(
            found.len() == 1,
            "Several programs are called '{wanted}'. Name one of them by its number: {}.",
            keys.join(", ")
        );
        Ok(found.remove(0))
    }
}

/// The physical addresses of the page tables that the processors use now.
fn tables(atlas: &Atlas) -> Vec<Option<Scheme>> {
    (0..atlas.hardware.cpus).map(|cpu| atlas.scheme(cpu, 0).ok().flatten()).collect()
}

/// Says for each program which processor runs it.
fn place_on_processors(atlas: &Atlas, programs: &mut [Running]) {
    // Bits below that are not a part of the address, and one says which of two tables of the same program it is.
    let same = |a: u64, b: u64| {
        if a.is_multiple_of(0x1000) || b.is_multiple_of(0x1000) { a & !0x1FFF == b & !0x1FFF } else { a == b }
    };
    let tables = tables(atlas);
    for program in programs {
        let Some(table) = program.table() else { continue };
        let cpu = tables.iter().position(|t| t.as_ref().is_some_and(|t| same(t.root, table)));
        program.cpu = cpu.map(|c| c as u32);
    }
}

impl Hardware {
    /// What runs in the guest. The first time, it can take a moment to find out what kind of system it is.
    pub fn programs(&self) -> Result<System> {
        let atlas = self.atlas(false)?;
        let is_long = self.arch == Arch::Aarch64 || atlas.scheme(0, 0).ok().flatten().is_some_and(|s| s.width == 8);
        type Find = fn(&Hardware, &Atlas) -> Result<Vec<Running>>;
        const ALL: [(&str, Find); 5] = [
            (dos::NAME, dos::programs),
            (nt::NAME, nt::programs),
            (temple::NAME, temple::programs),
            (linux::NAME, linux::programs),
            (spaces::NAME, spaces::programs),
        ];
        let known = *self.vm.knowledge.system.lock().unwrap();
        let mut order: Vec<_> = ALL.iter().filter(|(name, _)| *name != dos::NAME || !is_long).collect();
        order.sort_by_key(|(name, _)| Some(*name) != known);
        let is_special = known.is_some_and(|k| k != spaces::NAME);
        for (name, find) in order {
            // The guest goes on while this looks, so once can be a bad moment. That does not make it another system.
            let tries = if is_special && Some(*name) == known { TRIES } else { 1 };
            let found = (0..tries).find_map(|i| {
                std::thread::sleep(if i == 0 { Duration::ZERO } else { AGAIN });
                find(self, &atlas).ok().filter(|p| !p.is_empty())
            });
            let Some(mut programs) = found else { continue };
            place_on_processors(&atlas, &mut programs);
            if !is_special || *name != spaces::NAME {
                *self.vm.knowledge.system.lock().unwrap() = Some(name);
            }
            return Ok(System { name, programs });
        }
        anyhow::bail!("No programs were found. The guest may still be starting.")
    }

    /// The program `wanted`, if it has started. This is quick enough for programs that are gone in a moment. For that it
    /// may look only at those that run right now, unless `all` is wanted.
    fn started(&self, wanted: &str, all: bool) -> Result<Option<Running>> {
        let known = *self.vm.knowledge.system.lock().unwrap();
        // ARM processors only say which program they run while they are paused.
        if known == Some(spaces::NAME) && self.arch == Arch::X86_64 && !all {
            let programs = spaces::programs_now(self, &self.atlas(false)?);
            return Ok(programs.into_iter().find(|p| p.is_called(wanted)));
        }
        let Ok(system) = self.programs() else { return Ok(None) };
        if system.programs.iter().any(|p| p.is_called(wanted)) { system.pick(wanted).map(Some) } else { Ok(None) }
    }

    /// The one with this name, number or page table.
    pub fn program(&self, wanted: &str) -> Result<Running> {
        self.programs()?.pick(wanted)
    }

    /// How a program sees memory. Its page table can also be named when nothing knows a program that it belongs to.
    pub fn space_of(&self, wanted: &str, cpu: u32) -> Result<Space> {
        match self.program(wanted) {
            Ok(Running { space: Space::Virtual { table, .. }, .. }) => Ok(Space::Virtual { cpu, table }),
            Ok(running) => Ok(running.space),
            Err(e) => match parse_address(wanted) {
                Ok(table) if table != 0 && table.is_multiple_of(0x1000) => {
                    Ok(Space::Virtual { cpu, table: Some(table) })
                }
                _ => Err(e),
            },
        }
    }

    /// The programs and libraries that `running` has in memory. That includes those that it has put there itself, which
    /// its system knows nothing of.
    pub fn images(&self, running: &Running) -> Result<Vec<Image>> {
        self.images_in(running.space, running.part)
    }
}

impl Atlas<'_> {
    pub(super) fn program_places(&self, rest: &[&str]) -> Result<Option<Place>> {
        let system = self.hardware.programs()?;
        let Some((wanted, rest)) = rest.split_first() else {
            let mut place =
                Place::new("programs", "Programs", format!("What runs in the guest. Its system: {}.", system.name));
            for running in system.programs {
                let now = running.cpu.map(|c| format!(", on processor {c} right now")).unwrap_or_default();
                let command = if running.command.is_empty() { String::new() } else { format!(", {}", running.command) };
                let name = running.key();
                place.inside.push(Entry {
                    path: format!("programs/{name}"),
                    name,
                    about: format!("{}{command}{now}", running.name),
                });
            }
            return Ok(Some(place));
        };
        let is_linux = system.name == linux::NAME;
        let running = system.pick(wanted)?;
        let path = format!("programs/{}", running.key());
        match rest {
            [] => {
                let about = "What it has in memory. Add at/<address> to look at its addresses.";
                let mut place = Place::new(&path, &running.name, about);
                if let Some(id) = running.id {
                    place.add("id", id.to_string(), "");
                }
                if !running.command.is_empty() {
                    place.add("command", running.command.clone(), "");
                }
                if let Some(table) = running.table() {
                    let field = place.add("page_table", format!("{table:#x}"), "its address space");
                    field.link = Some(format!("physical/{:#x}", table & !0xFFF));
                }
                if let Some((start, length)) = running.part {
                    let field = place.add("memory", format!("{start:#x}"), size(length));
                    field.link = Some(format!("cpu0/at/{start:#x}"));
                }
                if let Some(record) = running.record {
                    let field = place.add("record", format!("{record:#x}"), "what its system knows about it");
                    let shape = if is_linux { "/task_struct" } else { "" };
                    field.link = Some(format!("cpu0/at/{record:#x}{shape}"));
                }
                for Image { thing, is_made } in self.hardware.images(&running)? {
                    let made = if is_made { ", with code made in memory" } else { "" };
                    let start = thing.start;
                    place.inside.push(Entry {
                        path: format!("{path}/at/{start:#x}"),
                        name: format!("{start:#x}"),
                        about: format!("{}, {}{made}", size(thing.length), thing.what),
                    });
                }
                Ok(Some(place))
            }
            ["at", address, rest @ ..] => {
                let address = self.evaluate(0, address)?;
                self.bytes(running.space, address, format!("{path}/at/{address:#x}"), rest)
            }
            _ => Ok(None),
        }
    }
}

/// Text of at most `most` letters that a system keeps in a place of that size.
fn letters(source: &Source, at: u64, most: usize) -> Option<String> {
    let bytes = source.bytes(at, most)?;
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(most);
    let is_text = end > 0 && bytes[..end].iter().all(|b| (0x20..0x7F).contains(b) || *b >= 0x80);
    is_text.then(|| String::from_utf8_lossy(&bytes[..end]).into_owned())
}

/// The last part of a path of any system.
fn file_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Memory as a program sees it, for reading its structures.
fn eyes<'a>(hardware: &'a Hardware, space: Space, address: u64) -> Result<Eyes<'a>> {
    Eyes::new(hardware, space, address).context("following the page tables of the program")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(name: &str, id: u32) -> Running {
        Running { id: Some(id), ..Running::new(name, Space::Virtual { cpu: 0, table: Some(0x1000) }) }
    }

    #[test]
    fn programs_are_found_by_what_people_call_them() {
        let all = || System {
            name: "",
            programs: vec![
                running("Long_named_tool.", 7),
                running("sh", 8),
                running("sh", 9),
                running("notepad.exe", 10),
            ],
        };
        for name in ["Long_named_tool.exe", "long_named_tool", "7", r"C:\Tools\Long_Named_Tool.exe"] {
            assert_eq!(all().pick(name).unwrap().id, Some(7), "{name}");
        }
        assert_eq!(all().pick("notepad").unwrap().id, Some(10));
        assert_eq!(all().pick("9").unwrap().id, Some(9));
        assert!(all().pick("sh").unwrap_err().to_string().contains("8, 9"));
        assert!(all().pick("Long").is_err() && all().pick("s").is_err());
    }

    #[test]
    fn a_program_without_a_number_goes_by_its_page_table() {
        let nameless = Running { id: None, ..running("init", 0) };
        assert_eq!(nameless.key(), "0x1000");
        assert!(nameless.is_called("0x1000") && nameless.is_called("init"));
    }
}
