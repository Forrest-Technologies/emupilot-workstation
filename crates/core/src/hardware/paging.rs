//! Page tables: from the addresses programs use to places in the machine's memory.

/// Four levels of 512 entries for pages of 4 KB. Both architectures share this shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Arm,
    X86,
}

pub const PAGE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    pub physical: u64,
    /// Bytes from there to the end of the page.
    pub left: u64,
}

fn index(address: u64, level: u32) -> u64 {
    address >> (39 - 9 * level) & 511
}

/// Follows the tables that start at `table`. `read` gets one entry of 8 bytes.
pub fn walk(format: Format, table: u64, address: u64, read: impl Fn(u64) -> Option<u64>) -> Option<Mapping> {
    let mut table = table & 0x000F_FFFF_FFFF_F000;
    for level in 0..4 {
        let entry = read(table + index(address, level) * 8)?;
        if entry & 1 == 0 {
            return None;
        }
        let next = entry
            & match format {
                Format::Arm => 0x0000_FFFF_FFFF_F000,
                Format::X86 => 0x000F_FFFF_FFFF_F000,
            };
        let large = match format {
            Format::Arm => entry & 2 == 0,
            Format::X86 => entry & 0x80 != 0,
        };
        let size = PAGE << (9 * (3 - level));
        match (level, large, format) {
            // Neither has such entries at the top, and the last level of ARM marks pages like tables.
            (0, true, _) | (3, true, Format::Arm) => return None,
            (3, ..) | (1 | 2, true, _) => {
                let inside = address & (size - 1);
                return Some(Mapping { physical: (next & !(size - 1)) + inside, left: size - inside });
            }
            _ => table = next,
        }
    }
    None
}

/// Whether a page can be the top table of an address space that contains `address`.
pub fn may_be_top(format: Format, page: &[u8], address: u64, is_memory: impl Fn(u64) -> bool) -> bool {
    let at = index(address, 0) as usize * 8;
    let entry = u64::from_le_bytes(page[at..at + 8].try_into().unwrap());
    let table = match format {
        Format::Arm => entry & 3 == 3,
        Format::X86 => entry & 0x81 == 1,
    };
    table && is_memory(entry & 0x0000_FFFF_FFFF_F000)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn follows_tables_to_pages_of_every_size() {
        let address = 0xFFFF_8001_2345_6789;
        let mut memory = HashMap::new();
        let mut put = |table: u64, level, entry: u64| memory.insert(table + index(address, level) * 8, entry);
        put(0x1000, 0, 0x2003);
        put(0x2000, 1, 0x3003);
        put(0x3000, 2, 0x4003);
        put(0x4000, 3, 0x0060_0000_0009_0703);
        // The same with a large page.
        put(0xA000, 0, 0xB003);
        put(0xB000, 1, 0xC003);
        put(0xC000, 2, 0x4000_0701);
        let read = |at| memory.get(&at).copied();

        let small = walk(Format::Arm, 0x1000, address, read).unwrap();
        assert_eq!(small, Mapping { physical: 0x9_0789, left: 0x877 });
        let large = walk(Format::Arm, 0xA000, address, read).unwrap();
        assert_eq!(large, Mapping { physical: 0x4005_6789, left: 0x20_0000 - 0x5_6789 });
        assert_eq!(walk(Format::Arm, 0x1000, address ^ 1 << 30, read), None);
    }

    #[test]
    fn follows_the_tables_of_a_pc() {
        let address = 0x0000_7FF6_1234_5678;
        let mut memory = HashMap::new();
        let mut put = |table: u64, level, entry: u64| memory.insert(table + index(address, level) * 8, entry);
        put(0x1000, 0, 0x2067);
        put(0x2000, 1, 0x3067);
        put(0x3000, 2, 0x8000_0000_1220_00E3);
        let found = walk(Format::X86, 0x1000, address, |at| memory.get(&at).copied()).unwrap();
        assert_eq!(found.physical, 0x1220_0000 + (address & 0x1F_FFFF));
    }

    #[test]
    fn recognizes_top_tables() {
        let address = 0xFFFF_8000_0000_0000;
        let mut page = vec![0; 4096];
        page[256 * 8..256 * 8 + 8].copy_from_slice(&0x4000_2003u64.to_le_bytes());
        let ram = |at: u64| at >= 0x4000_0000;
        assert!(may_be_top(Format::Arm, &page, address, ram));
        assert!(!may_be_top(Format::Arm, &page, 0x40_0000, ram));
        assert!(!may_be_top(Format::Arm, &page, address, |_| false));
    }
}
