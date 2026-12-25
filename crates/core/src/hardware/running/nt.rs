//! Windows since NT, and ReactOS. What a version keeps about a process has grown over the years, but the beginning of
//! it and some neighbors have stayed the same. The rest is measured on the process that everybody knows: the one
//! called System, with the number 4.

use anyhow::{Context, Result};

use super::super::atlas::Atlas;
use super::super::extract::{Eyes, Source};
use super::super::{Hardware, Space};
use super::{Running, letters};
use crate::model::Arch;

pub const NAME: &str = "Windows or ReactOS";
const SYSTEM: &[u8; 15] = b"System\0\0\0\0\0\0\0\0\0";
/// The kind of object that every process says it is, in its first byte.
const PROCESS: u64 = 3;
/// How long the record of a process can be.
const LONGEST: u64 = 0xC00;
const MOST: usize = 1 << 14;

/// Where the parts of a process are, in bytes from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    /// Bytes of a pointer.
    pointer: u64,
    /// Physical address of its top page table.
    table: u64,
    id: u64,
    /// Comes right after the number.
    links: u64,
    name: u64,
}

impl Layout {
    fn is_kernel(&self, address: u64) -> bool {
        if self.pointer == 8 { address >> 47 == 0x1FFFF } else { (0x8000_0000..=0xFFFF_FFFF).contains(&address) }
    }

    /// Tries whether the name at `at` is the one of the process System, by what else would have to be there. What comes
    /// before the process can look like its start, so there can be several answers.
    fn measure(physical: &Source, at: u64, pointer: u64, is_table: impl Fn(u64) -> bool) -> Vec<(u64, Self)> {
        let mut found = Vec::new();
        let table = if pointer == 8 { 0x28 } else { 0x18 };
        for start in (at.saturating_sub(LONGEST) & !15..at.saturating_sub(0x80)).step_by(8) {
            let is_process = physical.number(start, 1) == Some(PROCESS)
                && physical.number(start + table, pointer as usize).is_some_and(&is_table);
            if !is_process {
                continue;
            }
            for id in (table + pointer..at - start).step_by(pointer as usize) {
                let links = id + pointer;
                let layout = Self { pointer, table, id, links, name: at - start };
                let next = |n: u64| physical.number(start + links + n * pointer, pointer as usize);
                if physical.number(start + id, pointer as usize) == Some(4)
                    && [next(0), next(1)].iter().all(|a| a.is_some_and(|a| layout.is_kernel(a) && a % pointer == 0))
                {
                    found.push((start, layout));
                }
            }
        }
        found
    }
}

pub fn programs(hardware: &Hardware, atlas: &Atlas) -> Result<Vec<Running>> {
    let scheme = atlas.scheme(0, u64::MAX)?;
    let pointer = scheme.as_ref().map_or(8, |s| if hardware.arch == Arch::Aarch64 || s.is_long() { 8 } else { 4 });
    let eyes = super::eyes(hardware, Space::Physical, 0)?;
    let physical = eyes.source();
    // Its lowest bits have other uses.
    let is_table = |table: u64| {
        let place = table & 0x000F_FFFF_FFFF_F000;
        place != 0 && table >> 52 == 0 && physical.is_there(place)
    };
    let programs = |(start, layout): (u64, Layout)| {
        let table = physical.number(start + layout.table, pointer as usize).unwrap_or(0);
        // The kernel is a part of all address spaces, but while a program runs, much of it can be hidden from it.
        for space in [Space::Virtual { cpu: 0, table: Some(table) }, Space::Virtual { cpu: 0, table: None }] {
            let Ok(kernel) = Eyes::new(hardware, space, u64::MAX) else { continue };
            let found = all(hardware, &kernel.source(), &physical, start, layout);
            if !found.is_empty() {
                return Some(found);
            }
        }
        None
    };
    let mut known = hardware.vm.knowledge.first_task.lock().unwrap();
    // Other things can look like the record of a process, but do not lead to many more.
    let best = |at: u64| {
        let all = Layout::measure(&physical, at, pointer, is_table).into_iter().filter_map(programs);
        all.max_by_key(Vec::len)
    };
    if let Some(at) = known.filter(|at| physical.bytes(*at, SYSTEM.len()).is_some_and(|b| b == SYSTEM))
        && let Some(found) = best(at)
    {
        return Ok(found);
    }
    let all = hardware.search(SYSTEM, 0..u64::MAX, 4096)?.into_iter().filter_map(|at| Some((at, best(at)?)));
    let (at, found) = all.max_by_key(|(_, found)| found.len()).context("There is no process called System.")?;
    // While it starts, there may be a better one soon.
    *known = (found.len() > 1).then_some(at);
    Ok(found)
}

/// Follows the list from the record of System at the physical address `start`.
fn all(hardware: &Hardware, kernel: &Source, physical: &Source, start: u64, layout: Layout) -> Vec<Running> {
    let width = layout.pointer as usize;
    let number = |at: u64| kernel.number(at, width);
    let first = || {
        let next = physical.number(start + layout.links, width)?;
        // The one after it says where System itself is.
        number(next + layout.pointer).filter(|back| layout.is_kernel(*back) && number(*back) == Some(next))
    };
    let Some(first) = first() else { return Vec::new() };
    let mut found = Vec::new();
    let mut link = first;
    for _ in 0..MOST {
        let start = link.wrapping_sub(layout.links);
        // The head of the list is one of the links, and no process.
        if kernel.number(start, 1) == Some(PROCESS)
            && let (Some(table), Some(id)) = (number(start + layout.table), number(start + layout.id))
            && let Some(name) = letters(kernel, start + layout.name, 15)
        {
            let space = Space::Virtual { cpu: 0, table: Some(table) };
            found.push(Running { id: Some(id as u32), record: Some(start), ..Running::new(name, space) });
        }
        match number(link) {
            Some(next) if next != first && layout.is_kernel(next) => link = next,
            _ => break,
        }
    }
    let record = |running: &Running| kernel.known(running.record.unwrap_or(0), LONGEST as usize).0;
    let records: Vec<_> = found.iter().map(record).collect();
    let environments = environments(hardware, &found, &records, width);
    for (running, environment) in found.iter_mut().zip(environments) {
        let Some(environment) = environment else { continue };
        running.image = Some(environment.image);
        running.command = environment.command;
        // The record has room for 14 letters only.
        if running.name.len() >= 14 && environment.name.to_lowercase().starts_with(&running.name.to_lowercase()) {
            running.name = environment.name;
        }
    }
    found
}

/// What a process knows about itself.
struct Environment {
    image: u64,
    name: String,
    command: String,
}

/// Every process has a pointer to its environment at the same place, which is where it works for most of them.
fn environments(hardware: &Hardware, found: &[Running], records: &[Vec<u8>], width: usize) -> Vec<Option<Environment>> {
    let Some(Ok(eyes)) = found.first().map(|r| Eyes::new(hardware, r.space, 0)) else { return Vec::new() };
    let sources: Vec<_> = found.iter().map(|r| r.table().map(|t| eyes.source_of(t))).collect();
    let at = |index: usize, offset: usize| {
        let bytes = records[index].get(offset..offset + width)?;
        let address = bytes.iter().rev().fold(0u64, |sum, b| sum << 8 | *b as u64);
        let is_one = address % 0x1000 == 0 && address != 0 && address < if width == 8 { 1 << 47 } else { 0x8000_0000 };
        sources[index].as_ref().filter(|_| is_one).and_then(|s| environment(s, address, width))
    };
    let count = |offset: &usize| (0..found.len()).filter(|i| at(*i, *offset).is_some()).count();
    let mut known = hardware.vm.knowledge.environment.lock().unwrap();
    let best = known.filter(|offset| count(offset) > 0);
    let best = best.or_else(|| (0x40..LONGEST as usize - width).step_by(width).max_by_key(count));
    *known = best.filter(|offset| count(offset) > 1);
    (0..found.len()).map(|i| best.and_then(|offset| at(i, offset))).collect()
}

fn environment(source: &Source, at: u64, width: usize) -> Option<Environment> {
    let (image, parameters, path, command) =
        if width == 8 { (0x10, 0x20, 0x60, 0x70) } else { (0x8, 0x10, 0x38, 0x40) };
    let image = source.number(at + image, width).filter(|i| source.number(*i, 2) == Some(0x5A4D))?;
    let parameters = source.number(at + parameters, width).filter(|p| *p != 0);
    let text = |at: u64| {
        let start = parameters? + at;
        let length = source.number(start, 2)?.min(4096) as usize & !1;
        let letters = source.bytes(source.number(start + width as u64, width)?, length)?;
        let letters: Vec<u16> = letters.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        Some(String::from_utf16_lossy(&letters))
    };
    let name = text(path).map(|p| super::file_name(&p).to_owned()).unwrap_or_default();
    Some(Environment { image, name, command: text(command).unwrap_or_default() })
}

#[cfg(test)]
mod tests {
    use super::super::super::extract::memory_of;
    use super::*;

    /// A System process as some version of Windows keeps it.
    fn record(pointer: usize, id: usize, name: usize) -> Vec<u8> {
        let mut bytes = vec![0; 0x1000];
        let mut put = |at: usize, value: u64| {
            bytes[0x100 + at..0x100 + at + pointer].copy_from_slice(&value.to_le_bytes()[..pointer]);
        };
        let kernel: u64 = if pointer == 8 { 0xFFFF_A08C_1234_5000 } else { 0x8123_4000 };
        put(0, 3);
        put(if pointer == 8 { 0x28 } else { 0x18 }, 0x1A_D002);
        put(id, 4);
        put(id + pointer, kernel + 0x448);
        put(id + pointer * 2, kernel + 0x890);
        bytes[0x100 + name..0x106 + name].copy_from_slice(b"System");
        bytes
    }

    #[test]
    fn every_version_is_measured_by_itself() {
        // Windows XP, 7, 10 and 11 24H2.
        for (pointer, id, name) in [(4, 0x84, 0x174), (8, 0x180, 0x2E0), (8, 0x440, 0x5A8), (8, 0x1D0, 0x338)] {
            let source = memory_of(vec![(0x5000, record(pointer, id, name))]);
            let at = 0x5100 + name as u64;
            let found = Layout::measure(&source, at, pointer as u64, |t| t == 0x1A_D002);
            let found: Vec<_> = found.into_iter().map(|(start, layout)| (start, layout.id, layout.name)).collect();
            assert_eq!(found, [(0x5100, id as u64, name as u64)]);
            assert!(Layout::measure(&source, at, pointer as u64, |_| false).is_empty());
        }
    }
}
