//! What runs in a guest, whatever system that is.
//!
//! Nothing in the guest has to help. Linux describes its own structures, Windows and DOS have kept the start of theirs
//! the same for decades, and for all others the page tables say which address spaces there are, and the memory in them
//! which programs these belong to.

pub mod dos;
mod extender;
mod files;
mod footprint;
mod layout;
mod linux;
mod nt;
mod spaces;
mod temple;
mod unpack;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::atlas::{Atlas, Entry, Place, Scheme, size};
use super::extract::{Eyes, Image, Nature, Source};
use super::{Hardware, Space, mapped_size, parse_address};
use crate::model::Arch;
pub use footprint::Footprint;
pub(super) use layout::Known;
pub use layout::{Area, Caller, Module, Modules};
pub use unpack::{Kept, Stage, Unpacked};

/// How often to look for the programs of a system that was there before, and how long to wait in between.
const TRIES: usize = 4;
const AGAIN: Duration = Duration::from_millis(5);
/// For so long, the programs that were found are the ones that run.
const SAME: Duration = Duration::from_secs(1);
/// The most lines of a list of areas or functions. Nobody reads more, and a part of a name finds the rest.
const MOST_SHOWN: usize = 4000;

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
            let system = System { name, programs };
            *self.session.bench.known.system.lock().unwrap() = Some((Instant::now(), system.clone()));
            return Ok(system);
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
        // Who looks at a program asks for it many times in a row, and finding all of them takes a while.
        let known = self.session.bench.known.system.lock().unwrap().clone();
        if let Some((seen, system)) = known
            && seen.elapsed() < SAME
            && let Ok(found) = system.pick(wanted)
        {
            return Ok(found);
        }
        self.programs()?.pick(wanted)
    }

    /// How a program sees memory. Its page table can also be named when nothing knows a program that it belongs to.
    pub fn space_of(&self, wanted: &str, cpu: u32) -> Result<Space> {
        self.running_as(wanted, cpu).map(|running| running.space)
    }

    /// The program that is meant, with its memory as processor `cpu` follows page tables. For a page table that no
    /// program is known to have, it is whatever that table is of.
    pub fn running_as(&self, wanted: &str, cpu: u32) -> Result<Running> {
        match self.program(wanted) {
            Ok(mut running) => {
                if let Space::Virtual { table, .. } = running.space {
                    running.space = Space::Virtual { cpu, table };
                }
                Ok(running)
            }
            Err(e) => match parse_address(wanted) {
                Ok(table) if table != 0 && table.is_multiple_of(0x1000) => {
                    Ok(self.seen_as(Space::Virtual { cpu, table: Some(table) }))
                }
                _ => Err(e),
            },
        }
    }

    /// The programs and libraries that `running` has in memory. That includes those that it has put there itself, which
    /// its system knows nothing of.
    pub fn images(&self, running: &Running) -> Result<Vec<Image>> {
        let mut images = self.images_in(running.space, running.part)?;
        // Programs seldom say what they are called, but their system does.
        let name = file_name(&running.name);
        let mut programs = images.iter_mut().filter_map(|image| match &mut image.thing.nature {
            Nature::Program(program) => Some((program, &mut image.thing.what)),
            _ => None,
        });
        let own = match running.image {
            Some(image) => programs.find(|(program, _)| program.start == image),
            None => programs.find(|(program, _)| !program.is_library),
        };
        if let Some((program, what)) = own
            && program.name.is_empty()
            && !name.is_empty()
        {
            program.name = name.to_owned();
            *what = format!("{name}, {what}");
        }
        Ok(images)
    }
}

/// A baseline belongs to one observed program. CPU scheduling can change between samples.
#[derive(Debug, Clone)]
pub struct Sample {
    program: Running,
    pub footprint: Footprint,
}

/// The pinned map and high-water mark for one inspector. No history of guest bytes is kept.
pub struct Baseline {
    sample: Sample,
    peak: u128,
}

impl Baseline {
    pub fn pin(sample: &Sample) -> Option<Self> {
        (!sample.footprint.partial).then(|| Self { sample: sample.clone(), peak: sample.footprint.mapped })
    }

    pub fn mapped(&self) -> u128 {
        self.sample.footprint.mapped
    }

    pub fn peak(&self) -> u128 {
        self.peak
    }

    /// Only comparable samples contribute to the peak.
    pub fn observe(&mut self, current: &Sample) -> Option<(u128, u128)> {
        let changes = current.changes_since(&self.sample)?;
        self.peak = self.peak.max(current.footprint.mapped);
        Some(changes)
    }
}

impl Sample {
    /// Bytes mapped and unmapped since the baseline, if the samples are comparable.
    pub fn changes_since(&self, baseline: &Self) -> Option<(u128, u128)> {
        let (a, b) = (&self.program, &baseline.program);
        if a.id != b.id
            || a.name != b.name
            || a.table() != b.table()
            || a.record != b.record
            || a.part != b.part
            || a.image != b.image
            || a.command != b.command
        {
            return None;
        }
        self.footprint.changes_since(&baseline.footprint)
    }

    fn place(self, path: &str) -> Place {
        let f = &self.footprint;
        let title = format!("Memory footprint of {}", self.program.name);
        let about = if f.partial {
            "Partial map. Counts cover only the ranges read. Baseline comparison is unavailable."
        } else {
            "Mapped bytes exclude gaps. Resident RAM use can differ."
        };
        let mut place = Place::new(format!("{path}/footprint"), title, about);
        place.add("coverage", if f.partial { "Partial" } else { "Complete" }, "Map scan");
        place.add("mapped", mapped_size(f.mapped), "Each mapped address counts once");
        place.add("spans", f.spans.to_string(), "Contiguous runs of mapped addresses");
        place.add("largest", mapped_size(f.largest), "Largest contiguous span");
        place.add("gaps", mapped_size(f.gaps), "Unmapped space between spans");
        place.inside.push(Entry {
            path: format!("{path}/areas"),
            name: "areas".into(),
            about: "Inspect individual ranges".into(),
        });
        place.footprint = Some(self);
        place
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
                let about = "What it has in memory. Add at/<address> to look at its addresses. An address can be a \
                             name that stays the same wherever things are loaded: at/libc, at/kernel32!CreateFileW+0x10.";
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
                let about = "all of its memory in order, and what each piece belongs to";
                place.inside.push(Entry { path: format!("{path}/areas"), name: "areas".into(), about: about.into() });
                if running.table().is_some() || running.part.is_some() {
                    place.inside.push(Entry {
                        path: format!("{path}/footprint"),
                        name: "footprint".into(),
                        about: "Mapped bytes, contiguous spans and gaps".into(),
                    });
                }
                let about = "what its libraries offer by name, and where that is now";
                place.inside.push(Entry {
                    path: format!("{path}/functions"),
                    name: "functions".into(),
                    about: about.into(),
                });
                for module in &self.hardware.modules(&running, false)?.all {
                    let made = if module.is_made { ", with code made in memory" } else { "" };
                    let (start, what) = (module.start, &module.what);
                    // Some say what they are called in what they are.
                    let called =
                        if module.name.is_empty() || what.starts_with(&module.name) { "" } else { &module.name };
                    let called = if called.is_empty() { String::new() } else { format!("{called}: ") };
                    place.inside.push(Entry {
                        path: format!("{path}/at/{start:#x}"),
                        name: format!("{start:#x}"),
                        about: format!("{called}{}, {what}{made}", size(module.length)),
                    });
                }
                Ok(Some(place))
            }
            ["footprint"] => {
                let footprint = self.hardware.footprint(&running)?;
                Ok(Some(Sample { program: running, footprint }.place(&path)))
            }
            ["areas"] => {
                let (areas, is_cut) = self.hardware.areas(&running)?;
                let about =
                    "Its memory in order. Each piece is of one kind, and says what it belongs to if that is known.";
                let mut place = Place::new(format!("{path}/areas"), format!("Memory of {}", running.name), about);
                if is_cut {
                    place.notes.push("Partial map. Some ranges could not be included.".into());
                }
                if areas.len() > MOST_SHOWN {
                    place.notes.push(format!("These are the first {MOST_SHOWN}. There are more."));
                }
                for area in areas.into_iter().take(MOST_SHOWN) {
                    place.inside.push(Entry {
                        path: format!("{path}/at/{:#x}", area.start),
                        name: format!("{:#x}", area.start),
                        about: area.text(),
                    });
                }
                Ok(Some(place))
            }
            ["functions"] => {
                let about =
                    "The programs and libraries that say what they are called. Each leads to what it offers by name.";
                let mut place =
                    Place::new(format!("{path}/functions"), format!("Functions of {}", running.name), about);
                for module in self.hardware.modules(&running, false)?.all.iter().filter(|m| !m.name.is_empty()) {
                    place.inside.push(Entry {
                        path: format!("{path}/functions/{}", module.name),
                        name: module.name.clone(),
                        about: format!("at {:#x}, {}", module.start, module.what),
                    });
                }
                Ok(Some(place))
            }
            ["functions", wanted, part @ ..] => {
                let (module, offered) = self.hardware.functions(&running, wanted)?;
                let label = module.label();
                let part = part.first().map(|p| p.to_lowercase());
                let mut all: Vec<_> = offered.named().collect();
                all.retain(|f| part.as_ref().is_none_or(|p| f.0.to_lowercase().contains(p)));
                all.sort_unstable();
                let about = format!(
                    "What {label} offers by name: {} functions and variables. `{label}!<name>` is an address wherever \
                     addresses are asked for. Add a part of a name to see only those with it.",
                    all.len()
                );
                let mut place = Place::new(format!("{path}/functions/{label}"), format!("Functions of {label}"), about);
                if all.len() > MOST_SHOWN {
                    place.notes.push(format!("These are the first {MOST_SHOWN} of {}.", all.len()));
                }
                for (name, address) in all.into_iter().take(MOST_SHOWN) {
                    place.inside.push(Entry {
                        path: format!("{path}/at/{address:#x}"),
                        name: name.to_owned(),
                        about: format!("{address:#x}, {label}+{:#x}", address - module.start),
                    });
                }
                Ok(Some(place))
            }
            ["at", address, rest @ ..] => {
                let address = self.hardware.address_in(&running, 0, address)?;
                let place = self.bytes(running.space, address, format!("{path}/at/{address:#x}"), rest)?;
                Ok(place.map(|mut place| {
                    if place.title.is_empty() {
                        place.title = self.hardware.name_of(&running, address).unwrap_or_default();
                    }
                    place
                }))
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
    fn footprint_tracks_the_program_across_cpu_changes_but_rejects_reused_ids() {
        let base = Sample { program: running("worker", 7), footprint: Footprint::from_ranges([(0, 4095)], false) };
        let mut next = base.clone();
        next.program.cpu = Some(2);
        next.program.space = Space::Virtual { cpu: 2, table: Some(0x1000) };
        next.footprint = Footprint::from_ranges([(4096, 8191)], false);
        assert_eq!(next.changes_since(&base), Some((4096, 4096)));
        next.program.space = Space::Virtual { cpu: 2, table: Some(0x2000) };
        assert_eq!(next.changes_since(&base), None);
        next.program = running("worker", 8);
        assert_eq!(next.changes_since(&base), None);
        next.program = running("other", 7);
        assert_eq!(next.changes_since(&base), None);
        next.program = base.program.clone();
        next.program.record = Some(0x100);
        assert_eq!(next.changes_since(&base), None);
    }

    #[test]
    fn baseline_retains_only_comparable_peaks_and_resets_on_replacement() {
        let sample = |id, end, partial| Sample {
            program: running("worker", id),
            footprint: Footprint::from_ranges([(0, end)], partial),
        };
        let start = sample(1, 99, false);
        let mut base = Baseline::pin(&start).unwrap();
        assert_eq!(base.observe(&sample(1, 199, false)), Some((100, 0)));
        assert_eq!(base.observe(&sample(1, 49, false)), Some((0, 50)));
        assert_eq!(base.observe(&sample(2, 299, false)), None);
        assert_eq!(base.observe(&sample(1, 399, true)), None);
        assert_eq!((base.mapped(), base.peak()), (100, 200));
        assert!(Baseline::pin(&sample(1, 399, true)).is_none());
        assert_eq!(Baseline::pin(&start).unwrap().peak(), 100);
    }

    #[test]
    fn footprint_counts_beyond_the_display_limit_and_links_back_to_areas() {
        let ranges = (0..=MOST_SHOWN as u64).map(|i| (i * 2, i * 2));
        let footprint = Footprint::from_ranges(ranges, true);
        let sample = Sample { program: running("worker", 7), footprint };
        let page = sample.place("programs/7");
        assert_eq!(page.path, "programs/7/footprint");
        assert_eq!(page.inside[0].path, "programs/7/areas");
        assert_eq!(page.fields[0].value, "Partial");
        assert_eq!(page.fields[1].value, mapped_size(MOST_SHOWN as u128 + 1));
        assert_eq!(page.fields[2].value, (MOST_SHOWN + 1).to_string());
        let saved = page.footprint.unwrap();
        assert_eq!(saved.changes_since(&saved), None);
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
