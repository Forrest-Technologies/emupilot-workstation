//! Below the guest's operating system: processors, memory, device registers, interrupts and firmware.
//!
//! All of it is the machine that QEMU makes. Nothing here reaches the hardware or the kernel of the computer it
//! runs on, and commands that would open files or start programs there are not passed on.

pub mod atlas;
mod code;
mod cpu;
pub mod extract;
pub mod firmware;
mod gdb;
mod memory;
pub mod packets;
mod paging;
mod probe;
pub mod running;
mod tap;
mod trace;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use atlas::Home;
pub use code::Instruction;
pub use cpu::{Registers, Stop, can_change_register};
pub use gdb::Trap;
pub use memory::{Glance, Kind, MAX_READ, Region, RegionCoverage, Space, View, mapped_size};
use probe::Probe;
pub use trace::Recording;

use crate::model::Arch;
use crate::plan::Sockets;
use crate::vm::{Session, Vm};

/// What is kept between uses while a VM runs.
#[derive(Default)]
pub struct Bench {
    probe: Mutex<Option<Probe>>,
    /// The page table that was found last.
    table: Mutex<Option<u64>>,
    /// The one of the kernel, which stays the same until it starts anew, and an address that shows whether it has.
    kernel: Mutex<Option<(u64, u64)>>,
    debugging: Mutex<()>,
    is_debugging: AtomicBool,
    /// The one that is.
    debugs: Mutex<Option<ThreadId>>,
    recordings: trace::Recordings,
    /// What is in system registers of an ARM processor that stay the same, while it must not be stopped to ask it.
    steady: Mutex<HashMap<String, u64>>,
    /// Numbers of the system registers of an ARM processor.
    system: Mutex<HashMap<String, u32>>,
    journal: Mutex<Vec<atlas::Change>>,
    /// What programs have in memory, from the last look.
    known: running::Known,
}

impl Bench {
    pub(crate) fn is_debugging(&self) -> bool {
        self.is_debugging.load(Ordering::SeqCst)
    }
}

pub struct Hardware {
    vm: Arc<Vm>,
    session: Arc<Session>,
    sockets: Sockets,
    arch: Arch,
    cpus: u32,
    /// Whose changes go into the journal, see [`Hardware::signed`].
    who: Option<String>,
}

impl Vm {
    pub fn capture_folder(&self) -> Result<PathBuf> {
        let folder = self.folder().join(CAPTURES);
        std::fs::create_dir_all(&folder).with_context(|| format!("creating the folder {}", folder.display()))?;
        Ok(folder)
    }

    /// The hardware of a machine that is powered on.
    pub fn hardware(self: &Arc<Self>) -> Result<Hardware> {
        let session = self.live()?;
        let (arch, cpus, _) = self.processor_info();
        Ok(Hardware {
            vm: self.clone(),
            session,
            sockets: Sockets::new(&self.env.run_dir, self.id),
            arch,
            cpus,
            who: None,
        })
    }
}

/// Where recordings and copies of memory go, in the folder of the VM.
pub(crate) const CAPTURES: &str = "captures";

/// Nobody else debugs while this exists.
struct Debugging<'a> {
    hardware: &'a Hardware,
    _alone: MutexGuard<'a, ()>,
}

impl Drop for Debugging<'_> {
    fn drop(&mut self) {
        *self.hardware.session.bench.debugs.lock().unwrap() = None;
        self.hardware.session.bench.is_debugging.store(false, Ordering::SeqCst);
        if let Ok(paused) = self.hardware.is_paused() {
            self.hardware.vm.notice_pause(paused);
        }
    }
}

/// A function of a PCI device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

impl std::fmt::Display for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.bus, self.device, self.function)
    }
}

impl Slot {
    /// `00:02.0`, with a segment in front that has to be zero.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix("0000:").unwrap_or(text);
        let (bus, rest) = text.split_once(':')?;
        let (device, function) = rest.split_once('.').unwrap_or((rest, "0"));
        let part = |text: &str| u8::from_str_radix(text, 16).ok();
        let slot = Self { bus: part(bus)?, device: part(device)?, function: part(function)? };
        (slot.device < 32 && slot.function < 8).then_some(slot)
    }

    fn offset(self) -> u64 {
        (self.bus as u64) << 20 | (self.device as u64) << 15 | (self.function as u64) << 12
    }
}

/// A property of an object inside QEMU.
#[derive(Debug, Clone, Serialize)]
pub struct Property {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub value: Value,
}

impl Hardware {
    pub fn arch(&self) -> Arch {
        self.arch
    }

    fn debugging(&self) -> Debugging<'_> {
        let alone = self.session.bench.debugging.lock().unwrap();
        self.session.bench.is_debugging.store(true, Ordering::SeqCst);
        *self.session.bench.debugs.lock().unwrap() = Some(std::thread::current().id());
        Debugging { hardware: self, _alone: alone }
    }

    /// Whether this is the thread that is debugging. Then the guest does not have to be stopped once more.
    fn is_mine(&self) -> bool {
        *self.session.bench.debugs.lock().unwrap() == Some(std::thread::current().id())
    }

    /// Asks QEMU's monitor for people. `cpu` matters to commands about a processor.
    fn monitor(&self, cpu: Option<u32>, command: &str) -> Result<String> {
        let mut arguments = json!({ "command-line": command });
        if let Some(cpu) = cpu {
            arguments["cpu-index"] = cpu.into();
        }
        let answer = self.monitor_reply(arguments)?;
        let Value::String(answer) = answer else { return Ok(String::new()) };
        let mut text = if answer.contains('\r') { answer.replace('\r', "") } else { answer };
        text.truncate(text.trim_end().len());
        Ok(text)
    }

    fn monitor_reply(&self, arguments: Value) -> Result<Value> {
        // On ARM HVF, cpu_dump_state can wait for a vCPU that is itself
        // waiting for the main loop to finish a virtio GPU reset.
        #[cfg(target_os = "macos")]
        if self.arch == Arch::Aarch64
            && self.session.accel == crate::host::Accel::Hvf
            && arguments["command-line"].as_str().is_some_and(reads_registers)
        {
            return self.session.qmp.paused_monitor(arguments);
        }
        self.session.qmp.execute("human-monitor-command", arguments)
    }

    /// The monitor for somebody who is not trusted with the host.
    pub fn ask_monitor(&self, cpu: Option<u32>, command: &str) -> Result<String> {
        ensure!(is_harmless(command), "Only these monitor commands are available: {}.", HARMLESS.join(", "));
        self.monitor(cpu, command)
    }

    fn with_probe<T>(&self, work: impl FnOnce(&mut Probe) -> Result<T>) -> Result<T> {
        let mut slot = self.session.bench.probe.lock().unwrap();
        if slot.is_none() {
            *slot = Some(Probe::open(&self.session.qmp, &self.sockets.probe())?);
        }
        let result = work(slot.as_mut().unwrap());
        if result.is_err() {
            // Answers could be out of step now.
            *slot = None;
        }
        result
    }

    /// `width` is 1, 2 or 4 bytes.
    pub fn port_in(&self, port: u16, width: u8) -> Result<u64> {
        self.need_ports()?;
        self.with_probe(|p| p.port_in(port, width))
    }

    pub fn port_out(&self, port: u16, width: u8, value: u64) -> Result<()> {
        self.need_ports()?;
        let bytes = value.to_le_bytes();
        let home = || Ok(Home::Port { port, width });
        self.noted(home, bytes.get(..width as usize).unwrap_or(&bytes), || self.put_port(port, width, value))
    }

    fn put_port(&self, port: u16, width: u8, value: u64) -> Result<()> {
        self.with_probe(|p| p.port_out(port, width, value))
    }

    fn need_ports(&self) -> Result<()> {
        ensure!(self.arch == Arch::X86_64, "ARM machines have no I/O ports. Their devices are in the memory map.");
        Ok(())
    }

    /// The PCI devices with their addresses, as QEMU describes them.
    pub fn pci_devices(&self) -> Result<Vec<Value>> {
        let buses = self.session.qmp.execute("query-pci", Value::Null)?;
        let mut found = Vec::new();
        for bus in buses.as_array().into_iter().flatten() {
            collect_devices(&bus["devices"], &mut found);
        }
        Ok(found)
    }

    /// Reads from the 4096 bytes of configuration space of a PCI device.
    pub fn read_config(&self, slot: Slot, offset: u32, length: usize) -> Result<Vec<u8>> {
        let start = (offset & !3) as usize;
        let end = (offset as usize + length).next_multiple_of(4);
        ensure!(end <= 4096, "The configuration space of a PCI device has 4096 bytes.");
        let mut bytes = Vec::with_capacity(end - start);
        for at in (start..end).step_by(4) {
            bytes.extend((self.config_word(slot, at as u32, None)? as u32).to_le_bytes());
        }
        let skipped = offset as usize - start;
        Ok(bytes[skipped..skipped + length].to_vec())
    }

    /// Writes 1, 2 or 4 bytes of configuration space.
    pub fn write_config(&self, slot: Slot, offset: u32, width: u8, value: u32) -> Result<()> {
        ensure!(
            matches!(width, 1 | 2 | 4) && offset.is_multiple_of(width as u32),
            "Write 1, 2 or 4 bytes at a multiple of that."
        );
        ensure!(offset < 4096, "The configuration space of a PCI device has 4096 bytes.");
        let home = || Ok(Home::Config { slot, offset, width });
        self.noted(home, &value.to_le_bytes()[..width as usize], || self.put_config(slot, offset, width, value))
    }

    fn put_config(&self, slot: Slot, offset: u32, width: u8, value: u32) -> Result<()> {
        self.config_word(slot, offset, Some((width, value))).map(drop)
    }

    fn config_word(&self, slot: Slot, offset: u32, write: Option<(u8, u32)>) -> Result<u64> {
        let map = self.map(false)?;
        let window = map.iter().find(|r| r.name.contains("mmcfg") || r.name.contains("ecam"));
        if let Some(window) = window {
            let at = window.start + slot.offset() + offset as u64;
            ensure!(at <= window.last, "This machine has no PCI bus {:#x}.", slot.bus);
            return self.with_probe(|p| match write {
                Some((width, value)) => p.write(at, width, value as u64).map(|()| 0),
                None => p.read(at, 4),
            });
        }
        // PCs also have a pair of ports for the first 256 bytes, and only that until the firmware is done.
        self.need_ports()?;
        ensure!(offset < 256, "The firmware has not set up access to more than 256 bytes.");
        let address = 0x8000_0000 | slot.offset() as u32 >> 4 | offset & 0xFC;
        self.with_probe(|p| {
            p.port_out(0xCF8, 4, address as u64)?;
            match write {
                Some((width, value)) => p.port_out(0xCFC + (offset & 3) as u16, width, value as u64).map(|()| 0),
                None => p.port_in(0xCFC, 4),
            }
        })
    }

    /// Sets a line of the interrupt controller, as a device wired to it would. Numbers are those of the I/O APIC
    /// in a PC and of shared peripheral interrupts (SPI) on ARM.
    pub fn set_interrupt(&self, line: u32, high: bool) -> Result<()> {
        let (kind, count) = if self.arch == Arch::Aarch64 { ("gicv3", None) } else { ("ioapic", Some(24)) };
        let device = self.find_device(|k| k.contains(kind) && !k.contains("its") && !k.contains("gicv2m"))?;
        let device = device.context("The interrupt controller was not found.")?;
        let lines = self.session.qmp.execute("qom-list", json!({ "path": device }))?;
        let name = format!("unnamed-gpio-in[{line}]");
        let exists = lines.as_array().is_some_and(|l| l.iter().any(|p| p["name"] == name.as_str()));
        ensure!(exists && count.is_none_or(|c| line < c), "This machine has no interrupt line {line}.");
        self.with_probe(|p| p.set_line(&device, line, high))
    }

    /// The interrupt nobody can ignore, for which PCs have a button.
    pub fn interrupt_everything(&self) -> Result<()> {
        ensure!(self.arch == Arch::X86_64, "ARM machines have no interrupt that cannot be masked.");
        self.session.qmp.execute("inject-nmi", Value::Null).map(drop)
    }

    fn find_device(&self, wanted: impl Fn(&str) -> bool) -> Result<Option<String>> {
        // The chipset of a PC keeps some to itself, and a machine only has the place of its own chipset.
        for path in ["/machine/unattached", "/machine/q35", "/machine/i440fx"] {
            let devices = match self.session.qmp.execute("qom-list", json!({ "path": path })) {
                Err(e) if path == "/machine/unattached" => return Err(e),
                devices => devices.unwrap_or(Value::Null),
            };
            let mut devices = devices.as_array().into_iter().flatten();
            let found = devices.find_map(|d| {
                let kind = d["type"].as_str()?.strip_prefix("child<")?.strip_suffix('>')?;
                wanted(kind).then(|| format!("{path}/{}", d["name"].as_str().unwrap_or_default()))
            });
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Objects and properties at a place in QEMU's tree, such as `/machine/peripheral`.
    pub fn properties(&self, path: &str) -> Result<Vec<Property>> {
        let list = self.session.qmp.execute("qom-list", json!({ "path": path }))?;
        let list = list.as_array().context("QEMU sent no list of properties")?;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let read = |p: &Value| {
            let (name, kind) = (text(&p["name"]), text(&p["type"]));
            let has_value = !kind.starts_with("child<");
            let arguments = json!({ "path": path, "property": name });
            let value = has_value.then(|| self.session.qmp.execute("qom-get", arguments).unwrap_or(Value::Null));
            Property { name, kind, value: value.unwrap_or(Value::Null) }
        };
        Ok(list.iter().map(read).collect())
    }

    pub fn set_property(&self, path: &str, property: &str, value: Value) -> Result<()> {
        ensure!(path.starts_with("/machine"), "Only properties of the machine and its devices can be changed.");
        let arguments = json!({ "path": path, "property": property, "value": value });
        self.session.qmp.execute("qom-set", arguments).map(drop)
    }

    /// Writes a range of the machine's memory to a file in the VM's folder and returns its path.
    pub fn save_memory(&self, first: u64, length: u64, name: &str) -> Result<PathBuf> {
        use std::io::Write;
        ensure!(is_plain_name(name), "Use a file name without a folder.");
        let path = self.vm.capture_folder()?.join(name);
        let mut file = std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        let mut done = 0;
        while done < length {
            let piece = (length - done).min(4 << 20) as usize;
            file.write_all(&self.read(Space::Physical, first + done, piece, 4)?)?;
            done += piece as u64;
        }
        Ok(path)
    }
}

pub(crate) fn is_plain_name(name: &str) -> bool {
    crate::model::validate_name(name).is_ok() && !name.starts_with('.')
}

fn collect_devices(devices: &Value, found: &mut Vec<Value>) {
    for device in devices.as_array().into_iter().flatten() {
        let mut device = device.clone();
        let behind = device["pci_bridge"]["devices"].take();
        found.push(device);
        collect_devices(&behind, found);
    }
}

/// Commands that only look, or only touch the guest.
const HARMLESS: [&str; 8] = ["info", "x", "xp", "print", "gva2gpa", "qom-list", "qom-get", "help"];

#[cfg(any(target_os = "macos", test))]
fn reads_registers(command: &str) -> bool {
    let mut words = command.split_ascii_whitespace();
    words.next() == Some("info") && words.next() == Some("registers")
}

fn is_harmless(command: &str) -> bool {
    let word = command.trim_start().split([' ', '/', '\t']).next().unwrap_or("");
    // One command each time: the monitor takes the rest of the line as arguments.
    HARMLESS.contains(&word) && !command.contains(['\n', '\r', ';'])
}

/// Reads numbers as people write addresses: `0x1000`, `ffff8000_12345678h`, `4096`.
pub fn parse_address(text: &str) -> Result<u64> {
    let plain: String = text.trim().chars().filter(|c| !matches!(c, '_' | '`' | '\'')).collect();
    let digits = plain.strip_prefix("0x").or_else(|| plain.strip_prefix("0X")).or_else(|| plain.strip_suffix('h'));
    let number = match digits {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => plain.parse().ok().or_else(|| u64::from_str_radix(&plain, 16).ok().filter(|_| plain.len() >= 8)),
    };
    match number {
        Some(number) => Ok(number),
        None => bail!("'{text}' is not an address. Write it like 0x80000000."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_register_dumps_with_cpu_options_and_whitespace() {
        assert!(reads_registers("info registers"));
        assert!(reads_registers("  info\tregisters -a"));
        assert!(!reads_registers("info cpus"));
        assert!(!reads_registers("help info registers"));
    }

    #[test]
    fn untrusted_commands_only_look() {
        for allowed in ["info mtree -f", "xp /4i 0x1000", "x/3i 0", "  info pci"] {
            assert!(is_harmless(allowed), "{allowed}");
        }
        for refused in
            ["migrate exec:calc", "screendump c:/x", "quit", "information", "info pci\nquit", "", "logfile a"]
        {
            assert!(!is_harmless(refused), "{refused}");
        }
    }

    #[test]
    fn reads_addresses_and_slots() {
        assert_eq!(parse_address("0x40080000").unwrap(), 0x4008_0000);
        assert_eq!(parse_address("fffff800`12345678").unwrap(), 0xffff_f800_1234_5678);
        assert_eq!(parse_address("4096").unwrap(), 4096);
        assert!(parse_address("main").is_err() && parse_address("").is_err());
        assert_eq!(Slot::parse("00:1f.2"), Some(Slot { bus: 0, device: 31, function: 2 }));
        assert_eq!(Slot::parse("0000:01:00"), Some(Slot { bus: 1, device: 0, function: 0 }));
        assert!(Slot::parse("00:20.0").is_none() && Slot::parse("nvme").is_none());
        assert_eq!(Slot { bus: 1, device: 2, function: 3 }.offset(), 0x11_3000);
    }

    #[test]
    fn devices_behind_bridges_are_listed_too() {
        let mut found = Vec::new();
        let bus = json!([{ "slot": 1, "pci_bridge": { "bus": {}, "devices": [{ "slot": 0 }] } }, { "slot": 2 }]);
        collect_devices(&bus, &mut found);
        assert_eq!(found.iter().map(|d| d["slot"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 0, 2]);
    }
}
