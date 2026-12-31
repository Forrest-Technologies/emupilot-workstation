//! Coverage of a program's address space, independent of section names and page permissions.

use super::Area;

/// Mapped addresses count once, even when areas overlap. This does not measure resident RAM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Footprint {
    /// Total mapped bytes.
    pub mapped: u128,
    /// Number of contiguous mapped spans.
    pub spans: usize,
    /// Unmapped bytes between the first and last mapped addresses.
    pub gaps: u128,
    /// Length in bytes of the largest contiguous span.
    pub largest: u128,
    /// Only part of the map was available. All counts describe the observed portion.
    pub partial: bool,
    // Sorted, disjoint, half-open ranges. The end can be one past u64::MAX.
    ranges: Vec<(u128, u128)>,
}

impl Footprint {
    pub fn from_areas(areas: &[Area], partial: bool) -> Self {
        Self::from_ranges(areas.iter().map(|a| (a.start, a.last)), partial)
    }

    /// The start and last address of each range are both inclusive.
    pub(super) fn from_ranges(ranges: impl IntoIterator<Item = (u64, u64)>, partial: bool) -> Self {
        let mut ranges: Vec<_> = ranges
            .into_iter()
            .filter(|(start, last)| start <= last)
            .map(|(start, last)| (u128::from(start), u128::from(last) + 1))
            .collect();
        ranges.sort_unstable();
        ranges.dedup_by(|next, current| {
            if next.0 > current.1 {
                return false;
            }
            current.1 = current.1.max(next.1);
            true
        });

        let mut mapped = 0;
        let mut largest = 0;
        for &(start, end) in &ranges {
            mapped += end - start;
            largest = largest.max(end - start);
        }
        let gaps = ranges.windows(2).map(|pair| pair[1].0 - pair[0].1).sum();
        Self { mapped, spans: ranges.len(), gaps, largest, partial, ranges }
    }

    /// Bytes newly mapped and bytes no longer mapped, in that order. A partial sample
    /// cannot distinguish a removed mapping from one that was never observed.
    pub fn changes_since(&self, baseline: &Self) -> Option<(u128, u128)> {
        if self.partial || baseline.partial {
            return None;
        }
        let mut shared = 0;
        let (mut current, mut old) = (&self.ranges[..], &baseline.ranges[..]);
        while let (Some(&(a, b)), Some(&(c, d))) = (current.first(), old.first()) {
            shared += b.min(d).saturating_sub(a.max(c));
            if b <= d {
                current = &current[1..];
            }
            if d <= b {
                old = &old[1..];
            }
        }
        Some((self.mapped - shared, baseline.mapped - shared))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ranges: &[(u64, u64)]) -> Footprint {
        let areas: Vec<_> = ranges
            .iter()
            .map(|&(start, last)| Area { start, last, rights: String::new(), what: String::new() })
            .collect();
        Footprint::from_areas(&areas, false)
    }

    #[test]
    fn counts_only_internal_gaps() {
        let f = sample(&[(20, 24), (6, 8), (4, 5), (4, 4), (5, 10), (4, 5), (12, 12)]);
        assert_eq!((f.mapped, f.spans, f.gaps, f.largest), (13, 3, 8, 7));
        assert_eq!(f, sample(&[(4, 10), (12, 12), (20, 24)]));
    }

    #[test]
    fn empty_and_reversed_ranges_cover_nothing() {
        let empty = sample(&[]);
        assert_eq!((empty.mapped, empty.spans, empty.gaps, empty.largest), (0, 0, 0, 0));
        assert_eq!(sample(&[(2, 1)]), empty);
        assert_eq!(sample(&[(0, 0)]).changes_since(&empty), Some((1, 0)));
        assert_eq!(empty.changes_since(&sample(&[(0, 0)])), Some((0, 1)));
    }

    #[test]
    fn full_address_space_fits() {
        let full = sample(&[(0, u64::MAX - 1), (u64::MAX, u64::MAX)]);
        let ends = sample(&[(0, 0), (u64::MAX, u64::MAX)]);
        let size = 1_u128 << 64;
        assert_eq!((full.mapped, full.spans, full.gaps, full.largest), (size, 1, 0, size));
        assert_eq!(ends.gaps, size - 2);
        assert_eq!(full.changes_since(&ends), Some((size - 2, 0)));
    }

    #[test]
    fn equal_totals_can_hide_changes() {
        let old = sample(&[(0, 9), (15, 19)]);
        let new = sample(&[(5, 17), (30, 31)]);
        assert_eq!(new.changes_since(&old), Some((7, 7)));
        assert_eq!(new.changes_since(&new), Some((0, 0)));
    }

    #[test]
    fn partial_samples_cannot_be_compared() {
        let partial = Footprint::from_areas(&[], true);
        let complete = sample(&[(0, 9)]);
        assert_eq!(complete.changes_since(&partial), None);
        assert_eq!(partial.changes_since(&complete), None);
    }

    #[test]
    fn compare_every_pair_of_eight_byte_maps() {
        let maps: Vec<_> = (0..=255)
            .map(|bits| {
                let ranges: Vec<_> = (0..8).filter(|i| bits & (1 << i) != 0).map(|i| (i, i)).collect();
                sample(&ranges)
            })
            .collect();
        for (i, current) in maps.iter().enumerate() {
            for (j, old) in maps.iter().enumerate() {
                let added = u128::from((i & !j).count_ones());
                let removed = u128::from((j & !i).count_ones());
                assert_eq!(current.changes_since(old), Some((added, removed)));
            }
        }
    }
}
