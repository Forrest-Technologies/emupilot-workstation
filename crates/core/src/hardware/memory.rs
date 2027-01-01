//! The guest's address map: memory, firmware and the registers of its devices.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;

use super::Hardware;
use super::atlas::Scheme;
use super::paging::{self, Mapping, PAGE};
use crate::host::Accel;
use crate::model::Arch;
use crate::process::Memory;

/// Bytes looked at in one go. More would only push everything else out of the processor's cache.
const PIECE: usize = 4 << 20;
/// The most that is read into one answer.
pub const MAX_READ: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Ram,
    Rom,
    /// Reads like memory, but writes are commands to the flash chip.
    Flash,
    Device,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Region {
    pub start: u64,
    /// The last address, because a region can end where addresses do.
    pub last: u64,
    pub kind: Kind,
    pub name: String,
}

/// Unique physical addresses, counted once overall and once within each region type.
pub struct RegionCoverage {
    pub total: u128,
    pub overlap: bool,
    pub kinds: [(Kind, u128); 4],
}

impl RegionCoverage {
    pub fn new(regions: &[Region]) -> Self {
        let mut ordered: Vec<_> = regions.iter().filter(|r| r.start <= r.last).collect();
        ordered.sort_unstable_by_key(|region| region.start);
        let (total, overlap) = coverage(ordered.iter().copied());
        let kinds = [Kind::Ram, Kind::Rom, Kind::Flash, Kind::Device].map(|kind| {
            let (bytes, _) = coverage(ordered.iter().copied().filter(|region| region.kind == kind));
            (kind, bytes)
        });
        Self { total, overlap, kinds }
    }
}

/// Use an exclusive end one bit wider than a physical address so the last byte counts too.
/// Regions must be in ascending order by start address.
fn coverage<'a>(regions: impl Iterator<Item = &'a Region>) -> (u128, bool) {
    let (mut bytes, mut end, mut overlap) = (0, 0, false);
    for region in regions {
        let start = u128::from(region.start);
        let next = u128::from(region.last) + 1;
        overlap |= start < end;
        bytes += next.saturating_sub(start.max(end));
        end = end.max(next);
    }
    (bytes, overlap)
}

/// Keep byte counts exact, including small device windows inside large maps.
pub fn mapped_size(bytes: u128) -> String {
    for (shift, unit) in [(60, "EiB"), (50, "PiB"), (40, "TiB"), (30, "GiB"), (20, "MiB"), (10, "KiB")] {
        if bytes >= 1 << shift && bytes.is_multiple_of(1 << shift) {
            return format!("{} {unit}", bytes >> shift);
        }
    }
    format!("{bytes} B")
}

/// Which addresses are meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    Physical,
    /// As the program or kernel on a processor sees them.
    Virtual {
        cpu: u32,
        /// Physical address of the top page table, if it is not the one in use on the processor.
        table: Option<u64>,
    },
}

/// What is at an address, seen without disturbing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glance {
    /// Where the first byte is in the machine's memory.
    pub physical: u64,
    pub kind: Kind,
    pub name: String,
    /// Fewer than asked for if something else follows, and none of a device.
    pub bytes: Vec<u8>,
}

/// What the machine's memory looks like at one moment.
pub struct View<'a> {
    hardware: &'a Hardware,
    regions: Vec<Region>,
    /// QEMU's own memory, where this computer lets other programs read it. Otherwise QEMU is asked for each piece.
    process: Option<Memory>,
    /// The system has refused to let this program read QEMU's memory.
    is_refused: std::cell::Cell<bool>,
    /// Where regions start in the memory of QEMU.
    hosts: RefCell<HashMap<u64, u64>>,
    cache: RefCell<HashMap<u64, Vec<u8>>>,
    /// How the first processor of a PC that was asked follows its page tables.
    /// How each processor that was asked translates addresses.
    schemes: RefCell<HashMap<u32, Option<Scheme>>>,
}

impl View<'_> {
    /// Read a preview using this same address map, leaving devices untouched.
    pub fn glance(&self, space: Space, address: u64, length: usize) -> Result<Glance> {
        self.glance_parts(space, address, length, |_, _| {})
    }

    pub(super) fn glance_parts(
        &self,
        space: Space,
        address: u64,
        length: usize,
        mut record: impl FnMut(u64, usize),
    ) -> Result<Glance> {
        ensure!(length > 0 && length <= MAX_READ, "Read between 1 byte and {} MB at a time.", MAX_READ >> 20);
        let length = length.min(usize::try_from(u64::MAX - address).unwrap_or(usize::MAX));
        let mut seen: Option<Glance> = None;
        let result = self.hardware.pieces(self, space, address, length, |region, physical, part| {
            let glance = seen.get_or_insert_with(|| Glance {
                physical,
                kind: region.kind,
                name: region.name.clone(),
                bytes: Vec::new(),
            });
            ensure!(region.kind != Kind::Device, "{} is a device.", region.name);
            let before = glance.bytes.len();
            glance.bytes.resize(part.end, 0);
            if let Err(e) = self.read_content(region, physical, &mut glance.bytes[part]) {
                // A partial result must contain only bytes that were read successfully.
                glance.bytes.truncate(before);
                return Err(e);
            }
            record(physical, glance.bytes.len() - before);
            Ok(())
        });
        match (seen, result) {
            (Some(glance), _) if glance.kind == Kind::Device || !glance.bytes.is_empty() => Ok(glance),
            (_, Err(e)) => Err(e),
            _ => bail!("Nothing is at {address:#x}."),
        }
    }

    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    /// Forgets the page tables that were read, because they can have changed.
    pub(super) fn look_again(&self) {
        self.cache.borrow_mut().clear();
    }

    pub(super) fn region(&self, address: u64) -> Option<&Region> {
        let at = self.regions.partition_point(|r| r.last < address);
        self.regions.get(at).filter(|r| r.start <= address)
    }

    fn host_address(&self, region: &Region) -> Result<u64> {
        if let Some(host) = self.hosts.borrow().get(&region.start) {
            return Ok(*host);
        }
        let answer = self.hardware.monitor(None, &format!("gpa2hva {:#x}", region.start))?;
        let host = answer.rsplit(' ').next().and_then(|h| u64::from_str_radix(h.trim_start_matches("0x"), 16).ok());
        let host = host.with_context(|| format!("QEMU does not say where {} is: {answer}", region.name))?;
        self.hosts.borrow_mut().insert(region.start, host);
        Ok(host)
    }

    /// Reads memory within one region.
    pub(super) fn read_content(&self, region: &Region, address: u64, buffer: &mut [u8]) -> Result<()> {
        let host = self.host_address(region).map_err(|e| match region.kind {
            // A PC has a part of the chip a second time below the first megabyte, where it looks like any other ROM.
            Kind::Flash | Kind::Rom => {
                anyhow!("The guest is giving commands to the flash chip {}. Try again in a moment.", region.name)
            }
            _ => e,
        })?;
        let host = host + (address - region.start);
        let process = self.process.as_ref().filter(|_| !self.is_refused.get());
        match process.map(|p| p.read(host, buffer)) {
            Some(Ok(())) => Ok(()),
            Some(Err(e))
                if !matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported) =>
            {
                Err(e).with_context(|| format!("reading memory at {address:#x}"))
            }
            // Some systems do not let one program read another, even one it has started.
            _ => {
                self.is_refused.set(true);
                let read = self.hardware.with_probe(|probe| probe.read_memory(address, buffer));
                read.with_context(|| format!("reading memory at {address:#x}"))
            }
        }
    }

    /// QEMU's own memory, where only it can write.
    fn process(&self) -> Result<&Memory> {
        self.process.as_ref().filter(|_| !self.is_refused.get()).context(
            "This computer does not let EmuPilot Workstation into the memory of QEMU, which this needs. It works on \
             Windows and Linux.",
        )
    }

    /// One entry of a page table. Tables are looked at again and again, so their pages are kept.
    pub(super) fn entry(&self, address: u64) -> Option<u64> {
        let page = address & !(PAGE - 1);
        let at = (address - page) as usize & !7;
        let value = |bytes: &[u8]| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        if let Some(bytes) = self.cache.borrow().get(&page) {
            return Some(value(bytes));
        }
        let region = self.region(page).filter(|r| r.kind != Kind::Device)?;
        let mut bytes = vec![0; PAGE as usize];
        self.read_content(region, page, &mut bytes).ok()?;
        let entry = value(&bytes);
        self.cache.borrow_mut().insert(page, bytes);
        Some(entry)
    }

    /// The same for tables whose entries can be shorter.
    pub(super) fn number(&self, at: u64, width: u8) -> Option<u64> {
        let whole = self.entry(at)?;
        Some(if width == 8 { whole } else { whole >> ((at & 4) * 8) & 0xFFFF_FFFF })
    }

    fn scheme(&self, cpu: u32) -> Result<Option<Scheme>> {
        if let Some(known) = self.schemes.borrow().get(&cpu) {
            return Ok(known.clone());
        }
        let registers = self.hardware.registers(cpu)?;
        let of = |name| registers.get(name).unwrap_or(0);
        let scheme = Scheme::of_pc(of("CR0"), of("CR3"), of("CR4"), of("EFER"));
        self.schemes.borrow_mut().insert(cpu, scheme.clone());
        Ok(scheme)
    }

    fn walk(&self, table: u64, address: u64) -> Option<Mapping> {
        paging::walk(table, address, |at| self.entry(at))
    }

    /// Finds the top page table that knows all of `probes`, the first of them for certain.
    /// `leads_to` is where the first of them has to be in the machine's memory, if that is known.
    fn find_table(&self, probes: &[u64], leads_to: Option<u64>) -> Result<Option<u64>> {
        let is_ram = |at: u64| self.region(at).is_some_and(|r| r.kind == Kind::Ram);
        let mut buffer = vec![0; PIECE];
        for region in self.regions.iter().filter(|r| r.kind == Kind::Ram) {
            for start in (region.start..region.last).step_by(PIECE) {
                let length = ((region.last - start).saturating_add(1)).min(PIECE as u64) as usize;
                let piece = &mut buffer[..length & !(PAGE as usize - 1)];
                self.read_content(region, start, piece)?;
                for (page, at) in piece.as_chunks::<{ PAGE as usize }>().0.iter().zip((start..).step_by(PAGE as usize))
                {
                    if paging::may_be_top(page, probes[0], is_ram)
                        && probes.iter().all(|p| self.walk(at, *p).is_some_and(|m| is_ram(m.physical)))
                        && leads_to.is_none_or(|to| self.walk(at, probes[0]).is_some_and(|m| m.physical == to))
                    {
                        return Ok(Some(at));
                    }
                }
            }
        }
        Ok(None)
    }
}

impl Hardware {
    /// The regions of the machine's memory, or of the ports of a PC.
    pub fn map(&self, ports: bool) -> Result<Vec<Region>> {
        Ok(parse_map(&self.monitor(None, "info mtree -f")?, ports))
    }

    pub fn view(&self) -> Result<View<'_>> {
        Ok(View {
            hardware: self,
            regions: self.map(false)?,
            process: Memory::of(self.session.pid()).ok(),
            is_refused: Default::default(),
            hosts: RefCell::default(),
            cache: RefCell::default(),
            schemes: RefCell::default(),
        })
    }

    /// Calls `each` with the parts of a range of virtual or physical addresses that are in one piece.
    pub(super) fn pieces(
        &self,
        view: &View,
        space: Space,
        address: u64,
        length: usize,
        mut each: impl FnMut(&Region, u64, Range<usize>) -> Result<()>,
    ) -> Result<()> {
        ensure!(address.checked_add(length as u64).is_some() || length == 0, "This goes beyond the last address.");
        let mut done = 0;
        while done < length {
            let at = address + done as u64;
            let (physical, left) = match space {
                Space::Physical => (at, u64::MAX),
                Space::Virtual { cpu, table } => {
                    let page = self.translate(view, cpu, table, at)?;
                    (page.physical, page.left)
                }
            };
            let region = view.region(physical).with_context(|| match space {
                Space::Physical => format!("Nothing is at the physical address {physical:#x}. See the memory map."),
                Space::Virtual { .. } => {
                    format!("{at:#x} leads to the physical address {physical:#x}, where nothing is.")
                }
            })?;
            let end = (region.last - physical).saturating_add(1).min(left).min((length - done) as u64) as usize;
            each(region, physical, done..done + end)?;
            done += end;
        }
        Ok(())
    }

    /// `width` is how many bytes devices are asked for at a time; memory does not care.
    pub fn read(&self, space: Space, address: u64, length: usize, width: u8) -> Result<Vec<u8>> {
        ensure!(length <= MAX_READ, "Read at most {} MB at a time.", MAX_READ >> 20);
        let view = self.view()?;
        let mut bytes = vec![0; length];
        self.pieces(&view, space, address, length, |region, physical, part| {
            let part = &mut bytes[part];
            if region.kind != Kind::Device {
                return view.read_content(region, physical, part);
            }
            check_access(physical, part.len(), width)?;
            self.with_probe(|probe| {
                for (value, at) in part.chunks_exact_mut(width as usize).zip((physical..).step_by(width as usize)) {
                    value.copy_from_slice(&probe.read(at, width)?.to_le_bytes()[..width as usize]);
                }
                Ok(())
            })
        })?;
        Ok(bytes)
    }

    /// Reads for somebody who only watches. Devices are named but not read, because that alone can change them: a
    /// serial port forgets a character once it was read.
    pub fn glance(&self, space: Space, address: u64, length: usize) -> Result<Glance> {
        ensure!(length > 0 && length <= MAX_READ, "Read between 1 byte and {} MB at a time.", MAX_READ >> 20);
        self.view()?.glance(space, address, length)
    }

    /// Writes memory, device registers, or the content of the firmware chips. The last is gone when the machine
    /// is powered off, and only guests that use the real processor notice it at once.
    pub fn write(&self, space: Space, address: u64, bytes: &[u8], width: u8) -> Result<()> {
        self.noted(|| self.spots(space, address, bytes.len()), bytes, || self.put(space, address, bytes, width))
    }

    /// Like [`Hardware::write`], without a word about it in the journal.
    pub(super) fn put(&self, space: Space, address: u64, bytes: &[u8], width: u8) -> Result<()> {
        let view = self.view()?;
        // Nothing should be half written because the end turns out to be out of reach.
        self.pieces(&view, space, address, bytes.len(), |region, physical, part| match region.kind {
            Kind::Device => check_access(physical, part.len(), width),
            _ => Ok(()),
        })?;
        self.pieces(&view, space, address, bytes.len(), |region, physical, part| {
            let part = &bytes[part];
            match region.kind {
                Kind::Device => self.with_probe(|probe| {
                    for (value, at) in part.chunks_exact(width as usize).zip((physical..).step_by(width as usize)) {
                        let mut whole = [0; 8];
                        whole[..width as usize].copy_from_slice(value);
                        probe.write(at, width, u64::from_le_bytes(whole))?;
                    }
                    Ok(())
                }),
                Kind::Ram => {
                    self.with_probe(|probe| probe.write_memory(physical, part))?;
                    let host = view.host_address(region)? + (physical - region.start);
                    // Without a way into QEMU, its processors find out on their own.
                    Ok(view.process.as_ref().map_or(Ok(()), |p| p.code_changed(host, part.len()))?)
                }
                Kind::Rom | Kind::Flash => {
                    let host = view.host_address(region)? + (physical - region.start);
                    Ok(view.process()?.write(host, part)?)
                }
            }
        })
    }

    /// Physical addresses in memory where `pattern` is. Stops after `limit`.
    pub fn search(&self, pattern: &[u8], within: Range<u64>, limit: usize) -> Result<Vec<u64>> {
        ensure!(!pattern.is_empty(), "There is nothing to search for.");
        ensure!(pattern.len() < PIECE, "The pattern is too long.");
        // The guest can move the memory of its devices around meanwhile.
        self.search_once(pattern, &within, limit).or_else(|_| self.search_once(pattern, &within, limit))
    }

    fn search_once(&self, pattern: &[u8], within: &Range<u64>, limit: usize) -> Result<Vec<u64>> {
        let view = self.view()?;
        let finder = memchr::memmem::Finder::new(pattern);
        let mut buffer = vec![0; PIECE + pattern.len() - 1];
        let mut found = Vec::new();
        for region in view.regions.iter().filter(|r| r.kind != Kind::Device) {
            let (first, last) = (region.start.max(within.start), region.last.min(within.end.saturating_sub(1)));
            // While the guest writes to a flash chip, nothing can be read there.
            if first > last || (region.kind != Kind::Ram && view.host_address(region).is_err()) {
                continue;
            }
            for start in (first..=last).step_by(PIECE) {
                // Every piece reaches into the next one, or matches across the border would be missed.
                let length = (last - start).saturating_add(1).min(buffer.len() as u64) as usize;
                view.read_content(region, start, &mut buffer[..length])?;
                for at in finder.find_iter(&buffer[..length]) {
                    if at < PIECE {
                        found.push(start + at as u64);
                    }
                    if found.len() == limit {
                        return Ok(found);
                    }
                }
            }
        }
        Ok(found)
    }

    /// Where a virtual address is in the machine's memory.
    pub fn translate(&self, view: &View, cpu: u32, table: Option<u64>, address: u64) -> Result<Mapping> {
        let nowhere = || anyhow!("{address:#x} is not in memory for this processor and address space.");
        if let Some(table) = table {
            if self.arch == Arch::Aarch64 {
                return view.walk(table, address).with_context(nowhere);
            }
            // Those of a PC look different in 16, 32 and 64-bit systems.
            let scheme = view.scheme(cpu)?.context("Paging is off, so there is no other page table to use.")?;
            let scheme = scheme.with_root(table);
            let steps = scheme.walk(address, |at| view.number(at, scheme.width));
            let physical = steps.last().and_then(|s| scheme.target(s, address)).with_context(nowhere)?;
            return Ok(Mapping { physical, left: PAGE - address % PAGE });
        }
        // The tables of a PC are read here, which takes a thousandth of the time of asking QEMU for every page. What
        // they do not say, QEMU is asked, which knows the odd cases.
        if self.arch == Arch::X86_64
            && let Some(scheme) = view.scheme(cpu)?
            && let steps = scheme.walk(address, |at| view.number(at, scheme.width))
            && let Some(step) = steps.last()
            && let Some(physical) = scheme.target(step, address)
        {
            return Ok(Mapping { physical, left: step.covers - (address & (step.covers - 1)) });
        }
        let answer = self.monitor(Some(cpu), &format!("gva2gpa {address:#x}"))?;
        if let Some(physical) = answer.strip_prefix("gpa: 0x").and_then(|p| u64::from_str_radix(p.trim(), 16).ok()) {
            return Ok(Mapping { physical, left: PAGE - address % PAGE });
        }
        // Without the registers that say where the tables are, QEMU cannot know. That is how it is for ARM guests
        // on the real processor.
        ensure!(self.arch == Arch::Aarch64 && self.session.accel == Accel::Whpx, nowhere());
        let table = self.table_in_use(view, cpu, address)?;
        view.walk(table, address).with_context(nowhere)
    }

    /// The top page table for an address, recognized by what the processor is doing: its registers hold addresses
    /// that only this table can translate.
    pub fn table_in_use(&self, view: &View, cpu: u32, address: u64) -> Result<u64> {
        let upper = |a: u64| a >> 55 & 1;
        let registers = self.registers(cpu)?;
        let mut probes: Vec<u64> = ["PC", "X30", "X29"].iter().filter_map(|r| registers.get(r)).collect();
        probes.retain(|p| *p != 0 && upper(*p) == upper(address));
        let bench = &self.session.bench;
        let kernel = bench.kernel.lock().unwrap().filter(|_| upper(address) == 1);
        let kernel = kernel.filter(|(table, probe)| view.walk(*table, *probe).is_some()).map(|k| k.0);
        if probes.is_empty() {
            if let Some(table) = kernel {
                return Ok(table);
            }
            let (side, other) = if upper(address) == 1 { ("a program", "kernel") } else { ("the kernel", "program") };
            bail!(
                "Processor {cpu} is running {side} right now, so its {other} addresses cannot be followed. \
                 Try again, use another processor, or name the page table."
            );
        }
        let known = *bench.table.lock().unwrap();
        let fits = |table: &u64| probes.iter().all(|p| view.walk(*table, *p).is_some());
        if let Some(table) = kernel.filter(fits).or(known.filter(fits)) {
            return Ok(table);
        }
        // The other two are often not what they are supposed to be, such as in code without a stack frame.
        let mut table = view.find_table(&probes, None)?;
        if table.is_none() && probes.len() > 1 {
            table = view.find_table(&probes[..1], None)?;
        }
        let table = table.context(
            "The page tables in use could not be found. Only tables with pages of 4 KB and four levels are known.",
        )?;
        match upper(address) {
            1 => *bench.kernel.lock().unwrap() = Some((table, probes[0])),
            _ => *bench.table.lock().unwrap() = Some(table),
        }
        Ok(table)
    }

    /// Finds the page tables of the kernel by something of which both addresses are known. That also works while the
    /// processor is running a program.
    pub(super) fn learn_kernel_table(&self, view: &View, address: u64, physical: u64) -> Result<bool> {
        let found = view.find_table(&[address], Some(physical))?;
        if let Some(table) = found {
            *self.session.bench.kernel.lock().unwrap() = Some((table, address));
        }
        Ok(found.is_some())
    }
}

fn check_access(address: u64, length: usize, width: u8) -> Result<()> {
    ensure!(matches!(width, 1 | 2 | 4 | 8), "Devices are accessed 1, 2, 4 or 8 bytes at a time.");
    ensure!(
        length.is_multiple_of(width as usize) && address.is_multiple_of(width as u64),
        "{address:#x} belongs to a device, which is accessed {width} bytes at a time. \
         Use an address and length that are multiples of that, or another width."
    );
    ensure!(length <= 64 << 10, "Access at most 64 KB of device registers at a time.");
    Ok(())
}

/// Reads the output of `info mtree -f`.
pub(super) fn parse_map(text: &str, ports: bool) -> Vec<Region> {
    let wanted = if ports { " AS \"I/O\"," } else { " AS \"memory\"," };
    let views = text.split("FlatView #").filter(|v| v.lines().any(|l| l.starts_with(wanted)));
    let mut regions: Vec<Region> = Vec::new();
    for line in views.flat_map(str::lines) {
        let parse = || {
            let (range, rest) = line.trim_start().split_once(" (")?;
            let (start, last) = range.split_once('-')?;
            let (properties, name) = rest.split_once("): ")?;
            let name = name.split(" @").next()?;
            let kind = match properties.rsplit(' ').next()? {
                "ram" | "ramd" | "nv-ram" => Kind::Ram,
                "rom" | "nv-rom" => Kind::Rom,
                "romd" => Kind::Flash,
                // Parts of a bus where no device is.
                "container" if !name.contains("mmcfg") && !name.contains("ecam") => return None,
                _ => Kind::Device,
            };
            Some(Region {
                start: u64::from_str_radix(start, 16).ok()?,
                last: u64::from_str_radix(last, 16).ok()?,
                kind,
                name: name.to_owned(),
            })
        };
        regions.extend(parse());
    }
    regions.sort_by_key(|r| r.start);
    regions
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAP: &str = r#"FlatView #0
 AS "I/O", root: io
 Root memory region: io
  0000000000000000-0000000000000007 (prio 0, i/o): dma-chan
  0000000000000010-000000000000001f (prio 0, container): io @0000000000000010

FlatView #1
 AS "memory", root: system
 AS "cpu-memory-0", root: system
 Root memory region: system
  0000000000000000-0000000003ffffff (prio 0, romd): virt.flash0
  0000000008000000-000000000800ffff (prio 0, i/o): gicv3_dist
  0000000010002410-0000000010002fff (prio 0, container): gpex_mmio_window @0000000010002410
  000000003f000000-000000003fffffff (prio 0, container): pcie-mmcfg-mmio
  0000000040000000-000000007fffffff (prio 0, ram): mach-virt.ram
  0000000100000000-00000001bfffffff (prio 0, ram): pc.ram @0000000080000000
"#;

    #[test]
    fn region_totals_do_not_double_count_overlapping_views() {
        let map = parse_map(MAP, false);
        let once = RegionCoverage::new(&map);
        assert!(!once.overlap);
        let twice = RegionCoverage::new(&[map.clone(), map].concat());
        assert!(twice.overlap);
        assert_eq!(twice.total, once.total);
        assert_eq!(twice.kinds, once.kinds);
        assert_eq!(once.total, (4 << 30) + (80 << 20) + (64 << 10));
        assert_eq!(mapped_size(once.kinds[0].1), "4 GiB");
        assert_eq!(mapped_size(1 << 64), "16 EiB");
    }

    #[test]
    fn reads_the_address_map() {
        let map = parse_map(MAP, false);
        let names: Vec<_> = map.iter().map(|r| (r.name.as_str(), r.kind)).collect();
        assert_eq!(
            names,
            [
                ("virt.flash0", Kind::Flash),
                ("gicv3_dist", Kind::Device),
                ("pcie-mmcfg-mmio", Kind::Device),
                ("mach-virt.ram", Kind::Ram),
                ("pc.ram", Kind::Ram)
            ]
        );
        assert_eq!((map[3].start, map[3].last), (0x4000_0000, 0x7FFF_FFFF));
        assert_eq!(parse_map(MAP, true).len(), 1);
    }

    #[test]
    fn devices_want_aligned_accesses() {
        assert!(check_access(0x1000, 8, 4).is_ok());
        assert!(check_access(0x1002, 8, 4).is_err() && check_access(0x1000, 6, 4).is_err());
        assert!(check_access(0x1000, 3, 3).is_err() && check_access(0, 1 << 20, 4).is_err());
    }
}
