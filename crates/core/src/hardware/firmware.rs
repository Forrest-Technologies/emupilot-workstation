//! What the firmware brings along and keeps: its variables, and the tables it describes the machine with.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use uuid::Uuid;

use super::Hardware;
use crate::image::Images;
use crate::model::{Arch, Board};
use crate::process::Memory;
use crate::vm::Vm;

/// Vendor of the variables that the UEFI specification defines, such as `BootOrder`.
pub const GLOBAL: Uuid = Uuid::from_u128(0x8be4df61_93ca_11d2_aa0d_00e098032b8c);
const AUTHENTICATED_STORE: Uuid = Uuid::from_u128(0xaaf32c78_947b_439a_a180_2e144ec37792);
const PLAIN_STORE: Uuid = Uuid::from_u128(0xddcf3616_3275_4164_98b6_fe85707ffe7d);
const ADDED: u8 = 0x3F;
/// It was being replaced when the power went, so it still counts unless there is a new one.
const BEING_REPLACED: u8 = ADDED & 0xFE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub vendor: Uuid,
    pub attributes: u32,
    pub data: Vec<u8>,
    /// Counter, time and key of variables that only their owner may change.
    proof: [u8; 28],
}

impl Variable {
    pub fn new(name: &str, vendor: Uuid, attributes: u32, data: Vec<u8>) -> Self {
        Self { name: name.to_owned(), vendor, attributes, data, proof: [0; 28] }
    }

    /// What the attributes allow, in the abbreviations of the UEFI shell.
    pub fn access(&self) -> String {
        let names = [(1, "NV"), (2, "BS"), (4, "RT"), (8, "HR"), (0x10, "AW"), (0x20, "AT")];
        let names = names.iter().filter(|(bit, _)| self.attributes & bit != 0).map(|(_, name)| *name);
        names.collect::<Vec<_>>().join("+")
    }

    /// The meaning of variables that decide how the machine starts.
    pub fn meaning(&self) -> Option<String> {
        if self.vendor != GLOBAL && !matches!(self.name.as_str(), "SecureBootEnable") {
            return None;
        }
        let numbers = || self.data.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c));
        match self.name.as_str() {
            "BootOrder" => Some(numbers().map(|n| format!("Boot{n:04X}")).collect::<Vec<_>>().join(", ")),
            "BootNext" | "BootCurrent" => numbers().next().map(|n| format!("Boot{n:04X}")),
            "Timeout" => numbers().next().map(|n| format!("{n} seconds")),
            "SecureBoot" | "SetupMode" | "SecureBootEnable" => {
                Some(if self.data.first() == Some(&1) { "on" } else { "off" }.into())
            }
            name if name.len() == 8 && name.starts_with("Boot") => {
                let text = numbers().skip(3).take_while(|c| *c != 0).collect::<Vec<_>>();
                let active = self.data.first()? & 1 != 0;
                Some(format!("{}{}", String::from_utf16_lossy(&text), if active { "" } else { " (disabled)" }))
            }
            _ => None,
        }
    }
}

/// The part of the flash chip where edk2 keeps its variables.
struct Store {
    /// Range of the variables in the chip.
    start: usize,
    end: usize,
    authenticated: bool,
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().unwrap()))
}

fn guid(bytes: &[u8], at: usize) -> Option<Uuid> {
    Uuid::from_slice_le(bytes.get(at..at + 16)?).ok()
}

impl Store {
    fn find(chip: &[u8]) -> Result<Self> {
        let parse = || {
            if chip.get(0x28..0x2C)? != b"_FVH" {
                return None;
            }
            let header = u16::from_le_bytes([*chip.get(0x30)?, *chip.get(0x31)?]) as usize;
            let kind = guid(chip, header)?;
            let size = number(chip, header + 16)? as usize;
            let authenticated = kind == AUTHENTICATED_STORE;
            (authenticated || kind == PLAIN_STORE).then_some(())?;
            let end = header.checked_add(size).filter(|e| *e <= chip.len())?;
            Some(Self { start: header + 28, end, authenticated })
        };
        parse().context("The firmware has not stored anything yet. Power the virtual machine on once.")
    }

    fn header(&self) -> usize {
        if self.authenticated { 60 } else { 32 }
    }

    fn read(&self, chip: &[u8]) -> Vec<Variable> {
        let mut found: Vec<Variable> = Vec::new();
        let mut at = self.start;
        while let Some(header) = chip[..self.end].get(at..at + self.header()) {
            if header[..2] != [0xAA, 0x55] {
                break;
            }
            let state = header[2];
            let tail = self.header() - 24;
            let sizes = (number(header, tail).unwrap() as usize, number(header, tail + 4).unwrap() as usize);
            let name_at = at + self.header();
            let data_at = name_at.saturating_add(sizes.0);
            let end = data_at.saturating_add(sizes.1);
            if end > self.end {
                break;
            }
            if state == ADDED || state == BEING_REPLACED {
                let letters = chip[name_at..data_at].as_chunks().0.iter().map(|c| u16::from_le_bytes(*c));
                let mut proof = [0; 28];
                if self.authenticated {
                    proof.copy_from_slice(&header[8..36]);
                }
                let variable = Variable {
                    name: String::from_utf16_lossy(&letters.take_while(|c| *c != 0).collect::<Vec<_>>()),
                    vendor: guid(header, tail + 8).unwrap(),
                    attributes: number(header, 4).unwrap(),
                    data: chip[data_at..end].to_vec(),
                    proof,
                };
                let same = |v: &Variable| v.name == variable.name && v.vendor == variable.vendor;
                match found.iter_mut().find(|v| same(v)) {
                    Some(old) if state == ADDED => *old = variable,
                    Some(_) => {}
                    None => found.push(variable),
                }
            }
            at = end.next_multiple_of(4);
        }
        found
    }

    fn write(&self, chip: &mut [u8], variables: &[Variable]) -> Result<()> {
        let mut bytes = Vec::new();
        for v in variables {
            let name: Vec<u8> = v.name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            bytes.extend([0xAA, 0x55, ADDED, 0]);
            bytes.extend(v.attributes.to_le_bytes());
            if self.authenticated {
                bytes.extend(v.proof);
            }
            bytes.extend((name.len() as u32).to_le_bytes());
            bytes.extend((v.data.len() as u32).to_le_bytes());
            bytes.extend(v.vendor.to_bytes_le());
            bytes.extend(name);
            bytes.extend(&v.data);
            bytes.resize(bytes.len().next_multiple_of(4), 0xFF);
        }
        ensure!(bytes.len() <= self.end - self.start, "The firmware has no room for that much.");
        let (used, free) = chip[self.start..self.end].split_at_mut(bytes.len());
        used.copy_from_slice(&bytes);
        free.fill(0xFF);
        Ok(())
    }
}

/// A table that describes the machine to the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpiTable {
    pub signature: String,
    pub revision: u8,
    pub oem: String,
    pub content: Vec<u8>,
}

fn split_tables(bytes: &[u8]) -> Vec<AcpiTable> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(start) = bytes.get(at..at + 36) {
        let length = number(start, 4).unwrap() as usize;
        if !start[..4].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) || length < 36 {
            at += 1;
            continue;
        }
        let Some(content) = bytes.get(at..at + length) else { break };
        let text = |range: std::ops::Range<usize>| String::from_utf8_lossy(&start[range]).trim().to_owned();
        found.push(AcpiTable {
            signature: text(0..4),
            revision: start[8],
            oem: format!("{} {}", text(10..16), text(16..24)).trim_matches([' ', '\0']).to_owned(),
            content: content.to_vec(),
        });
        at += length;
    }
    found
}

// Some ARM EDK II builds install ACPI just below the end of the first
// 128 MiB bank. Probe that small window before the usual top of low RAM.
// Keep the total scan bounded even on hosts with large guests.
fn acpi_windows(start: u64, end: u64) -> impl Iterator<Item = std::ops::Range<u64>> {
    let high = start.max(end.saturating_sub(128 << 20));
    let bank = start.saturating_add(128 << 20);
    let early = bank.saturating_sub(2 << 20)..bank.min(high);
    [early, high..end].into_iter().filter(|range| !range.is_empty())
}

impl Hardware {
    /// ACPI tables from QEMU, or from the firmware once installed on macOS.
    pub fn acpi_tables(&self) -> Result<Vec<AcpiTable>> {
        if cfg!(target_os = "macos") {
            return self.installed_tables();
        }
        let tables = self.read_block("/rom@etc/acpi/tables", usize::MAX)?;
        Ok(split_tables(&tables.context("This machine has no ACPI tables.")?))
    }

    /// Where the host cannot read QEMU's private ACPI block, use the checksummed
    /// tables that UEFI installed in guest RAM. Never follow a pointer into MMIO.
    fn installed_tables(&self) -> Result<Vec<AcpiTable>> {
        let view = self.view()?;
        let read = |at: u64, len: usize| -> Option<Vec<u8>> {
            let region = view.region(at)?;
            if region.kind != super::Kind::Ram || at.checked_add(len as u64 - 1)? > region.last {
                return None;
            }
            let mut bytes = vec![0; len];
            view.read_content(region, at, &mut bytes).ok()?;
            Some(bytes)
        };
        let mut budget = 16 << 20;
        let mut table = |at| -> Option<Vec<u8>> {
            let length = number(&read(at, 36)?, 4)? as usize;
            if !(36..=budget).contains(&length) {
                return None;
            }
            budget -= length;
            let bytes = read(at, length)?;
            if number(&bytes, 4)? as usize != length {
                return None;
            }
            (bytes.iter().copied().fold(0u8, u8::wrapping_add) == 0).then_some(bytes)
        };
        let ram = view.regions().iter().filter(|r| r.kind == super::Kind::Ram && r.start < 1 << 32);
        for window in ram.rev().flat_map(|r| acpi_windows(r.start, r.last.saturating_add(1))) {
            for at in self.search(b"XSDT", window, 64)? {
                let Some(root) = table(at) else { continue };
                if !root.starts_with(b"XSDT") || root.len() > 36 + 256 * 8 || !(root.len() - 36).is_multiple_of(8) {
                    continue;
                }
                let mut found = Vec::new();
                for address in root[36..].as_chunks::<8>().0 {
                    let Some(bytes) = table(u64::from_le_bytes(*address)) else { continue };
                    if bytes.starts_with(b"FACP") {
                        let extended = bytes.get(140..148).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
                        let dsdt = extended.filter(|p| *p != 0).or_else(|| number(&bytes, 40).map(u64::from));
                        if let Some(data) = dsdt.and_then(&mut table).filter(|b| b.starts_with(b"DSDT")) {
                            found.extend(split_tables(&data));
                        }
                    }
                    found.extend(split_tables(&bytes));
                }
                if found.iter().any(|t| t.signature == "FACP") {
                    return Ok(found);
                }
            }
        }
        bail!("No installed ACPI tables were found in guest RAM.")
    }

    /// The content of a piece of memory inside QEMU, whether the guest sees it at the moment or not.
    fn read_block(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        let blocks = self.monitor(None, "info ramblock")?;
        let Some(line) = blocks.lines().find(|l| l.split_whitespace().next() == Some(name)) else { return Ok(None) };
        let numbers = line.split_whitespace().filter_map(|w| u64::from_str_radix(w.strip_prefix("0x")?, 16).ok());
        let [_, used, _, host] = numbers.collect::<Vec<_>>()[..] else {
            bail!("QEMU describes its memory in an unknown way.")
        };
        let mut bytes = vec![0; (used as usize).min(limit)];
        // Only QEMU has it, and the guest does not see it, so the test channel does not reach it either.
        let refused = || {
            "This computer does not let EmuPilot Workstation into the memory of QEMU, where this is. It works on Windows \
             and Linux."
        };
        Memory::of(self.session.pid()).and_then(|m| m.read(host, &mut bytes)).with_context(refused)?;
        Ok(Some(bytes))
    }

    /// Writes the device tree of an ARM machine to a file in the VM's folder.
    pub fn save_device_tree(&self) -> Result<PathBuf> {
        ensure!(self.arch == Arch::Aarch64, "PCs have no device tree. Look at the ACPI tables instead.");
        let path = self.vm.capture_folder()?.join("machine.dtb");
        let name = path.to_string_lossy().replace('\\', "/");
        let answer = self.monitor(None, &format!("dumpdtb \"{name}\""))?;
        ensure!(path.is_file(), "QEMU could not write the device tree: {answer}");
        Ok(path)
    }

    fn variable_chip(&self) -> Result<Vec<u8>> {
        // The guest cannot read the chip while it writes to it, but it is still there. Only its start is in use.
        let name = if self.arch == Arch::Aarch64 { "virt.flash1" } else { "system.flash1" };
        if !cfg!(target_os = "macos") {
            return self.read_block(name, 4 << 20)?.context("This machine's firmware keeps no variables.");
        }
        let view = self.view()?;
        let chip = view
            .regions()
            .iter()
            .find(|r| r.name == name && r.kind == super::Kind::Flash)
            .context("The firmware variable flash is missing or busy.")?;
        let mut bytes = vec![0; (chip.last - chip.start + 1).min(4 << 20) as usize];
        view.read_content(chip, chip.start, &mut bytes)?;
        Ok(bytes)
    }
}

impl Vm {
    /// The UEFI variables, of a running guest too.
    pub fn firmware_variables(self: &Arc<Self>) -> Result<Vec<Variable>> {
        let chip = match self.hardware() {
            Ok(hardware) => hardware.variable_chip()?,
            Err(_) => self.stored_chip()?,
        };
        Ok(Store::find(&chip)?.read(&chip))
    }

    fn stored_chip(&self) -> Result<Vec<u8>> {
        let qemu = self.env.qemu()?;
        let (stored, raw) = (self.nvram_file(), format!("{}.raw", self.nvram_file()));
        ensure!(
            self.folder().join(&stored).is_file(),
            "The firmware has not stored anything yet. Power the virtual machine on once."
        );
        let images = Images { qemu: &qemu, folder: self.folder() };
        let result = images.convert(&stored, &raw, "raw", "", &|_| {});
        let bytes = result.and_then(|()| Ok(std::fs::read(self.folder().join(&raw))?));
        let _ = std::fs::remove_file(self.folder().join(&raw));
        bytes
    }

    /// Starts the machine with another firmware from now on, or with the usual one.
    pub fn replace_firmware(&self, image: Option<&[u8]>) -> Result<()> {
        const NAME: &str = "firmware.fd";
        /// What the flash chips of ARM machines hold. They refuse anything smaller.
        const ARM_CHIP: usize = 64 << 20;
        let arm = self.status().config.arch == Arch::Aarch64;
        if let Some(image) = image {
            ensure!(!image.is_empty(), "The firmware image is empty.");
            ensure!(image.len() <= if arm { ARM_CHIP } else { 16 << 20 }, "The firmware image is too large.");
            ensure!(self.power().is_editable(), "The virtual machine must be powered off to replace its firmware.");
            let mut image = image.to_vec();
            if arm {
                image.resize(ARM_CHIP, 0);
            }
            crate::model::write_atomic(&self.folder().join(NAME), &image)?;
        }
        self.edit(true, |c| c.options.board.firmware = image.map(|_| NAME.to_owned()))?;
        if image.is_none() {
            let _ = std::fs::remove_file(self.folder().join(NAME));
        }
        Ok(())
    }

    /// A file that firmware and drivers can ask QEMU for by a name such as `opt/org.example/x`. Without content it
    /// is taken away.
    pub fn set_config_file(&self, name: &str, content: Option<&[u8]>) -> Result<()> {
        let old = self.status().config.options.board.config_files.get(name).cloned();
        ensure!(content.is_some() || old.is_some(), "There is no file '{name}'.");
        let new = content.map(|content| self.keep_board_file("bin", content)).transpose()?;
        self.edit_board(new.as_ref(), |board| match &new {
            Some(file) => drop(board.config_files.insert(name.to_owned(), file.clone())),
            None => drop(board.config_files.remove(name)),
        })?;
        if let Some(old) = old {
            let _ = std::fs::remove_file(self.folder().join(old));
        }
        Ok(())
    }

    /// Adds a table to those that describe a PC, and returns the name of its file.
    pub fn add_acpi_table(&self, table: &[u8]) -> Result<String> {
        let whole = number(table, 4).is_some_and(|length| length as usize == table.len()) && table.len() >= 36;
        ensure!(whole, "This is not an ACPI table with its header of 36 bytes.");
        let file = self.keep_board_file("aml", table)?;
        self.edit_board(Some(&file), |board| board.acpi_tables.push(file.clone()))?;
        Ok(file)
    }

    pub fn remove_acpi_table(&self, file: &str) -> Result<()> {
        let tables = self.status().config.options.board.acpi_tables;
        ensure!(tables.iter().any(|t| t == file), "There is no added table '{file}'. There are {tables:?}.");
        self.edit_board(None, |board| board.acpi_tables.retain(|t| t != file))?;
        let _ = std::fs::remove_file(self.folder().join(file));
        Ok(())
    }

    fn keep_board_file(&self, extension: &str, content: &[u8]) -> Result<String> {
        ensure!(self.power().is_editable(), "The virtual machine must be powered off to change its firmware.");
        ensure!(content.len() <= 16 << 20, "This is too large. At most 16 MB are possible.");
        let names = (1..).map(|n| format!("board-{n}.{extension}"));
        let name = names.into_iter().find(|n| !self.folder().join(n).exists()).unwrap();
        crate::model::write_atomic(&self.folder().join(&name), content)?;
        Ok(name)
    }

    /// `new` is a file that is only there for this change.
    fn edit_board(&self, new: Option<&String>, change: impl FnOnce(&mut Board)) -> Result<()> {
        let result = self.edit(true, |c| change(&mut c.options.board));
        if let (Err(_), Some(file)) = (&result, new) {
            let _ = std::fs::remove_file(self.folder().join(file));
        }
        result
    }

    /// Changes the UEFI variables of a machine that is off. A running one would not notice, and later overwrite it.
    pub fn edit_firmware_variables(&self, change: impl FnOnce(&mut Vec<Variable>) -> Result<()>) -> Result<()> {
        let _operation = self.begin("Changing firmware variables")?;
        if !self.power().is_editable() {
            bail!("The virtual machine must be powered off to change firmware variables from outside.");
        }
        let mut chip = self.stored_chip()?;
        let store = Store::find(&chip)?;
        let mut variables = store.read(&chip);
        change(&mut variables)?;
        store.write(&mut chip, &variables)?;

        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let (stored, raw) = (self.nvram_file(), format!("{}.raw", self.nvram_file()));
        let new = format!("{stored}.new");
        let write = || {
            std::fs::write(self.folder().join(&raw), &chip)?;
            images.convert(&raw, &new, "qcow2", "", &|_| {})?;
            std::fs::rename(self.folder().join(&new), self.folder().join(&stored))?;
            Ok(())
        };
        let result = write();
        let _ = std::fs::remove_file(self.folder().join(&raw));
        let _ = std::fs::remove_file(self.folder().join(&new));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acpi_search_covers_both_firmware_layouts_without_scanning_the_guest() {
        let ranges: Vec<_> = acpi_windows(0x4000_0000, 0x6000_0000).collect();
        assert!(ranges[0].contains(&0x47ff_3f18));
        assert!(ranges[1].contains(&0x5fff_0000));
        assert!(ranges.iter().map(|r| r.end - r.start).sum::<u64>() <= 130 << 20);
        assert_eq!(acpi_windows(0, 64 << 20).count(), 1);
    }

    fn chip(authenticated: bool) -> Vec<u8> {
        let mut chip = vec![0xFF; 4096];
        chip[0x28..0x2C].copy_from_slice(b"_FVH");
        chip[0x30..0x32].copy_from_slice(&72u16.to_le_bytes());
        let kind = if authenticated { AUTHENTICATED_STORE } else { PLAIN_STORE };
        chip[72..88].copy_from_slice(&kind.to_bytes_le());
        chip[88..92].copy_from_slice(&2048u32.to_le_bytes());
        chip
    }

    #[test]
    fn variables_survive_a_round_trip() {
        for authenticated in [true, false] {
            let mut chip = chip(authenticated);
            let store = Store::find(&chip).unwrap();
            assert!(store.read(&chip).is_empty());
            let variables = [
                Variable::new("BootOrder", GLOBAL, 7, vec![1, 0, 0, 0]),
                Variable::new("Odd", Uuid::from_u128(5), 3, vec![9; 5]),
                Variable::new("Boot0001", GLOBAL, 7, b"\x01\0\0\0\x04\0D\0i\0s\0k\0\0\0\x7f\xff\x04\0".to_vec()),
            ];
            store.write(&mut chip, &variables).unwrap();
            assert_eq!(store.read(&chip), variables);
            assert_eq!(variables[0].meaning().unwrap(), "Boot0001, Boot0000");
            assert_eq!(variables[2].meaning().unwrap(), "Disk");
            assert_eq!((variables[0].access().as_str(), variables[1].meaning()), ("NV+BS+RT", None));
            assert!(store.write(&mut chip, &[Variable::new("Big", GLOBAL, 7, vec![0; 2048])]).is_err());
        }
        assert!(Store::find(&vec![0; 4096]).is_err());
    }

    #[test]
    fn deleted_and_replaced_variables_do_not_count() {
        let mut chip = chip(true);
        let store = Store::find(&chip).unwrap();
        let old = Variable::new("A", GLOBAL, 7, vec![1]);
        let new = Variable::new("A", GLOBAL, 7, vec![2]);
        store.write(&mut chip, &[old, new.clone(), Variable::new("B", GLOBAL, 7, vec![3])]).unwrap();
        let states: Vec<usize> =
            (store.start..store.end).filter(|at| chip[*at..].starts_with(&[0xAA, 0x55, ADDED])).collect();
        chip[states[0] + 2] = BEING_REPLACED;
        chip[states[2] + 2] = ADDED & 0xFD;
        assert_eq!(store.read(&chip), [new]);
    }

    #[test]
    fn tables_are_found_between_padding() {
        let mut bytes = vec![0; 7];
        for name in [b"FACP", b"DSDT"] {
            bytes.extend(name);
            bytes.extend(40u32.to_le_bytes());
            bytes.extend(b"\x05\0BOCHS BXPC    ");
            bytes.resize(bytes.len() + 40 - 25, 1);
            bytes.push(0);
        }
        let tables = split_tables(&bytes);
        assert_eq!(tables.iter().map(|t| t.signature.as_str()).collect::<Vec<_>>(), ["FACP", "DSDT"]);
        assert_eq!((tables[0].revision, tables[0].oem.as_str(), tables[0].content.len()), (5, "BOCHS BXPC", 40));
    }
}
