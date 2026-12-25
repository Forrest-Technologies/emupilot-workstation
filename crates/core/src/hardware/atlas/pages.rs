//! Page tables with everything their entries say. [`super::super::paging`] only finds where an address leads.

use super::bits::{self, Bits};

/// The way from an address to a page, for one address space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scheme {
    /// Physical address of the top table.
    pub root: u64,
    levels: &'static [Level],
    /// Bytes of an entry.
    pub width: u8,
    is_arm: bool,
    /// Entries have the top bits of 52-bit addresses in another place (LPA2).
    is_wide: bool,
    /// How many bits of an address choose an entry in the top table.
    top: u32,
    /// Without it the bit for that means something else.
    pub no_execute: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Level {
    name: &'static str,
    /// The lowest address bit that chooses an entry.
    shift: u32,
    bits: u32,
    /// An entry can map a page of this size by itself.
    maps: bool,
}

const fn level(name: &'static str, shift: u32, bits: u32, maps: bool) -> Level {
    Level { name, shift, bits, maps }
}

static LONG: [Level; 5] = [
    level("pml5", 48, 9, false),
    level("pml4", 39, 9, false),
    level("pdpt", 30, 9, true),
    level("pd", 21, 9, true),
    level("pt", 12, 9, true),
];
static PAE: [Level; 3] = [level("pdpt", 30, 2, false), level("pd", 21, 9, true), level("pt", 12, 9, true)];
static OLD: [Level; 2] = [level("pd", 22, 10, true), level("pt", 12, 10, true)];
static ARM: [Level; 5] = [
    level("level-1", 48, 4, false),
    level("level0", 39, 9, false),
    level("level1", 30, 9, true),
    level("level2", 21, 9, true),
    level("level3", 12, 9, true),
];

/// One entry on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub level: &'static str,
    /// Physical address of the entry.
    pub at: u64,
    pub entry: u64,
    /// It maps a page and does not lead to another table.
    pub is_page: bool,
    /// Bytes that this entry decides about.
    pub covers: u64,
}

/// What can be done with memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rights {
    pub write: bool,
    /// Whether programs have access, and not only the kernel.
    pub user: bool,
    /// Whether whoever has access can run code there.
    pub run: bool,
}

impl Rights {
    pub fn text(self) -> String {
        let who = if self.user { "programs" } else { "kernel only" };
        let write = if self.write { "read, write" } else { "read" };
        format!("{write}{}, {who}", if self.run { ", execute" } else { "" })
    }
}

/// Neighboring addresses with the same rights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    pub start: u64,
    pub last: u64,
    pub rights: Rights,
}

/// `2 MB`, for sizes that are powers of two or sums of pages.
pub fn size(bytes: u64) -> String {
    match bytes {
        _ if bytes >= 1 << 40 && bytes.is_multiple_of(1 << 40) => format!("{} TB", bytes >> 40),
        _ if bytes >= 1 << 30 && bytes.is_multiple_of(1 << 30) => format!("{} GB", bytes >> 30),
        _ if bytes >= 1 << 20 && bytes.is_multiple_of(1 << 20) => format!("{} MB", bytes >> 20),
        _ if bytes >= 1 << 10 && bytes.is_multiple_of(1 << 10) => format!("{} KB", bytes >> 10),
        1 => "1 byte".into(),
        _ => format!("{bytes} bytes"),
    }
}

impl Scheme {
    /// In a few words.
    pub fn text(&self) -> String {
        format!("{} levels of page tables from {:#x}", self.levels.len(), self.root)
    }

    /// `None` while paging is off.
    pub fn of_pc(cr0: u64, cr3: u64, cr4: u64, efer: u64) -> Option<Self> {
        let no_execute = efer & 1 << 11 != 0;
        let scheme = |levels: &'static [Level], width, root| {
            Some(Self { root, levels, width, is_arm: false, is_wide: false, top: levels[0].bits, no_execute })
        };
        match () {
            _ if cr0 & 1 << 31 == 0 => None,
            _ if efer & 1 << 10 != 0 => {
                let levels = if cr4 & 1 << 12 != 0 { &LONG[..] } else { &LONG[1..] };
                scheme(levels, 8, cr3 & 0x000F_FFFF_FFFF_F000)
            }
            _ if cr4 & 1 << 5 != 0 => scheme(&PAE, 8, cr3 & 0xFFFF_FFE0),
            _ => scheme(&OLD, 4, cr3 & 0xFFFF_F000),
        }
    }

    /// For pages of 4 KB. `bits` is how many of an address are translated, and `is_wide` is TCR.DS.
    pub fn of_arm(base: u64, bits: u32, is_wide: bool) -> Self {
        // Fewer bits skip the first levels, and make the first table smaller.
        let levels = &ARM[ARM.iter().take(4).filter(|l| l.shift >= bits).count()..];
        let top = levels[0].bits.min(bits - levels[0].shift);
        let root = match is_wide {
            true => base & 0x0000_FFFF_FFFF_FFC0 | (base >> 2 & 15) << 48,
            false => base & 0x0000_FFFF_FFFF_FFFE,
        };
        Self { root, levels, width: 8, is_arm: true, is_wide, top, no_execute: true }
    }

    fn index_bits(&self, index: usize) -> u32 {
        if index == 0 { self.top } else { self.levels[index].bits }
    }

    fn is_valid(entry: u64) -> bool {
        entry & 1 == 1
    }

    fn is_page(&self, index: usize, entry: u64) -> bool {
        let last = index + 1 == self.levels.len();
        last || self.levels[index].maps && if self.is_arm { entry & 2 == 0 } else { entry & 0x80 != 0 }
    }

    fn next(&self, entry: u64) -> u64 {
        if self.is_wide {
            return entry & 0x0003_FFFF_FFFF_F000 | (entry >> 8 & 3) << 50;
        }
        entry
            & match (self.is_arm, self.width) {
                (true, _) => 0x0000_FFFF_FFFF_F000,
                (_, 8) => 0x000F_FFFF_FFFF_F000,
                _ => 0xFFFF_F000,
            }
    }

    /// Follows an address as far as it goes. The last step is the page, or the entry where nothing is mapped.
    pub fn walk(&self, address: u64, read: impl Fn(u64) -> Option<u64>) -> Vec<Step> {
        let mut table = self.root;
        let mut steps = Vec::new();
        for (index, level) in self.levels.iter().enumerate() {
            let at = table + (address >> level.shift & ((1 << self.index_bits(index)) - 1)) * self.width as u64;
            let Some(entry) = read(at) else { break };
            let is_page = Self::is_valid(entry) && self.is_page(index, entry);
            steps.push(Step { level: level.name, at, entry, is_page, covers: 1 << level.shift });
            if is_page || !Self::is_valid(entry) {
                break;
            }
            table = self.next(entry);
        }
        steps
    }

    /// Where the last step leads.
    pub fn target(&self, step: &Step, address: u64) -> Option<u64> {
        let frame = self.next(step.entry) & !(step.covers - 1);
        step.is_page.then_some(frame + (address & (step.covers - 1)))
    }

    /// The same for another address space, whose top table is `root`.
    pub fn with_root(self, root: u64) -> Self {
        let bytes = (self.width as u64) << self.top;
        Self { root: root & 0x000F_FFFF_FFFF_FFFF & !(bytes - 1), ..self }
    }

    /// Whether addresses have more than 32 bits.
    pub fn is_long(&self) -> bool {
        self.levels.len() > 3 || self.is_arm
    }

    /// Whether a page was written to since it was mapped. For ARM, where
    /// that is up to the system, the answer is whether it could have been.
    pub fn was_written(&self, step: &Step) -> bool {
        let bit =
            if self.is_arm { step.entry & 1 << 7 == 0 || step.entry & 1 << 55 != 0 } else { step.entry & 0x40 != 0 };
        step.is_page && bit
    }

    /// What all entries on the way allow together.
    pub fn rights(&self, steps: &[Step]) -> Rights {
        let start = Rights { write: true, user: true, run: true };
        steps.iter().fold(start, |sum, s| self.narrowed(sum, s.entry, s.is_page, s.covers))
    }

    fn narrowed(&self, so_far: Rights, entry: u64, is_page: bool, covers: u64) -> Rights {
        // The first of three levels says nothing about rights.
        if self.levels.len() == 3 && !self.is_arm && covers == 1 << 30 {
            return so_far;
        }
        let bit = |n: u32| entry >> n & 1 == 1;
        let (write, user, run) = match (self.is_arm, is_page) {
            (true, true) => (!bit(7), bit(6), if bit(6) { !bit(54) } else { !bit(53) }),
            (true, false) => (!bit(62), !bit(61), !bit(59)),
            _ => (bit(1), bit(2), !(self.no_execute && self.width == 8 && bit(63))),
        };
        Rights { write: so_far.write && write, user: so_far.user && user, run: so_far.run && run }
    }

    /// Fills in the upper bits of an address, which all have to be the same.
    fn whole(&self, address: u64, upper: bool) -> u64 {
        let bits = self.levels[0].shift + self.top;
        let sign = if self.is_arm { upper } else { bits >= 48 && address >> (bits - 1) & 1 == 1 };
        if sign && bits < 64 { address | u64::MAX << bits } else { address }
    }

    /// What is mapped, in order. `upper` is for the kernel's half of an ARM processor. Tables narrow the rights of
    /// what is below them, so `wanted` has to be false for all rights within those it is false for. Stops after so
    /// many ranges or tables, and says whether it did.
    pub fn ranges(
        &self,
        upper: bool,
        most: usize,
        wanted: fn(Rights) -> bool,
        read: impl Fn(u64) -> Option<u64>,
    ) -> (Vec<Range>, bool) {
        let mut survey = Survey { scheme: self, upper, most, wanted, tables: 0, found: Vec::new(), read };
        let done = survey.table(0, self.root, 0, Rights { write: true, user: true, run: true });
        (survey.found, !done)
    }

    /// What the bits of an entry mean.
    pub fn bits(&self, step: &Step) -> &'static [Bits] {
        match (self.is_arm, self.width, step.is_page, step.covers) {
            (true, _, false, _) if self.is_wide => &bits::ARM_TABLE_WIDE,
            (true, _, true, 0x1000) if self.is_wide => &bits::ARM_PAGE_WIDE,
            (true, _, true, 0x20_0000) if self.is_wide => &bits::ARM_BLOCK_2M_WIDE,
            (true, ..) if self.is_wide => &bits::ARM_BLOCK_1G_WIDE,
            (true, _, false, _) => &bits::ARM_TABLE,
            (true, _, true, 0x1000) => &bits::ARM_PAGE,
            (true, _, true, 0x20_0000) => &bits::ARM_BLOCK_2M,
            (true, ..) => &bits::ARM_BLOCK_1G,
            // An empty entry in the last table is going to be a page.
            (_, 8, false, 0x1000) => &bits::X86_PAGE,
            (_, 8, false, _) => &bits::X86_TABLE,
            (_, 8, true, 0x1000) => &bits::X86_PAGE,
            (_, 8, true, 0x20_0000) => &bits::X86_PAGE_2M,
            (_, 8, true, _) => &bits::X86_PAGE_1G,
            (_, _, false, 0x1000) | (_, _, true, 0x1000) => &bits::X86_PAGE_32,
            (_, _, false, _) => &bits::X86_TABLE_32,
            _ => &bits::X86_PAGE_4M,
        }
    }
}

/// Tables looked at before a survey gives up. A machine with that many has a loop in them.
const MOST_TABLES: usize = 100_000;

struct Survey<'a, F> {
    scheme: &'a Scheme,
    upper: bool,
    most: usize,
    wanted: fn(Rights) -> bool,
    tables: usize,
    found: Vec<Range>,
    read: F,
}

impl<F: Fn(u64) -> Option<u64>> Survey<'_, F> {
    /// Whether it got to the end.
    fn table(&mut self, index: usize, table: u64, base: u64, so_far: Rights) -> bool {
        self.tables += 1;
        if self.tables > MOST_TABLES {
            return false;
        }
        let level = &self.scheme.levels[index];
        for number in 0..1u64 << self.scheme.index_bits(index) {
            let Some(entry) = (self.read)(table + number * self.scheme.width as u64) else { continue };
            if !Scheme::is_valid(entry) {
                continue;
            }
            let address = base + (number << level.shift);
            let is_page = self.scheme.is_page(index, entry);
            let rights = self.scheme.narrowed(so_far, entry, is_page, 1 << level.shift);
            if !(self.wanted)(rights) {
                continue;
            }
            if !is_page {
                if !self.table(index + 1, self.scheme.next(entry), address, rights) {
                    return false;
                }
                continue;
            }
            let start = self.scheme.whole(address, self.upper);
            let last = start + ((1 << level.shift) - 1);
            let is_full = self.found.len() == self.most;
            match self.found.last_mut() {
                Some(r) if r.rights == rights && r.last.wrapping_add(1) == start => r.last = last,
                _ if is_full => return false,
                _ => self.found.push(Range { start, last, rights }),
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const LONG_MODE: (u64, u64, u64) = (1 << 31 | 1, 1 << 5, 0xD00);

    #[test]
    fn a_walk_remembers_every_entry() {
        let (cr0, cr4, efer) = LONG_MODE;
        let scheme = Scheme::of_pc(cr0, 0x1018, cr4, efer).unwrap();
        let address = 0xFFFF_8000_0020_3456;
        let memory: HashMap<u64, u64> = [
            (0x1000 + 256 * 8, 0x2003),
            (0x2000, 0x3003),
            (0x3000 + 8, 0x4003),
            (0x4000 + 3 * 8, 0x8000_0000_0009_0001),
        ]
        .into();
        let read = |at| Some(memory.get(&at).copied().unwrap_or(0));
        let steps = scheme.walk(address, read);
        assert_eq!(steps.iter().map(|s| s.level).collect::<Vec<_>>(), ["pml4", "pdpt", "pd", "pt"]);
        assert_eq!(scheme.target(&steps[3], address), Some(0x9_0456));
        assert_eq!(scheme.rights(&steps), Rights { write: false, user: false, run: false });
        // One that ends early says where.
        let steps = scheme.walk(address + 0x20_0000, read);
        assert_eq!((steps.len(), steps[2].entry, steps[2].at), (3, 0, 0x3010));
        assert_eq!(scheme.target(&steps[2], address), None);
        let (ranges, cut) = scheme.ranges(false, 10, |_| true, read);
        assert_eq!(
            (ranges.len(), cut, ranges[0].start, ranges[0].last),
            (1, false, 0xFFFF_8000_0020_3000, 0xFFFF_8000_0020_3FFF)
        );
    }

    #[test]
    fn neighbors_with_the_same_rights_are_one_range() {
        // 32-bit paging: the first 4 MB as pages of which the third is writable, and 4 MB in one.
        let scheme = Scheme::of_pc(1 << 31 | 1, 0x1000, 1 << 4, 0).unwrap();
        let read = |at: u64| {
            Some(match at {
                0x1000 => 0x2007,
                0x1004 => 0x40_0083,
                0x2000..0x2010 => 0x5000 + (at - 0x2000) / 4 * 0x1000 + if at == 0x2008 { 7 } else { 5 },
                _ => 0,
            })
        };
        let (ranges, _) = scheme.ranges(false, 10, |_| true, read);
        let found: Vec<_> = ranges.iter().map(|r| (r.start, r.last, r.rights.write, r.rights.user)).collect();
        assert_eq!(
            found,
            [
                (0, 0x1FFF, false, true),
                (0x2000, 0x2FFF, true, true),
                (0x3000, 0x3FFF, false, true),
                (0x40_0000, 0x7F_FFFF, true, false)
            ]
        );
        assert!(scheme.ranges(false, 2, |_| true, read).1, "more than was asked for");
        assert!(ranges[0].rights.text().contains("execute"), "there is no bit against it");
        assert_eq!(Scheme::of_pc(1, 0x1000, 0, 0), None);
    }

    #[test]
    fn tables_that_contain_themselves_end() {
        let (cr0, cr4, efer) = LONG_MODE;
        let scheme = Scheme::of_pc(cr0, 0x1000, cr4, efer).unwrap();
        // The last entry of the top table is the table itself, as small systems do it.
        let read = |at: u64| Some(if at == 0x1FF8 { 0x1003 } else { 0 });
        let (ranges, cut) = scheme.ranges(false, 10, |_| true, read);
        assert_eq!((ranges.len(), ranges[0].last, cut), (1, u64::MAX, false));
    }

    #[test]
    fn arm_skips_levels_that_addresses_do_not_need() {
        let scheme = Scheme::of_arm(0x4000_0001, 39, false);
        let read = |at: u64| Some(if at == 0x4000_0000 { 0x0060_0000_8000_0705 } else { 0 });
        let steps = scheme.walk(0xFFFF_FF80_1234_5678, read);
        assert_eq!((steps.len(), steps[0].level, steps[0].is_page), (1, "level1", true));
        assert_eq!(scheme.target(&steps[0], 0x1234_5678), Some(0x9234_5678));
        assert_eq!(scheme.rights(&steps), Rights { write: true, user: false, run: false });
        let (ranges, _) = scheme.ranges(true, 10, |_| true, read);
        assert_eq!(ranges[0].start, 0xFFFF_FF80_0000_0000);
        assert_eq!(Scheme::of_arm(0, 48, false).levels.len(), 4);
    }

    #[test]
    fn arm_addresses_can_have_52_bits() {
        // A top table of 16 entries, which does not begin where a page does.
        let scheme = Scheme::of_arm(0x4000_0040, 52, true);
        assert_eq!((scheme.levels.len(), scheme.top, scheme.root), (5, 4, 0x4000_0040));
        let read = |at: u64| match at {
            0x4000_0058 => Some(0x5000_0003),
            0x5000_0000 => Some(0x6000_0003),
            // 1 GB far up in physical memory, whose last two bits are in another place.
            0x6000_0000 => Some(0x0001_0000_4000_0000 | 0x401 | 2 << 8),
            _ => Some(0),
        };
        let address = 0x0003_0000_1234_5678;
        let steps = scheme.walk(address, read);
        assert_eq!((steps.len(), steps[2].level), (3, "level1"));
        assert_eq!(scheme.target(&steps[2], address), Some(0x0009_0000_5234_5678));
        let frame = scheme.bits(&steps[2]).iter().find(|b| b.name == "frame").unwrap();
        assert_eq!(bits::extract(&frame.pieces, steps[2].entry as u128), 0x0009_0000_4000_0000);
        assert_eq!(scheme.ranges(false, 10, |_| true, read).0[0].start, 0x0003_0000_0000_0000);
    }
}
