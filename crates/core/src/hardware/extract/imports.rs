//! Functions that a program for Windows has from libraries. A loader replaces their names by addresses, and an
//! unpacker does so on its own and tells nobody. The addresses say which functions they are.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::calls::{Site, Way, follow, sites};
use super::source::{Source, get, put};

/// The name of a library without its ending, as forwards name it.
fn stem(library: &str) -> String {
    let name = library.to_ascii_lowercase();
    name.rsplit_once('.').map_or(name.clone(), |n| n.0.to_owned())
}

/// The functions of a library, by the address each is loaded at. Every one has a number, and most have a name.
#[derive(Debug, Default)]
pub struct Exports {
    pub library: String,
    pub addresses: BTreeMap<u64, (Option<String>, u16)>,
    /// More names for some of these, such as `_mbscpy` for `strcpy`.
    pub twins: BTreeMap<u64, Vec<String>>,
    /// Functions that are only a name for one of another library: their name, their number, and where they lead,
    /// such as `NTDLL.RtlAllocateHeap` or `NTDLL.#12`.
    pub forwards: Vec<(Option<String>, u16, String)>,
}

impl Exports {
    fn stem(&self) -> String {
        stem(&self.library)
    }

    /// Where the library leads one of its functions that is only a name for another.
    fn forward_of(&self, function: &str) -> Option<&str> {
        let number = function.strip_prefix('#').and_then(|n| n.parse::<u16>().ok());
        let found = self.forwards.iter().find(|f| match number {
            Some(number) => f.1 == number,
            None => f.0.as_deref() == Some(function),
        });
        found.map(|f| f.2.as_str())
    }

    /// Where a function is, by its name or by its number as `#12`.
    pub fn address_of(&self, function: &str) -> Option<u64> {
        match function.strip_prefix('#') {
            Some(number) => {
                let number: u16 = number.parse().ok()?;
                self.addresses.iter().find(|f| f.1.1 == number).map(|f| *f.0)
            }
            None => {
                let twin = || self.twins.iter().find(|t| t.1.iter().any(|name| name == function)).map(|t| *t.0);
                self.addresses.iter().find(|f| f.1.0.as_deref() == Some(function)).map(|f| *f.0).or_else(twin)
            }
        }
    }

    /// The function that an address belongs to, and how far it is from where that begins. Only functions with a
    /// name count, and nothing says where one ends.
    pub fn at(&self, address: u64) -> Option<(&str, u64)> {
        let mut before = self.addresses.range(..=address).rev();
        before.find_map(|(start, (name, _))| Some((name.as_deref()?, address - start)))
    }

    /// All that have a name, in the order of their addresses.
    pub fn named(&self) -> impl Iterator<Item = (&str, u64)> {
        self.addresses.iter().filter_map(|(at, (name, _))| Some((name.as_deref()?, *at)))
    }

    /// Adds a function. If it is there already under another name, the plainest name is the one it is called by.
    pub fn add(&mut self, at: u64, name: Option<String>, number: u16) {
        let Some(known) = self.addresses.get_mut(&at) else {
            self.addresses.insert(at, (name, number));
            return;
        };
        let Some(name) = name else { return };
        // Names of the C library that begin with an underscore are for special cases, and longer ones often too.
        let rank = |n: &str| (!n.starts_with(|c: char| c.is_ascii_alphabetic()), n.len(), n.to_owned());
        let other = match &mut known.0 {
            Some(old) if rank(old) <= rank(&name) => name,
            old => {
                known.1 = number;
                match old.replace(name) {
                    Some(old) => old,
                    None => return,
                }
            }
        };
        self.twins.entry(at).or_default().push(other);
    }
}

/// Whether the program does not name the library, whether it is the one that does the work, and its place in the
/// list. Less is better.
type Rank = (bool, bool, usize);

/// Libraries of Windows that do the work for the sets of functions whose names begin with api-ms- or ext-ms-.
const BEHIND_SETS: [&str; 3] = ["kernelbase", "ucrtbase", "ntdll"];

/// All functions of all libraries by their addresses, each under the name that a program most likely uses for it.
/// Windows hands out the address of the function that does the work, but programs ask for it by the name that
/// leads there, such as KERNEL32's AddVectoredExceptionHandler for NTDLL's RtlAddVectoredExceptionHandler.
#[derive(Debug, Default)]
pub struct Functions {
    by_address: BTreeMap<u64, Known>,
}

#[derive(Debug, Clone)]
struct Known {
    library: String,
    function: Function,
    /// The same function has this name too, in the same library.
    twin: Option<String>,
}

impl Functions {
    /// `own` is the program itself. `imported` has the libraries it names in its headers, which come first.
    pub fn new(libraries: &[Exports], own: std::ops::Range<u64>, imported: &BTreeSet<String>) -> Self {
        // For each address: how much it is liked, and what it is. Less is better.
        let mut best: BTreeMap<u64, (Rank, Known)> = BTreeMap::new();
        let mut offer = |at: u64, rank: Rank, library: &str, function: Function, twin: Option<String>| {
            if own.contains(&at) {
                return;
            }
            let is_better = best.get(&at).is_none_or(|known| rank < known.0);
            if is_better {
                best.insert(at, (rank, Known { library: library.to_owned(), function, twin }));
            }
        };
        let of = |name: &Option<String>, number: u16| name.clone().map_or(Function::Number(number), Function::Name);
        for (order, library) in libraries.iter().enumerate() {
            let is_named = !imported.contains(&library.stem());
            for (at, (name, number)) in &library.addresses {
                let twin = library.twins.get(at).and_then(|t| t.first()).cloned();
                offer(*at, (is_named, true, order), &library.library, of(name, *number), twin);
            }
            for (name, number, to) in &library.forwards {
                let Some(at) = forwarded(libraries, library, to) else { continue };
                offer(at, (is_named, false, order), &library.library, of(name, *number), None);
            }
        }
        Self { by_address: best.into_iter().map(|(at, (_, known))| (at, known)).collect() }
    }

    fn get(&self, at: u64) -> Option<&Known> {
        self.by_address.get(&at)
    }

    fn slot(&self, at: u64) -> Slot {
        let Known { library, function, twin } = self.by_address[&at].clone();
        Slot { library, function, twin, thunk: 0 }
    }

    /// The function at `at` or the nearest one before it.
    fn nearest(&self, at: u64) -> Option<u64> {
        self.by_address.range(..=at).next_back().map(|f| *f.0)
    }

    fn library_of(&self, at: u64) -> &str {
        &self.by_address[&at].library
    }

    fn is_empty(&self) -> bool {
        self.by_address.is_empty()
    }
}

/// Forwards that lead to forwards are followed this far.
const MOST_FORWARDS: usize = 8;

/// Where a forward such as `NTDLL.RtlAllocateHeap` of `from` leads, among the loaded `libraries`. It can lead to
/// another forward, as KERNEL32's EnterCriticalSection leads through KERNELBASE to NTDLL.
fn forwarded(libraries: &[Exports], from: &Exports, to: &str) -> Option<u64> {
    let mut from = from;
    let mut to = to.to_owned();
    for _ in 0..MOST_FORWARDS {
        let (library, function) = to.split_once('.')?;
        let library = library.to_ascii_lowercase();
        let target = match libraries.iter().find(|l| l.stem() == library) {
            Some(target) => target,
            // A set of functions is no file. Windows looks up which library has them.
            None if library.starts_with("api-ms-") || library.starts_with("ext-ms-") => {
                let has = |l: &&Exports| {
                    l.library != from.library && (l.address_of(function).is_some() || l.forward_of(function).is_some())
                };
                let behind =
                    BEHIND_SETS.iter().find_map(|stem| libraries.iter().filter(has).find(|l| l.stem() == *stem));
                behind.or_else(|| libraries.iter().find(has))?
            }
            None => return None,
        };
        if let Some(at) = target.address_of(function) {
            return Some(at);
        }
        to = target.forward_of(function)?.to_owned();
        from = target;
    }
    None
}

/// What stands for a function in the file: its name or its number.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Function {
    Name(String),
    Number(u16),
}

#[derive(Debug)]
struct Slot {
    library: String,
    function: Function,
    /// Another name of it that the program may have asked for instead.
    twin: Option<String>,
    /// What is there in a file: where the name is, or the number.
    thunk: u64,
}

/// By the place that its address goes to, from the start of the program.
#[derive(Debug, Default)]
pub struct Imports {
    slots: BTreeMap<u64, Slot>,
    /// All libraries that the program names in its headers, also those without a list of functions.
    named: BTreeSet<String>,
}

/// How far a library goes on behind one of its functions at most, more or less.
const LIBRARY: u64 = 1 << 20;
/// Bytes of a jump through a slot.
const JUMP: u64 = 6;
/// Bytes of an entry in the list of libraries.
const DESCRIPTOR: usize = 20;

fn text(image: &[u8], at: u64) -> Option<String> {
    let bytes = image.get(at as usize..)?;
    let end = bytes.iter().take(512).position(|b| *b == 0)?;
    let text = std::str::from_utf8(&bytes[..end]).ok()?;
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic())).then(|| text.to_owned())
}

impl Imports {
    /// Those that the program tells about itself.
    pub fn read(image: &[u8], table: Option<u64>, pointer: usize) -> Self {
        let mut found = Self::default();
        let Some(table) = table else { return found };
        for index in 0..4096 {
            let at = table as usize + index * DESCRIPTOR;
            let of = |field: usize| get(image, at + field, 4).filter(|v| *v != 0);
            let (Some(library), Some(slots)) = (of(12).and_then(|n| text(image, n)), of(16)) else { break };
            found.named.insert(stem(&library));
            // Without the list of names there is nothing left of them but addresses.
            let Some(names) = of(0) else { continue };
            for number in 0..65536 {
                let Some(name) = get(image, names as usize + number * pointer, pointer).filter(|n| *n != 0) else {
                    break;
                };
                let by_number = name >> (pointer * 8 - 1) == 1;
                let function = match by_number {
                    true => Some(Function::Number(name as u16)),
                    false => text(image, name + 2).map(Function::Name),
                };
                let Some(function) = function else { break };
                let slot = Slot { library: library.clone(), function, twin: None, thunk: name };
                found.slots.insert(slots + (number * pointer) as u64, slot);
            }
        }
        found
    }

    /// The libraries that the program names in its headers, without their endings.
    pub fn named_libraries(&self) -> &BTreeSet<String> {
        &self.named
    }

    /// Looks for addresses of functions that the program did not tell about, and returns how many there are. They are
    /// in lists, as a loader fills them, which can begin at any four bytes.
    pub fn find_lost(&mut self, image: &[u8], pointer: usize, functions: &Functions) -> usize {
        let value = |at: usize| get(image, at, pointer);
        let is_function = |value: Option<u64>| value.is_some_and(|v| functions.get(v).is_some());
        // A list ends with nothing, and a single address among other numbers is no list.
        let is_in_list = |at: usize| {
            let before = at.checked_sub(pointer).map(value).unwrap_or(Some(0));
            let after = value(at + pointer);
            [before, after].into_iter().any(|v| v == Some(0) || is_function(v))
        };
        let mut lost = 0;
        for at in (0..image.len().saturating_sub(pointer - 1)).step_by(4) {
            if !is_function(value(at)) || self.slots.contains_key(&(at as u64)) || !is_in_list(at) {
                continue;
            }
            // Lists of addresses do not overlap.
            if self.slots.range((at as u64).saturating_sub(pointer as u64 - 1)..at as u64).next().is_some() {
                continue;
            }
            self.slots.insert(at as u64, functions.slot(value(at).unwrap()));
            lost += 1;
        }
        lost
    }

    /// Follows what a protector has put in place of functions from libraries, and undoes it in `image`, which is the
    /// program at `start`. New slots, and jumps that lead through them, get a place of their own at `room`.
    pub fn undo_detours(
        &mut self,
        image: &mut [u8],
        source: &Source,
        start: u64,
        pointer: usize,
        functions: &Functions,
        room: u64,
    ) -> Result<Detours> {
        let own = start..start + image.len() as u64;
        let mut made = Detours::default();
        if functions.is_empty() {
            return Ok(made);
        }
        let is_wide = pointer == 8;
        let nearest = |at: u64| functions.nearest(at);
        let slot_of = |function: u64| functions.slot(function);
        // What is outside, and is code. An address that only comes out of some numbers is often nothing at all.
        let is_away = |to: u64| !own.contains(&to) && source.is_code(to);
        let all: Vec<Site> = sites(image, start, is_wide).collect();
        let mut known: BTreeMap<u64, Option<u64>> = BTreeMap::new();
        let mut calls: Vec<(Site, u64, bool)> = Vec::new();
        for site in all {
            match site.way {
                Way::Slot(slot) => {
                    let Some(at) = slot.checked_sub(start).filter(|at| at + pointer as u64 <= image.len() as u64)
                    else {
                        continue;
                    };
                    if self.slots.contains_key(&at) {
                        continue;
                    }
                    let Some(to) = get(image, at as usize, pointer).filter(|to| is_away(*to)) else { continue };
                    // The address of the function itself is no disguise.
                    if functions.get(to).is_some() {
                        self.slots.insert(at, slot_of(to));
                        made.plain += 1;
                        continue;
                    }
                    let arrived = *known.entry(to).or_insert_with(|| {
                        let arrival = follow(source, to, site.next(), is_wide, nearest)?;
                        (arrival.is_plain && arrival.returns == site.next()).then_some(arrival.function)
                    });
                    match arrived {
                        Some(function) => {
                            self.slots.insert(at, slot_of(function));
                            made.slots += 1;
                        }
                        None => made.leave(to),
                    }
                }
                Way::Direct(to) if is_away(to) => {
                    let Some(arrival) = follow(source, to, site.next(), is_wide, nearest) else {
                        // Nobody calls the middle of a library, so that one was no call at all.
                        if nearest(to).is_none_or(|f| to - f > LIBRARY) {
                            made.leave(to);
                        }
                        continue;
                    };
                    // The instruction that was there before can have been one byte longer.
                    let is_longer = arrival.returns == site.next() + 1;
                    match arrival.is_plain && (arrival.returns == site.next() || is_longer && site.is_call) {
                        true => calls.push((site, arrival.function, is_longer)),
                        false => made.leave(to),
                    }
                }
                Way::Direct(_) => {}
            }
        }
        if calls.is_empty() {
            return Ok(made);
        }
        let wanted: BTreeSet<u64> = calls.iter().map(|c| c.1).collect();
        // Functions of a library next to each other become one list.
        let mut wanted: Vec<u64> = wanted.into_iter().collect();
        wanted.sort_by_key(|f| functions.library_of(*f).to_owned());
        let place = |index: usize| room + (index * pointer) as u64;
        let first_jump = place(wanted.len());
        let mut jumps = vec![0; wanted.len() * pointer];
        for (index, function) in wanted.iter().enumerate() {
            self.slots.insert(place(index), slot_of(*function));
            let at = first_jump + index as u64 * JUMP;
            let slot = match is_wide {
                true => place(index).wrapping_sub(at + JUMP),
                false => start + place(index),
            };
            jumps.extend([0xFF, 0x25]);
            jumps.extend((slot as u32).to_le_bytes());
        }
        for (site, function, is_longer) in &calls {
            let index = wanted.iter().position(|f| f == function).unwrap();
            let at = site.at - start;
            match is_longer {
                true => {
                    let slot = if is_wide { place(index).wrapping_sub(at + JUMP) } else { start + place(index) };
                    image[at as usize..at as usize + 2].copy_from_slice(&[0xFF, 0x15]);
                    put(image, at as usize + 2, 4, slot & 0xFFFF_FFFF)?;
                }
                false => {
                    let jump = first_jump + index as u64 * JUMP;
                    put(image, at as usize + 1, 4, jump.wrapping_sub(at + 5) & 0xFFFF_FFFF)?;
                }
            }
        }
        made.calls = calls.len();
        made.jumps = jumps;
        Ok(made)
    }

    pub fn count(&self) -> usize {
        self.slots.len()
    }

    /// How many have more than one name, and one of them with both.
    pub fn twins(&self) -> Option<(usize, String)> {
        let mut all = self.slots.values().filter_map(|slot| match (&slot.function, &slot.twin) {
            (Function::Name(name), Some(twin)) => Some(format!("{name}, which is also {twin}")),
            _ => None,
        });
        let first = all.next()?;
        Some((all.count() + 1, first))
    }

    pub fn libraries(&self) -> usize {
        let names: std::collections::BTreeSet<_> = self.slots.values().map(|s| s.library.to_lowercase()).collect();
        names.len()
    }

    pub fn touches(&self, start: u64, end: u64) -> bool {
        self.slots.range(start..end).next().is_some()
    }

    /// A new table for all of them that is going to be at `at`, and how long the list of libraries in it is.
    pub fn table(&mut self, at: u64, pointer: usize) -> Result<(Vec<u8>, u64)> {
        // Slots next to each other whose functions are from the same library: where they start and how many.
        let mut runs: Vec<(u64, usize)> = Vec::new();
        for (place, slot) in &self.slots {
            match runs.last_mut() {
                Some((start, count))
                    if *start + (*count * pointer) as u64 == *place
                        && self.slots[start].library.eq_ignore_ascii_case(&slot.library) =>
                {
                    *count += 1;
                }
                _ => runs.push((*place, 1)),
            }
        }
        let list = (runs.len() + 1) * DESCRIPTOR;
        let names = list.next_multiple_of(pointer);
        let mut table = vec![0; names + (self.slots.len() + runs.len()) * pointer];
        let mut libraries: BTreeMap<String, u64> = BTreeMap::new();
        let mut next = names;
        for (index, (start, count)) in runs.iter().enumerate() {
            let library = self.slots[start].library.clone();
            let name = *libraries.entry(library.to_lowercase()).or_insert_with(|| {
                let place = at + table.len() as u64;
                table.extend(library.as_bytes());
                table.push(0);
                place
            });
            let entry = index * DESCRIPTOR;
            put(&mut table, entry, 4, at + next as u64)?;
            put(&mut table, entry + 12, 4, name)?;
            put(&mut table, entry + 16, 4, *start)?;
            for number in 0..*count {
                let slot = self.slots.get_mut(&(start + (number * pointer) as u64)).unwrap();
                slot.thunk = match &slot.function {
                    Function::Number(number) => 1 << (pointer * 8 - 1) | *number as u64,
                    Function::Name(name) => {
                        // In front of the name is a hint where to look for it, which can be wrong.
                        table.resize(table.len().next_multiple_of(2) + 2, 0);
                        let place = at + table.len() as u64 - 2;
                        table.extend(name.as_bytes());
                        table.push(0);
                        place
                    }
                };
                put(&mut table, next, pointer, slot.thunk)?;
                next += pointer;
            }
            next += pointer;
        }
        Ok((table, list as u64))
    }

    /// Puts names where the loader had put addresses, as they are in a file. It leaves out what is empty.
    pub fn restore(&self, image: &mut [u8], pointer: usize) -> Result<()> {
        let inside = self.slots.range(..image.len() as u64);
        inside.into_iter().try_for_each(|(at, slot)| put(image, *at as usize, pointer, slot.thunk))
    }
}

impl Imports {
    /// The same for the slots that are not in the program itself but in `room`, which is at `at`.
    pub fn restore_new(&self, room: &mut [u8], at: u64, pointer: usize) -> Result<()> {
        let inside = self.slots.range(at..at + room.len() as u64);
        inside.into_iter().try_for_each(|(place, slot)| put(room, (place - at) as usize, pointer, slot.thunk))
    }
}

/// What was found out about the detours that lead to library functions.
#[derive(Debug, Default)]
pub struct Detours {
    /// Slots that the program calls through and that had the address of a function, as a loader puts it there.
    pub plain: usize,
    /// Slots that had the address of a detour to one.
    pub slots: usize,
    /// Calls that led to one without a slot.
    pub calls: usize,
    /// New slots, and behind them a jump through each.
    pub jumps: Vec<u8>,
    /// Places outside that the program calls and that lead to no function, with how often.
    pub unknown: BTreeMap<u64, usize>,
}

impl Detours {
    fn leave(&mut self, to: u64) {
        *self.unknown.entry(to).or_default() += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_are_named_by_their_addresses() {
        let library = |name: &str, functions: &[(u64, Option<&str>, u16)]| Exports {
            library: name.into(),
            addresses: functions.iter().map(|(a, n, i)| (*a, (n.map(str::to_owned), *i))).collect(),
            ..Exports::default()
        };
        let libraries = [
            library("KERNEL32.dll", &[(0x7FF0_1000, Some("CreateFileW"), 1), (0x7FF0_2000, Some("ReadFile"), 2)]),
            library("WS2_32.dll", &[(0x7FF9_0000, None, 115)]),
        ];
        for pointer in [4, 8] {
            let mut image = vec![0; 0x400];
            let slots = [0x7FF0_2000, 0x7FF0_1000, 0x7FF9_0000, 0x7FF0_1001, 0x7FF0_1000];
            for (i, value) in slots.iter().enumerate() {
                put(&mut image, 0x100 + i * pointer, pointer, *value).unwrap();
            }
            let mut imports = Imports::read(&image, None, pointer);
            let functions = Functions::new(&libraries, 0x40_0000..0x40_0400, &BTreeSet::new());
            assert_eq!(imports.find_lost(&image, pointer, &functions), 4);
            assert_eq!((imports.count(), imports.libraries()), (4, 2));
            let (table, list) = imports.table(0x400, pointer).unwrap();
            assert_eq!(list, 4 * 20, "three runs, and an empty one at the end");
            imports.restore(&mut image, pointer).unwrap();
            image.extend(table);
            // What was made is read as if a linker had made it.
            let mut again = Imports::read(&image, Some(0x400), pointer);
            assert_eq!(again.find_lost(&image, pointer, &functions), 0);
            let all: Vec<_> = again.slots.values().map(|s| (s.library.as_str(), s.function.clone())).collect();
            let name = |n: &str| Function::Name(n.into());
            assert_eq!(
                all,
                [
                    ("KERNEL32.dll", name("ReadFile")),
                    ("KERNEL32.dll", name("CreateFileW")),
                    ("WS2_32.dll", Function::Number(115)),
                    ("KERNEL32.dll", name("CreateFileW")),
                ]
            );
            assert_eq!(get(&image, 0x100 + 3 * pointer, pointer), Some(0x7FF0_1001), "that is not a function");
        }
    }

    #[test]
    fn lists_of_addresses_are_found_at_any_four_bytes_and_alone_they_are_no_list() {
        let libraries = [Exports {
            library: "KERNEL32.dll".into(),
            addresses: [(0x7FF0_1000, (Some("Sleep".into()), 1)), (0x7FF0_2000, (Some("GetLastError".into()), 2))]
                .into(),
            ..Exports::default()
        }];
        let functions = Functions::new(&libraries, 0x40_0000..0x40_0400, &BTreeSet::new());
        let mut image = vec![0x11; 0x400];
        // A list as linkers for 64-bit programs make it, four bytes after a multiple of eight, ending with nothing.
        for (at, value) in [(0x104, 0x7FF0_1000), (0x10C, 0x7FF0_2000), (0x114, 0)] {
            put(&mut image, at, 8, value).unwrap();
        }
        // An address between other numbers.
        put(&mut image, 0x204, 8, 0x7FF0_1000).unwrap();
        let mut imports = Imports::read(&image, None, 8);
        assert_eq!(imports.find_lost(&image, 8, &functions), 2);
        assert!(imports.touches(0x104, 0x105) && imports.touches(0x10C, 0x10D) && !imports.touches(0x200, 0x210));
    }

    #[test]
    fn a_function_has_the_name_that_the_program_asks_for() {
        let library = |name: &str, addresses: &[(u64, &str)], forwards: &[(&str, &str)]| Exports {
            library: name.into(),
            addresses: addresses.iter().map(|(at, n)| (*at, (Some((*n).to_owned()), 1))).collect(),
            forwards: forwards.iter().map(|(n, to)| (Some((*n).to_owned()), 2, (*to).to_owned())).collect(),
            ..Exports::default()
        };
        let libraries = [
            library(
                "ntdll.dll",
                &[(0x7FF9_1000, "RtlAddVectoredExceptionHandler"), (0x7FF9_2000, "RtlEnterCriticalSection")],
                &[],
            ),
            library(
                "KERNELBASE.dll",
                &[(0x7FF8_2000, "CreateSemaphoreA")],
                &[("EnterCriticalSection", "NTDLL.RtlEnterCriticalSection")],
            ),
            library(
                "KERNEL32.dll",
                &[(0x7FF7_3000, "CloseHandle")],
                &[
                    ("AddVectoredExceptionHandler", "NTDLL.RtlAddVectoredExceptionHandler"),
                    ("CreateSemaphoreA", "api-ms-win-core-synch-l1-1-0.CreateSemaphoreA"),
                    ("EnterCriticalSection", "api-ms-win-core-synch-l1-2-0.EnterCriticalSection"),
                    ("Gone", "NOWHERE.Gone"),
                ],
            ),
        ];
        let name = |imported: &[&str], at: u64| {
            let imported = imported.iter().map(|n| (*n).to_owned()).collect();
            let functions = Functions::new(&libraries, 0x40_0000..0x50_0000, &imported);
            let Known { library, function, .. } = functions.get(at).cloned().unwrap();
            let Function::Name(function) = function else { panic!() };
            format!("{library}!{function}")
        };
        assert_eq!(name(&["kernel32"], 0x7FF9_1000), "KERNEL32.dll!AddVectoredExceptionHandler");
        assert_eq!(name(&["kernel32"], 0x7FF8_2000), "KERNEL32.dll!CreateSemaphoreA");
        assert_eq!(name(&["kernel32"], 0x7FF7_3000), "KERNEL32.dll!CloseHandle");
        assert_eq!(name(&["kernel32"], 0x7FF9_2000), "KERNEL32.dll!EnterCriticalSection", "a forward to a forward");
        assert_eq!(name(&["ntdll"], 0x7FF9_1000), "ntdll.dll!RtlAddVectoredExceptionHandler");
        // Without a hint, the name that leads there is the one that programs use.
        assert_eq!(name(&[], 0x7FF9_1000), "KERNEL32.dll!AddVectoredExceptionHandler");
    }

    #[test]
    fn libraries_count_as_named_without_a_list_of_their_functions() {
        // As UPX leaves it: the name of the library and its slots, and no list of names.
        let mut image = vec![0; 0x100];
        put(&mut image, 12, 4, 0x80).unwrap();
        put(&mut image, 16, 4, 0x90).unwrap();
        image[0x80..0x8C].copy_from_slice(b"KERNEL32.DLL");
        let imports = Imports::read(&image, Some(0), 8);
        assert_eq!((imports.count(), imports.named_libraries()), (0, &BTreeSet::from(["kernel32".to_owned()])));
    }

    #[test]
    fn a_function_with_two_names_goes_by_the_plainest_one() {
        let mut library = Exports { library: "msvcrt.dll".into(), ..Exports::default() };
        for (at, name) in [(0x7FF1_1000, "_mbscpy"), (0x7FF1_1000, "strcpy"), (0x7FF1_1000, "_tcscpy")] {
            library.add(at, Some(name.into()), 1);
        }
        library.add(0x7FF1_2000, None, 2);
        library.add(0x7FF1_2000, Some("puts".into()), 3);
        assert_eq!(library.address_of("_mbscpy"), Some(0x7FF1_1000), "it is found by each of its names");
        let functions = Functions::new(&[library], 0x40_0000..0x40_0100, &BTreeSet::new());
        let mut image = vec![0; 0x100];
        put(&mut image, 0x10, 8, 0x7FF1_1000).unwrap();
        put(&mut image, 0x18, 8, 0x7FF1_2000).unwrap();
        let mut imports = Imports::read(&image, None, 8);
        assert_eq!(imports.find_lost(&image, 8, &functions), 2);
        assert_eq!(imports.twins(), Some((1, "strcpy, which is also _mbscpy".to_owned())));
    }
}
