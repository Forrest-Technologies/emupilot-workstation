//! Programs for DOS that leave the first megabyte behind. A small one starts, brings the processor into its 32-bit
//! mode, and loads the real one above that. The two are one file, and the real one can be packed again.

use anyhow::{Context, Result};

use super::super::extract::{Extracted, Eyes, Fresh, missing, with_large_part};
use super::super::{Hardware, Space};

/// What is above that belongs to no part of DOS.
pub const ABOVE: u64 = 0x11_0000;
/// The largest program that is saved.
const MOST: u64 = 256 << 20;
const PAGE: u64 = 0x1000;

impl Hardware {
    /// The 32-bit program that is about to begin at `fresh`, put behind `stub`, which is the one that DOS has started.
    pub(super) fn large_part(&self, stub: Option<&[u8]>, fresh: &Fresh) -> Result<Extracted> {
        let cpu = fresh.at.map_or(0, |at| at.0);
        let (base, limit) = self.registers(cpu)?.code_segment().context("The processor does not say where it is.")?;
        let eyes = Eyes::whole(self, Space::Virtual { cpu, table: None }, fresh.entry)?;
        let source = eyes.source();
        let (start, end) = match limit < MOST {
            true => {
                // Many of them keep the first page away, so that a pointer to nothing is noticed.
                let pages = (base..=base + limit).step_by(PAGE as usize);
                (pages.into_iter().find(|p| source.is_there(*p)).unwrap_or(base), base + limit + 1)
            }
            // With all of memory in one segment, it is what was written there.
            false => (fresh.start, (fresh.start + fresh.length).min(fresh.start + MOST)),
        };
        let (bytes, holes) = source.known(start, (end - start) as usize);
        let made = with_large_part(stub, &bytes, start - base, fresh.entry - base)?;
        let mut notes = vec![format!(
            "This is its 32-bit part, which runs above the first megabyte. In there it begins at {:#x}, and that is {:#x} \
             in memory.",
            fresh.entry - base,
            fresh.entry
        )];
        notes.push(match made.has_stub {
            true => "In front of it is the small program that starts it. Its headers were made again.".into(),
            false => {
                "What starts it is not known, so this file is for tools that read COFF, and DOS cannot start it.".into()
            }
        });
        notes.extend(missing(&holes));
        let extension = if made.has_stub { "exe" } else { "coff" };
        Ok(Extracted { bytes: made.bytes, extension, start, length: end - start, notes })
    }
}
