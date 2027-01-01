//! The machine in words. Everything in it has a place with a readable name, such as `cpu0/idt/14/handler` or
//! `cpu0/at/init_task/task_struct/comm`. A place says what is there, what each part means and what depends on it,
//! and its fields can be changed by that name. People and agents use the same places.

mod bits;
mod journal;
mod names;
mod pages;
mod places;
mod shapes;
mod walk;

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};

use super::running::Running;
use super::{Hardware, parse_address};
use crate::model::Arch;
use crate::vm::Vm;
use bits::{Form, Piece};
pub(super) use journal::Home;
pub use journal::{Change, Plan};
use names::Symbols;
pub(super) use pages::{Range, Rights, Scheme, Step, size};
pub(super) use places::Atlas;
use shapes::Library;

/// Something in the machine that has a name.
#[derive(Debug, Clone, Default)]
pub struct Place {
    pub path: String,
    pub title: String,
    pub about: String,
    /// The number all of the fields are in, and how many bits it has.
    pub raw: Option<(u128, u32)>,
    pub fields: Vec<Field>,
    /// What can be looked at next.
    pub inside: Vec<Entry>,
    pub notes: Vec<String>,
    /// Local comparison data for the program footprint page.
    pub footprint: Option<super::running::Sample>,
    whole: Option<Site>,
}

/// A part of a place that has a value.
#[derive(Debug, Clone, Default)]
pub struct Field {
    pub name: String,
    pub value: String,
    pub meaning: String,
    pub about: String,
    /// What to know before changing it.
    pub risk: String,
    /// The place that the value leads to.
    pub link: Option<String>,
    /// Why it cannot be changed. Empty if it can.
    pub fixed: String,
    site: Option<Site>,
}

impl Field {
    pub fn can_change(&self) -> bool {
        self.fixed.is_empty() && self.site.is_some()
    }

    /// The bits of [`Place::raw`] it is in, as the first one and how many.
    pub fn bits(&self) -> Vec<(u32, u32)> {
        let Some(Site { part: Part::Bits(pieces, _), .. }) = &self.site else { return Vec::new() };
        pieces.iter().filter(|p| p.width > 0).map(|p| (p.from as u32, p.width as u32)).collect()
    }

    /// The values it can have in words, if there are only a few.
    pub fn choices(&self) -> Vec<String> {
        match self.site.as_ref().map(|s| &s.part) {
            Some(Part::Bits(_, Form::Flag(off, on))) if off != on => vec![off.to_string(), on.to_string()],
            Some(Part::Bits(_, Form::Choice(all))) => all.iter().map(|c| c.1.to_owned()).collect(),
            Some(Part::Bits(_, Form::Named(all))) if all.len() <= 40 => all.iter().map(|c| c.1.clone()).collect(),
            _ => Vec::new(),
        }
    }
}

/// A place inside of another, in one line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub about: String,
}

/// Where a value is kept and which part of that it is.
#[derive(Debug, Clone)]
struct Site {
    home: Home,
    part: Part,
    /// Processors remember what it said, and have to forget that when it changes.
    is_mapping: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Bits([Piece; 4], Form),
    /// Letters up to the first zero.
    Text,
}

fn wide(bytes: &[u8]) -> u128 {
    bytes.iter().take(16).rev().fold(0, |sum, b| sum << 8 | *b as u128)
}

impl Part {
    fn show(&self, bytes: &[u8]) -> (String, String) {
        match self {
            Part::Bits(pieces, form) => {
                let value = bits::extract(pieces, wide(bytes));
                (form.show(value), form.meaning(value))
            }
            Part::Text => {
                let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
                (format!("\"{}\"", bytes[..end].escape_ascii()), String::new())
            }
        }
    }
}

impl Place {
    pub(super) fn new(path: impl Into<String>, title: impl Into<String>, about: impl Into<String>) -> Self {
        Self { path: path.into(), title: title.into(), about: about.into(), ..Self::default() }
    }

    pub(super) fn add(
        &mut self,
        name: impl Into<String>,
        value: impl Into<String>,
        meaning: impl Into<String>,
    ) -> &mut Field {
        let field = Field { name: name.into(), value: value.into(), meaning: meaning.into(), ..Field::default() };
        self.fields.push(field);
        self.fields.last_mut().unwrap()
    }

    fn enter(&mut self, name: impl Into<String>, about: impl Into<String>) {
        let name = name.into();
        let path = if self.path.is_empty() { name.clone() } else { format!("{}/{name}", self.path) };
        self.inside.push(Entry { path, name, about: about.into() });
    }

    /// Keeps only what has `part` in its name, value or meaning.
    pub fn filter(&mut self, part: &str) {
        let part = part.to_lowercase();
        let has = |texts: &[&str]| texts.iter().any(|t| t.to_lowercase().contains(&part));
        self.fields.retain(|f| has(&[&f.name, &f.value, &f.meaning]));
        self.inside.retain(|e| has(&[&e.name, &e.about]));
    }

    /// The place in lines of text. `most` is how many fields, and how many places inside, are written out.
    pub fn text(&self, most: usize) -> String {
        let name = if self.path.is_empty() { "The machine" } else { &self.path };
        let mut text = name.to_owned();
        if !self.title.is_empty() {
            let _ = write!(text, ": {}", self.title);
        }
        text.push('\n');
        if !self.about.is_empty() {
            let _ = writeln!(text, "{}", self.about);
        }
        if let Some((raw, bits)) = self.raw {
            let _ = writeln!(text, "raw {raw:#0w$x}", w = bits as usize / 4 + 2);
        }
        let width = |widths: &mut dyn Iterator<Item = usize>, most: usize| widths.max().unwrap_or(0).min(most);
        let names = width(&mut self.fields.iter().take(most).map(|f| f.name.len()), 24);
        let values = width(&mut self.fields.iter().take(most).map(|f| f.value.len()), 20);
        for field in self.fields.iter().take(most) {
            let mut line = format!("  {:names$}  {:values$}", field.name, field.value);
            for part in [&field.meaning, &field.about].into_iter().filter(|p| !p.is_empty()) {
                let _ = write!(line, "  {part}");
            }
            if let Some(link) = field.link.as_ref().filter(|l| !l.is_empty()) {
                let _ = write!(line, "  -> {link}");
            }
            if !field.fixed.is_empty() && field.site.is_some() {
                line += "  (read-only)";
            }
            let _ = writeln!(text, "{}", line.trim_end());
        }
        left_out(&mut text, self.fields.len(), most, "fields");
        if !self.inside.is_empty() {
            let names = width(&mut self.inside.iter().take(most).map(|e| e.name.len()), 40);
            text += "Inside:\n";
            for entry in self.inside.iter().take(most) {
                let _ = writeln!(text, "{}", format!("  {:names$}  {}", entry.name, entry.about).trim_end());
            }
            left_out(&mut text, self.inside.len(), most, "places");
        }
        for note in &self.notes {
            let _ = writeln!(text, "Note: {note}");
        }
        text
    }
}

fn left_out(text: &mut String, all: usize, most: usize, what: &str) {
    if all > most {
        let _ = writeln!(text, "  ... and {} more {what}.", all - most);
    }
}

/// What was taught about the system in a guest, and how the machine once was.
#[derive(Default)]
pub(crate) struct Knowledge {
    taught: Mutex<Taught>,
    marks: Mutex<BTreeMap<String, Arc<Mark>>>,
    /// Which kind of system was found last.
    pub(super) system: Mutex<Option<&'static str>>,
    /// Where the first task of a Linux was found, or the name of the one of Windows.
    pub(super) first_task: Mutex<Option<u64>>,
    /// Where a Windows keeps the address of its environment in the record of a process.
    pub(super) environment: Mutex<Option<usize>>,
    /// Where a Linux would keep the record of the first page of memory.
    pub(super) first_page: Mutex<Option<u64>>,
}

impl Knowledge {
    /// How many bytes a structure takes.
    pub(super) fn size(&self, structure: &str) -> Option<u64> {
        let (library, shape) = self.taught.lock().unwrap().structure(structure)?;
        Some(library.bytes(shape))
    }

    /// Where a member of a structure is, in bytes from its start.
    pub(super) fn member(&self, structure: &str, member: &str) -> Option<u64> {
        let (library, shape) = self.taught.lock().unwrap().structure(structure)?;
        library.members(shape).iter().find(|(_, m)| m.name == member).map(|(at, _)| *at as u64 / 8)
    }
}

#[derive(Default, Clone)]
pub struct Taught {
    symbols: Vec<Arc<Symbols>>,
    libraries: Vec<Arc<Library>>,
}

/// What some places said at one moment.
struct Mark {
    paths: Vec<String>,
    said: BTreeMap<String, String>,
}

/// A difference to a mark. One side is missing if something came or went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub path: String,
    pub was: Option<String>,
    pub now: Option<String>,
}

/// Where a kernel was loaded.
#[derive(Debug, Clone)]
pub enum Slide {
    /// As far from where it was built for as its page fault handler is.
    Find,
    By(u64),
    /// By where one of its symbols is.
    Anchor(String, u64),
}

impl Vm {
    /// Learns structures that are described as in C.
    pub fn teach_structures(&self, name: &str, text: &str) -> Result<String> {
        let pointer = 8;
        let library = Library::parse(name, text, pointer)?;
        let all: Vec<_> = library.matching("").into_iter().map(|(n, bytes)| format!("{n} ({bytes} bytes)")).collect();
        self.learn(library);
        Ok(all.join(", "))
    }

    /// Learns the types of a kernel from its file with type information.
    pub fn teach_types(&self, file: &Path) -> Result<String> {
        let source = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let library = Library::of_btf(&source, &names::section(file, ".BTF")?)?;
        let count = library.matching("").len();
        self.learn(library);
        Ok(format!("{count} structures"))
    }

    fn learn(&self, library: Library) {
        let mut taught = self.knowledge.taught.lock().unwrap();
        taught.libraries.retain(|l| l.source != library.source);
        taught.libraries.insert(0, Arc::new(library));
    }

    /// Sources of what was learned, with how much it is.
    pub fn taught(&self) -> Vec<(String, String)> {
        let taught = self.knowledge.taught.lock().unwrap();
        let symbols = taught.symbols.iter().map(|s| {
            let slide = if s.slide == 0 { String::new() } else { format!(", moved by {:#x}", s.slide) };
            (s.source.clone(), format!("{} symbols{slide}", s.len()))
        });
        let libraries = taught.libraries.iter();
        symbols.chain(libraries.map(|l| (l.source.clone(), format!("{} structures", l.matching("").len())))).collect()
    }

    pub fn forget(&self, source: &str) -> Result<()> {
        let mut taught = self.knowledge.taught.lock().unwrap();
        let count = taught.symbols.len() + taught.libraries.len();
        taught.symbols.retain(|s| s.source != source);
        taught.libraries.retain(|l| l.source != source);
        ensure!(taught.symbols.len() + taught.libraries.len() < count, "Nothing was learned from '{source}'.");
        Ok(())
    }
}

/// The start of the types that Linux keeps about itself.
const BTF: [u8; 4] = [0x9F, 0xEB, 1, 0];

impl Hardware {
    /// Whose changes these are. They are written into the journal under that name.
    pub fn signed(mut self, who: &str) -> Self {
        self.who = Some(who.to_owned());
        self
    }

    pub(super) fn atlas(&self, touch: bool) -> Result<Atlas<'_>> {
        let atlas = self.for_lookup(touch);
        atlas.view()?;
        Ok(atlas)
    }

    fn for_lookup(&self, touch: bool) -> Atlas<'_> {
        Atlas::new(self, self.vm.knowledge.taught.lock().unwrap().clone(), touch)
    }

    /// What is at a place. Registers of devices are only read with `touch`, because that alone can change them.
    pub fn look(&self, path: &str, touch: bool) -> Result<Place> {
        self.for_lookup(touch).look(path)
    }

    /// Read-only inspector navigation. Keep the whole place and select the requested field.
    pub fn look_in_context(&self, path: &str) -> Result<(Place, Option<String>)> {
        self.for_lookup(false).in_context(path)
    }

    /// Places, symbols and structures that have to do with a word.
    pub fn find(&self, text: &str, most: usize) -> Result<Vec<Entry>> {
        self.for_lookup(false).find(text, most)
    }

    /// Adds up numbers, registers of a processor and symbols.
    pub fn evaluate(&self, cpu: u32, text: &str) -> Result<u64> {
        self.for_lookup(false).evaluate(cpu, text)
    }

    /// The same in the memory of a program, where its libraries count too: `libc`, `kernel32!CreateFileW+0x10`.
    pub fn address_in(&self, running: &Running, cpu: u32, text: &str) -> Result<u64> {
        let atlas = self.for_lookup(false);
        names::evaluate(text, |name| match atlas.known(cpu, name)? {
            // Any word could be the name of a library, but a number is a number.
            None if name.contains('!') || parse_address(name).is_err() => self.named_place(running, name, true),
            found => Ok(found),
        })
    }

    /// `name+0x10` for an address that belongs to a symbol.
    pub fn symbol_at(&self, address: u64) -> Option<String> {
        self.vm.knowledge.taught.lock().unwrap().symbol_at(address)
    }

    /// Learns what functions and variables are called.
    pub fn teach_symbols(&self, file: &Path, slide: Slide) -> Result<String> {
        self.name_addresses(Symbols::load(file)?, slide)
    }

    /// The same from lines as `nm` prints them.
    pub fn teach_symbol_lines(&self, name: &str, text: &str, slide: Slide) -> Result<String> {
        self.name_addresses(Symbols::parse(name, text)?, slide)
    }

    fn name_addresses(&self, mut symbols: Symbols, slide: Slide) -> Result<String> {
        let mut how = String::new();
        symbols.slide = match slide {
            Slide::By(slide) => slide,
            Slide::Anchor(name, address) => {
                let built = symbols.address(&name).with_context(|| format!("There is no symbol '{name}'."))?;
                address.wrapping_sub(built)
            }
            Slide::Find => match self.atlas(false)?.slide(&symbols) {
                Some((slide, by)) => {
                    how = format!(", recognized by {by}");
                    slide
                }
                None => {
                    how = ". Whether the system was loaded where it was built for is not known".into();
                    0
                }
            },
        };
        let text = format!("{} symbols, moved by {:#x}{how}", symbols.len(), symbols.slide);
        let mut taught = self.vm.knowledge.taught.lock().unwrap();
        taught.symbols.retain(|s| s.source != symbols.source);
        taught.symbols.insert(0, Arc::new(symbols));
        Ok(text)
    }

    /// Learns the structures of a running Linux, which has a description of them in its memory.
    pub fn teach_linux(&self) -> Result<String> {
        const WHY: &str = "No Linux that describes its types is in memory. It needs a kernel with \
                           CONFIG_DEBUG_INFO_BTF, which most distributions have, and has to be running.";
        for at in self.search(&BTF, 0..u64::MAX, 4096)? {
            let Ok(head) = self.read(super::Space::Physical, at, 24, 4) else { continue };
            let number = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap()) as u64;
            let head = number(4);
            let length = head + (number(8) + number(12)).max(number(16) + number(20));
            // Every module has one too, which is a lot smaller and of no use without this one.
            if !(24..=4096).contains(&head) || !(64 << 10..64 << 20).contains(&length) {
                continue;
            }
            let Ok(bytes) = self.read(super::Space::Physical, at, length as usize, 4) else { continue };
            let Ok(library) = Library::of_btf("Linux", &bytes) else { continue };
            // Modules only describe what is new in them.
            if library.find("task_struct").is_some_and(|t| library.bytes(t) > 0) {
                let count = library.matching("").len();
                self.vm.learn(library);
                return Ok(format!("{count} structures"));
            }
        }
        bail!(WHY)
    }

    /// Remembers what places say now, or the whole machine except for its general registers.
    pub fn mark(&self, name: &str, paths: &[String]) -> Result<usize> {
        let paths = if paths.is_empty() { self.usual_places() } else { paths.to_vec() };
        let mark = Mark { said: self.said(&paths, true)?, paths };
        let count = mark.said.len();
        self.vm.knowledge.marks.lock().unwrap().insert(name.to_owned(), Arc::new(mark));
        Ok(count)
    }

    pub fn marks(&self) -> Vec<String> {
        self.vm.knowledge.marks.lock().unwrap().keys().cloned().collect()
    }

    /// What is different now from when the mark was made.
    pub fn compare(&self, name: &str) -> Result<Vec<Difference>> {
        let marks = self.vm.knowledge.marks.lock().unwrap();
        let mark = marks.get(name).cloned().with_context(|| {
            let known: Vec<_> = marks.keys().cloned().collect();
            format!(
                "There is no mark '{name}'. Marks: {}.",
                if known.is_empty() { "none".into() } else { known.join(", ") }
            )
        })?;
        drop(marks);
        Ok(differences(&mark.said, &self.said(&mark.paths, false)?))
    }

    fn usual_places(&self) -> Vec<String> {
        let of_cpu: &[&str] = match self.arch {
            Arch::X86_64 => &["cr0", "cr3", "cr4", "efer", "segments", "gdt", "idt", "pages"],
            Arch::Aarch64 if self.has_debugger() => {
                &["sctlr_el1", "tcr_el1", "ttbr0_el1", "ttbr1_el1", "vbar_el1", "mair_el1", "pages"]
            }
            Arch::Aarch64 => &["pages"],
        };
        let cpus = (0..self.cpus).flat_map(|cpu| of_cpu.iter().map(move |p| format!("cpu{cpu}/{p}")));
        let shared: &[&str] = if self.arch == Arch::X86_64 { &["memory", "pci", "ioapic"] } else { &["memory", "pci"] };
        cpus.chain(shared.iter().map(|p| p.to_string())).collect()
    }

    /// All that `paths` say, by the name of each part. The first time, a place that does not exist is a mistake.
    fn said(&self, paths: &[String], strict: bool) -> Result<BTreeMap<String, String>> {
        let atlas = self.for_lookup(false);
        let mut cpus = paths.iter().filter_map(|path| path.split('/').next()?.strip_prefix("cpu")?.parse::<u32>().ok());
        if let Some(first) = cpus.next()
            && cpus.any(|cpu| cpu != first)
        {
            atlas.prefetch_processors();
        }
        let mut said = BTreeMap::new();
        for path in paths {
            let place = match atlas.look(path) {
                Ok(place) => place,
                // Such as page tables while paging is still off.
                Err(e) if !strict || paths.len() > 1 => {
                    said.insert(path.clone(), format!("{e:#}"));
                    continue;
                }
                Err(e) => return Err(e),
            };
            for field in place.fields {
                let text = format!("{} {}", field.value, field.meaning).trim_end().to_owned();
                said.insert(format!("{}/{}", place.path, field.name), text);
            }
            said.extend(place.inside.into_iter().map(|e| (e.path, e.about)));
        }
        Ok(said)
    }
}

fn differences(was: &BTreeMap<String, String>, now: &BTreeMap<String, String>) -> Vec<Difference> {
    let mut all: Vec<_> = was
        .iter()
        .filter(|(path, text)| now.get(*path) != Some(text))
        .map(|(path, text)| Difference { path: path.clone(), was: Some(text.clone()), now: now.get(path).cloned() })
        .collect();
    let new = now.iter().filter(|(path, _)| !was.contains_key(*path));
    all.extend(new.map(|(path, text)| Difference { path: path.clone(), was: None, now: Some(text.clone()) }));
    all.sort_by(|a, b| a.path.cmp(&b.path));
    all
}

impl Taught {
    fn symbol_at(&self, address: u64) -> Option<String> {
        let (name, offset) = self.symbols.iter().find_map(|s| s.at(address))?;
        Some(if offset == 0 { name.to_owned() } else { format!("{name}+{offset:#x}") })
    }

    /// The symbol an address belongs to, and where that ends.
    pub fn end_of_symbol(&self, address: u64) -> Option<(String, u64)> {
        self.symbols.iter().find_map(|s| Some((s.at(address)?.0.to_owned(), s.end(address)?)))
    }

    pub fn address(&self, name: &str) -> Option<u64> {
        self.symbols.iter().find_map(|s| s.address(name))
    }

    fn structure(&self, name: &str) -> Option<(Arc<Library>, shapes::Id)> {
        self.libraries.iter().find_map(|l| Some((l.clone(), l.find(name)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_name_what_came_went_and_changed() {
        let said = |all: &[(&str, &str)]| all.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
        let was = said(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let now = said(&[("a", "1"), ("b", "5"), ("d", "4")]);
        let found = differences(&was, &now);
        let text = |d: &Difference| format!("{} {:?} {:?}", d.path, d.was.as_deref(), d.now.as_deref());
        let found: Vec<_> = found.iter().map(text).collect();
        assert_eq!(found, ["b Some(\"2\") Some(\"5\")", "c Some(\"3\") None", "d None Some(\"4\")"]);
        assert!(differences(&was, &was).is_empty());
    }

    #[test]
    fn places_are_written_out_for_people_and_agents_alike() {
        let mut place = Place::new("cpu0/cr0", "CR0", "How the processor works.");
        place.raw = Some((0x11, 32));
        place.add("PE", "1", "protected mode");
        place.add("PG", "0", "paging is off").link = Some("cpu0/pages".into());
        place.enter("next", "something");
        place.notes.push("Careful.".into());
        let expected = "cpu0/cr0: CR0\nHow the processor works.\nraw 0x00000011\n  PE  1  protected mode\n  PG  0  \
                        paging is off  -> cpu0/pages\nInside:\n  next  something\nNote: Careful.\n";
        assert_eq!(place.text(10), expected);
        assert!(place.text(1).contains("... and 1 more fields."));
        place.filter("PAGING");
        assert_eq!((place.fields.len(), place.inside.len()), (1, 0));
    }

    #[test]
    fn text_ends_at_the_first_zero() {
        assert_eq!(Part::Text.show(b"init\0junk").0, "\"init\"");
        assert_eq!(Part::Text.show(b"a\"b").0, "\"a\\\"b\"");
    }
}
