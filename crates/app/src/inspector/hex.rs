//! Bytes at an address, what has changed about them, and what the user is about to write.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const ROW: usize = 16;
/// How long a byte stands out after it has changed.
pub const GLOW: Duration = Duration::from_millis(2500);

/// Edits wait here until they are written together, so that a guest never sees half of them.
#[derive(Default)]
pub struct Hex {
    pub base: u64,
    pub bytes: Vec<u8>,
    changed: Vec<Option<Instant>>,
    pub cursor: u64,
    /// Where a selection that ends at the cursor began. It can reach beyond the bytes on display.
    anchor: Option<u64>,
    /// The first digit of the byte at the cursor is in place.
    halfway: bool,
    pub staged: BTreeMap<u64, u8>,
}

impl Hex {
    /// Takes in what was read. Bytes that were seen before and are different now start to glow.
    pub fn show(&mut self, base: u64, bytes: Vec<u8>, now: Instant) {
        // Live refresh usually covers exactly the same addresses. Preserve old
        // highlights and only touch timestamps for bytes that actually changed.
        if base == self.base && bytes.len() == self.bytes.len() {
            if self.bytes != bytes {
                for (index, (old, new)) in self.bytes.iter().zip(&bytes).enumerate() {
                    if old != new {
                        self.changed[index] = Some(now);
                    }
                }
                self.bytes = bytes;
            }
            return;
        }
        let known = |i: usize| {
            let at = (base + i as u64).checked_sub(self.base)? as usize;
            Some((*self.bytes.get(at)?, self.changed[at]))
        };
        let changed = (0..bytes.len()).map(|i| match known(i) {
            Some((old, _)) if old != bytes[i] => Some(now),
            Some((_, since)) => since,
            None => None,
        });
        self.changed = changed.collect();
        self.base = base;
        self.bytes = bytes;
    }

    pub fn select(&mut self, address: u64) {
        self.cursor = address;
        self.anchor = None;
        self.halfway = false;
    }

    /// Moves the cursor and selects everything up to there from where it was, or from where that began.
    pub fn extend(&mut self, address: u64) {
        self.anchor.get_or_insert(self.cursor);
        self.cursor = address;
        self.halfway = false;
    }

    pub fn go(&mut self, address: u64, extend: bool) {
        if extend { self.extend(address) } else { self.select(address) }
    }

    pub fn mark(&mut self, first: u64, last: u64) {
        self.select(first);
        self.extend(last);
    }

    /// The first and the last address of what is selected, if that is more than the byte at the cursor.
    pub fn selection(&self) -> Option<(u64, u64)> {
        let anchor = self.anchor.filter(|a| *a != self.cursor)?;
        Some((anchor.min(self.cursor), anchor.max(self.cursor)))
    }

    pub fn clear(&mut self) {
        self.bytes.clear();
        self.changed.clear();
        self.anchor = None;
        self.discard();
    }

    /// From 1 for a byte that has just changed down to 0.
    pub fn glow(&self, index: usize, now: Instant) -> f32 {
        let since = self.changed.get(index).copied().flatten();
        since.map_or(0.0, |t| 1.0 - (now.saturating_duration_since(t).as_secs_f32() / GLOW.as_secs_f32()).min(1.0))
    }

    pub fn is_glowing(&self, now: Instant) -> bool {
        self.changed.iter().flatten().any(|t| now.saturating_duration_since(*t) < GLOW)
    }

    /// The byte as it will be once the edits are written.
    pub fn byte(&self, address: u64) -> Option<u8> {
        let index = usize::try_from(address.checked_sub(self.base)?).ok()?;
        self.staged.get(&address).or_else(|| self.bytes.get(index)).copied()
    }

    /// Up to 8 bytes at the cursor as one number, the lowest first.
    pub fn number(&self, width: u64) -> Option<u64> {
        (0..width).try_fold(0, |sum, i| Some(sum | (self.byte(self.cursor.checked_add(i)?)? as u64) << (8 * i)))
    }

    /// One hexadecimal digit at the cursor, or at the start of the selection. Returns whether there was a byte to
    /// change.
    pub fn type_digit(&mut self, digit: u8) -> bool {
        if let Some((first, _)) = self.selection().filter(|s| self.byte(s.0).is_some()) {
            self.select(first);
        }
        let Some(old) = self.byte(self.cursor) else { return false };
        if self.halfway {
            self.staged.insert(self.cursor, old & 0xF0 | digit);
            self.halfway = false;
            if self.cursor.checked_add(1).is_some_and(|next| self.byte(next).is_some()) {
                self.cursor += 1;
            }
        } else {
            self.staged.insert(self.cursor, digit << 4 | old & 0x0F);
            self.halfway = true;
        }
        true
    }

    /// Takes back the edit at the cursor, or the one before it.
    pub fn erase(&mut self) {
        if self.staged.remove(&self.cursor).is_none()
            && let Some(before) = self.cursor.checked_sub(1).filter(|b| self.byte(*b).is_some())
        {
            self.cursor = before;
            self.staged.remove(&before);
        }
        self.halfway = false;
    }

    pub fn discard(&mut self) {
        self.staged.clear();
        self.halfway = false;
    }

    /// The edits as pieces without gaps.
    pub fn runs(&self) -> Vec<(u64, Vec<u8>)> {
        let mut runs: Vec<(u64, Vec<u8>)> = Vec::new();
        for (address, byte) in &self.staged {
            match runs.last_mut() {
                Some((start, bytes)) if start.checked_add(bytes.len() as u64) == Some(*address) => bytes.push(*byte),
                _ => runs.push((*address, vec![*byte])),
            }
        }
        runs
    }
}

/// How many bytes to give a device at a time: as many as the place and the length allow, up to 4.
pub fn access_width(address: u64, length: usize) -> u8 {
    [4u8, 2].into_iter().find(|w| address.is_multiple_of(*w as u64) && length.is_multiple_of(*w as usize)).unwrap_or(1)
}

/// The first of several accesses that write `length` bytes at `offset`, each at a multiple of its width.
pub fn first_access(offset: u64, length: usize) -> u8 {
    [4u8, 2].into_iter().find(|w| offset.is_multiple_of(*w as u64) && length >= *w as usize).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(bytes: &[u8]) -> Hex {
        let mut hex = Hex::default();
        hex.show(0x1000, bytes.to_vec(), Instant::now());
        hex.select(0x1000);
        hex
    }

    #[test]
    fn refresh_preserves_existing_glow_and_staged_edits() {
        let mut h = shown(&[1, 2, 3]);
        let base = h.base;
        let now = Instant::now();
        h.staged.insert(base, 9);
        h.show(base, vec![1, 5, 3], now);
        let later = now + GLOW / 2;
        h.show(base, vec![1, 5, 3], later);
        h.show(base, vec![1, 5, 4], later);
        assert_eq!(h.glow(1, later), 0.5);
        assert_eq!(h.glow(2, later), 1.0);
        assert_eq!(h.byte(base), Some(9));
    }

    #[test]
    fn typing_only_stages_edits() {
        let mut hex = shown(&[0x11, 0x22, 0x33]);
        assert!(hex.type_digit(0xA));
        assert_eq!((hex.byte(0x1000), hex.cursor), (Some(0xA1), 0x1000));
        assert!(hex.type_digit(0xB));
        assert_eq!((hex.byte(0x1000), hex.cursor), (Some(0xAB), 0x1001));
        assert_eq!(hex.bytes, [0x11, 0x22, 0x33]);
        // What the guest writes meanwhile does not undo an edit.
        hex.show(0x1000, vec![0, 0, 0], Instant::now());
        assert_eq!((hex.byte(0x1000), hex.byte(0x1001)), (Some(0xAB), Some(0)));
        hex.erase();
        assert!(hex.staged.is_empty() && hex.cursor == 0x1000);
        hex.select(0x1003);
        assert!(!hex.type_digit(1), "there is nothing behind the end");
        hex.select(0xFFF);
        assert!(!hex.type_digit(1), "nor before the start");
    }

    #[test]
    fn a_selection_goes_both_ways_and_beyond_what_is_shown() {
        let mut hex = shown(&[0; 16]);
        assert_eq!(hex.selection(), None);
        hex.extend(0x1004);
        hex.extend(0x9000);
        assert_eq!(hex.selection(), Some((0x1000, 0x9000)));
        hex.extend(0x800);
        assert_eq!(hex.selection(), Some((0x800, 0x1000)));
        hex.extend(0x1000);
        assert_eq!(hex.selection(), None, "the byte at the cursor alone is none");
        // Looking elsewhere keeps it, and moving the cursor does not.
        hex.mark(0x1002, 0x1005);
        hex.show(0x2000, vec![0; 16], Instant::now());
        assert_eq!(hex.selection(), Some((0x1002, 0x1005)));
        hex.show(0x1000, vec![0; 16], Instant::now());
        // Typing begins at its start.
        assert!(hex.type_digit(7));
        assert_eq!((hex.byte(0x1002), hex.selection(), hex.cursor), (Some(0x70), None, 0x1002));
    }

    #[test]
    fn edits_are_written_in_pieces() {
        let mut hex = shown(&[0; 16]);
        for (address, byte) in [(0x1004, 4), (0x1001, 1), (0x1002, 2), (0x1005, 5)] {
            hex.staged.insert(address, byte);
        }
        assert_eq!(hex.runs(), [(0x1001, vec![1, 2]), (0x1004, vec![4, 5])]);
        hex.staged = BTreeMap::from([(u64::MAX, 1)]);
        assert_eq!(hex.runs(), [(u64::MAX, vec![1])]);
    }

    #[test]
    fn only_what_was_seen_before_can_change() {
        let now = Instant::now();
        let mut hex = shown(&[1, 2, 3, 4]);
        assert!(!hex.is_glowing(now), "new bytes are not changes");
        hex.show(0x1000, vec![1, 9, 3, 4], now);
        assert_eq!((hex.glow(0, now), hex.glow(1, now)), (0.0, 1.0));
        // The glow follows its byte when the view scrolls.
        hex.show(0x1001, vec![9, 3, 4, 5], now);
        assert_eq!((hex.glow(0, now), hex.glow(3, now)), (1.0, 0.0));
        assert!(!hex.is_glowing(now + GLOW));
    }

    #[test]
    fn numbers_are_little_endian_and_need_all_their_bytes() {
        let mut hex = shown(&[0x78, 0x56, 0x34, 0x12]);
        assert_eq!((hex.number(2), hex.number(4), hex.number(8)), (Some(0x5678), Some(0x1234_5678), None));
        hex.staged.insert(0x1000, 0xFF);
        assert_eq!(hex.number(2), Some(0x56FF));
    }

    #[test]
    fn devices_are_accessed_at_multiples() {
        assert_eq!([access_width(8, 4), access_width(6, 4), access_width(5, 2), access_width(8, 3)], [4, 2, 1, 1]);
        assert_eq!([first_access(4, 7), first_access(2, 7), first_access(1, 7), first_access(4, 1)], [4, 2, 1, 1]);
    }
}
