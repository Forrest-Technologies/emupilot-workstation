//! What Linux knows about the files that a program has mapped, for the pages that it has not touched yet.

use std::collections::HashMap;

use anyhow::{Context, Result};

use super::super::Hardware;
use super::super::extract::Source;
use super::super::paging::PAGE;

/// The most pages to look for. Programs with more than a gigabyte of files are left at that.
const MOST_PAGES: u64 = 1 << 18;
const MOST_AREAS: usize = 1 << 16;
/// How deep a tree is at most.
const DEEPEST: usize = 12;

/// A range of addresses of a program that shows a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    start: u64,
    last: u64,
    /// Which page of the file comes first.
    offset: u64,
    /// The first entry of the tree with the pages of the file.
    tree: u64,
}

/// Which record the kernel has for each page of the files that a program has mapped, by address.
pub fn records(hardware: &Hardware, kernel: &Source, task: u64) -> Result<Records> {
    let of = |structure, member| {
        let at = hardware.vm.knowledge.member(structure, member);
        at.with_context(|| format!("{structure} has no {member}."))
    };
    let number = |at: u64| kernel.number(at, 8);
    let memory = number(task + of("task_struct", "mm")?).context("The task is gone.")?;
    // Up to version 6.0, they were a list.
    let addresses = match of("mm_struct", "mm_mt") {
        Ok(tree) => ranges(kernel, number(memory + tree + of("maple_tree", "ma_root")?).unwrap_or(0)),
        Err(_) => {
            let next = of("vm_area_struct", "vm_next")?;
            let first = number(memory + of("mm_struct", "mmap")?);
            std::iter::successors(first, |at| number(at + next)).take_while(|at| *at != 0).take(MOST_AREAS).collect()
        }
    };
    let (start, end) = (of("vm_area_struct", "vm_start")?, of("vm_area_struct", "vm_end")?);
    let (offset, file) = (of("vm_area_struct", "vm_pgoff")?, of("vm_area_struct", "vm_file")?);
    let (mapping, pages) = (of("file", "f_mapping")?, of("address_space", "i_pages")? + of("xarray", "xa_head")?);
    let areas = addresses.into_iter().filter_map(|at| {
        let file = number(at + file).filter(|f| *f != 0)?;
        let tree = number(number(file + mapping)? + pages)?;
        let (start, last) = (number(at + start)?, number(at + end)?.checked_sub(1)?);
        (start < last).then_some(Area { start, last, offset: number(at + offset)?, tree })
    });
    let nodes = Nodes { kernel, shift: of("xa_node", "shift")?, slots: of("xa_node", "slots")? };
    let size = hardware.vm.knowledge.size("page").filter(|s| *s > 0).context("The size of a page is not known.")?;
    let mut all = Vec::new();
    let mut left = MOST_PAGES;
    for area in areas {
        for at in (area.start..area.last).step_by(PAGE as usize) {
            let index = area.offset + (at - area.start) / PAGE;
            all.extend(nodes.page(area.tree, index, size).map(|record| (at, record)));
            left -= 1;
            if left == 0 {
                break;
            }
        }
        if left == 0 {
            break;
        }
    }
    Ok(Records { all, size })
}

pub struct Records {
    all: Vec<(u64, u64)>,
    /// How long each is.
    size: u64,
}

impl Records {
    /// Where the record of the first page of the machine would be. Pages that are mapped already tell. `mapped` says
    /// where an address is.
    pub fn base(&self, mapped: impl Fn(u64) -> Option<u64>) -> Option<u64> {
        /// Pages that the program has changed are its own, and have nothing to do with the file.
        const ENOUGH: usize = 4;
        let mut votes: HashMap<u64, usize> = HashMap::new();
        for (at, record) in &self.all {
            let Some(place) = mapped(*at) else { continue };
            *votes.entry(record.wrapping_sub(place / PAGE * self.size)).or_default() += 1;
        }
        votes.into_iter().max_by_key(|v| v.1).filter(|v| v.1 >= ENOUGH).map(|v| v.0)
    }

    /// Where the pages are that are not mapped yet.
    pub fn unmapped(&self, base: u64, mapped: impl Fn(u64) -> Option<u64>) -> HashMap<u64, u64> {
        let missing = self.all.iter().filter(|(at, _)| mapped(*at).is_none());
        let places = missing.filter_map(|(at, record)| {
            let distance = record.checked_sub(base)?;
            (distance % self.size == 0).then_some((*at, distance / self.size * PAGE))
        });
        places.collect()
    }
}

/// What is stored in a tree of ranges (a "maple tree"), in order.
fn ranges(kernel: &Source, root: u64) -> Vec<u64> {
    let mut found = Vec::new();
    if is_node(root) {
        visit(kernel, root, 0, &mut found);
    } else if root != 0 {
        found.push(root);
    }
    found
}

fn visit(kernel: &Source, node: u64, depth: usize, found: &mut Vec<u64>) {
    /// Kinds of nodes, and where their entries are: how many bytes from the start, and how many.
    const LEAF: u64 = 1;
    const KINDS: [(u64, u64, u64); 3] = [(LEAF, 128, 16), (2, 128, 16), (3, 80, 10)];
    let (at, kind) = (node & !0xFF, node >> 3 & 15);
    let Some((_, first, count)) = KINDS.into_iter().find(|k| k.0 == kind).filter(|_| depth < DEEPEST) else { return };
    for i in 0..count {
        // After the last entry comes what the kernel has to remember about the node. The border before it is the end.
        let entry = kernel.number(at + first + i * 8, 8).unwrap_or(0);
        let is_last =
            i + 1 == count || kernel.number(at + 8 + i * 8, 8).is_none_or(|border| border == 0 || border == u64::MAX);
        if entry != 0 && found.len() < MOST_AREAS {
            match kind {
                LEAF if entry & 3 == 0 => found.push(entry),
                LEAF => {}
                _ => visit(kernel, entry, depth + 1, found),
            }
        }
        if is_last {
            break;
        }
    }
}

/// Entries that lead to more entries, and not to what is stored.
fn is_node(entry: u64) -> bool {
    entry & 3 == 2 && entry > 4096
}

/// The tree with the pages of a file (an "xarray").
struct Nodes<'a, 's> {
    kernel: &'s Source<'a>,
    shift: u64,
    slots: u64,
}

impl Nodes<'_, '_> {
    /// The record of a page, if it is in memory. `size` is how long such a record is.
    fn page(&self, tree: u64, index: u64, size: u64) -> Option<u64> {
        if !is_node(tree) && index > 0 {
            return None;
        }
        let (mut entry, mut first) = (tree, 0);
        for _ in 0..DEEPEST {
            if !is_node(entry) {
                break;
            }
            let node = entry - 2;
            let shift = self.kernel.number(node + self.shift, 1).filter(|s| *s < 64)?;
            let mut slot = index >> shift & 63;
            if entry == tree && index >> shift > 63 {
                return None;
            }
            entry = self.kernel.number(node + self.slots + slot * 8, 8)?;
            if entry & 3 == 2 && entry < 256 {
                // Pages that belong together have one record, which is in the slot of the first one.
                slot = entry >> 2;
                entry = self.kernel.number(node + self.slots + slot * 8, 8)?;
            }
            first += slot << shift;
        }
        // Odd ones say that the page was in memory once.
        (entry != 0 && entry & 3 == 0).then(|| entry + (index - first) * size)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::extract::memory_of;
    use super::*;

    const KERNEL: u64 = 0xFFFF_8880_0000_0000;

    fn page(numbers: &[(u64, u64)]) -> Vec<u8> {
        let mut bytes = vec![0; PAGE as usize];
        for (at, number) in numbers {
            bytes[*at as usize..*at as usize + 8].copy_from_slice(&number.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn the_areas_of_a_program_are_the_leaves_of_a_tree() {
        let leaf = |at: u64| (KERNEL + at) | 1 << 3 | 4;
        let content = page(&[
            // The top has two leaves, and their border.
            (80, leaf(0x100)),
            (8, 0x4F_FFFF),
            (88, leaf(0x200)),
            // The first leaf: nothing, an area, nothing up to the end.
            (0x108, 0x3F_FFFF),
            (0x100 + 136, KERNEL + 0x5000),
            (0x110, 0x40_FFFF),
            (0x118, u64::MAX),
            // The second one has a single area. Behind the border of the last one is something else.
            (0x200 + 128, KERNEL + 0x6000),
            (0x208, u64::MAX),
            (0x200 + 136, 0x1234),
        ]);
        let source = memory_of(vec![(KERNEL, content)]);
        assert_eq!(ranges(&source, KERNEL | 3 << 3 | 2), [KERNEL + 0x5000, KERNEL + 0x6000]);
        assert_eq!(ranges(&source, KERNEL + 0x7000), [KERNEL + 0x7000], "a single one needs no tree");
        assert!(ranges(&source, 0).is_empty());
    }

    #[test]
    fn mapped_pages_say_where_the_others_are() {
        let base = 0xFFFF_EA00_0000_0000;
        let record = |place: u64| base + place / PAGE * 64;
        let all = (1..=6).map(|i| (i * PAGE, record(0x10_0000 + i * PAGE))).collect();
        let records = Records { all, size: 64 };
        // The program has changed the second page, and got a copy. It has never touched the sixth.
        let mapped = |at: u64| match at / PAGE {
            2 => Some(0x50_0000),
            6 => None,
            i => Some(0x10_0000 + i * PAGE),
        };
        assert_eq!(records.base(mapped), Some(base));
        assert_eq!(records.unmapped(base, mapped), HashMap::from([(6 * PAGE, 0x10_6000)]));
        assert_eq!(records.base(|_| None), None);
    }

    #[test]
    fn a_page_of_a_file_is_found_by_its_number() {
        let (top, low) = (KERNEL + 0x100, KERNEL + 0x400);
        let record = 0xFFFF_EA00_0000_1000;
        let content = page(&[
            (0x100, 6),
            (0x108 + 8, low + 2),
            (0x400, 0),
            (0x408 + 4 * 8, record),
            // The next three pages belong to the same record.
            (0x408 + 5 * 8, 4 << 2 | 2),
            (0x408 + 9 * 8, 0x55),
        ]);
        let source = memory_of(vec![(KERNEL, content)]);
        let nodes = Nodes { kernel: &source, shift: 0, slots: 8 };
        assert_eq!(nodes.page(top + 2, 64 + 4, 64), Some(record));
        assert_eq!(nodes.page(top + 2, 64 + 5, 64), Some(record + 64));
        assert_eq!(nodes.page(top + 2, 64 + 9, 64), None, "it is not in memory any more");
        assert_eq!(nodes.page(top + 2, 4096, 64), None, "the file is not that long");
        assert_eq!(nodes.page(record, 0, 64), Some(record), "a file of one page has no tree");
        assert_eq!(nodes.page(record, 1, 64), None);
    }
}
