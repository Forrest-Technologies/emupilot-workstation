//! A Linux describes its own structures, and the first of its tasks leads to all others.

use std::collections::HashMap;

use anyhow::{Context, Result};

use super::super::atlas::Atlas;
use super::super::extract::{Eyes, Source};
use super::super::{Hardware, Space};
use super::{Running, files};
use crate::model::Arch;

pub const NAME: &str = "Linux";
/// The name of the task that every Linux begins with, with the zeros up to its end.
const FIRST: &[u8; 16] = b"swapper/0\0\0\0\0\0\0\0";
const MOST: usize = 1 << 16;

/// Where the parts of a task are that matter here, in bytes.
struct Parts {
    name: u64,
    group: u64,
    next: u64,
    memory: u64,
    table: u64,
    /// Start and end of the arguments, and what the kernel has told the program about itself. Not needed.
    arguments: Option<(u64, u64)>,
    note: Option<u64>,
}

/// The memory of the kernel, and what it says about its tasks. It is read a page at a time, and only once.
struct Tasks<'a> {
    parts: Parts,
    eyes: &'a Eyes<'a>,
    kernel: Source<'a>,
    /// Sees the half that belongs to programs.
    programs: Eyes<'a>,
}

pub fn programs(hardware: &Hardware, _: &Atlas) -> Result<Vec<Running>> {
    let mut found = Vec::new();
    each_task(hardware, |tasks, task| {
        found.extend(tasks.running(task));
        true
    })?;
    Ok(found)
}

/// Pages of a program that are in memory without being a part of its address space yet: virtual and physical address.
/// Linux loads a file in larger pieces than the program needs, and maps a page only when the program touches it.
pub fn unmapped(hardware: &Hardware, table: u64) -> Result<HashMap<u64, u64>> {
    let mut own = None;
    let mut base = *hardware.vm.knowledge.first_page.lock().unwrap();
    each_task(hardware, |tasks, task| {
        let Some((_, other)) = tasks.table_of(task) else { return true };
        let is_it = other & !0x1FFF == table & !0x1FFF;
        // Any program can say where the records are, and one that has just started has hardly anything mapped.
        if (is_it || base.is_none())
            && let Ok(records) = files::records(hardware, &tasks.kernel, task)
        {
            base = records.base(|at| tasks.programs.way_of(other, at)).or(base);
            own = if is_it { Some(records) } else { own.take() };
        }
        base.is_none() || own.is_none()
    })?;
    let own = own.context("The program is gone.")?;
    let base = base.context("Where the records of pages are is not known.")?;
    *hardware.vm.knowledge.first_page.lock().unwrap() = Some(base);
    let eyes = Eyes::new(hardware, Space::Virtual { cpu: 0, table: Some(table) }, 0)?;
    Ok(own.unmapped(base, |at| eyes.way(at).map(|w| w.0)))
}

/// Calls `visit` with every task, for as long as it wants more.
fn each_task(hardware: &Hardware, mut visit: impl FnMut(&Tasks, u64) -> bool) -> Result<()> {
    if hardware.vm.knowledge.member("task_struct", "comm").is_none() {
        hardware.teach_linux()?;
    }
    let of = |structure, member| {
        let at = hardware.vm.knowledge.member(structure, member);
        at.with_context(|| format!("{structure} has no {member}."))
    };
    let parts = Parts {
        name: of("task_struct", "comm")?,
        group: of("task_struct", "tgid")?,
        next: of("task_struct", "tasks")?,
        memory: of("task_struct", "mm")?,
        table: of("mm_struct", "pgd")?,
        arguments: of("mm_struct", "arg_start").ok().zip(of("mm_struct", "arg_end").ok()),
        note: of("mm_struct", "saved_auxv").ok(),
    };
    // Nothing says where the tables of an ARM guest on the real processor are, and while that runs a program, it does
    // not do anything either that would show those of the kernel.
    if hardware.arch == Arch::Aarch64 && hardware.atlas(false)?.scheme(0, u64::MAX).is_err() {
        learn_table(hardware, parts.name, of("task_struct", "group_leader")?)?;
    }
    let mut tables = vec![None];
    if hardware.arch == Arch::X86_64 {
        // While a program runs, most of the kernel can be hidden from it. The tables with all of it come before.
        tables.push(Some(hardware.registers(0)?.get("CR3").unwrap_or(0) & !0x1FFF));
    }
    let all = tables.into_iter().map(|table| Eyes::new(hardware, Space::Virtual { cpu: 0, table }, u64::MAX));
    let all: Vec<_> = all.collect::<Result<_>>()?;
    let (first, eyes) = first(hardware, &parts, &all)?;
    let programs = Eyes::new(hardware, Space::Virtual { cpu: 0, table: Some(0) }, 0)?;
    let tasks = Tasks { parts, eyes, kernel: eyes.source(), programs };
    let mut task = first;
    for _ in 0..MOST {
        // The guest can be changing the list right now. What was read until then is still right.
        let Some(next) = tasks.kernel.number(task + tasks.parts.next, 8) else { break };
        task = next.wrapping_sub(tasks.parts.next);
        if task == first || !visit(&tasks, task) {
            break;
        }
    }
    Ok(())
}

/// The record of the first task says where it is itself, because that task leads its own group.
fn learn_table(hardware: &Hardware, name: u64, leader: u64) -> Result<()> {
    let eyes = super::eyes(hardware, Space::Physical, 0)?;
    let physical = eyes.source();
    let view = hardware.view()?;
    for at in hardware.search(FIRST, 0..u64::MAX, 256)? {
        let Some(place) = at.checked_sub(name) else { continue };
        let Some(address) = physical.number(place + leader, 8).filter(|a| a >> 48 == 0xFFFF) else { continue };
        if address % 0x1000 == place % 0x1000 && hardware.learn_kernel_table(&view, address, place)? {
            return Ok(());
        }
    }
    anyhow::bail!("The page tables of the kernel were not found. The guest may still be starting.")
}

/// The first task, and one of `all` in which the kernel can be read.
fn first<'a>(hardware: &Hardware, parts: &Parts, all: &'a [Eyes<'a>]) -> Result<(u64, &'a Eyes<'a>)> {
    let sources: Vec<_> = all.iter().map(Eyes::source).collect();
    let knowledge = &hardware.vm.knowledge;
    let taught = hardware.atlas(false)?.taught.address("init_task");
    let known = *knowledge.first_task.lock().unwrap();
    for task in [known, taught].into_iter().flatten() {
        let name = task.wrapping_add(parts.name);
        if let Some(i) = sources.iter().position(|s| s.bytes(name, 7).is_some_and(|b| b == b"swapper")) {
            return Ok((task, &all[i]));
        }
    }
    let eyes = super::eyes(hardware, Space::Physical, 0)?;
    let physical = eyes.source();
    for at in hardware.search(FIRST, 0..u64::MAX, 256)? {
        let Some(place) = at.checked_sub(parts.name) else { continue };
        // The one after it knows its address.
        let Some(next) = physical.number(place + parts.next, 8) else { continue };
        for (eyes, kernel) in all.iter().zip(&sources) {
            let Some(back) = kernel.number(next.wrapping_add(8), 8) else { continue };
            let task = back.wrapping_sub(parts.next);
            if eyes.way(task.wrapping_add(parts.name)).is_some_and(|w| w.0 == at) {
                *knowledge.first_task.lock().unwrap() = Some(task);
                // It has started anew since, or is another one.
                *knowledge.first_page.lock().unwrap() = None;
                return Ok((task, eyes));
            }
        }
    }
    anyhow::bail!("The list of tasks was not found. The guest may still be starting.")
}

impl Tasks<'_> {
    /// What the kernel knows about the memory of a task, and its page table. `None` for the threads of the kernel,
    /// which have no memory of their own.
    fn table_of(&self, task: u64) -> Option<(u64, u64)> {
        let memory = self.kernel.number(task + self.parts.memory, 8).filter(|m| *m != 0)?;
        let root = self.kernel.number(memory + self.parts.table, 8)?;
        Some((memory, self.eyes.way(root)?.0))
    }

    fn running(&self, task: u64) -> Option<Running> {
        let (memory, table) = self.table_of(task)?;
        let name = self.kernel.bytes(task + self.parts.name, FIRST.len())?;
        let name = String::from_utf8_lossy(name.split(|b| *b == 0).next().unwrap_or_default()).into_owned();
        let id = self.kernel.number(task + self.parts.group, 4)? as u32;
        let space = Space::Virtual { cpu: 0, table: Some(table) };
        let command = self.arguments(memory, table).unwrap_or_default();
        let (image, entry) = self.image(memory).unzip();
        let name = whole_name(name, &command);
        Some(Running { id: Some(id), record: Some(task), image, entry, command, ..Running::new(name, space) })
    }

    fn arguments(&self, memory: u64, table: u64) -> Option<String> {
        const MOST_LETTERS: u64 = 4096;
        let (first, last) = self.parts.arguments?;
        let start = self.kernel.number(memory + first, 8)?;
        let length = self.kernel.number(memory + last, 8)?.checked_sub(start)?.min(MOST_LETTERS);
        let bytes = self.programs.source_of(table).bytes(start, length as usize)?;
        let words = bytes.split(|b| *b == 0).filter(|w| !w.is_empty()).map(String::from_utf8_lossy);
        Some(words.collect::<Vec<_>>().join(" "))
    }

    /// Its headers are 64 or 52 bytes after its start, and the kernel has told it where they are and where it begins.
    fn image(&self, memory: u64) -> Option<(u64, u64)> {
        const HEADERS: u64 = 3;
        const ENTRY: u64 = 9;
        const MOST_PAIRS: u64 = 24;
        let at = memory + self.parts.note?;
        // Programs of 32 bits get smaller numbers.
        [8, 4].into_iter().find_map(|width| {
            let number = |i: u64| self.kernel.number(at + i * width, width as usize);
            let value = |kind| (0..MOST_PAIRS).find(|i| number(i * 2) == Some(kind)).and_then(|i| number(i * 2 + 1));
            Some((value(HEADERS)? & !0xFFF, value(ENTRY)?))
        })
    }
}

/// A task has room for 15 letters of its name. The first argument can have the rest.
fn whole_name(name: String, command: &str) -> String {
    const KEPT: usize = 15;
    let first = super::file_name(command.split(' ').next().unwrap_or_default());
    if name.len() == KEPT && first.starts_with(&name) { first.to_owned() } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_are_completed_from_the_arguments() {
        let whole = |name: &str, command| whole_name(name.to_owned(), command);
        assert_eq!(whole("NetworkManager-", "/usr/bin/NetworkManager-dispatcher --no"), "NetworkManager-dispatcher");
        assert_eq!(whole("getty", "/sbin/getty 38400 tty1"), "getty");
        assert_eq!(whole("a-worker-of-the", "something else"), "a-worker-of-the");
    }
}
