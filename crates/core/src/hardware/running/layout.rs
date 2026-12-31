//! Where everything of a program is, by address and by name. A system loads programs and libraries somewhere else each
//! time, so an address from one run means nothing in the next. A name and the distance from it stay the same: the
//! function of a library is found by what it is called, wherever the library went.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::super::atlas::size;
use super::super::cpu::without_signature;
use super::super::extract::{Exports, Eyes, Image, Nature, offered, recognize_thing};
use super::super::{Hardware, Space};
use super::Running;
use crate::model::Arch;

/// How long what was found in an address space is taken for what is there. Programs seldom load something new, and
/// looking through all of their memory takes a moment.
const FRESH: Duration = Duration::from_secs(2);
/// Looking again for a name that is not there is of no use before something could have changed.
const AGAIN: Duration = Duration::from_millis(200);
/// An address outside of everything that is known is seldom in something new.
const KEPT: Duration = Duration::from_secs(30);
/// How far behind the start of a function an address still goes by its name. Nothing says where a function ends.
const REACH: u64 = 0x4000;
const MOST_AREAS: usize = 1 << 16;

/// A program or library that an address space has in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    /// `kernel32.dll`. Empty if nothing says what it is called.
    pub name: String,
    pub start: u64,
    pub length: u64,
    /// `library for Windows (x86-64), as it was loaded`.
    pub what: String,
    pub entry: u64,
    /// Name, address and length of its parts.
    pub sections: Vec<(String, u64, u64)>,
    /// Its code was written in memory, and not only loaded from its file.
    pub is_made: bool,
    /// Others use it, and it is not one to start.
    pub is_library: bool,
}

impl Module {
    fn of(image: Image) -> Option<Self> {
        let Nature::Program(program) = image.thing.nature else { return None };
        Some(Self {
            name: program.name,
            is_library: program.is_library,
            start: program.start,
            length: program.length,
            what: image.thing.what,
            entry: program.entry,
            sections: program.sections,
            is_made: image.is_made,
        })
    }

    /// What to call it where it needs a name: its own, or where it begins.
    pub fn label(&self) -> String {
        if self.name.is_empty() { format!("{:#x}", self.start) } else { self.name.clone() }
    }

    fn contains(&self, address: u64) -> bool {
        address >= self.start && address - self.start < self.length
    }

    /// Whether `text` means it: its name, also without what follows the first dot, the last one, or `.so`. So
    /// `libc.musl-x86_64.so.1` is also `libc`, and `kernel32.dll` is `kernel32`.
    fn is_called(&self, text: &str) -> bool {
        let (name, text) = (self.name.to_lowercase(), text.to_lowercase());
        let ends = [name.find(".so"), name.rfind('.'), name.find('.'), Some(name.len())];
        !text.is_empty() && ends.into_iter().flatten().any(|end| name[..end] == text)
    }
}

/// What an address space has loaded, at one moment.
pub struct Modules {
    pub all: Vec<Module>,
    seen: Instant,
    /// What each offers by name, once somebody asked.
    offered: Mutex<HashMap<u64, Option<Arc<Exports>>>>,
}

impl Modules {
    /// The one that an address is in.
    pub fn around(&self, address: u64) -> Option<&Module> {
        self.all.iter().find(|m| m.contains(address))
    }

    /// The one with this name. Several can have the same name, and then nobody knows which one is meant. One
    /// without a name goes by where it begins.
    fn named(&self, name: &str) -> Result<Option<&Module>> {
        let start = super::super::parse_address(name).ok();
        let mut found = self.all.iter().filter(|m| m.is_called(name) || start == Some(m.start));
        let (first, second) = (found.next(), found.next());
        if let (Some(first), Some(second)) = (first, second) {
            bail!(
                "Several things in memory are called '{name}'. Name one by where it begins: {:#x} or {:#x}.",
                first.start,
                second.start
            );
        }
        Ok(first)
    }
}

/// A piece of the memory of a program that is of one kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Area {
    pub start: u64,
    pub last: u64,
    /// `read, write, programs`. Empty where every address is where it says, and there are no rights.
    pub rights: String,
    /// What it belongs to, such as `kernel32.dll .text`. Empty if nothing tells.
    pub what: String,
}

/// A place in code that a processor is at, or goes back to when what it is doing is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub address: u64,
    /// `kernel32.dll!CreateFileW+0x1a`, if it is in something that has a name.
    pub name: Option<String>,
    /// Where on the stack that address is kept. The first one is where the processor is, and kept nowhere.
    pub kept: Option<u64>,
    /// It was found by following the frames that functions leave on the stack. The others are only addresses of
    /// code on the stack, of which some are left over from calls that are done.
    pub is_certain: bool,
}

/// Which memory of the machine an address space is about, for telling one from another.
type Key = (u64, u64);

/// What is known about address spaces from the last look.
#[derive(Default)]
pub(in super::super) struct Known {
    modules: Mutex<HashMap<Key, Arc<Modules>>>,
    /// The programs that ran a moment ago.
    pub(super) system: Mutex<Option<(Instant, super::System)>>,
}

impl Hardware {
    /// Whatever sees memory in this way, as a program of which nothing else is known.
    pub fn seen_as(&self, space: Space) -> Running {
        let cpu = if let Space::Virtual { cpu, table: None } = space { Some(cpu) } else { None };
        Running { cpu, ..Running::new("", space) }
    }

    fn key(&self, running: &Running) -> Option<Key> {
        let part = running.part.map_or(0, |p| p.0);
        match running.space {
            Space::Physical => Some((0, part)),
            Space::Virtual { table: Some(table), .. } => Some((table & !0xFFF, part)),
            Space::Virtual { cpu, table: None } => {
                let scheme = self.atlas(false).ok()?.scheme(cpu, 0).ok()?;
                Some((scheme.map_or(0, |s| s.root), part))
            }
        }
    }

    /// The programs and libraries that `running` has in memory, with their names. What was found a moment ago is
    /// taken again, unless it is to be `fresh`.
    pub fn modules(&self, running: &Running, fresh: bool) -> Result<Arc<Modules>> {
        self.modules_since(running, if fresh { Duration::ZERO } else { FRESH })
    }

    fn modules_since(&self, running: &Running, age: Duration) -> Result<Arc<Modules>> {
        let key = self.key(running);
        let known = &self.session.bench.known.modules;
        if let Some(found) = key.and_then(|k| known.lock().unwrap().get(&k).cloned())
            && found.seen.elapsed() < age
        {
            return Ok(found);
        }
        let all = self.images(running)?.into_iter().filter_map(Module::of).collect();
        let found = Arc::new(Modules { all, seen: Instant::now(), offered: Mutex::default() });
        if let Some(key) = key {
            let mut known = known.lock().unwrap();
            // Programs come and go, and what is known about those that went is of no use.
            known.retain(|_, m| m.seen.elapsed() < KEPT);
            known.insert(key, found.clone());
        }
        Ok(found)
    }

    /// The functions and variables that a program or library offers to others by name.
    pub fn offered(&self, running: &Running, modules: &Modules, module: &Module) -> Result<Arc<Exports>> {
        if let Some(found) = modules.offered.lock().unwrap().get(&module.start) {
            return found.clone().with_context(|| format!("{} offers nothing by name.", module.label()));
        }
        let eyes = Eyes::whole(self, running.space, module.start)?;
        let found = offered(&eyes.source(), module.start).filter(|e| e.named().next().is_some()).map(Arc::new);
        modules.offered.lock().unwrap().insert(module.start, found.clone());
        found.with_context(|| format!("{} offers nothing by name.", module.label()))
    }

    /// Where something with a name is: `kernel32` is where that library begins, and `kernel32!CreateFileW` one of its
    /// functions. `!CreateFileW` looks in all of them. A name without `!` only counts if `bare` names are wanted,
    /// because any word could be one. `None` if nothing in memory has that name.
    pub(in super::super) fn named_place(&self, running: &Running, term: &str, bare: bool) -> Result<Option<u64>> {
        let (name, function) = match term.split_once('!') {
            Some((name, function)) => (name.trim(), Some(function.trim()).filter(|f| !f.is_empty())),
            None if bare => (term.trim(), None),
            None => return Ok(None),
        };
        let mut modules = self.modules(running, false)?;
        let is_there = |modules: &Modules| name.is_empty() || matches!(modules.named(name), Ok(Some(_)) | Err(_));
        // Only what is written as a name is worth another look. Any word could be one.
        if term.contains('!') && !is_there(&modules) && modules.seen.elapsed() > AGAIN {
            modules = self.modules(running, true)?;
        }
        if name.is_empty() {
            let function = function.context("Name a function behind the `!`, or a library before it.")?;
            let offers = |module| self.offered(running, &modules, module).ok()?.address_of(function);
            let found = modules.all.iter().find_map(offers);
            let known = modules.all.len();
            return found
                .with_context(|| format!("None of the {known} programs and libraries in memory offers '{function}'."))
                .map(Some);
        }
        let Some(module) = modules.named(name)? else {
            // With the `!` it was meant as a name, and then it is worth saying which ones there are.
            ensure!(function.is_none() && !term.contains('!'), "{}", self.unknown(name, &modules));
            return Ok(None);
        };
        let Some(function) = function else { return Ok(Some(module.start)) };
        let offered = self.offered(running, &modules, module)?;
        let at = offered.address_of(function).with_context(|| {
            let part = function.to_lowercase();
            let close: Vec<_> = offered.named().filter(|f| f.0.to_lowercase().contains(&part)).take(8).collect();
            let close: Vec<_> = close.iter().map(|f| f.0).collect();
            let hint = if close.is_empty() { String::new() } else { format!(" Close to it: {}.", close.join(", ")) };
            format!("{} offers nothing called '{function}'.{hint}", module.label())
        })?;
        Ok(Some(at))
    }

    /// A program or library by its name or by where it begins, and what it offers to others by name.
    pub fn functions(&self, running: &Running, wanted: &str) -> Result<(Module, Arc<Exports>)> {
        let at = match super::super::parse_address(wanted) {
            Ok(at) => at,
            Err(_) => self.named_place(running, &format!("{wanted}!"), true)?.context("Nothing has that name.")?,
        };
        let modules = self.modules(running, false)?;
        let module = modules.around(at).filter(|m| m.start == at);
        let module = module.with_context(|| format!("No program or library begins at {at:#x}."))?;
        Ok((module.clone(), self.offered(running, &modules, module)?))
    }

    fn unknown(&self, name: &str, modules: &Modules) -> String {
        let mut names: Vec<_> = modules.all.iter().filter(|m| !m.name.is_empty()).map(|m| m.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let more = if names.len() > 40 { format!(" and {} more", names.len() - 40) } else { String::new() };
        names.truncate(40);
        match names.is_empty() {
            true => format!("Nothing in memory is called '{name}', and nothing there says its name."),
            false => format!("Nothing in memory is called '{name}'. There are: {}{more}.", names.join(", ")),
        }
    }

    /// An address as a name that stays the same when the program is loaded somewhere else: `kernel32.dll!CreateFileW`
    /// for the start of a function, `kernel32.dll!CreateFileW+0x1a` for what follows it, and `notepad.exe+0x1234`
    /// where no function is known. `None` outside of everything that has a name.
    pub fn name_of(&self, running: &Running, address: u64) -> Option<String> {
        let modules = self.modules_since(running, KEPT).ok()?;
        let module = modules.around(address)?;
        let label = module.label();
        let function = self.offered(running, &modules, module).ok();
        if let Some((function, behind)) = function.as_ref().and_then(|o| o.at(address)).filter(|f| f.1 < REACH) {
            return Some(if behind == 0 {
                format!("{label}!{function}")
            } else {
                format!("{label}!{function}+{behind:#x}")
            });
        }
        let behind = address - module.start;
        Some(if behind == 0 { label } else { format!("{label}+{behind:#x}") })
    }

    fn program_ranges(
        &self,
        eyes: &Eyes<'_>,
        running: &Running,
        allow_fallback: bool,
    ) -> (Vec<super::super::atlas::Range>, bool) {
        let (mut ranges, partial) = match running.part {
            Some((start, length)) => {
                let last = start.saturating_add(length.saturating_sub(1));
                let (mut all, partial) = eyes.mapping(false, |_| true);
                all.retain(|r| length != 0 && r.start <= last && r.last >= start);
                all.iter_mut().for_each(|r| (r.start, r.last) = (r.start.max(start), r.last.min(last)));
                (all, partial)
            }
            None => {
                // As for its programs and libraries: the half of the kernel is the same for every program.
                let (mut own, partial) = eyes.mapping(false, |r| r.user);
                own.retain(|r| r.start >> 63 == 0);
                if own.is_empty() && self.arch == Arch::X86_64 && allow_fallback {
                    eyes.mapping(false, |_| true)
                } else {
                    (own, partial)
                }
            }
        };
        let is_cut = partial || ranges.len() > MOST_AREAS;
        ranges.truncate(MOST_AREAS);
        (ranges, is_cut)
    }

    /// Count mapped addresses without reading program contents or attributing kernel mappings to an empty process.
    pub(super) fn footprint(&self, running: &Running) -> Result<super::Footprint> {
        let eyes = Eyes::new(self, running.space, 0)?;
        ensure!(eyes.has_tables() || running.part.is_some(), "No program address map is available.");
        let (ranges, partial) = self.program_ranges(&eyes, running, false);
        Ok(super::Footprint::from_ranges(ranges.into_iter().map(|r| (r.start, r.last)), partial))
    }

    /// The memory of a program in order, in pieces of one kind: each part of its own file and of its libraries, the
    /// stack that it is using, and the rest by what can be done with it. The second answer is whether there is more.
    pub fn areas(&self, running: &Running) -> Result<(Vec<Area>, bool)> {
        let modules = self.modules(running, false)?;
        let eyes = Eyes::whole(self, running.space, 0)?;
        let source = eyes.source();
        let (ranges, is_cut) = self.program_ranges(&eyes, running, true);
        // Where one kind ends and the next begins, inside of what has a name.
        let mut parts: Vec<(u64, u64, String)> = Vec::new();
        for module in &modules.all {
            let label = module.label();
            let mut sections: Vec<_> = module.sections.iter().filter(|s| s.2 > 0 && module.contains(s.1)).collect();
            sections.sort_by_key(|s| s.1);
            let mut at = module.start;
            for (name, start, length) in sections {
                if *start > at {
                    let what = if at == module.start { format!("{label} headers") } else { label.clone() };
                    parts.push((at, *start - 1, what));
                }
                let last = (start + (length - 1)) | 0xFFF;
                if last >= at {
                    parts.push(((*start).max(at), last, format!("{label} {name}").trim_end().to_owned()));
                    at = last + 1;
                }
            }
            // The rest of its last page is its own too: a loader leaves it empty.
            let end = (module.start + (module.length - 1)) | 0xFFF;
            if at <= end {
                parts.push((at, end, label));
            }
        }
        parts.sort_by_key(|p| p.0);
        let stack = running.cpu.and_then(|cpu| Some((cpu, self.registers(cpu).ok()?.stack())));
        let has_rights = eyes.has_tables();
        let mut areas = Vec::new();
        for range in ranges {
            let rights = if has_rights { range.rights.text() } else { String::new() };
            let mut area = |start: u64, last: u64, what: String| {
                areas.push(Area { start, last, rights: rights.clone(), what });
            };
            let rest = |start: u64, last: u64| match stack {
                Some((cpu, stack)) if (start..=last).contains(&stack) => {
                    format!("the stack that processor {cpu} is using")
                }
                _ => recognize_thing(&source, start, false).map(|t| t.what).unwrap_or_default(),
            };
            let mut at = range.start;
            let first = parts.partition_point(|p| p.1 < range.start);
            for (start, last, what) in parts[first..].iter().take_while(|p| p.0 <= range.last) {
                if *start > at {
                    area(at, start - 1, rest(at, start - 1));
                }
                let end = (*last).min(range.last);
                if end >= at {
                    area((*start).max(at), end, what.clone());
                }
                match end.checked_add(1) {
                    Some(next) => at = at.max(next),
                    None => break,
                }
            }
            if at <= range.last {
                area(at, range.last, rest(at, range.last));
            }
        }
        Ok((areas, is_cut))
    }
}

impl Hardware {
    /// Where `pattern` is in memory as a program sees it, in the order of its addresses. Without a range that is
    /// what the program has of its own, and not what the kernel keeps in every address space.
    pub fn search_in(
        &self,
        space: Space,
        pattern: &[u8],
        within: Option<Range<u64>>,
        limit: usize,
    ) -> Result<Vec<u64>> {
        const PIECE: u64 = 1 << 20;
        if space == Space::Physical {
            return self.search(pattern, within.unwrap_or(0..u64::MAX), limit);
        }
        ensure!(!pattern.is_empty(), "There is nothing to search for.");
        ensure!((pattern.len() as u64) < PIECE, "The pattern is too long.");
        let own = if self.arch == Arch::X86_64 { 0..1 << 63 } else { 0..u64::MAX };
        let within = within.unwrap_or(own);
        let eyes = Eyes::whole(self, space, within.start)?;
        let source = eyes.source();
        // The kernel's half of an ARM processor has tables of its own.
        let upper = self.arch == Arch::Aarch64 && within.start >> 55 & 1 == 1;
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for range in eyes.mapped(upper, |_| true) {
            let (start, last) = (range.start.max(within.start), range.last.min(within.end.saturating_sub(1)));
            match ranges.last_mut() {
                _ if start > last => {}
                // What follows right behind is searched together, or what lies across the border would be missed.
                Some(before) if before.1.checked_add(1) == Some(start) => before.1 = last,
                _ => ranges.push((start, last)),
            }
        }
        let finder = memchr::memmem::Finder::new(pattern);
        let reach = pattern.len() as u64 - 1;
        let mut found = Vec::new();
        for (first, last) in ranges {
            let mut start = first;
            loop {
                let length = (last - start).saturating_add(1).min(PIECE + reach);
                let (bytes, holes) = source.known(start, length as usize);
                for at in finder.find_iter(&bytes).map(|at| start + at as u64).filter(|at| at - start < PIECE) {
                    // Where nothing could be read are zeros, which are not what is there.
                    if holes.iter().all(|hole| at + reach < hole.0 || at > hole.1) {
                        found.push(at);
                    }
                    if found.len() == limit {
                        return Ok(found);
                    }
                }
                match start.checked_add(PIECE).filter(|next| *next <= last) {
                    Some(next) => start = next,
                    None => break,
                }
            }
        }
        Ok(found)
    }
}

impl Hardware {
    /// Who called what a processor is doing: where it is, and where it goes back to from there, the nearest first.
    pub fn callers(&self, cpu: u32, most: usize) -> Result<Vec<Caller>> {
        /// Frames further apart than this are not of the same stack.
        const FAR: u64 = 1 << 20;
        /// How much of the stack is looked through for addresses of code, if there are no frames.
        const LOOKED: u64 = 1024;
        let registers = self.registers(cpu)?;
        let space = Space::Virtual { cpu, table: None };
        let running = self.seen_as(space);
        let stack = registers.stack();
        let eyes = Eyes::new(self, space, stack)?;
        let source = eyes.source();
        let name = |address: u64| self.symbol_at(address).or_else(|| self.name_of(&running, address));
        let is_arm = self.arch == Arch::Aarch64;
        // Systems for ARM sign where a function goes back to, so that nobody can put something else there.
        let plain = |address: u64| if is_arm { without_signature(address) } else { address };
        let width = if is_arm || registers.get("RIP").is_some_and(|_| registers.get("EFER").unwrap_or(0) >> 10 & 1 == 1)
        {
            8
        } else {
            4
        };
        let at = registers.position();
        let mut found = vec![Caller { address: at, name: name(at), kept: None, is_certain: true }];
        let frame = if is_arm { registers.get("X29") } else { registers.get("RBP").or_else(|| registers.get("EBP")) };
        // Every function that keeps frames puts the one before on the stack, and behind it where it goes back to.
        let mut frame = frame.filter(|f| f.is_multiple_of(width as u64) && *f >= stack && *f - stack < FAR);
        while let Some(here) = frame
            && found.len() < most
            && let Some(before) = source.number(here, width)
            && let Some(back) = source.number(here + width as u64, width).filter(|back| *back != 0).map(plain)
        {
            found.push(Caller { address: back, name: name(back), kept: Some(here + width as u64), is_certain: true });
            frame = Some(before).filter(|b| *b > here && *b - here < FAR && b.is_multiple_of(width as u64));
        }
        if found.len() > 2 {
            return Ok(found);
        }
        // Much code keeps no frames. What is on the stack and leads into code is still mostly where calls go back to.
        found.truncate(1);
        let first = stack & !(width as u64 - 1);
        for kept in (first..first.saturating_add(LOOKED * width as u64)).step_by(width) {
            let Some(back) = source.number(kept, width).map(plain) else { break };
            // What leads to the stack itself is a variable of a function, also where a system lets all memory run.
            let is_code = back >= 0x1000 && !(stack..stack.saturating_add(FAR)).contains(&back);
            if found.len() < most && is_code && eyes.rights(back).is_some_and(|rights| rights.run) {
                found.push(Caller { address: back, name: name(back), kept: Some(kept), is_certain: false });
            }
        }
        Ok(found)
    }
}

impl Area {
    /// `0x7ff6_0000 to 0x7ff6_0fff, 4 KB: read, programs  notepad.exe headers`, without the start.
    pub fn text(&self) -> String {
        let length = size((self.last - self.start).saturating_add(1));
        let rights = if self.rights.is_empty() { String::new() } else { format!(": {}", self.rights) };
        format!("to {:#x}, {length}{rights}  {}", self.last, self.what).trim_end().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str, start: u64) -> Module {
        Module {
            name: name.into(),
            start,
            length: 0x1_0000,
            what: String::new(),
            entry: start,
            sections: Vec::new(),
            is_made: false,
            is_library: true,
        }
    }

    #[test]
    fn libraries_are_found_by_what_people_call_them() {
        let all = vec![
            module("KERNEL32.DLL", 0x1000_0000),
            module("libc.so.6", 0x2000_0000),
            module("libstdc++.so.6", 0x3000_0000),
            module("libc.musl-x86_64.so.1", 0x7000_0000),
            module("", 0x4000_0000),
            module("twice.dll", 0x5000_0000),
            module("twice.dll", 0x6000_0000),
        ];
        let modules = Modules { all, seen: Instant::now(), offered: Mutex::default() };
        for (name, start) in [
            ("kernel32", 0x1000_0000u64),
            ("Kernel32.dll", 0x1000_0000),
            ("libc.so", 0x2000_0000),
            ("libc.musl-x86_64", 0x7000_0000),
            ("LIBC.MUSL-x86_64.so.1", 0x7000_0000),
            ("libc.so.6", 0x2000_0000),
            ("libstdc++", 0x3000_0000),
        ] {
            assert_eq!(modules.named(name).unwrap().map(|m| m.start), Some(start), "{name}");
        }
        assert!(modules.named("kernel").unwrap().is_none() && modules.named("").unwrap().is_none());
        assert!(modules.named("libc").unwrap_err().to_string().contains("0x20000000"), "two are called so");
        let twice = modules.named("twice").unwrap_err().to_string();
        assert!(twice.contains("0x50000000") && twice.contains("0x60000000"), "{twice}");
        assert_eq!(modules.around(0x4000_FFFF).map(Module::label).as_deref(), Some("0x40000000"));
        assert_eq!(modules.named("0x40000000").unwrap().map(|m| m.start), Some(0x4000_0000));
        assert!(modules.around(0x4001_0000).is_none());
    }
}
