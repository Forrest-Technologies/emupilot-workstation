//! Below the operating system of a guest: processors, memory, devices, firmware, and recordings of all that.

use std::collections::VecDeque;
use std::fmt::Write;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::base64;
use emupilot_core::hardware::extract::{Form as FileForm, Wanted};
use emupilot_core::hardware::firmware::{GLOBAL, Variable};
use emupilot_core::hardware::running::Running;
use emupilot_core::hardware::{Hardware, Kind, Slot, Space, Trap, packets, parse_address};
use emupilot_core::model::{Arch, IDENTITY};
use emupilot_core::vm::{Power, Vm};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Call, Effect, Reply, Tool, shortened, size, tool};
use crate::devicetree;

/// Bytes shown in one answer.
const MOST_SHOWN: u64 = 64 << 10;
/// What is looked through of a recording.
const MOST_RECORDED: u64 = 512 << 20;
/// Recordings of packets are read as a whole.
const MOST_PACKETS: u64 = 128 << 20;

pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "processor",
            "Examine and control the processors",
            "Works on the virtual processors at every privilege level, kernel and firmware included, unnoticed by the \
             guest: registers, disassemble, step, run_until an instruction is reached or memory is touched, \
             set_register, and backtrace, which says who called what a processor is doing, by name.\n\
             Addresses are numbers, registers, symbols, and names that stay wherever things are loaded, such as \
             `kernel32!CreateFileW` or `libc+0x1234`, in `program` or in what `cpu` is running.\n\
             step and a run_until that arrives leave the guest paused; go on with set_power (resume). Changing \
             registers and watching memory need a virtual machine with emulated processors (change_vm, emulate).",
            Effect::Changes,
            processor,
        )
        .below(),
        tool(
            "memory",
            "Examine and change memory",
            "Works on the whole memory of the virtual machine, unnoticed by the guest: map lists what is where, read, \
             write, search for bytes or text, translate virtual addresses, and save a range to a file. Physical \
             addresses include the registers of devices. Virtual addresses are those of `program`, or of what `cpu` is \
             running. search then looks through that program only and names what each place belongs to. They can be \
             names such as `libc!malloc+0x10`; see `extract`.",
            Effect::Destroys,
            memory,
        )
        .below(),
        tool(
            "devices",
            "Examine and control devices",
            "Works on the virtual hardware: pci lists devices, read_config and write_config use their configuration \
             space, read_port and write_port the I/O ports of a PC, interrupt sets a line of the interrupt \
             controller, nmi raises the interrupt nobody can ignore. properties and set_property show and change \
             QEMU's own objects. monitor asks QEMU's monitor (info, x, xp, gva2gpa, print, qom-list, qom-get, help). \
             The registers of devices are in memory.",
            Effect::Destroys,
            devices,
        )
        .below(),
        tool(
            "firmware",
            "Examine and change the firmware",
            "Reads UEFI variables, ACPI tables and the device tree, also while the guest runs. While it is powered \
             off, sets and deletes variables, starts with another firmware image, adds ACPI tables and configuration \
             files (fw_cfg), sets the machine's SMBIOS identity, and gives emulated ARM processors the levels EL2 and \
             EL3.",
            Effect::Destroys,
            firmware,
        )
        .below(),
        tool(
            "trace",
            "Record what the hardware does",
            "Records what goes on inside the virtual hardware: events of QEMU's devices such as `pci_nvme_*` or \
             `virtio_*`, items of its log such as guest_errors, int or in_asm, and the packets of a network adapter \
             as a pcap file. events finds the names. read shows a recording, also while it goes on.",
            Effect::Changes,
            trace,
        )
        .below(),
    ]
}

// ---- Words and numbers ---------------------------------------------------------------------------------

/// Models write numbers and addresses with and without quotes.
pub(super) fn loose<'de, D: Deserializer<'de>>(source: D) -> std::result::Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(source)? {
        Value::Null => None,
        Value::String(text) => Some(text),
        other => Some(other.to_string()),
    })
}

fn loose_list<'de, D: Deserializer<'de>>(source: D) -> std::result::Result<Vec<String>, D::Error> {
    let all = match Value::deserialize(source)? {
        Value::Null => Vec::new(),
        Value::Array(all) => all,
        one => vec![one],
    };
    Ok(all.into_iter().map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned)).collect())
}

fn number(text: &str, name: &str) -> Result<u64> {
    parse_address(text).with_context(|| format!("`{name}` is not a number"))
}

/// Bytes written as `90 90`, `0x9090` or `de:ad`.
fn parse_hex(text: &str) -> Result<Vec<u8>> {
    let mut digits = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | '-' | '_')) {
        let word = word.strip_prefix("0x").or_else(|| word.strip_prefix("\\x")).unwrap_or(word);
        ensure!(word.len() == 1 || word.len().is_multiple_of(2), "Write every byte with two hexadecimal digits.");
        if word.len() == 1 {
            digits.push(0);
        }
        for c in word.chars() {
            digits.push(c.to_digit(16).with_context(|| format!("'{c}' is not a hexadecimal digit."))? as u8);
        }
    }
    Ok(digits.as_chunks::<2>().0.iter().map(|[high, low]| high << 4 | low).collect())
}

/// The bytes an agent gives in one of these ways.
fn content(bytes: Option<&str>, text: Option<&str>, wide: bool) -> Result<Vec<u8>> {
    match (bytes, text) {
        (Some(_), Some(_)) => bail!("Give either `bytes` or `text`."),
        (Some(bytes), None) => parse_hex(bytes),
        (None, Some(text)) if wide => Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        (None, Some(text)) => Ok(text.into()),
        (None, None) => bail!("Give `bytes` or `text`."),
    }
}

/// `ffff0000: 01 02 ... |..|`, 16 bytes to a line, and equal lines only once.
fn dump(bytes: &[u8], address: u64) -> String {
    let mut text = String::new();
    let (mut last, mut skipping) = (None, false);
    let count = bytes.len().div_ceil(16);
    for (i, line) in bytes.chunks(16).enumerate() {
        if last == Some(line) && i + 1 != count {
            if !skipping {
                text += "*\n";
            }
            skipping = true;
            continue;
        }
        (last, skipping) = (Some(line), false);
        let hex: Vec<_> = line.iter().map(|b| format!("{b:02x}")).collect();
        let letters: String = line.iter().map(|b| if (b' '..=b'~').contains(b) { *b as char } else { '.' }).collect();
        let _ = writeln!(text, "{:x}: {:47} |{letters}|", address.wrapping_add(i as u64 * 16), hex.join(" "));
    }
    text
}

fn words(bytes: &[u8], address: u64, width: usize) -> String {
    let mut text = String::new();
    let word = |part: &[u8]| {
        let mut whole = [0; 8];
        whole[..part.len()].copy_from_slice(part);
        format!("{:#0w$x}", u64::from_le_bytes(whole), w = width * 2 + 2)
    };
    for (i, line) in bytes.chunks(16.max(width)).enumerate() {
        let line: Vec<_> = line.chunks(width).map(word).collect();
        let _ = writeln!(text, "{:x}: {}", address.wrapping_add(i as u64 * 16), line.join(" "));
    }
    text
}

pub(super) fn paused(vm: &Vm) -> &'static str {
    if vm.power() == Power::Paused { "The guest is paused. Go on with set_power (resume)." } else { "" }
}

// ---- Processors ----------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Processor {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: ProcessorAction,
    /// Which processor, from 0.
    #[serde(default)]
    cpu: u32,
    /// For disassemble and run_until: an address such as `0xffff800012340000`, `pc`, `x30+0x10` or
    /// `kernel32!CreateFileW`. Disassembles from the next instruction when left out.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    address: Option<String>,
    /// For run_until: more addresses to stop at.
    #[serde(default, deserialize_with = "loose_list")]
    #[schemars(with = "Vec<String>")]
    more_addresses: Vec<String>,
    /// For run_until: an address in memory to watch, instead of or besides instructions.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    watch: Option<String>,
    /// For run_until: how many bytes to watch.
    #[serde(default = "eight")]
    watch_length: u32,
    /// For run_until: which use of the memory to stop at.
    #[serde(default)]
    watch_for: Access,
    /// How many instructions to list or to step, or callers to name.
    count: Option<u32>,
    /// For disassemble: `address` is physical.
    #[serde(default)]
    physical: bool,
    /// Program whose addresses and names are meant: its name, number or page table, as `extract` programs lists them.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    program: Option<String>,
    /// For set_register: such as `x0`, `sp`, `pc` or `rax`.
    register: Option<String>,
    /// For set_register.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    value: Option<String>,
    /// For run_until: how long to wait at most.
    #[serde(default = "ten")]
    timeout_seconds: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ProcessorAction {
    Registers,
    Disassemble,
    Step,
    RunUntil,
    SetRegister,
    Backtrace,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Access {
    #[default]
    Write,
    Read,
    Both,
}

fn eight() -> u32 {
    8
}

fn ten() -> u32 {
    10
}

fn processor(call: &Call, input: Processor) -> Result<Reply> {
    use ProcessorAction::*;
    let looks = matches!(input.action, Registers | Disassemble | Backtrace);
    let what = if looks { "Examining the processors" } else { "Controlling the processors" };
    let vm = call.board(input.vm.as_deref(), what, !looks)?;
    let hardware = vm.hardware()?.signed(&call.caller.name);
    let cpu = input.cpu;
    let seen = Seen::of(&hardware, input.program.as_deref(), input.physical, cpu)?;
    let place = |text: &str| seen.place(text);
    match input.action {
        Registers => Ok(Reply::text(hardware.registers(cpu)?.text)),
        Disassemble => {
            let address = place(input.address.as_deref().unwrap_or("pc"))?;
            let name = seen.name(address).map(|n| format!("{n}:\n")).unwrap_or_default();
            Ok(Reply::text(name + &hardware.disassemble(seen.space, address, input.count.unwrap_or(20))?))
        }
        Step => {
            hardware.step(cpu, input.count.unwrap_or(1))?;
            Ok(Reply::text(position(&hardware, cpu)? + paused(&vm)))
        }
        RunUntil => {
            let addresses: Vec<u64> =
                input.address.iter().chain(&input.more_addresses).map(|a| place(a)).collect::<Result<_>>()?;
            let length = input.watch_length.clamp(1, 4096);
            let trap = match input.watch_for {
                Access::Write => Trap::Write(length),
                Access::Read => Trap::Read(length),
                Access::Both => Trap::Access(length),
            };
            let watch: Vec<_> = input.watch.iter().map(|w| Ok((trap, place(w)?))).collect::<Result<_>>()?;
            let timeout = Duration::from_secs(input.timeout_seconds.clamp(1, 600) as u64);
            let Some(stop) = hardware.run_until(&addresses, &watch, timeout)? else {
                return Ok(Reply::text(format!("That did not happen within {} seconds.", timeout.as_secs())));
            };
            let mut text = match stop.watched {
                Some(watched) => format!("Processor {} has touched {watched:#x}, just before:\n", stop.cpu),
                None => {
                    let there = Seen::of(&hardware, input.program.as_deref(), false, stop.cpu);
                    let symbol = there.ok().and_then(|t| t.name(stop.address));
                    let symbol = symbol.map(|s| format!(" ({s})")).unwrap_or_default();
                    format!("Processor {} has arrived at {:#x}{symbol}.\n", stop.cpu, stop.address)
                }
            };
            text += &position(&hardware, stop.cpu)?;
            Ok(Reply::text(text + paused(&vm)))
        }
        Backtrace => {
            let callers = hardware.callers(cpu, input.count.unwrap_or(32).clamp(1, 256) as usize)?;
            let mut text = String::new();
            for (index, caller) in callers.iter().enumerate() {
                let name = caller.name.as_deref().unwrap_or_default();
                let kept = caller.kept.map(|k| format!("  (kept at {k:#x})")).unwrap_or_default();
                let _ = writeln!(text, "{index:>2}  {:#x}  {name}{kept}", caller.address);
            }
            if callers.iter().skip(1).any(|c| !c.is_certain) {
                text += "This code keeps no frames, so these are the addresses of code on the stack. Some of them are \
                         left over from calls that are done.\n";
            }
            Ok(Reply::text(text))
        }
        SetRegister => {
            let register = input.register.context("`register` is missing.")?;
            let value = place(input.value.as_deref().context("`value` is missing.")?)?;
            hardware.set_register(cpu, &register, value)?;
            Ok(Reply::text(format!("{register} is {value:#x} now.")))
        }
    }
}

/// Whose memory is meant, and what addresses in it are called.
pub(super) struct Seen<'a> {
    hardware: &'a Hardware,
    pub space: Space,
    /// What sees memory in that way. Nothing does for physical addresses.
    pub running: Option<Running>,
    cpu: u32,
}

impl<'a> Seen<'a> {
    pub fn of(hardware: &'a Hardware, program: Option<&str>, physical: bool, cpu: u32) -> Result<Self> {
        let running = match program {
            _ if physical => None,
            Some(program) => Some(hardware.running_as(program, cpu)?),
            None => Some(hardware.seen_as(Space::Virtual { cpu, table: None })),
        };
        let space = running.as_ref().map_or(Space::Physical, |r| r.space);
        Ok(Self { hardware, space, running, cpu })
    }

    /// An address from numbers, registers, symbols and the names of programs and libraries.
    pub fn place(&self, text: &str) -> Result<u64> {
        match &self.running {
            Some(running) => self.hardware.address_in(running, self.cpu, text),
            None => self.hardware.evaluate(self.cpu, text),
        }
    }

    /// What an address belongs to, as a name that is the same the next time: `libc.so!malloc+0x10`.
    pub fn name(&self, address: u64) -> Option<String> {
        let running = self.running.as_ref()?;
        self.hardware.symbol_at(address).or_else(|| self.hardware.name_of(running, address))
    }
}

/// The next instructions of a processor, and its registers.
fn position(hardware: &Hardware, cpu: u32) -> Result<String> {
    let registers = hardware.registers(cpu)?;
    let next = hardware.disassemble(Space::Virtual { cpu, table: None }, registers.position(), 5);
    let next = next.unwrap_or_else(|e| format!("The next instruction is at {:#x}. {e:#}", registers.position()));
    Ok(format!("{}\n\n{}\n", next.trim_end(), registers.text))
}

// ---- Memory --------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Memory {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: MemoryAction,
    /// Where, such as `0x40000000`, `sp+0x20` or `libc!malloc`. For search and save, where to begin.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    address: Option<String>,
    /// Which addresses are meant. For translate always virtual. Virtual with `program`.
    #[serde(default)]
    space: Which,
    /// Processor whose virtual addresses are meant.
    #[serde(default)]
    cpu: u32,
    /// Program whose virtual addresses are meant: its name, number or page table, as `extract` programs lists them.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    program: Option<String>,
    /// For read and save: how many bytes. For search: how far. Everything when left out, and 256 bytes for read.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    length: Option<String>,
    /// How to show what is read.
    #[serde(default, rename = "as")]
    form: Form,
    /// Size of words, and of accesses to registers of devices: 1, 2, 4 or 8 bytes.
    #[serde(default = "four")]
    width: u8,
    /// For write and search: bytes in hexadecimal, such as `1f 20 03 d5`.
    bytes: Option<String>,
    /// For write and search: text instead of bytes.
    text: Option<String>,
    /// Whether text has 2 bytes for each character, as Windows stores it.
    #[serde(default)]
    wide: bool,
    /// For search: the most places to report.
    #[serde(default = "twenty")]
    limit: u32,
    /// For map: only regions with this in their name. For save: name of the file.
    name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum MemoryAction {
    Map,
    Read,
    Write,
    Search,
    Translate,
    Save,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Which {
    #[default]
    Physical,
    Virtual,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Form {
    #[default]
    Dump,
    Words,
    Text,
    Base64,
}

fn four() -> u8 {
    4
}

fn twenty() -> u32 {
    20
}

fn memory(call: &Call, input: Memory) -> Result<Reply> {
    use MemoryAction::*;
    let acts = input.action == Write;
    let vm = call.board(input.vm.as_deref(), if acts { "Changing memory" } else { "Examining memory" }, acts)?;
    let hardware = vm.hardware()?.signed(&call.caller.name);
    let cpu = input.cpu;
    let is_physical = input.program.is_none() && input.space == Which::Physical && input.action != Translate;
    let seen = Seen::of(&hardware, input.program.as_deref(), is_physical, cpu)?;
    let place = |text: Option<&String>| seen.place(text.context("`address` is missing.")?);
    let space = seen.space;
    let length = input.length.as_deref().map(|l| number(l, "length")).transpose()?;
    ensure!(matches!(input.width, 1 | 2 | 4 | 8), "`width` is 1, 2, 4 or 8.");
    match input.action {
        Map => {
            let filter = input.name.unwrap_or_default().to_lowercase();
            let mut lines = Vec::new();
            for (ports, regions) in [(false, hardware.map(false)?), (true, hardware.map(true).unwrap_or_default())] {
                for region in regions.iter().filter(|r| r.name.to_lowercase().contains(&filter)) {
                    let kind = match region.kind {
                        _ if ports => "ports",
                        Kind::Ram => "ram",
                        Kind::Rom => "rom",
                        Kind::Flash => "flash",
                        Kind::Device => "device",
                    };
                    lines.push(format!("{:#x} to {:#x} {kind} {}", region.start, region.last, region.name));
                }
            }
            Ok(Reply::text(if lines.is_empty() { "Nothing has that name.".into() } else { lines.join("\n") }))
        }
        Read => {
            let address = place(input.address.as_ref())?;
            let length = length.unwrap_or(256);
            ensure!(length <= MOST_SHOWN, "Read at most {MOST_SHOWN} bytes at a time, or use save.");
            let bytes = hardware.read(space, address, length as usize, input.width)?;
            let name = seen.name(address).map(|n| format!("{n}:\n")).unwrap_or_default();
            Ok(Reply::text(match input.form {
                Form::Dump => name + &dump(&bytes, address),
                Form::Words => name + &words(&bytes, address, input.width as usize),
                Form::Text if input.wide => {
                    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                    until_end(&String::from_utf16_lossy(&units))
                }
                Form::Text => until_end(&String::from_utf8_lossy(&bytes)),
                Form::Base64 => base64::encode(&bytes),
            }))
        }
        Write => {
            let address = place(input.address.as_ref())?;
            let bytes = content(input.bytes.as_deref(), input.text.as_deref(), input.wide)?;
            hardware.write(space, address, &bytes, input.width)?;
            Ok(Reply::text(format!("{} written to {address:#x}.", size(bytes.len() as u64))))
        }
        Search => {
            let start = input.address.as_ref().map(|a| place(Some(a))).transpose()?;
            let end = length.map_or(u64::MAX, |l| start.unwrap_or(0).saturating_add(l));
            // Without a place to begin at or an end, a program is searched where it keeps what is its own.
            let within = (start.is_some() || length.is_some()).then(|| start.unwrap_or(0)..end);
            let pattern = content(input.bytes.as_deref(), input.text.as_deref(), input.wide)?;
            let limit = input.limit.clamp(1, 1000) as usize;
            call.tell("Searching the memory");
            let found = hardware.search_in(space, &pattern, within, limit)?;
            let mut text = String::new();
            for at in &found {
                // What is around it often says what it is.
                let from = at.saturating_sub(16) & !15;
                let around = hardware.glance(space, from, 64).map(|g| dump(&g.bytes, from)).unwrap_or_default();
                let name = seen.name(*at).map(|n| format!("  {n}")).unwrap_or_default();
                let _ = write!(text, "{at:#x}{name}\n{around}");
            }
            if found.is_empty() {
                text = match space {
                    Space::Physical => "It is nowhere in memory.".into(),
                    Space::Virtual { .. } => "It is nowhere in the memory of this program.".into(),
                };
            } else if found.len() == limit {
                text += "There may be more. Raise `limit`, or begin after the last one.";
            }
            Ok(Reply::text(text))
        }
        Translate => {
            let address = place(input.address.as_ref())?;
            let table = if let Space::Virtual { table, .. } = space { table } else { None };
            let mapping = hardware.translate(&hardware.view()?, cpu, table, address)?;
            Ok(Reply::text(format!(
                "{address:#x} is at the physical address {:#x}, and {} bytes from there on belong to the same page.",
                mapping.physical, mapping.left
            )))
        }
        Save => {
            let start = place(input.address.as_ref())?;
            let length = length.context("`length` is missing.")?;
            let name = input.name.unwrap_or_else(|| format!("memory-{start:x}.bin"));
            call.tell("Saving the memory");
            if space == Space::Physical {
                let file = hardware.save_memory(start, length, &name)?;
                return Ok(Reply::text(format!("Saved to {} on this computer.", file.display())));
            }
            let wanted = Wanted { space, start, length: Some(length), form: FileForm::Raw, entry: None };
            let extracted = hardware.extract(&wanted)?;
            let file = hardware.keep(Some(&name), &extracted)?;
            let mut text = format!("Saved to {} on this computer.", file.display());
            for note in &extracted.notes {
                let _ = write!(text, "\n{note}");
            }
            Ok(Reply::text(text))
        }
    }
}

/// A text in memory ends with a zero.
fn until_end(text: &str) -> String {
    text.split('\0').next().unwrap_or_default().to_owned()
}

// ---- Devices -------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Devices {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: DeviceAction,
    /// For read_config and write_config: the device, such as `00:02.0`.
    slot: Option<String>,
    /// For read_config and write_config: offset in the configuration space.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    offset: Option<String>,
    /// For read_config: how many bytes. 256 when left out.
    length: Option<u32>,
    /// For read_port and write_port: number of the port, such as `0x3f8`.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    port: Option<String>,
    /// For ports and write_config: 1, 2 or 4 bytes.
    #[serde(default = "one")]
    width: u8,
    /// What to write or set. For set_property as JSON.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    value: Option<String>,
    /// For interrupt: number of the line, as for the I/O APIC in a PC, or of the shared peripheral interrupt on ARM.
    line: Option<u32>,
    /// For interrupt: what to do with the line.
    #[serde(default)]
    level: Level,
    /// For properties and set_property: a place in QEMU's tree. Begin with `/machine`, `/machine/peripheral` or
    /// `/machine/unattached`.
    path: Option<String>,
    /// For set_property: which one.
    property: Option<String>,
    /// For monitor: such as `info qtree`, `info irq` or `help info`.
    command: Option<String>,
    /// For monitor: the processor that the command is about.
    cpu: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum DeviceAction {
    Pci,
    ReadConfig,
    WriteConfig,
    ReadPort,
    WritePort,
    Interrupt,
    Nmi,
    Properties,
    SetProperty,
    Monitor,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Level {
    #[default]
    Pulse,
    High,
    Low,
}

fn one() -> u8 {
    1
}

fn devices(call: &Call, input: Devices) -> Result<Reply> {
    use DeviceAction::*;
    let looks = matches!(input.action, Pci | ReadConfig | ReadPort | Properties | Monitor);
    let what = if looks { "Examining devices" } else { "Controlling devices" };
    let vm = call.board(input.vm.as_deref(), what, !looks)?;
    let hardware = vm.hardware()?.signed(&call.caller.name);
    let slot = || {
        let text = input.slot.as_deref().context("`slot` is missing.")?;
        Slot::parse(text.trim()).with_context(|| format!("'{text}' is not a PCI device. Write it like 00:02.0."))
    };
    let offset = || input.offset.as_deref().map_or(Ok(0), |o| number(o, "offset"));
    let value = || number(input.value.as_deref().context("`value` is missing.")?, "value");
    let port = || {
        let port = number(input.port.as_deref().context("`port` is missing.")?, "port")?;
        u16::try_from(port).context("Ports end at 0xffff.")
    };
    match input.action {
        Pci => {
            let devices = hardware.pci_devices()?;
            Ok(Reply::text(devices.iter().map(pci_line).collect::<Vec<_>>().join("\n")))
        }
        ReadConfig => {
            let (slot, offset) = (slot()?, offset()?);
            let bytes = hardware.read_config(slot, offset.min(4096) as u32, input.length.unwrap_or(256) as usize)?;
            Ok(Reply::text(dump(&bytes, offset)))
        }
        WriteConfig => {
            hardware.write_config(slot()?, offset()?.min(4096) as u32, input.width, value()? as u32)?;
            Ok(Reply::text("Written."))
        }
        ReadPort => {
            let (port, width) = (port()?, port_width(input.width)?);
            Ok(Reply::text(format!("{:#0w$x}", hardware.port_in(port, width)?, w = width as usize * 2 + 2)))
        }
        WritePort => {
            hardware.port_out(port()?, port_width(input.width)?, value()?)?;
            Ok(Reply::text("Written."))
        }
        Interrupt => {
            let line = input.line.context("`line` is missing.")?;
            if input.level != Level::Low {
                hardware.set_interrupt(line, true)?;
            }
            if input.level != Level::High {
                hardware.set_interrupt(line, false)?;
            }
            Ok(Reply::text(format!("Line {line} is {} now.", if input.level == Level::High { "high" } else { "low" })))
        }
        Nmi => {
            hardware.interrupt_everything()?;
            Ok(Reply::text("The interrupt was raised."))
        }
        Properties => {
            let path = input.path.as_deref().unwrap_or("/machine");
            let mut text = String::new();
            for property in hardware.properties(path)? {
                let value = match &property.value {
                    Value::Null => String::new(),
                    value => format!(" = {}", shortened(&value.to_string(), 500)),
                };
                let _ = writeln!(text, "{} ({}){value}", property.name, property.kind);
            }
            Ok(Reply::text(shortened(&text, 60_000)))
        }
        SetProperty => {
            let path = input.path.as_deref().context("`path` is missing.")?;
            let property = input.property.as_deref().context("`property` is missing.")?;
            let text = input.value.as_deref().context("`value` is missing.")?;
            let value = serde_json::from_str(text).unwrap_or_else(|_| json!(text));
            hardware.set_property(path, property, value)?;
            Ok(Reply::text(format!("{property} is set.")))
        }
        Monitor => {
            let answer = hardware.ask_monitor(input.cpu, input.command.as_deref().unwrap_or("help"))?;
            Ok(Reply::text(if answer.is_empty() {
                "QEMU has nothing to say about that.".into()
            } else {
                shortened(&answer, 60_000)
            }))
        }
    }
}

fn port_width(width: u8) -> Result<u8> {
    ensure!(matches!(width, 1 | 2 | 4), "`width` is 1, 2 or 4 for ports.");
    Ok(width)
}

/// `00:02.0 1af4:1050 Display controller, id gpu0, irq 5, bar0 0x10000000 memory 16.0 KB`
fn pci_line(device: &Value) -> String {
    let hex = |v: &Value| v.as_u64().unwrap_or(0);
    let mut line = format!(
        "{:02x}:{:02x}.{:x} {:04x}:{:04x} {}",
        hex(&device["bus"]),
        hex(&device["slot"]),
        hex(&device["function"]),
        hex(&device["id"]["vendor"]),
        hex(&device["id"]["device"]),
        device["class_info"]["desc"].as_str().unwrap_or("device")
    );
    if let Some(id) = device["qdev_id"].as_str().filter(|i| !i.is_empty()) {
        let _ = write!(line, ", id {id}");
    }
    if let Some(irq) = device["irq"].as_u64() {
        let _ = write!(line, ", irq {irq}");
    }
    for region in device["regions"].as_array().into_iter().flatten() {
        let (address, length) = (region["address"].as_i64().unwrap_or(-1), hex(&region["size"]));
        let kind = region["type"].as_str().unwrap_or_default();
        let place = if address < 0 { "not mapped".into() } else { format!("{address:#x}") };
        let _ = write!(line, ", bar{} {place} {kind} {}", hex(&region["bar"]), size(length));
    }
    line
}

// ---- Firmware ------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Firmware {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do. Those that change something need the virtual machine powered off.
    action: FirmwareAction,
    /// Name of a variable, of an ACPI table such as `FACP`, of the file for remove_acpi_table, or of a configuration
    /// file such as `opt/org.example/x`. For variables and device_tree, only what has this in its name.
    name: Option<String>,
    /// Vendor GUID of a variable. That of the UEFI specification when left out.
    vendor: Option<String>,
    /// Attributes of a variable: 1 keep, 2 for boot services, 4 for the running system. 7 when left out.
    attributes: Option<u32>,
    /// Content in hexadecimal.
    bytes: Option<String>,
    /// Content as text.
    text: Option<String>,
    /// Whether text has 2 bytes for each character, as UEFI stores it.
    #[serde(default)]
    wide: bool,
    /// Full path of a file on this computer with the content, instead of bytes or text.
    file: Option<String>,
    /// For set_identity: any of manufacturer, product, version, serial, sku and family. An empty text goes back to
    /// the usual one.
    #[serde(default)]
    identity: std::collections::BTreeMap<String, String>,
    /// For set_all_levels.
    #[serde(default = "super::yes")]
    enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum FirmwareAction {
    Variables,
    SetVariable,
    DeleteVariable,
    AcpiTables,
    ReadAcpiTable,
    AddAcpiTable,
    RemoveAcpiTable,
    DeviceTree,
    SetConfigFile,
    RemoveConfigFile,
    UseImage,
    UseStandardImage,
    SetIdentity,
    SetAllLevels,
}

fn firmware(call: &Call, input: Firmware) -> Result<Reply> {
    use FirmwareAction::*;
    let looks = matches!(input.action, Variables | AcpiTables | ReadAcpiTable | DeviceTree);
    let what = if looks { "Examining the firmware" } else { "Changing the firmware" };
    let vm = call.board(input.vm.as_deref(), what, !looks)?;
    let name = || input.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).context("`name` is missing.");
    let content = || match &input.file {
        Some(file) => read_local(call, file),
        None => content(input.bytes.as_deref(), input.text.as_deref(), input.wide),
    };
    let done = |what: String| Ok(Reply::text(what));
    match input.action {
        Variables => {
            let filter = input.name.as_deref().unwrap_or_default().to_lowercase();
            let all = vm.firmware_variables()?;
            let shown = all.iter().filter(|v| v.name.to_lowercase().contains(&filter));
            let lines: Vec<_> = shown.map(|v| variable_line(v, !filter.is_empty())).collect();
            done(if lines.is_empty() {
                "There is no such variable.".into()
            } else {
                shortened(&lines.join("\n"), 60_000)
            })
        }
        SetVariable => {
            let (name, vendor) = (name()?, vendor(input.vendor.as_deref())?);
            let data = content()?;
            let attributes = input.attributes.unwrap_or(7);
            vm.edit_firmware_variables(|all| {
                let new = Variable::new(name, vendor, attributes, data);
                match all.iter_mut().find(|v| v.name == name && v.vendor == vendor) {
                    Some(old) => *old = new,
                    None => all.push(new),
                }
                Ok(())
            })?;
            done(format!("{name} is set."))
        }
        DeleteVariable => {
            let (name, vendor) = (name()?, vendor(input.vendor.as_deref())?);
            vm.edit_firmware_variables(|all| {
                let before = all.len();
                all.retain(|v| v.name != name || v.vendor != vendor);
                ensure!(all.len() < before, "There is no variable '{name}' of {vendor}.");
                Ok(())
            })?;
            done(format!("{name} is deleted."))
        }
        AcpiTables => {
            let mut text = String::new();
            for table in vm.hardware()?.acpi_tables()? {
                let (signature, revision) = (&table.signature, table.revision);
                let _ = writeln!(text, "{signature} revision {revision}, {} bytes, {}", table.content.len(), table.oem);
            }
            for file in &vm.status().config.options.board.acpi_tables {
                let _ = writeln!(text, "Added from the file {file}");
            }
            done(text)
        }
        ReadAcpiTable => {
            let name = name()?;
            let tables = vm.hardware()?.acpi_tables()?;
            let found: Vec<_> = tables.iter().filter(|t| t.signature.eq_ignore_ascii_case(name)).collect();
            ensure!(!found.is_empty(), "There is no table '{name}'. See acpi_tables.");
            let mut text = String::new();
            for table in found {
                let shown = table.content.len().min(MOST_SHOWN as usize / 4);
                text += &dump(&table.content[..shown], 0);
                if shown < table.content.len() {
                    let file = vm.capture_folder()?.join(format!("{}.aml", table.signature));
                    std::fs::write(&file, &table.content).with_context(|| format!("writing {}", file.display()))?;
                    let _ = writeln!(text, "All {} bytes are in {}.", table.content.len(), file.display());
                }
            }
            done(text)
        }
        AddAcpiTable => {
            let file = vm.add_acpi_table(&content()?)?;
            done(format!("The table is there from the next start on, from the file {file}."))
        }
        RemoveAcpiTable => {
            vm.remove_acpi_table(name()?)?;
            done("The table is gone from the next start on.".into())
        }
        DeviceTree => {
            let file = vm.hardware()?.save_device_tree()?;
            let bytes = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let text = devicetree::listing(&bytes, input.name.as_deref().unwrap_or_default());
            let text = text.context("QEMU has written a damaged device tree.")?;
            done(if text.is_empty() { "No node has that in its path.".into() } else { shortened(&text, 60_000) })
        }
        SetConfigFile => {
            let name = name()?;
            vm.set_config_file(name, Some(&content()?))?;
            done(format!("{name} is there from the next start on."))
        }
        RemoveConfigFile => {
            vm.set_config_file(name()?, None)?;
            done("The file is gone from the next start on.".into())
        }
        UseImage => {
            let file = input.file.as_deref().context("Name the image in `file`.")?;
            vm.replace_firmware(Some(&read_local(call, file)?))?;
            done("The virtual machine starts with this firmware from now on.".into())
        }
        UseStandardImage => {
            vm.replace_firmware(None)?;
            done("The virtual machine starts with its usual firmware again.".into())
        }
        SetIdentity => {
            ensure!(!input.identity.is_empty(), "`identity` is missing. It has {}.", IDENTITY.join(", "));
            vm.edit(true, |c| {
                let identity = &mut c.options.board.identity;
                identity.extend(input.identity);
                identity.retain(|_, value| !value.is_empty());
            })?;
            Reply::json(&vm.status().config.options.board.identity)
        }
        SetAllLevels => {
            ensure!(
                vm.status().config.arch == Arch::Aarch64,
                "This is about ARM processors, and this machine is a PC."
            );
            vm.edit(true, |c| c.options.board.all_levels = input.enabled)?;
            done("Set. It has an effect while the processors are emulated (change_vm, emulate).".into())
        }
    }
}

fn read_local(call: &Call, file: &str) -> Result<Vec<u8>> {
    let path = call.local(file, false)?;
    let length = std::fs::metadata(&path).with_context(|| format!("reading {}", path.display()))?.len();
    ensure!(length <= 64 << 20, "'{}' is too large for a firmware.", path.display());
    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))
}

fn vendor(text: Option<&str>) -> Result<Uuid> {
    text.map_or(Ok(GLOBAL), |t| Uuid::parse_str(t.trim()).with_context(|| format!("'{t}' is not a GUID")))
}

fn variable_line(variable: &Variable, whole: bool) -> String {
    let mut line = variable.name.clone();
    if variable.vendor != GLOBAL {
        let _ = write!(line, " of {}", variable.vendor);
    }
    let _ = write!(line, " ({}, {} bytes)", variable.access(), variable.data.len());
    if let Some(meaning) = variable.meaning() {
        let _ = write!(line, " = {meaning}");
    }
    let shown = if whole { 4096 } else { 32 };
    let hex: Vec<_> = variable.data.iter().take(shown).map(|b| format!("{b:02x}")).collect();
    let more = if variable.data.len() > shown { " ..." } else { "" };
    format!("{line} [{}{more}]", hex.join(" "))
}

// ---- Recordings ----------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Trace {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: TraceAction,
    /// For events and start_events: names of events, with `*` for anything.
    #[serde(default, deserialize_with = "loose_list")]
    #[schemars(with = "Vec<String>")]
    patterns: Vec<String>,
    /// For start_events: items of QEMU's log, of guest_errors, unimp, invalid_mem, mmu, int, cpu_reset, in_asm, exec,
    /// nochain, cpu and pcall. Those from in_asm on work with emulated processors.
    #[serde(default, deserialize_with = "loose_list")]
    #[schemars(with = "Vec<String>")]
    log_items: Vec<String>,
    /// For start_packets: id of the network adapter from get_vm. The first one when left out.
    adapter: Option<String>,
    /// For read: name of the recording. The newest one when left out.
    file: Option<String>,
    /// For read: only lines with this text.
    #[serde(default)]
    filter: String,
    /// For events and read: the most lines. The last ones of events, and the first ones of packets.
    #[serde(default = "two_hundred")]
    limit: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum TraceAction {
    Events,
    StartEvents,
    StopEvents,
    StartPackets,
    StopPackets,
    Read,
}

fn two_hundred() -> u32 {
    200
}

fn trace(call: &Call, input: Trace) -> Result<Reply> {
    use TraceAction::*;
    let vm = call.board(input.vm.as_deref(), "Recording what the hardware does", false)?;
    let limit = input.limit.clamp(1, 5000) as usize;
    let started = |file: PathBuf| Ok(Reply::text(format!("Recording to {} on this computer.", file.display())));
    match input.action {
        Events => {
            let hardware = vm.hardware()?;
            let mut lines = Vec::new();
            let everything = ["*".to_owned()];
            let patterns = if input.patterns.is_empty() { &everything[..] } else { &input.patterns };
            for pattern in patterns {
                for (name, on) in hardware.trace_events(pattern)? {
                    lines.push(if on { format!("{name} (recorded)") } else { name });
                }
            }
            let count = lines.len();
            lines.truncate(limit);
            if count > limit {
                lines.push(format!("[{} more, choose narrower patterns]", count - limit));
            }
            Ok(Reply::text(if lines.is_empty() { "No event has such a name.".into() } else { lines.join("\n") }))
        }
        StartEvents => started(vm.hardware()?.record_events(&input.patterns, &input.log_items)?),
        StartPackets => {
            let first = || vm.status().config.nics.first().map(|n| n.id.clone());
            let adapter = input.adapter.or_else(first).context("This virtual machine has no network adapter.")?;
            started(vm.hardware()?.record_packets(&adapter)?)
        }
        StopEvents | StopPackets => {
            let hardware = vm.hardware()?;
            let ended = if input.action == StopEvents { hardware.stop_events()? } else { hardware.stop_packets()? };
            let full = if ended.full { " It had ended by itself, because it had become too large." } else { "" };
            Ok(Reply::text(format!("{} are in {}.{full}", size(ended.bytes), ended.file.display())))
        }
        Read => {
            let file = recording(&vm, input.file.as_deref())?;
            let lines = if file.extension().is_some_and(|e| e == "pcap") {
                packets::describe(&start_of(&file, MOST_PACKETS)?, &input.filter, limit)?
            } else {
                last_lines(&file, &input.filter, limit)?
            };
            let text = shortened(&lines.join("\n"), 100_000);
            let about = format!("[{} lines of {}]", lines.len(), file.display());
            Ok(Reply::text(if text.is_empty() { "Nothing was recorded yet.".into() } else { text }).and_text(about))
        }
    }
}

fn recording(vm: &Arc<Vm>, name: Option<&str>) -> Result<PathBuf> {
    let folder = vm.capture_folder()?;
    let files = std::fs::read_dir(&folder)?.filter_map(Result::ok).map(|f| f.path());
    let mut files: Vec<_> = files.filter(|f| f.extension().is_some_and(|e| e == "pcap" || e == "log")).collect();
    files.sort_by_key(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok());
    match name {
        // Agents may well use the whole path they were told.
        Some(name) => {
            let wanted = Path::new(name).file_name();
            files
                .into_iter()
                .find(|f| f.file_name() == wanted)
                .with_context(|| format!("There is no recording '{name}'."))
        }
        None => files.pop().context("Nothing was recorded yet."),
    }
}

fn start_of(file: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let source = std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
    source.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn last_lines(file: &Path, filter: &str, limit: usize) -> Result<Vec<String>> {
    let source = std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
    let mut source = BufReader::new(source.take(MOST_RECORDED));
    let filter = filter.to_lowercase();
    let (mut lines, mut line) = (VecDeque::new(), Vec::new());
    while source.read_until(b'\n', &mut line)? > 0 {
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end();
        if !text.is_empty() && (filter.is_empty() || text.to_lowercase().contains(&filter)) {
            if lines.len() == limit {
                lines.pop_front();
            }
            lines.push_back(text.to_owned());
        }
        line.clear();
    }
    Ok(lines.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_written_in_many_ways() {
        for text in ["deadbeef", "de ad be ef", "0xde 0xad,0xbe,0xef", "DE:AD:BE:EF", "\\xde \\xad \\xbe \\xef"] {
            assert_eq!(parse_hex(text).unwrap(), [0xDE, 0xAD, 0xBE, 0xEF], "{text}");
        }
        assert_eq!(parse_hex("1 2").unwrap(), [1, 2]);
        assert!(parse_hex("123").is_err() && parse_hex("xy").is_err());
        assert_eq!(content(None, Some("Hi"), true).unwrap(), [b'H', 0, b'i', 0]);
        assert!(content(Some("00"), Some("a"), false).is_err() && content(None, None, false).is_err());
    }

    #[test]
    fn dumps_leave_out_what_repeats() {
        let mut bytes = vec![0; 64];
        bytes.extend(b"Hello");
        let text = dump(&bytes, 0x1000);
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[0].starts_with("1000: 00 00") && lines[0].ends_with("|................|"));
        assert_eq!(lines[1], "*");
        assert_eq!(lines[2], format!("1040: {:47} |Hello|", "48 65 6c 6c 6f"));
        assert_eq!(words(&[1, 0, 0, 0, 2, 0, 0, 0], 0x10, 4), "10: 0x00000001 0x00000002\n");
    }

    #[test]
    fn pci_devices_take_one_line() {
        let device = json!({
            "bus": 0, "slot": 2, "function": 0, "id": { "vendor": 0x1af4, "device": 0x1050 },
            "class_info": { "desc": "Display controller" }, "qdev_id": "gpu", "irq": 5,
            "regions": [{ "bar": 1, "type": "memory", "size": 4096, "address": 0x1000_0000 }, { "bar": 4, "type": "io", "size": 16, "address": -1 }],
        });
        assert_eq!(
            pci_line(&device),
            "00:02.0 1af4:1050 Display controller, id gpu, irq 5, bar1 0x10000000 memory 4 KB, bar4 not mapped io 16 bytes"
        );
    }

    #[test]
    fn the_end_of_a_recording_is_shown() {
        let file = std::env::temp_dir().join(format!("fte-trace-{}.log", std::process::id()));
        std::fs::write(&file, "one\ntwo a\n\nthree A\nfour a\n").unwrap();
        assert_eq!(last_lines(&file, "", 2).unwrap(), ["three A", "four a"]);
        assert_eq!(last_lines(&file, "a", 9).unwrap(), ["two a", "three A", "four a"]);
        std::fs::remove_file(&file).unwrap();
    }
}
