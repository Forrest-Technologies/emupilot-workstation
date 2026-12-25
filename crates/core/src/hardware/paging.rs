//! Page tables of ARM processors, for finding the one in use when the hypervisor does not say which it is. They have
//! four levels of 512 entries for pages of 4 KB. All others are followed by [`super::atlas::Scheme`].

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
pub fn walk(table: u64, address: u64, read: impl Fn(u64) -> Option<u64>) -> Option<Mapping> {
    let mut table = table & 0x000F_FFFF_FFFF_F000;
    for level in 0..4 {
        let entry = read(table + index(address, level) * 8)?;
        if entry & 1 == 0 {
            return None;
        }
        let next = entry & 0x0000_FFFF_FFFF_F000;
        let large = entry & 2 == 0;
        let size = PAGE << (9 * (3 - level));
        match (level, large) {
            // There are no such entries at the top, and the last level marks pages like tables.
            (0 | 3, true) => return None,
            (3, _) | (_, true) => {
                let inside = address & (size - 1);
                return Some(Mapping { physical: (next & !(size - 1)) + inside, left: size - inside });
            }
            _ => table = next,
        }
    }
    None
}

/// Whether a page can be the top table of an address space that contains `address`.
pub fn may_be_top(page: &[u8], address: u64, is_memory: impl Fn(u64) -> bool) -> bool {
    let at = index(address, 0) as usize * 8;
    let entry = u64::from_le_bytes(page[at..at + 8].try_into().unwrap());
    entry & 3 == 3 && is_memory(entry & 0x0000_FFFF_FFFF_F000)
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

        let small = walk(0x1000, address, read).unwrap();
        assert_eq!(small, Mapping { physical: 0x9_0789, left: 0x877 });
        let large = walk(0xA000, address, read).unwrap();
        assert_eq!(large, Mapping { physical: 0x4005_6789, left: 0x20_0000 - 0x5_6789 });
        assert_eq!(walk(0x1000, address ^ 1 << 30, read), None);
    }

    #[test]
    fn recognizes_top_tables() {
        let address = 0xFFFF_8000_0000_0000;
        let mut page = vec![0; 4096];
        page[256 * 8..256 * 8 + 8].copy_from_slice(&0x4000_2003u64.to_le_bytes());
        let ram = |at: u64| at >= 0x4000_0000;
        assert!(may_be_top(&page, address, ram));
        assert!(!may_be_top(&page, 0x40_0000, ram));
        assert!(!may_be_top(&page, address, |_| false));
    }
}
