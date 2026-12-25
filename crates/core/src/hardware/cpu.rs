//! Processors: registers, instructions, stopping at an address, and single steps.
//!
//! QEMU's debugger interface does this for emulated processors. It refuses to work with the hypervisor of
//! Windows on ARM, so there the instruction at an address is replaced by a jump to itself. A processor that is
//! found going around in it has arrived, and the original instruction is put back before anybody looks.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use super::Hardware;
use super::atlas::Home;
use super::gdb::{Debugger, Trap};
use super::memory::{Space, View};
use super::paging::PAGE;
use crate::host::Accel;
use crate::model::Arch;

/// `b .`
const LOOP: [u8; 4] = [0, 0, 0, 0x14];
/// How long one instruction may take, which includes interrupts that come in between.
const STEP_PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct Registers {
    /// As QEMU prints them, with flags and descriptors.
    pub text: String,
    pub values: Vec<(String, u64)>,
}

impl Registers {
    pub fn get(&self, name: &str) -> Option<u64> {
        self.values.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| *value)
    }

    /// Address of the next instruction.
    pub fn position(&self) -> u64 {
        if let Some(at) = self.get("PC").or_else(|| self.get("RIP")) {
            return at;
        }
        // Outside of 64-bit code it counts from where the segment begins.
        self.segment("CS").wrapping_add(self.get("EIP").unwrap_or(0)) & 0xFFFF_FFFF
    }

    /// Address of what was put on the stack last.
    pub fn stack(&self) -> u64 {
        if let Some(at) = self.get("SP").or_else(|| self.get("RSP")) {
            return at;
        }
        self.segment("SS").wrapping_add(self.get("ESP").unwrap_or(0)) & 0xFFFF_FFFF
    }

    /// Where the segment with the code begins and the last address in it, if the processor is in its 32-bit mode.
    pub fn code_segment(&self) -> Option<(u64, u64)> {
        const VIRTUAL_8086: u64 = 1 << 17;
        let is_protected = self.get("CR0")? & 1 == 1 && self.get("EFL")? & VIRTUAL_8086 == 0;
        let line = self.text.lines().find(|l| l.starts_with("CS") && is_protected)?;
        let limit = u64::from_str_radix(line.split('=').nth(1)?.split_whitespace().nth(2)?, 16).ok()?;
        Some((self.segment("CS"), limit))
    }

    /// Where a segment begins, as it was loaded.
    fn segment(&self, name: &str) -> u64 {
        let line = self.text.lines().find(|l| l.starts_with(name)).and_then(|l| l.split('=').nth(1));
        line.and_then(|l| u64::from_str_radix(l.split_whitespace().nth(1)?, 16).ok()).unwrap_or(0)
    }
}

/// Where a processor was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stop {
    pub cpu: u32,
    pub address: u64,
    /// The address that was read or written, when watching for that.
    pub watched: Option<u64>,
}

impl Hardware {
    pub fn cpus(&self) -> u32 {
        self.cpus
    }

    pub(super) fn check_cpu(&self, cpu: u32) -> Result<()> {
        ensure!(cpu < self.cpus, "This machine has the processors 0 to {}.", self.cpus - 1);
        Ok(())
    }

    pub fn registers(&self, cpu: u32) -> Result<Registers> {
        self.check_cpu(cpu)?;
        let text = self.monitor(Some(cpu), "info registers")?;
        let text = if text.starts_with(char::is_whitespace) { text.trim_start().to_owned() } else { text };
        Ok(Registers { values: parse_registers(&text), text })
    }

    /// Fetch a whole overview in one monitor round trip. Older monitors may only
    /// return one processor, so callers still fetch missing CPUs individually.
    pub(super) fn all_registers(&self) -> Result<Vec<(u32, Registers)>> {
        let text = self.monitor(None, "info registers -a")?;
        Ok(split_processors(&text, self.cpus))
    }

    /// Whether QEMU can stop the processors by itself, which also allows to watch memory and change registers.
    pub fn has_debugger(&self) -> bool {
        self.session.accel == Accel::Tcg
    }

    pub(super) fn debugger(&self) -> Result<Debugger> {
        let socket = self.sockets.debugger();
        if let Ok(debugger) = Debugger::connect(&socket) {
            return Ok(debugger);
        }
        let path = socket.to_string_lossy().replace('\\', "/");
        self.monitor(None, &format!("gdbserver \"unix:{path},server=on,wait=off\""))?;
        Debugger::connect(&socket)
    }

    pub(super) fn is_paused(&self) -> Result<bool> {
        Ok(self.session.qmp.execute("query-status", Value::Null)?["running"] != true)
    }

    pub(super) fn halt(&self) -> Result<()> {
        self.session.qmp.execute("stop", Value::Null).map(drop)
    }

    pub(super) fn go_on(&self) -> Result<()> {
        self.session.qmp.execute("cont", Value::Null).map(drop)
    }

    fn positions(&self) -> Result<Vec<u64>> {
        (0..self.cpus).map(|cpu| Ok(self.registers(cpu)?.position())).collect()
    }

    fn instruction_length(&self) -> u32 {
        if self.arch == Arch::Aarch64 { 4 } else { 1 }
    }

    /// Runs the guest until a processor is about to execute one of `addresses`, or touches memory as `watch` says.
    /// The guest is paused then. Without that within `timeout`, it continues as it was.
    pub fn run_until(&self, addresses: &[u64], watch: &[(Trap, u64)], timeout: Duration) -> Result<Option<Stop>> {
        ensure!(!addresses.is_empty() || !watch.is_empty(), "Name at least one address to stop at.");
        if self.arch == Arch::Aarch64 && addresses.iter().any(|a| a % 4 != 0) {
            bail!("Instructions of ARM processors start at multiples of 4.");
        }
        let _alone = self.debugging();
        let was_paused = self.is_paused()?;
        let stop = if self.has_debugger() {
            self.run_with_debugger(addresses, watch, timeout)
        } else {
            ensure!(
                watch.is_empty(),
                "Watching memory needs an emulated processor. In the virtual machine's settings, set hardware \
                 acceleration to emulation."
            );
            self.run_into_loops(addresses, None, timeout)
        };
        if !was_paused && !matches!(stop, Ok(Some(_))) {
            self.go_on()?;
        }
        stop
    }

    fn run_with_debugger(&self, addresses: &[u64], watch: &[(Trap, u64)], timeout: Duration) -> Result<Option<Stop>> {
        let mut debugger = self.debugger()?;
        for (cpu, at) in (0..).zip(self.positions()?) {
            if addresses.contains(&at) {
                debugger.step(cpu)?;
            }
        }
        let length = self.instruction_length();
        let traps: Vec<_> = addresses.iter().map(|a| (Trap::Run, *a)).chain(watch.iter().copied()).collect();
        let mut set = 0;
        let mut result = Ok(None);
        for (trap, address) in &traps {
            if let Err(e) = debugger.set_trap(*trap, *address, length) {
                result = Err(e);
                break;
            }
            set += 1;
        }
        if result.is_ok() {
            result = debugger.run(timeout);
        }
        for (trap, address) in &traps[..set] {
            debugger.clear_trap(*trap, *address, length)?;
        }
        let Some(halt) = result? else { return Ok(None) };
        let address = self.registers(halt.cpu)?.position();
        Ok(Some(Stop { cpu: halt.cpu, address, watched: halt.watched }))
    }

    /// Only for `only` if that is given, otherwise for whichever processor comes first.
    fn run_into_loops(&self, addresses: &[u64], only: Option<u32>, timeout: Duration) -> Result<Option<Stop>> {
        ensure!(
            self.arch == Arch::Aarch64,
            "Stopping at an address needs an emulated processor for this kind of machine."
        );
        self.halt()?;
        let positions = self.positions()?;
        if only.is_none() {
            for (cpu, at) in (0..).zip(&positions) {
                if addresses.contains(at) {
                    self.step_over(cpu)?;
                }
            }
        }
        let anyone = positions.iter().position(|p| addresses.iter().any(|a| a >> 55 == p >> 55)).unwrap_or(0) as u32;
        let view = self.view()?;
        let loops = Loops::set(self, &view, only.unwrap_or(anyone), addresses)?;
        let deadline = Instant::now() + timeout;
        let caught = || -> Result<Option<Stop>> {
            for cpu in 0..self.cpus {
                let address = self.registers(cpu)?.position();
                if only.is_none_or(|o| o == cpu) && addresses.contains(&address) {
                    return Ok(Some(Stop { cpu, address, watched: None }));
                }
            }
            Ok(None)
        };
        loop {
            self.go_on()?;
            let mut seen = None;
            while seen.is_none() && Instant::now() < deadline {
                seen = caught()?;
                if seen.is_none() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            self.halt()?;
            // It could have been in an interrupt at this very moment, from which it returns to the loop.
            let stop = caught()?;
            if stop.is_some() || seen.is_none() {
                loops.remove()?;
                return Ok(stop);
            }
        }
    }

    /// Executes `count` instructions of one processor. The guest is paused before and after.
    pub fn step(&self, cpu: u32, count: u32) -> Result<u64> {
        self.check_cpu(cpu)?;
        ensure!((1..=10_000).contains(&count), "Step between 1 and 10000 instructions.");
        let _alone = self.debugging();
        if self.has_debugger() {
            let mut debugger = self.debugger()?;
            for _ in 0..count {
                if self.registers(cpu)?.text.contains("HLT=1") {
                    debugger.wake_and_step(cpu)?;
                } else {
                    debugger.step(cpu)?;
                }
            }
        } else {
            self.halt()?;
            for _ in 0..count {
                self.step_over(cpu)?;
            }
        }
        Ok(self.registers(cpu)?.position())
    }

    fn step_over(&self, cpu: u32) -> Result<()> {
        let registers = self.registers(cpu)?;
        let at = registers.position();
        let code = self.read(Space::Virtual { cpu, table: None }, at, 4, 4)?;
        let instruction = u32::from_le_bytes(code.try_into().unwrap());
        let mut next = successors(instruction, at, &registers).with_context(|| {
            format!("The instruction at {at:#x} leaves an exception, and the hypervisor does not say to where.")
        })?;
        next.retain(|a| *a != at);
        if next.is_empty() {
            return Ok(());
        }
        next.dedup();
        match self.run_into_loops(&next, Some(cpu), STEP_PATIENCE)? {
            Some(_) => Ok(()),
            None => bail!(
                "Processor {cpu} did not come to the instruction after {at:#x} within {} seconds. It is waiting \
                 there, or the instruction caused an exception.",
                STEP_PATIENCE.as_secs()
            ),
        }
    }

    pub fn set_register(&self, cpu: u32, name: &str, value: u64) -> Result<()> {
        self.check_cpu(cpu)?;
        ensure!(
            self.has_debugger(),
            "Registers can only be changed on an emulated processor. In the virtual machine's settings, set \
             hardware acceleration to emulation."
        );
        let (_, length) = register_number(self.arch, name)
            .with_context(|| format!("'{name}' cannot be changed. Use a general register, the stack or the flags."))?;
        let home = || Ok(Home::Register { cpu, name: name.to_owned(), width: length });
        self.held(|| self.noted(home, &value.to_le_bytes()[..length], || self.put_register(cpu, name, value)))
    }

    /// Only while the guest is held, see [`Hardware::held`].
    pub(super) fn put_register(&self, cpu: u32, name: &str, value: u64) -> Result<()> {
        let (number, length) =
            register_number(self.arch, name).with_context(|| format!("'{name}' cannot be changed."))?;
        self.debugger()?.set_register(cpu, number, &value.to_le_bytes()[..length])
    }

    /// Nobody else debugs and the guest stands still while `work` goes on. It must not ask for the same again.
    pub(super) fn held<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let _alone = self.debugging();
        let was_paused = self.is_paused()?;
        self.halt()?;
        let result = work();
        if !was_paused {
            self.go_on()?;
        }
        result
    }

    /// Does something while a processor of a PC sees the memory of another program.
    fn with_table<T>(&self, cpu: u32, table: u64, work: impl FnOnce() -> Result<T>) -> Result<T> {
        self.held(|| {
            let own = self.registers(cpu)?.get("CR3").context("QEMU does not show CR3.")?;
            if own == table {
                return work();
            }
            ensure!(
                self.has_debugger(),
                "Code of another program can only be shown on an emulated processor. In the virtual machine's \
                 settings, set hardware acceleration to emulation."
            );
            // Where it is matters even if nothing was mapped there: the guest is held, and it is put back at once.
            self.put_register(cpu, "CR3", table)?;
            let result = work();
            self.put_register(cpu, "CR3", own).context("The page table of the guest could not be put back.")?;
            result
        })
    }

    /// The system registers of an emulated ARM processor, only while the guest is held.
    pub(super) fn system_register(&self, cpu: u32, name: &str) -> Result<u64> {
        let mut debugger = self.debugger()?;
        let mut known = self.session.bench.system.lock().unwrap();
        if known.is_empty() {
            *known = debugger.system_registers()?;
        }
        let number = known.get(name).with_context(|| format!("This processor has no register {name}."))?;
        debugger.register(cpu, *number)
    }

    /// Makes emulated processors look at the page tables again, only while the guest is held. QEMU throws all
    /// translations away when it begins to watch something that is on two pages.
    pub(super) fn forget_translations(&self) -> Result<()> {
        let (watch, across) = (Trap::Write(16), PAGE - 8);
        let mut debugger = self.debugger()?;
        debugger.set_trap(watch, across, self.instruction_length())?;
        debugger.clear_trap(watch, across, self.instruction_length())
    }

    /// `count` instructions in the notation of QEMU's disassembler.
    pub fn disassemble(&self, space: Space, address: u64, count: u32) -> Result<String> {
        ensure!((1..=2000).contains(&count), "List between 1 and 2000 instructions.");
        let (cpu, table) = match space {
            Space::Physical => {
                return self.monitor(None, &format!("xp /{count}i {address:#x}"));
            }
            Space::Virtual { cpu, table } => (cpu, table),
        };
        self.check_cpu(cpu)?;
        let listing = || self.monitor(Some(cpu), &format!("x /{count}i {address:#x}"));
        if table.is_none() && (self.has_debugger() || self.arch == Arch::X86_64) {
            return listing();
        }
        if self.arch == Arch::X86_64 {
            // Instructions have any length there, so it is the disassembler that has to see them in one piece.
            return self.with_table(cpu, table.unwrap_or(0), listing);
        }
        let view = self.view()?;
        let mut text = String::new();
        let (mut at, end) = (address & !3, (address & !3) + count as u64 * 4);
        while at < end {
            let physical = self.translate(&view, cpu, table, at)?.physical;
            let here = ((PAGE - at % PAGE).min(end - at)) / 4;
            let listing = self.monitor(None, &format!("xp /{here}i {physical:#x}"))?;
            for line in listing.lines() {
                text += &moved(line, at.wrapping_sub(physical));
                text.push('\n');
            }
            at += here * 4;
        }
        Ok(text)
    }
}

/// Instructions that are replaced by loops for a moment.
struct Loops<'a> {
    hardware: &'a Hardware,
    originals: Vec<(u64, Vec<u8>)>,
}

impl<'a> Loops<'a> {
    fn set(hardware: &'a Hardware, view: &View, cpu: u32, addresses: &[u64]) -> Result<Self> {
        let mut loops = Self { hardware, originals: Vec::new() };
        for address in addresses {
            let physical = hardware.translate(view, cpu, None, *address)?.physical;
            let original = hardware.read(Space::Physical, physical, 4, 4)?;
            loops.originals.push((physical, original));
            hardware.put(Space::Physical, physical, &LOOP, 4)?;
        }
        Ok(loops)
    }

    fn undo(&mut self) -> Result<()> {
        while let Some((physical, original)) = self.originals.last() {
            self.hardware.put(Space::Physical, *physical, original, 4)?;
            self.originals.pop();
        }
        Ok(())
    }

    fn remove(mut self) -> Result<()> {
        self.undo().context("The guest's original instructions could not be put back. Restart the guest.")
    }
}

impl Drop for Loops<'_> {
    fn drop(&mut self) {
        let _ = self.undo();
    }
}

/// Associate each valid block with the CPU number printed by QEMU.
fn split_processors(text: &str, cpus: u32) -> Vec<(u32, Registers)> {
    text.trim_start()
        .split("\nCPU#")
        .enumerate()
        .filter_map(|(index, block)| {
            let block = if index == 0 { block.strip_prefix("CPU#")? } else { block };
            let (id, body) = block.split_once('\n')?;
            let cpu = id.trim().parse::<u32>().ok().filter(|id| *id < cpus)?;
            let values = parse_registers(body);
            if values.is_empty() {
                return None;
            }
            Some((cpu, Registers { values, text: format!("CPU#{}", block.trim_end()) }))
        })
        .collect()
}

/// Reads `NAME=hex`, where the name can be followed by a space and the value preceded by some.
fn parse_registers(text: &str) -> Vec<(String, u64)> {
    let mut values = Vec::new();
    for (at, _) in text.match_indices('=') {
        let before = text[..at].trim_end_matches(' ');
        let name = before.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or("");
        let after = text[at + 1..].trim_start_matches(' ');
        let digits = after.split(|c: char| !c.is_ascii_hexdigit()).next().unwrap_or("");
        // Shorter ones are flags and descriptors, which the text shows better.
        if !name.is_empty() && (8..=16).contains(&digits.len()) {
            values.extend(u64::from_str_radix(digits, 16).ok().map(|value| (name.to_owned(), value)));
        }
    }
    values
}

/// Whether the debugger knows this register, so that it can be changed on an emulated processor.
pub fn can_change_register(arch: Arch, name: &str) -> bool {
    register_number(arch, name).is_some()
}

/// Numbers of registers in the debugger protocol, and how many bytes they have.
fn register_number(arch: Arch, name: &str) -> Option<(u32, usize)> {
    let name = name.to_ascii_lowercase();
    if arch == Arch::Aarch64 {
        return match name.as_str() {
            "fp" => Some((29, 8)),
            "lr" => Some((30, 8)),
            "sp" => Some((31, 8)),
            "pc" => Some((32, 8)),
            "pstate" | "cpsr" => Some((33, 4)),
            _ => name.strip_prefix('x')?.parse().ok().filter(|n| *n <= 30).map(|n| (n, 8)),
        };
    }
    const NAMES: [&str; 17] = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15",
        "rip",
    ];
    const CONTROL: [(&str, u32); 6] = [("cr0", 27), ("cr2", 28), ("cr3", 29), ("cr4", 30), ("cr8", 31), ("efer", 32)];
    if let Some((_, number)) = CONTROL.iter().find(|c| c.0 == name) {
        return Some((*number, 8));
    }
    // Outside of 64-bit code they go by the names of their lower halves.
    let name = if name.len() == 3 && name.starts_with('e') { format!("r{}", &name[1..]) } else { name };
    match name.as_str() {
        "eflags" | "rflags" | "rfl" => Some((17, 4)),
        _ => NAMES.iter().position(|n| *n == name).map(|n| (n as u32, 8)),
    }
}

fn signed(value: u32, bits: u32) -> i64 {
    ((value as u64) << (64 - bits)) as i64 >> (64 - bits)
}

/// Where a processor can go from an ARM instruction. `None` if only the processor knows.
fn successors(instruction: u32, at: u64, registers: &Registers) -> Option<Vec<u64>> {
    let i = instruction;
    let next = at.wrapping_add(4);
    let jump = |field: u32, bits| at.wrapping_add((signed(field, bits) * 4) as u64);
    let register = |n: u32| match n {
        31 => Some(0),
        n => registers.get(&format!("X{n:02}")),
    };
    Some(match i {
        _ if i & 0x7C00_0000 == 0x1400_0000 => vec![jump(i & 0x03FF_FFFF, 26)],
        // Conditional branches, and compare or test and branch.
        _ if i & 0xFF00_0000 == 0x5400_0000 => vec![jump(i >> 5 & 0x7_FFFF, 19), next],
        _ if i & 0x7E00_0000 == 0x3400_0000 => vec![jump(i >> 5 & 0x7_FFFF, 19), next],
        _ if i & 0x7E00_0000 == 0x3600_0000 => vec![jump(i >> 5 & 0x3FFF, 14), next],
        // ERET and its variants.
        _ if i & 0xFFFF_F000 == 0xD69F_0000 => return None,
        // Through a register. Those that authenticate the address have a signature in its upper bits.
        _ if i & 0xFE1F_F000 == 0xD61F_0000 => {
            let authenticated = i & 0x800 != 0;
            let returns = i & 0x00E0_0000 == 0x0040_0000;
            let target = register(if authenticated && returns { 30 } else { i >> 5 & 31 })?;
            vec![if authenticated { without_signature(target) } else { target }]
        }
        _ => vec![next],
    })
}

/// Bit 55 says which half of the address space it is, and so what the bits above 47 were.
fn without_signature(address: u64) -> u64 {
    if address >> 55 & 1 == 1 { address | 0xFFFF_0000_0000_0000 } else { address & 0x0000_FFFF_FFFF_FFFF }
}

/// A line of the disassembler as it would be if the code were `offset` further on.
fn moved(line: &str, offset: u64) -> String {
    let shift = |digits: &str| u64::from_str_radix(digits, 16).ok().map(|a| a.wrapping_add(offset));
    let parse = || {
        let (address, rest) = line.strip_prefix("0x")?.split_once(':')?;
        let address = shift(address)?;
        let mut words = rest.split_whitespace();
        let mnemonic = words.nth(1).unwrap_or("");
        let jumps = matches!(mnemonic, "b" | "bl" | "cbz" | "cbnz" | "tbz" | "tbnz" | "adr" | "adrp")
            || mnemonic.starts_with("b.")
            || mnemonic.starts_with("bc.");
        let target = jumps.then(|| rest.rfind("0x")).flatten();
        let rest = match target.and_then(|at| Some((at, shift(rest[at + 2..].trim_end())?))) {
            Some((at, target)) => format!("{}{target:#x}", &rest[..at]),
            None => rest.to_owned(),
        };
        Some(format!("{address:#x}:{rest}"))
    };
    parse().unwrap_or_else(|| line.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_uses_cpu_ids_and_leaves_missing_cpus_for_individual_queries() {
        let all = split_processors(
            "\nCPU#2\nRIP=0000000000012345\nCPU#0\nRIP=0000000000001000\nCPU#1\nerror\nCPU#3\nRIP=00000000",
            3,
        );
        assert_eq!(all.iter().map(|(id, r)| (*id, r.position())).collect::<Vec<_>>(), [(2, 0x12345), (0, 0x1000)]);
        assert!(split_processors("unknown option", 4).is_empty());
    }

    #[test]
    fn reads_registers_of_both_architectures() {
        let arm = Registers {
            text: String::new(),
            values: parse_registers(
                "\nCPU#1\n PC=ffff8000810908d4 X00=0000000000000000 X01=00000000000000a1\nX30=ffff800081090000  \
                 SP=ffff800083a3bd80\nPSTATE=600000c5 -ZC- EL1h  SVCR=00000000 --\n",
            ),
        };
        assert_eq!(arm.position(), 0xffff_8000_8109_08d4);
        assert_eq!((arm.get("x01"), arm.get("PSTATE")), (Some(0xa1), Some(0x6000_00c5)));
        let pc = parse_registers(
            "RAX=0000000000000001 RBX=000000007ef890e8\nR8 =0000000000000007 R9 =0000000000000000\n\
             RIP=000000007ef66af1 RFL=00000046 [---Z-P-] CPL=0 II=0\nES =0030 0000000000000000 ffffffff\n\
             GDT=     000000007f9dc000 00000047\nCR0=80010033 CR2=0000000000000000",
        );
        let find = |name: &str| pc.iter().find(|(n, _)| n == name).map(|(_, v)| *v);
        assert_eq!((find("R8"), find("RIP"), find("CR0")), (Some(7), Some(0x7ef6_6af1), Some(0x8001_0033)));
        assert_eq!((find("GDT"), find("CPL")), (Some(0x7f9d_c000), None));
        let text = "EAX=00000000 EBX=00000000\nEIP=00000105 EFL=00000202\nCS =2011 00020110 0000ffff 00009b00";
        let old = Registers { text: text.into(), values: parse_registers(text) };
        assert_eq!(old.position(), 0x2_0215, "segments count in real mode");
    }

    #[test]
    fn knows_where_instructions_lead() {
        let registers = Registers { text: String::new(), values: vec![("X30".into(), 0x1234), ("X08".into(), 0x4000)] };
        let to = |i| successors(i, 0x1_0000, &registers);
        assert_eq!(to(0xD503_201F), Some(vec![0x1_0004])); // nop
        assert_eq!(to(0x1400_0002), Some(vec![0x1_0008])); // b
        assert_eq!(to(0x97FF_FFFF), Some(vec![0x0_FFFC])); // bl back
        assert_eq!(to(0x5400_0041), Some(vec![0x1_0008, 0x1_0004])); // b.ne
        assert_eq!(to(0xB4FF_FFE0), Some(vec![0x0_FFFC, 0x1_0004])); // cbz x0
        assert_eq!(to(0x3607_FFE1), Some(vec![0x0_FFFC, 0x1_0004])); // tbz w1, #0
        assert_eq!(to(0xD65F_03C0), Some(vec![0x1234])); // ret
        assert_eq!(to(0xD63F_0100), Some(vec![0x4000])); // blr x8
        assert_eq!(to(0xD65F_0BFF), Some(vec![0x1234])); // retaa
        assert_eq!(to(0xD69F_03E0), None); // eret
        assert_eq!(without_signature(0x0080_8000_1234_5678), 0xFFFF_8000_1234_5678);
        assert_eq!(without_signature(0x1234_7FFF_1234_5678), 0x0000_7FFF_1234_5678);
    }

    #[test]
    fn listings_show_the_addresses_the_guest_uses() {
        let offset = 0xffff_8000_4000_0000;
        let at = |line| moved(line, offset);
        assert_eq!(
            at("0x41000000:  f9400a62  ldr      x2, [x19, #0x10]"),
            "0xffff800081000000:  f9400a62  ldr      x2, [x19, #0x10]"
        );
        assert_eq!(
            at("0x41000004:  54000041  b.ne     #0x4100000c"),
            "0xffff800081000004:  54000041  b.ne     #0xffff80008100000c"
        );
        assert_eq!(at("no address"), "no address");
    }
}
