//! Where everything is, by name: processors with their tables, memory, devices, and what was taught.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use super::super::memory::{Region, RegionCoverage, mapped_size};
use super::super::{Hardware, Kind, Registers, Slot, Space, View, parse_address};
use super::bits::{self, Bits, Form};
use super::journal::{Home, register};
use super::names::{self, Symbols};
use super::pages::{Rights, Scheme};
use super::{Entry, Field, Part, Place, Site, Taught, wide};
use crate::model::Arch;

/// Ranges of addresses that are listed.
const MOST_RANGES: usize = 400;
/// Bytes shown of a piece of memory without a structure.
const SHOWN: usize = 64;
/// Symbols and structures that are listed.
const MOST_NAMES: usize = 200;

const SUMMARY: &str = "This sums up other places.";
const BY_DEVICE: &str = "Only the device changes it.";
const NOT_EMULATED: &str = "Registers can only be changed on an emulated processor. In the virtual machine's settings, \
                            set hardware acceleration to emulation.";
const ARM_ONLY_SHOWS: &str = "QEMU shows the system registers of ARM processors, but does not change them.";

pub(super) fn no_touch(name: &str, address: u64) -> String {
    format!("{address:#x} belongs to the device {name}. Look at physical/{address:#x} to use its registers.")
}

/// The machine at one moment.
pub struct Atlas<'a> {
    pub hardware: &'a Hardware,
    view: OnceCell<Result<View<'a>>>,
    pub taught: Taught,
    touch: bool,

    processors: RefCell<HashMap<u32, Registers>>,
    system: RefCell<HashMap<(u32, String), u64>>,
}

/// A register whose bits are known.
struct Control {
    name: &'static str,
    title: &'static str,
    table: &'static [Bits],
}

const fn control(name: &'static str, title: &'static str, table: &'static [Bits]) -> Control {
    Control { name, title, table }
}

static PC: [Control; 5] = [
    control("cr0", "How the processor works", &bits::CR0),
    control("cr2", "Address of the last page fault", &bits::CR2),
    control("cr3", "Address space in use", &bits::CR3),
    control("cr4", "Features that are turned on", &bits::CR4),
    control("efer", "Long mode and system calls", &bits::EFER),
];
static ARM: [Control; 10] = [
    control("sctlr", "How the processor works", &bits::SCTLR),
    control("tcr", "Layout of the address space", &bits::TCR),
    control("ttbr0", "Page tables of programs", &bits::TTBR),
    control("ttbr1", "Page tables of the kernel", &bits::TTBR),
    control("vbar", "Where exceptions go", &bits::WHOLE_ADDRESS),
    control("esr", "Reason of the last exception", &bits::ESR),
    control("far", "Address of the last fault", &bits::WHOLE_ADDRESS),
    control("elr", "Where the last exception came from", &bits::WHOLE_ADDRESS),
    control("spsr", "State before the last exception", &bits::PSTATE),
    control("mair", "Types of memory", &bits::WHOLE_ADDRESS),
];
const SEGMENTS: [&str; 8] = ["ES", "CS", "SS", "DS", "FS", "GS", "LDT", "TR"];
/// What an entry of the ARM exception vectors is for: who was running, and what happened.
const VECTORS: [[&str; 4]; 2] = [
    ["this level, with the stack of EL0", "this level", "a lower level in 64-bit code", "a lower level in 32-bit code"],
    ["synchronous", "interrupt", "fast interrupt", "system error"],
];

impl<'a> Atlas<'a> {
    pub fn new(hardware: &'a Hardware, taught: Taught, touch: bool) -> Self {
        Self {
            hardware,
            view: OnceCell::new(),
            taught,
            touch,

            processors: RefCell::default(),
            system: RefCell::default(),
        }
    }

    /// Only memory-dependent paths need a map. Never share one between requests.
    pub fn view(&self) -> Result<&View<'a>> {
        self.view.get_or_init(|| self.hardware.view()).as_ref().map_err(|e| anyhow::anyhow!("{e:#}"))
    }

    // ---- Names -----------------------------------------------------------------------------------------

    /// What is at a place. The last part of a path can also be a field.
    pub fn look(&self, path: &str) -> Result<Place> {
        let path = self.complete(path)?;
        if let Some(place) = self.place(&path)? {
            return Ok(place);
        }
        let (mut place, field) = self.field(&path, false)?;
        place.path = path;
        place.fields = vec![field];
        place.inside.clear();
        place.raw = None;
        Ok(place)
    }

    /// Keep the parent already read to resolve a field, including through a pointer.
    pub fn in_context(&self, path: &str) -> Result<(Place, Option<String>)> {
        let path = self.complete(path)?;
        if let Some(place) = self.place(&path)? {
            return Ok((place, None));
        }
        let (place, field) = self.field(&path, true)?;
        Ok((place, Some(field.name)))
    }

    /// A field and its full name.
    pub fn locate(&self, path: &str) -> Result<(String, Field)> {
        let path = self.complete(path)?;
        if let Some(place) = self.place(&path)? {
            let site = place.whole.with_context(|| {
                let names: Vec<_> = place.fields.iter().filter(|f| f.can_change()).map(|f| f.name.as_str()).collect();
                match names.is_empty() {
                    true => format!("{path} has nothing that can be changed."),
                    false => format!("Say what to change in {path}: {}.", names.join(", ")),
                }
            })?;
            return Ok((path, Field { name: "raw".into(), site: Some(site), ..Field::default() }));
        }
        let (_, field) = self.field(&path, false)?;
        Ok((path, field))
    }

    fn field(&self, path: &str, context: bool) -> Result<(Place, Field)> {
        let missing = || format!("There is no place '{path}'. Look at a shorter path to see what is there.");
        let (parent, name) = path.rsplit_once('/').with_context(missing)?;
        let place = match self.parent(parent, (!context).then_some(name))? {
            Some(place) => place,
            // Behind a pointer.
            None => self.place(&format!("{parent}/*"))?.with_context(missing)?,
        };
        let field = place.fields.iter().find(|f| f.name.eq_ignore_ascii_case(name)).cloned();
        let field = field.with_context(|| {
            let mut names: Vec<_> = place.fields.iter().map(|f| f.name.as_str()).collect();
            names.extend(place.inside.iter().map(|e| e.name.as_str()));
            names.truncate(40);
            format!("{parent} has no '{name}'. It has: {}.", names.join(", "))
        })?;
        Ok((place, field))
    }

    pub fn cpu_of(&self, path: &str) -> u32 {
        let first = path.split('/').next().unwrap_or("");
        first.strip_prefix("cpu").and_then(|n| n.parse().ok()).unwrap_or(0)
    }

    /// Adds what may be left out: `idt/14` is about the first processor, and `init_task` is an address.
    fn complete(&self, path: &str) -> Result<String> {
        let path = path.trim().trim_matches('/');
        let (first, rest) = path.split_once('/').unwrap_or((path, ""));
        let lower = first.to_ascii_lowercase();
        let shared = ["", "programs", "memory", "physical", "pci", "ioapic", "serial", "symbols", "structures"];
        if shared.contains(&lower.as_str()) || lower.strip_prefix("cpu").is_some_and(|n| n.parse::<u32>().is_ok()) {
            return Ok(format!("{lower}{}", &path[first.len()..]));
        }
        if self.is_of_cpu(&lower) {
            return Ok(format!("cpu0/{lower}{}", &path[first.len()..]));
        }
        if let Ok(slot) = self.device(first) {
            return Ok(format!(
                "pci/{}",
                if rest.is_empty() { slot.0.to_string() } else { format!("{}/{rest}", slot.0) }
            ));
        }
        if let Err(e) = self.evaluate(0, first) {
            // What is wrong with a sum is worth knowing. That a word is no number is not.
            let why = if first.contains(['+', '-']) { format!(" {e:#}") } else { String::new() };
            bail!(
                "'{first}' is no place, register, symbol or address. Try to find it, or look at the whole machine.{why}"
            );
        }
        Ok(format!("cpu0/at/{path}"))
    }

    fn is_of_cpu(&self, name: &str) -> bool {
        let common = ["registers", "flags", "pages", "callers", "at"];
        common.contains(&name)
            || match self.hardware.arch {
                Arch::X86_64 => ["segments", "gdt", "idt"].contains(&name) || PC.iter().any(|c| c.name == name),
                Arch::Aarch64 => name == "vectors" || arm_control(name).is_some(),
            }
    }

    /// Adds up numbers, registers and symbols.
    pub fn evaluate(&self, cpu: u32, text: &str) -> Result<u64> {
        names::evaluate(text, |name| match self.known(cpu, name)? {
            // `kernel32!CreateFileW`, in what that processor is running.
            None if name.contains('!') => {
                self.hardware.named_place(&self.hardware.seen_as(self.space(cpu)), name, false)
            }
            found => Ok(found),
        })
    }

    /// What a register or a symbol stands for.
    pub(in super::super) fn known(&self, cpu: u32, name: &str) -> Result<Option<u64>> {
        let found = register(self.hardware.arch, &*self.registers(cpu)?, name).or_else(|| self.taught.address(name));
        Ok(match found {
            None if arm_control(name).is_some() && self.hardware.arch == Arch::Aarch64 => Some(self.system(cpu, name)?),
            found => found,
        })
    }

    fn space(&self, cpu: u32) -> Space {
        Space::Virtual { cpu, table: None }
    }

    fn place(&self, path: &str) -> Result<Option<Place>> {
        self.parent(path, None)
    }

    fn parent(&self, path: &str, only: Option<&str>) -> Result<Option<Place>> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some((first, rest)) = parts.split_first() else { return self.machine().map(Some) };
        match (*first, rest) {
            ("programs", rest) => self.program_places(rest),
            ("memory", []) => Ok(Some(self.memory()?)),
            ("physical", []) => bail!("Name an address, such as physical/0x100000."),
            ("physical", [address, rest @ ..]) => {
                let address = self.evaluate(0, address)?;
                self.bytes(Space::Physical, address, format!("physical/{address:#x}"), rest)
            }
            ("pci", rest) => self.pci(rest),
            ("ioapic", []) => self.routes().map(Some),
            ("ioapic", [pin]) => self.route(pin).map(Some),
            ("serial", rest) => self.serial(rest),
            ("symbols", rest) => Ok(Some(self.symbols(rest.first().unwrap_or(&"")))),
            ("structures", rest) => self.structures(rest),
            _ if first.starts_with("cpu") => {
                let cpu = first[3..].parse().context("Processors are called cpu0, cpu1 and so on.")?;
                self.hardware.check_cpu(cpu)?;
                self.processor(cpu, rest, only)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn prefetch_processors(&self) {
        if self.hardware.cpus > 1
            && self.processors.borrow().is_empty()
            && let Ok(all) = self.hardware.all_registers()
        {
            self.processors.borrow_mut().extend(all);
        }
    }

    fn machine(&self) -> Result<Place> {
        let mut place = Place::new("", "", "");
        place.about = format!(
            "An {} machine. Every place has a path, and what has a value can be changed by its path.",
            self.hardware.arch.label()
        );
        self.prefetch_processors();
        for cpu in 0..self.hardware.cpus {
            let state = self.registers(cpu).map(|r| self.doing(&r)).unwrap_or_default();
            place.enter(format!("cpu{cpu}"), state);
        }
        place.enter("programs", "what runs in the guest, each with its own memory");
        // Both address spaces are in the same monitor response.
        let tree = self.hardware.monitor(None, "info mtree -f")?;
        let regions = super::super::memory::parse_map(&tree, false);
        let map = RegionCoverage::new(&regions);
        let ram = map.kinds.iter().find(|(kind, _)| *kind == Kind::Ram).map_or(0, |(_, bytes)| *bytes);
        place.enter("memory", format!("{} regions with {} mapped RAM", regions.len(), mapped_size(ram)));
        place.enter("pci", format!("{} devices", self.hardware.pci_devices()?.len()));
        if self.hardware.arch == Arch::X86_64 {
            place.enter("ioapic", "which device interrupt goes to which processor");
        }
        let serial = match self.hardware.arch {
            Arch::X86_64 => self.has_serial(&super::super::memory::parse_map(&tree, true)),
            Arch::Aarch64 => self.has_serial(&regions),
        };
        if serial {
            place.enter("serial", "the first serial port");
        }
        let count = self.taught.symbols.iter().map(|s| s.len()).sum::<usize>();
        place.enter("symbols", if count == 0 { "none were taught".into() } else { format!("{count} names") });
        let count = self.taught.libraries.iter().map(|l| l.matching("").len()).sum::<usize>();
        place.enter("structures", if count == 0 { "none were taught".into() } else { format!("{count} structures") });
        Ok(place)
    }

    // ---- Processors ------------------------------------------------------------------------------------

    pub fn registers(&self, cpu: u32) -> Result<std::cell::Ref<'_, Registers>> {
        if !self.processors.borrow().contains_key(&cpu) {
            let registers = self.hardware.registers(cpu)?;
            self.processors.borrow_mut().insert(cpu, registers);
        }
        Ok(std::cell::Ref::map(self.processors.borrow(), |all| &all[&cpu]))
    }

    /// A system register of an ARM processor.
    fn system(&self, cpu: u32, name: &str) -> Result<u64> {
        ensure!(
            self.hardware.has_debugger(),
            "The hypervisor does not tell what is in {name}. In the virtual machine's settings, set hardware \
             acceleration to emulation."
        );
        let key = (cpu, name.to_ascii_uppercase());
        {
            let steady = self.hardware.session.bench.steady.lock().unwrap();
            if !steady.is_empty() {
                return steady
                    .get(&key.1)
                    .copied()
                    .with_context(|| format!("{name} is only known while the guest is paused."));
            }
        }
        if let Some(value) = self.system.borrow().get(&key) {
            return Ok(*value);
        }
        let read = || self.hardware.system_register(cpu, &key.1);
        let value = if self.hardware.is_mine() { read()? } else { self.hardware.held(read)? };
        self.system.borrow_mut().insert(key, value);
        Ok(value)
    }

    /// What a processor does right now, in one line.
    fn doing(&self, registers: &Registers) -> String {
        let at = registers.position();
        let at = self.taught.symbol_at(at).unwrap_or_else(|| format!("{at:#x}"));
        let state = if registers.text.contains("HLT=1") { "waits for an interrupt" } else { "is" };
        format!("{state} at {at}, {}", self.privilege(registers))
    }

    fn privilege(&self, registers: &Registers) -> String {
        match self.hardware.arch {
            Arch::X86_64 => {
                let ring = registers.text.split("CPL=").nth(1).and_then(|t| t.chars().next()).unwrap_or('0');
                let who = if ring == '3' { "a program" } else { "the kernel" };
                format!("in ring {ring}, {who}")
            }
            Arch::Aarch64 => {
                let mode = bits::PSTATE[0].form.meaning(registers.get("PSTATE").unwrap_or(0) & 15);
                format!("in {mode}")
            }
        }
    }

    fn processor(&self, cpu: u32, rest: &[&str], only: Option<&str>) -> Result<Option<Place>> {
        let path = format!("cpu{cpu}");
        let Some((name, inner)) = rest.split_first() else { return self.overview(cpu).map(Some) };
        let name = name.to_ascii_lowercase();
        let is_pc = self.hardware.arch == Arch::X86_64;
        // A field lookup will build its parent below. Avoid constructing that
        // entire parent once just to discard it here.
        if !inner.is_empty() && !matches!(name.as_str(), "pages" | "at" | "gdt" | "idt") {
            return Ok(None);
        }
        let nothing_more = |place: Place| Ok(inner.is_empty().then_some(place));
        match name.as_str() {
            "registers" => nothing_more(self.general(cpu, only)?),
            "flags" => nothing_more(self.flags(cpu)?),
            "pages" => self.pages(cpu, inner),
            "callers" => nothing_more(self.callers(cpu)?),
            "at" => {
                let (address, rest) = inner.split_first().context("Name an address, such as at/0x100000 or at/pc.")?;
                let address = self.evaluate(cpu, address)?;
                self.bytes(Space::Virtual { cpu, table: None }, address, format!("{path}/at/{address:#x}"), rest)
            }
            "segments" if is_pc => nothing_more(self.segments(cpu)?),
            "gdt" if is_pc => self.descriptors(cpu, inner),
            "idt" if is_pc => self.gates(cpu, inner),
            "vectors" if !is_pc => nothing_more(self.vectors(cpu)?),
            _ if is_pc => match PC.iter().find(|c| c.name == name) {
                Some(control) => nothing_more(self.control(cpu, control)?),
                None => Ok(None),
            },
            _ => match arm_control(&name) {
                Some(control) => {
                    let value = self.system(cpu, &name)?;
                    let mut place = Place::new(format!("{path}/{name}"), control.title, "");
                    place.raw = Some((value as u128, 64));
                    place.fields = self.values(control.table, value as u128, None);
                    place.fields.iter_mut().for_each(|f| f.fixed = ARM_ONLY_SHOWS.into());
                    nothing_more(place)
                }
                None => Ok(None),
            },
        }
    }

    fn callers(&self, cpu: u32) -> Result<Place> {
        let path = format!("cpu{cpu}");
        let callers = self.hardware.callers(cpu, 64)?;
        let about = match callers.iter().skip(1).all(|c| c.is_certain) {
            true => "Where it is, and where it goes back to from there, the nearest first.",
            false => {
                "Where it is, and the addresses of code on its stack, the nearest first. This code keeps no frames, so \
                 some of them are left over from calls that are done."
            }
        };
        let mut place = Place::new(format!("{path}/callers"), "Who called this", about);
        for (index, caller) in callers.into_iter().enumerate() {
            let kept = caller.kept.map(|k| format!("kept at {k:#x}")).unwrap_or_else(|| "it is here".into());
            place.inside.push(Entry {
                path: format!("{path}/at/{:#x}", caller.address),
                name: format!("{index}"),
                about: format!("{:#x}  {}  ({kept})", caller.address, caller.name.unwrap_or_default()),
            });
        }
        Ok(place)
    }

    fn overview(&self, cpu: u32) -> Result<Place> {
        let registers = self.registers(cpu)?;
        let is_pc = self.hardware.arch == Arch::X86_64;
        let path = format!("cpu{cpu}");
        let mut place = Place::new(&path, "Processor", self.doing(&registers));
        let at = registers.position();
        let field = place.add("position", format!("{at:#x}"), self.taught.symbol_at(at).unwrap_or_default());
        field.link = Some(format!("{path}/at/{at:#x}"));
        place.add("privilege", self.privilege(&registers).trim_start_matches("in "), "");
        let flags = registers.get("PSTATE").or_else(|| register(self.hardware.arch, &registers, "rflags")).unwrap_or(0);
        let lets = if is_pc { flags & 1 << 9 != 0 } else { flags & 1 << 7 == 0 };
        let field = place.add("interrupts", if lets { "on" } else { "off" }, "");
        field.link = Some(format!("{path}/flags"));
        if is_pc {
            let mode = |name| registers.get(name).unwrap_or(0);
            let scheme = Scheme::of_pc(mode("CR0"), mode("CR3"), mode("CR4"), mode("EFER"));
            let works = match (mode("CR0") & 1, mode("EFER") >> 10 & 1) {
                (0, _) => "real mode",
                (_, 1) => "long mode",
                _ => "protected mode",
            };
            place.add("mode", works, "").link = Some(format!("{path}/cr0"));
            match scheme {
                Some(scheme) => {
                    place.add("paging", scheme.text(), "").link = Some(format!("{path}/pages"));
                }
                None => _ = place.add("paging", "off", ""),
            }
        }
        place.fields.iter_mut().for_each(|f| f.fixed = SUMMARY.into());
        place.enter("registers", "the general registers");
        place.enter("flags", "results of calculations, interrupts and privilege");
        if is_pc {
            PC.iter().for_each(|c| place.enter(c.name, c.title));
            place.enter("segments", "segment registers with what is loaded in them");
            place.enter("gdt", "descriptors of segments");
            place.enter("idt", "where exceptions and interrupts go");
        } else if self.hardware.has_debugger() {
            let level = level(&registers);
            let own = |c: &&Control| level == 1 || c.name != "ttbr1";
            ARM.iter().filter(own).for_each(|c| place.enter(format!("{}_el{level}", c.name), c.title));
            place.enter("vectors", "where exceptions and interrupts go");
        } else {
            place.notes.push("Its system registers are only known for emulated processors.".into());
        }
        place.enter("pages", "what is mapped where, and who can use it");
        place.enter("callers", "who called what it is doing, and where it goes back to");
        place.enter("at", "memory as this processor sees it, for example at/pc");
        Ok(place)
    }

    /// Whether a value is likely to be an address, for a link to it.
    fn link(&self, cpu: u32, value: u64) -> Option<String> {
        if value < 0x1000 {
            return None;
        }
        let is_mapped = match self.hardware.arch {
            // Following the tables of an ARM processor could stop it for a moment, only for a link.
            Arch::Aarch64 => self.taught.symbol_at(value).is_some(),
            Arch::X86_64 => match self.scheme(cpu, value) {
                Ok(Some(scheme)) => {
                    scheme.walk(value, |at| self.entry(at, scheme.width)).last().is_some_and(|s| s.is_page)
                }
                _ => false,
            },
        };
        is_mapped.then(|| format!("cpu{cpu}/at/{value:#x}"))
    }

    fn general(&self, cpu: u32, only: Option<&str>) -> Result<Place> {
        let registers = self.registers(cpu)?;
        let mut place = Place::new(format!("cpu{cpu}/registers"), "General registers", "");
        let names: Vec<String> = match self.hardware.arch {
            Arch::X86_64 => ["rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp"]
                .into_iter()
                .map(String::from)
                .chain((8..16).map(|n| format!("r{n}")))
                .chain(["rip".into()])
                .collect(),
            Arch::Aarch64 => (0..31).map(|n| format!("x{n}")).chain(["sp".into(), "pc".into()]).collect(),
        };
        for name in names {
            let Some(value) = register(self.hardware.arch, &registers, &name) else { continue };
            let site = Site {
                home: Home::Register { cpu, name: name.clone(), width: 8 },
                part: Part::Bits(bits::whole(64), Form::Hex),
                is_mapping: false,
            };
            let field = place.add(name, format!("{value:#x}"), self.taught.symbol_at(value).unwrap_or_default());
            // A link can require a page-table walk. Skip siblings for isolated field reads.
            if only.is_none_or(|wanted| wanted.eq_ignore_ascii_case(&field.name)) {
                field.link = self.link(cpu, value);
            }
            field.site = Some(site);
            field.fixed = self.why_fixed();
        }
        Ok(place)
    }

    fn why_fixed(&self) -> String {
        if self.hardware.has_debugger() { String::new() } else { NOT_EMULATED.into() }
    }

    fn flags(&self, cpu: u32) -> Result<Place> {
        let (name, table): (_, &[Bits]) = match self.hardware.arch {
            Arch::X86_64 => ("rflags", &bits::RFLAGS),
            Arch::Aarch64 => ("pstate", &bits::PSTATE),
        };
        let value = register(self.hardware.arch, &*self.registers(cpu)?, name).context("QEMU shows no flags.")?;
        let home = Home::Register { cpu, name: name.into(), width: 4 };
        let mut place = Place::new(format!("cpu{cpu}/flags"), "Flags", "");
        self.fill(&mut place, table, value as u128, 32, home);
        place.fields.iter_mut().filter(|f| f.fixed.is_empty()).for_each(|f| f.fixed = self.why_fixed());
        Ok(place)
    }

    fn control(&self, cpu: u32, control: &Control) -> Result<Place> {
        let value =
            self.registers(cpu)?.get(control.name).with_context(|| format!("QEMU does not show {}.", control.name))?;
        let mut place = Place::new(format!("cpu{cpu}/{}", control.name), control.title, "");
        let home = Home::Register { cpu, name: control.name.into(), width: 8 };
        self.fill(&mut place, control.table, value as u128, 64, home);
        for field in &mut place.fields {
            match field.name.as_str() {
                "table" => field.link = Some(format!("cpu{cpu}/pages")),
                "address" => field.link = Some(format!("cpu{cpu}/pages/{}", field.value)),
                _ => {}
            }
            if field.fixed.is_empty() {
                field.fixed = self.why_fixed();
            }
        }
        if !self.hardware.has_debugger() {
            place.whole = None;
        }
        Ok(place)
    }

    /// The fields of a value, and where they are kept if they can be changed.
    fn values(&self, table: &[Bits], raw: u128, home: Option<&Home>) -> Vec<Field> {
        let field = |b: &Bits| {
            let value = bits::extract(&b.pieces, raw);
            let mut field = Field { name: b.name.into(), value: b.form.show(value), ..Field::default() };
            field.meaning = match b.form {
                Form::Address => self.taught.symbol_at(value).unwrap_or_default(),
                _ => b.form.meaning(value),
            };
            field.about = b.about.into();
            field.risk = b.risk.into();
            if b.fixed {
                field.fixed = "Only the hardware sets it.".into();
            }
            // Without a home the bits are still known.
            let home = home.cloned().unwrap_or(Home::Memory(Vec::new()));
            field.site = Some(Site { home, part: Part::Bits(b.pieces, b.form.clone()), is_mapping: false });
            field
        };
        table.iter().map(field).collect()
    }

    fn fill(&self, place: &mut Place, table: &[Bits], raw: u128, width: u32, home: Home) {
        place.raw = Some((raw, width));
        place.fields = self.values(table, raw, Some(&home));
        if width <= 64 {
            let part = Part::Bits(bits::whole(width as u8), Form::Hex);
            place.whole = Some(Site { home, part, is_mapping: false });
        }
    }

    fn segments(&self, cpu: u32) -> Result<Place> {
        let registers = self.registers(cpu)?;
        let mut place = Place::new(format!("cpu{cpu}/segments"), "Segment registers", "What was loaded from the GDT.");
        let is_long = registers.get("EFER").unwrap_or(0) & 1 << 10 != 0;
        for name in SEGMENTS {
            let Some(line) = registers.text.lines().find(|l| l.split('=').next().is_some_and(|n| n.trim_end() == name))
            else {
                continue;
            };
            let words: Vec<_> = line.split('=').nth(1).unwrap_or("").split_whitespace().collect();
            let number = |at: usize| words.get(at).and_then(|w| u64::from_str_radix(w, 16).ok()).unwrap_or(0);
            let (selector, base, limit, flags) = (number(0), number(1), number(2), number(3));
            let raw = (flags as u128) << 32;
            let table: &[Bits] = if flags >> 12 & 1 == 1 { &bits::SEGMENT } else { &bits::SYSTEM_SEGMENT };
            let kind = table.iter().find(|b| b.name == "type").unwrap();
            // In long mode, most of them stay empty.
            let kind = match flags >> 15 & 1 {
                0 => "nothing loaded".to_owned(),
                _ => kind.form.meaning(bits::extract(&kind.pieces, raw)),
            };
            let long = if is_long && flags >> 21 & 1 == 1 { ", 64-bit" } else { "" };
            let field =
                place.add(name, format!("{selector:#x}"), format!("{kind}{long}, base {base:#x}, limit {limit:#x}"));
            field.link = (selector & !7 != 0 && selector & 4 == 0).then(|| format!("cpu{cpu}/gdt/{}", selector >> 3));
            field.fixed = "Change the descriptor, or the base of FS and GS with an instruction of the guest.".into();
        }
        Ok(place)
    }

    /// Address and limit of the GDT or IDT.
    fn table(&self, cpu: u32, name: &str) -> Result<(u64, u64)> {
        let registers = self.registers(cpu)?;
        let line = registers.text.lines().find_map(|l| l.strip_prefix(name)?.trim_start().strip_prefix('='));
        let mut words = line.unwrap_or("").split_whitespace().map(|w| u64::from_str_radix(w, 16).ok());
        match (words.next().flatten(), words.next().flatten()) {
            (Some(base), Some(limit)) => Ok((base, limit)),
            _ => bail!("QEMU does not say where the {name} is."),
        }
    }

    fn is_long(&self, cpu: u32) -> Result<bool> {
        Ok(self.registers(cpu)?.get("EFER").unwrap_or(0) & 1 << 10 != 0)
    }

    fn descriptors(&self, cpu: u32, rest: &[&str]) -> Result<Option<Place>> {
        let (base, limit) = self.table(cpu, "GDT")?;
        let path = format!("cpu{cpu}/gdt");
        let count = (limit + 1) / 8;
        let space = Space::Virtual { cpu, table: None };
        let is_long = self.is_long(cpu)?;
        // Those of the system have another form, and in long mode twice the length.
        let table = |low: u64| -> (&'static [Bits], usize) {
            match (low >> 44 & 1, is_long) {
                (1, _) => (&bits::SEGMENT, 8),
                (_, true) => (&bits::SYSTEM_SEGMENT, 16),
                _ => (&bits::SYSTEM_SEGMENT[..], 8),
            }
        };
        let Some((which, inner)) = rest.split_first() else {
            let mut place = Place::new(&path, "Global descriptor table", format!("{count} descriptors at {base:#x}."));
            let window = self.window(space, base, limit as usize + 1)?;
            let mut index = 0;
            while index < count as usize {
                let at = index * 8;
                let low = wide(&window.bytes[at..(at + 8).min(window.bytes.len())]) as u64;
                let (table, length) = table(low);
                if low != 0 {
                    let raw = wide(&window.bytes[at..(at + length).min(window.bytes.len())]);
                    place.enter(index.to_string(), brief(table, raw, &["type", "dpl", "base"], &self.taught));
                }
                index += length / 8;
            }
            return Ok(Some(place));
        };
        let Ok(index) = parse_address(which) else { bail!("Name a descriptor by its number, such as {path}/1.") };
        ensure!(index < count, "The GDT has the descriptors 0 to {}.", count.saturating_sub(1));
        if !inner.is_empty() {
            return Ok(None);
        }
        let first = self.window(space, base + index * 8, 8)?;
        let low = wide(&first.bytes) as u64;
        let (table, length) = table(low);
        let mut place = Place::new(format!("{path}/{index}"), "Descriptor", format!("Selector {:#x}.", index * 8));
        let window = if length == 8 { first } else { self.window(space, base + index * 8, length)? };
        let home = window.part(0, length);
        self.fill(&mut place, table, wide(&window.bytes), length as u32 * 8, home);
        place.notes.push("Processors notice a change when they load the segment the next time.".into());
        Ok(Some(place))
    }

    fn gates(&self, cpu: u32, rest: &[&str]) -> Result<Option<Place>> {
        let (base, limit) = self.table(cpu, "IDT")?;
        let path = format!("cpu{cpu}/idt");
        let space = Space::Virtual { cpu, table: None };
        ensure!(
            self.registers(cpu)?.get("CR0").unwrap_or(0) & 1 == 1,
            "In real mode, interrupts go to the addresses at physical/0x0."
        );
        let (table, length): (&[Bits], usize) =
            if self.is_long(cpu)? { (&bits::GATE64, 16) } else { (&bits::GATE32, 8) };
        let count = (limit as usize + 1) / length;
        let Some((which, inner)) = rest.split_first() else {
            let about = format!("{count} gates at {base:#x}. Exceptions can also be named, such as {path}/#PF.");
            let mut place = Place::new(&path, "Interrupt descriptor table", about);
            let window = self.window(space, base, count * length)?;
            for (index, raw) in window.bytes.chunks_exact(length).enumerate() {
                let raw = wide(raw);
                if raw >> 47 & 1 == 1 {
                    let text = brief(table, raw, &["handler", "dpl"], &self.taught);
                    place.enter(index.to_string(), format!("{}: {text}", exception(index)));
                }
            }
            return Ok(Some(place));
        };
        let short = which.trim_start_matches('#').to_ascii_uppercase();
        let named = bits::EXCEPTIONS.iter().position(|e| e.contains(&format!("(#{short})")));
        let index = match named {
            Some(index) => index,
            None => parse_address(which)
                .ok()
                .with_context(|| format!("'{which}' is not a gate. Use a number or a name such as #PF."))?
                as usize,
        };
        ensure!(index < count, "The IDT has the gates 0 to {}.", count.saturating_sub(1));
        if !inner.is_empty() {
            return Ok(None);
        }
        let at = base + (index * length) as u64;
        let mut place = Place::new(format!("{path}/{index}"), exception(index), "");
        let window = self.window(space, at, length)?;
        self.fill(&mut place, table, wide(&window.bytes), length as u32 * 8, window.part(0, length));
        for field in &mut place.fields {
            match field.name.as_str() {
                "handler" => field.link = Some(format!("cpu{cpu}/at/{}", field.value)),
                "selector" => {
                    let selector = wide(&window.bytes) as u64 >> 16 & 0xFFFF;
                    field.link = (selector >> 3 != 0).then(|| format!("cpu{cpu}/gdt/{}", selector >> 3));
                }
                _ => {}
            }
        }
        Ok(Some(place))
    }

    fn vectors(&self, cpu: u32) -> Result<Place> {
        let level = level(&*self.registers(cpu)?);
        let base = self.system(cpu, &format!("vbar_el{level}"))? & !0x7FF;
        let about = format!("The code at {base:#x} that runs for each kind of exception.");
        let mut place = Place::new(format!("cpu{cpu}/vectors"), "Exception vectors", about);
        for index in 0..16 {
            let address = base + index * 0x80;
            let (from, what) = (VECTORS[0][index as usize / 4], VECTORS[1][index as usize % 4]);
            let symbol = self.taught.symbol_at(address).unwrap_or_default();
            place.inside.push(Entry {
                path: format!("cpu{cpu}/at/{address:#x}"),
                name: format!("{address:#x}"),
                about: format!("{what} from {from}  {symbol}").trim_end().to_owned(),
            });
        }
        Ok(place)
    }

    // ---- Page tables -----------------------------------------------------------------------------------

    /// One entry of a page table.
    pub fn entry(&self, at: u64, width: u8) -> Option<u64> {
        self.view().ok()?.number(at, width)
    }

    /// The page tables that a processor uses for an address. `None` while there are none.
    pub fn scheme(&self, cpu: u32, address: u64) -> Result<Option<Scheme>> {
        if self.hardware.arch == Arch::X86_64 {
            let registers = self.registers(cpu)?;
            let of = |name| registers.get(name).unwrap_or(0);
            return Ok(Scheme::of_pc(of("CR0"), of("CR3"), of("CR4"), of("EFER")));
        }
        if !self.hardware.has_debugger() {
            return Ok(Some(Scheme::of_arm(self.hardware.table_in_use(self.view()?, cpu, address)?, 48, false)));
        }
        let level = level(&*self.registers(cpu)?);
        if self.system(cpu, &format!("sctlr_el{level}"))? & 1 == 0 {
            return Ok(None);
        }
        let upper = address >> 55 & 1 == 1 && level == 1;
        let tcr = self.system(cpu, &format!("tcr_el{level}"))?;
        let (size, granule, small) =
            if upper { (tcr >> 16 & 63, tcr >> 30 & 3, 2) } else { (tcr & 63, tcr >> 14 & 3, 0) };
        ensure!(granule == small, "Only page tables with pages of 4 KB can be followed.");
        let bits = 64 - size as u32;
        let is_wide = tcr >> if level == 1 { 59 } else { 32 } & 1 == 1;
        ensure!((21..=if is_wide { 52 } else { 48 }).contains(&bits), "Addresses of {bits} bits cannot be followed.");
        let root = self.system(cpu, &format!("ttbr{}_el{level}", upper as u8))?;
        Ok(Some(Scheme::of_arm(root, bits, is_wide)))
    }

    /// The same for another program, whose top table is `table`.
    pub fn scheme_of(&self, cpu: u32, table: u64, address: u64) -> Result<Scheme> {
        if self.hardware.arch == Arch::Aarch64 {
            // How a processor divides addresses is only known while it can be asked, and nearly always this.
            let scheme = self.scheme(cpu, address).ok().flatten();
            return Ok(scheme.unwrap_or_else(|| Scheme::of_arm(table, 48, false)).with_root(table));
        }
        let scheme = self.scheme(cpu, address)?;
        Ok(scheme.context("Paging is off, so there is no other page table to use.")?.with_root(table))
    }

    fn pages(&self, cpu: u32, rest: &[&str]) -> Result<Option<Place>> {
        const OFF: &str = "Paging is off, so every address is where it says.";
        // A failed map query must not be reported as an empty set of mappings.
        self.view()?;
        let path = format!("cpu{cpu}/pages");
        match rest {
            [] | ["writable-code"] => {
                let mut place = Place::new(&path, "What is mapped", "");
                let only_risky = !rest.is_empty();
                if only_risky {
                    place = Place::new(format!("{path}/writable-code"), "Memory that can be written and run", "");
                }
                // The kernel of an ARM system has tables of its own.
                let level = if self.hardware.arch == Arch::Aarch64 { level(&*self.registers(cpu)?) } else { 0 };
                let halves: &[u64] = if level == 1 { &[0, 0xFFFF_0000_0000_0000] } else { &[0] };
                for half in halves {
                    let scheme = match self.scheme(cpu, *half) {
                        Ok(Some(scheme)) => scheme,
                        Ok(None) => bail!(OFF),
                        Err(e) if halves.len() > 1 => {
                            place.notes.push(format!("{e:#}"));
                            continue;
                        }
                        Err(e) => return Err(e),
                    };
                    let wanted = if only_risky { |r: Rights| r.write && r.run } else { |_: Rights| true };
                    let (ranges, cut) =
                        scheme.ranges(*half != 0, MOST_RANGES, wanted, |at| self.entry(at, scheme.width));
                    place.about += &format!("{}. ", scheme.text());
                    for range in ranges {
                        let size = super::pages::size(range.last.wrapping_sub(range.start).saturating_add(1));
                        let symbol = self.taught.symbol_at(range.start).unwrap_or_default();
                        place.inside.push(Entry {
                            path: format!("{path}/{:#x}", range.start),
                            name: format!("{:#x}", range.start),
                            about: format!("to {:#x}, {size}: {}  {symbol}", range.last, range.rights.text())
                                .trim_end()
                                .into(),
                        });
                    }
                    if cut {
                        place.notes.push("There is more. Name an address to see how it is mapped.".into());
                    }
                }
                place.about = place.about.trim_end().to_owned();
                if only_risky && place.inside.is_empty() && place.notes.is_empty() {
                    place.about += " There is none.";
                }
                if !only_risky {
                    place.enter("writable-code", "only what can both be written and run");
                }
                Ok(Some(place))
            }
            [address, inner @ ..] => {
                let address = self.evaluate(cpu, address)?;
                let scheme = self.scheme(cpu, address)?.context(OFF)?;
                let steps = scheme.walk(address, |at| self.entry(at, scheme.width));
                let last = steps.last().context("The page table is not in memory.")?;
                let step = match inner {
                    [] => last,
                    [level] => match steps.iter().find(|s| s.level == *level) {
                        Some(step) => step,
                        None => return Ok(None),
                    },
                    _ => return Ok(None),
                };
                let base = format!("{path}/{address:#x}");
                let mut place = Place::new(&base, "", "");
                let covers = super::pages::size(step.covers);
                if inner.is_empty() {
                    place.title = "How an address is mapped".into();
                    place.about = match scheme.target(last, address) {
                        Some(physical) => {
                            let rights = scheme.rights(&steps).text();
                            format!("It is at physical address {physical:#x}, in a page of {covers}: {rights}.")
                        }
                        None => format!(
                            "Nothing is mapped there. The way ends in {} with an entry for {covers}.",
                            last.level
                        ),
                    };
                    for step in &steps {
                        let text = if step.is_page { "the page" } else { "a table" };
                        let text = if step.entry & 1 == 0 { "empty" } else { text };
                        place.enter(step.level, format!("{text}, entry {:#x} at {:#x}", step.entry, step.at));
                    }
                } else {
                    place.path = format!("{base}/{}", step.level);
                    place.title = "Entry of a page table".into();
                    place.about = format!("The entry at {:#x}, which decides about {covers}.", step.at);
                }
                let home = Home::Memory(vec![(step.at, scheme.width as usize)]);
                self.fill(&mut place, scheme.bits(step), step.entry as u128, scheme.width as u32 * 8, home);
                let start = address & !(step.covers - 1);
                for field in &mut place.fields {
                    if step.covers > 4096 {
                        let reach = format!("It decides about {covers} from {start:#x}.");
                        field.risk = format!("{} {reach}", field.risk).trim_start().to_owned();
                    }
                    if matches!(field.name.as_str(), "frame" | "table") {
                        field.link = Some(format!("physical/{}", field.value));
                    }
                }
                let sites = place.fields.iter_mut().filter_map(|f| f.site.as_mut()).chain(place.whole.as_mut());
                sites.for_each(|s| s.is_mapping = true);
                if !self.hardware.has_debugger() {
                    let note = "A processor may use what this said before until the guest makes it forget that.";
                    place.notes.push(note.into());
                }
                Ok(Some(place))
            }
        }
    }

    // ---- Memory ----------------------------------------------------------------------------------------

    fn memory(&self) -> Result<Place> {
        let mut place = Place::new("memory", "Memory map", "What is at which physical address.");
        let view = self.view()?;
        let map = RegionCoverage::new(view.regions());
        place.add("mapped", mapped_size(map.total), "Distinct physical addresses");
        for (kind, bytes) in map.kinds {
            if bytes == 0 {
                continue;
            }
            let (name, meaning) = match kind {
                Kind::Ram => ("ram", "RAM"),
                Kind::Rom => ("rom", "Read-only memory"),
                Kind::Flash => ("flash", "Flash memory"),
                Kind::Device => ("devices", "Device registers"),
            };
            place.add(name, mapped_size(bytes), meaning);
        }
        if map.overlap {
            place.notes.push("Regions overlap. Each address counts once per type and once in the total.".into());
        }
        for region in view.regions() {
            let kind = match region.kind {
                Kind::Ram => "memory",
                Kind::Rom => "read-only memory",
                Kind::Flash => "flash",
                Kind::Device => "device",
            };
            let size = mapped_size((u128::from(region.last) + 1).saturating_sub(u128::from(region.start)));
            place.inside.push(Entry {
                path: format!("physical/{:#x}", region.start),
                name: format!("{:#x}", region.start),
                about: format!("to {:#x}, {size}: {}, {kind}", region.last, region.name),
            });
        }
        Ok(place)
    }

    /// Memory at an address, as numbers or as a structure.
    pub fn bytes(&self, space: Space, address: u64, path: String, rest: &[&str]) -> Result<Option<Place>> {
        if space == Space::Physical
            && let Some(region) = self.view()?.region(address).filter(|r| r.kind == Kind::Device)
        {
            return Ok(if rest.is_empty() { Some(self.device_register(region, address, path)?) } else { None });
        }
        if !rest.is_empty() && !is_plain(rest) {
            return self.structure(space, address, &path, rest);
        }
        if !rest.is_empty() {
            return Ok(None);
        }
        let mut parts = Vec::new();
        let seen = self.view()?.glance_parts(space, address, SHOWN, |at, len| parts.push((at, len)))?;
        ensure!(seen.kind != Kind::Device, no_touch(&seen.name, seen.physical));
        let window = super::walk::Window { bytes: seen.bytes, parts };
        let mut place = Place::new(path, self.taught.symbol_at(address).unwrap_or_default(), "");
        place.about = format!("At {:#x} in {}.", seen.physical, seen.name);
        let cpu = if let Space::Virtual { cpu, .. } = space { cpu } else { 0 };
        for (name, width) in [("u8", 8), ("u16", 16), ("u32", 32), ("u64", 64)] {
            if window.bytes.len() * 8 < width as usize {
                continue;
            }
            let mut field = window.field(name, 0, width, Form::Hex);
            let value = wide(&window.bytes[..width as usize / 8]) as u64;
            field.meaning =
                if width == 64 { self.taught.symbol_at(value).unwrap_or_default() } else { value.to_string() };
            field.link = if width == 64 { self.link(cpu, value) } else { None };
            place.fields.push(field);
        }
        let length = window.bytes.iter().take_while(|b| matches!(b, b' '..=b'~' | b'\t' | b'\n' | b'\r')).count();
        if length >= 3 {
            place.fields.push(window.show("text", 0, length, Part::Text));
        }
        for (index, line) in window.bytes.chunks(16).enumerate() {
            const DIGITS: &[u8] = b"0123456789abcdef";
            let mut hex = String::with_capacity(47);
            for &byte in line {
                if !hex.is_empty() {
                    hex.push(' ');
                }
                hex.push(DIGITS[(byte >> 4) as usize] as char);
                hex.push(DIGITS[(byte & 15) as usize] as char);
            }
            let letters: String =
                line.iter().map(|b| if (b' '..=b'~').contains(b) { *b as char } else { '.' }).collect();
            place.inside.push(Entry {
                path: format!(
                    "{}/{:#x}",
                    place.path.rsplit_once('/').map_or("", |p| p.0),
                    address.wrapping_add(index as u64 * 16)
                ),
                name: format!("+{:#x}", index * 16),
                about: format!("{hex:47}  {letters}"),
            });
        }
        if let Space::Virtual { cpu, .. } = space {
            place.notes.push(format!("How it is mapped is in cpu{cpu}/pages/{address:#x}."));
        }
        if !self.taught.libraries.is_empty() {
            place.notes.push(format!("Add the name of a structure to read it as one: {}/<structure>.", place.path));
        }
        Ok(Some(place))
    }

    fn device_register(&self, region: &Region, address: u64, path: String) -> Result<Place> {
        let about = format!("{:#x} bytes into the registers of {}.", address - region.start, region.name);
        let mut place = Place::new(path, "Register of a device", about);
        for width in [1u8, 2, 4, 8] {
            if !address.is_multiple_of(width as u64) {
                continue;
            }
            let part = Part::Bits(bits::whole(width * 8), Form::Hex);
            // One access, of the width that nearly all devices are made for.
            let value = match self.touch && width == 4 {
                true => format!("{:#x}", wide(&self.hardware.read(Space::Physical, address, 4, 4)?)),
                false => "not read".into(),
            };
            let field = place.add(format!("u{}", width as u32 * 8), value, "");
            field.risk = "Writing to a device is a command to it, and cannot be taken back.".into();
            field.site = Some(Site { home: Home::Device { address, width }, part, is_mapping: false });
        }
        if !self.touch {
            place
                .notes
                .push("Reading a register can change the device, so it is only read when that is asked for.".into());
        }
        Ok(place)
    }

    // ---- Devices ---------------------------------------------------------------------------------------

    fn device(&self, name: &str) -> Result<(Slot, Value)> {
        let slot = Slot::parse(name);
        for device in self.hardware.pci_devices()? {
            let of = |key: &str| device[key].as_u64().unwrap_or(0) as u8;
            let own = Slot { bus: of("bus"), device: of("slot"), function: of("function") };
            let id = device["qdev_id"].as_str().unwrap_or("");
            if slot == Some(own) || !id.is_empty() && (id == name || id.strip_suffix("-dev") == Some(name)) {
                return Ok((own, device));
            }
        }
        bail!("There is no PCI device '{name}'.")
    }

    fn pci(&self, rest: &[&str]) -> Result<Option<Place>> {
        let kind = |device: &Value| {
            let text = device["class_info"]["desc"].as_str().unwrap_or("Device");
            match device["qdev_id"].as_str().unwrap_or("") {
                "" => text.to_owned(),
                id => format!("{text} {id}"),
            }
        };
        let Some((name, inner)) = rest.split_first() else {
            let mut place = Place::new("pci", "PCI devices", "");
            for device in self.hardware.pci_devices()? {
                let of = |key: &str| device[key].as_u64().unwrap_or(0) as u8;
                let slot = Slot { bus: of("bus"), device: of("slot"), function: of("function") };
                let command = wide(&self.hardware.read_config(slot, 4, 2)?);
                let on: Vec<_> = bits::PCI_COMMAND
                    .iter()
                    .filter(|b| bits::extract(&b.pieces, command) == 1)
                    .map(|b| b.name)
                    .collect();
                let on = if on.is_empty() { "all off".into() } else { on.join(", ") };
                place.enter(slot.to_string(), format!("{}: {on}", kind(&device)));
            }
            return Ok(Some(place));
        };
        let (slot, device) = self.device(name)?;
        let path = format!("pci/{slot}");
        let config = self.hardware.read_config(slot, 0, 256)?;
        let word = |at: usize| u16::from_le_bytes([config[at], config[at + 1]]);
        let capabilities = capabilities(&config);
        let register = |name: &str, title: &str, table: &'static [Bits], offset: usize| {
            let mut place = Place::new(format!("{path}/{name}"), title, kind(&device));
            let home = Home::Config { slot, offset: offset as u32, width: 2 };
            self.fill(&mut place, table, word(offset) as u128, 16, home);
            Ok(Some(place))
        };
        let capability = |id: u8| capabilities.iter().find(|c| c.0 == id).map(|c| c.1);
        match inner {
            [] => {}
            ["command"] => return register("command", "What the device may do", &bits::PCI_COMMAND, 4),
            ["status"] => return register("status", "What happened to the device", &bits::PCI_STATUS, 6),
            ["msi"] if let Some(at) = capability(5) => {
                return register("msi", "Message interrupts", &bits::MSI, at + 2);
            }
            ["msix"] if let Some(at) = capability(17) => {
                return register("msix", "Message interrupts (MSI-X)", &bits::MSIX, at + 2);
            }
            _ => return Ok(None),
        }
        let mut place = Place::new(&path, kind(&device), "");
        let known = |value: String, meaning: &str| (value, meaning.to_owned());
        for (name, (value, meaning)) in [
            ("vendor", known(format!("{:#06x}", word(0)), vendor(word(0)))),
            ("device", known(format!("{:#06x}", word(2)), "")),
            ("revision", known(config[8].to_string(), "")),
        ] {
            place.add(name, value, meaning).fixed = BY_DEVICE.into();
        }
        let part = Part::Bits(bits::whole(8), Form::Number);
        let home = Home::Config { slot, offset: 0x3C, width: 1 };
        let field = place.add("interrupt_line", config[0x3C].to_string(), "");
        field.about = "What the firmware tells the system about its interrupt. Changes nothing by itself.".into();
        field.site = Some(Site { home, part, is_mapping: false });
        for region in device["regions"].as_array().into_iter().flatten() {
            let address = region["address"].as_i64().unwrap_or(-1);
            let is_memory = region["type"] == "memory";
            let value = if address < 0 { "nowhere".into() } else { format!("{address:#x}") };
            let size = super::pages::size(region["size"].as_u64().unwrap_or(0));
            let meaning = format!("{size} of {}", if is_memory { "registers or memory" } else { "I/O ports" });
            let field = place.add(format!("bar{}", region["bar"].as_u64().unwrap_or(0)), value, meaning);
            field.fixed = "Moving it needs the size of the area. Use the configuration space itself.".into();
            // A device that is off, or behind a bridge that is, does not answer there.
            let answers = is_memory && address >= 0 && self.view()?.region(address as u64).is_some();
            field.link = answers.then(|| format!("physical/{address:#x}"));
        }
        place.enter("command", brief(&bits::PCI_COMMAND, word(4) as u128, &["memory", "bus_master"], &self.taught));
        place.enter("status", brief(&bits::PCI_STATUS, word(6) as u128, &["interrupt"], &self.taught));
        for (id, name, table) in [(5, "msi", &bits::MSI[..]), (17, "msix", &bits::MSIX[..])] {
            if let Some(at) = capability(id) {
                place.enter(name, brief(table, word(at + 2) as u128, &["enabled"], &self.taught));
            }
        }
        let mut others: Vec<_> = capabilities.iter().filter_map(|c| capability_name(c.0)).collect();
        others.sort();
        others.dedup();
        if !others.is_empty() {
            place.notes.push(format!("It also has: {}.", others.join(", ")));
        }
        Ok(Some(place))
    }

    fn routes(&self) -> Result<Place> {
        let (_, routes) = self.hardware.routes()?;
        let mut place = Place::new("ioapic", "I/O APIC", "Where the interrupt lines of devices go.");
        for (pin, route) in routes.iter().enumerate() {
            let names: &[&str] = if route >> 16 & 1 == 1 { &["masked"] } else { &["vector", "level", "destination"] };
            place.enter(pin.to_string(), brief(&bits::ROUTE, *route as u128, names, &self.taught));
        }
        Ok(place)
    }

    fn route(&self, pin: &str) -> Result<Place> {
        let (_, routes) = self.hardware.routes()?;
        let pin = parse_address(pin).context("Name an interrupt line by its number, such as ioapic/4.")?;
        let route =
            routes.get(pin as usize).with_context(|| format!("There are only the lines 0 to {}.", routes.len() - 1))?;
        let mut place = Place::new(format!("ioapic/{pin}"), "Interrupt line", "");
        self.fill(&mut place, &bits::ROUTE, *route as u128, 64, Home::Route(pin as u32));
        if let Some(field) = place.fields.iter_mut().find(|f| f.name == "vector") {
            field.link = (route & 0xFF != 0).then(|| format!("cpu0/idt/{}", route & 0xFF));
        }
        Ok(place)
    }

    fn has_serial(&self, regions: &[Region]) -> bool {
        match self.hardware.arch {
            Arch::X86_64 => regions.iter().any(|r| r.start == 0x3F8 && r.name.contains("serial")),
            Arch::Aarch64 => regions.iter().any(|r| r.start <= 0x900_0000 && r.last >= 0x900_0000 && r.name == "pl011"),
        }
    }

    /// Only registers that can be read without a character getting lost.
    fn serial(&self, rest: &[&str]) -> Result<Option<Place>> {
        let is_pc = self.hardware.arch == Arch::X86_64;
        let present =
            if is_pc { self.has_serial(&self.hardware.map(true)?) } else { self.has_serial(self.view()?.regions()) };
        ensure!(present, "This machine has no serial port.");
        let registers: &[(&str, &str, u64, &'static [Bits])] = if is_pc {
            &[
                ("interrupts", "When it interrupts", 0x3F9, &bits::UART_IER),
                ("line", "What characters look like", 0x3FB, &bits::UART_LCR),
                ("modem", "Lines to the other side", 0x3FC, &bits::UART_MCR),
            ]
        } else {
            &[
                ("state", "What it is doing", 0x900_0018, &bits::PL011_FR),
                ("line", "What characters look like", 0x900_002C, &bits::PL011_LCR),
                ("control", "What is turned on", 0x900_0030, &bits::PL011_CR),
                ("interrupts", "When it interrupts", 0x900_0038, &bits::PL011_IMSC),
            ]
        };
        let read = |at: u64| match is_pc {
            true => self.hardware.port_in(at as u16, 1),
            false => self.hardware.read(Space::Physical, at, 4, 4).map(|b| wide(&b) as u64),
        };
        match rest {
            [] => {
                let mut place = Place::new("serial", "Serial port", "");
                registers.iter().for_each(|r| place.enter(r.0, r.1));
                Ok(Some(place))
            }
            [name] => {
                let Some((name, title, at, table)) = registers.iter().find(|r| r.0 == *name) else { return Ok(None) };
                ensure!(
                    !is_pc || *at != 0x3F9 || read(0x3FB)? & 0x80 == 0,
                    "The guest is setting the speed of the port, which is in the same register right now."
                );
                let mut place = Place::new(format!("serial/{name}"), *title, "");
                let (home, width) = match is_pc {
                    true => (Home::Port { port: *at as u16, width: 1 }, 8),
                    false => (Home::Device { address: *at, width: 4 }, 32),
                };
                self.fill(&mut place, table, read(*at)? as u128, width, home);
                Ok(Some(place))
            }
            _ => Ok(None),
        }
    }

    // ---- What was taught -------------------------------------------------------------------------------

    fn symbols(&self, part: &str) -> Place {
        let path = if part.is_empty() { "symbols".into() } else { format!("symbols/{part}") };
        let mut place = Place::new(path, "Symbols", "");
        for symbols in &self.taught.symbols {
            let left = MOST_NAMES - place.inside.len().min(MOST_NAMES);
            place.inside.extend(symbols.matching(part, left).into_iter().map(|(name, address)| Entry {
                path: format!("cpu0/at/{address:#x}"),
                name: name.to_owned(),
                about: format!("{address:#x}"),
            }));
        }
        if self.taught.symbols.is_empty() {
            place
                .notes
                .push("No symbols were taught. They come from an ELF file, System.map or /proc/kallsyms.".into());
        } else if place.inside.len() == MOST_NAMES {
            place.notes.push("There are more. Name a part of them: symbols/<part>.".into());
        }
        place
    }

    fn structures(&self, rest: &[&str]) -> Result<Option<Place>> {
        if let [name, inner @ ..] = rest {
            if !inner.is_empty() {
                return Ok(None);
            }
            let (library, id) =
                self.taught.structure(name).with_context(|| format!("No structure '{name}' is known."))?;
            let about = format!("{} bytes, from {}.", library.bytes(id), library.source);
            let mut place = Place::new(format!("structures/{name}"), "Structure", about);
            for (at, member) in library.members(id) {
                let bits = member.bits.map(|b| format!(", {b} bits from bit {}", at % 8)).unwrap_or_default();
                let field = place.add(&member.name, format!("+{:#x}", at / 8), library.describe(member.shape) + &bits);
                field.about = member.about.clone();
                field.fixed = "This is a description, not memory.".into();
            }
            return Ok(Some(place));
        }
        let mut place = Place::new("structures", "Structures", "");
        for library in &self.taught.libraries {
            let left = MOST_NAMES - place.inside.len().min(MOST_NAMES);
            for (name, bytes) in library.matching("").into_iter().take(left) {
                place.enter(name, format!("{bytes} bytes, from {}", library.source));
            }
        }
        if self.taught.libraries.is_empty() {
            place
                .notes
                .push("No structures were taught. Describe them as in C, or take them from a running Linux.".into());
        } else if place.inside.len() == MOST_NAMES {
            place.notes.push("There are more. Name one: structures/<name>.".into());
        }
        Ok(Some(place))
    }

    /// How far the system is from where it was built for: its page fault handler has a name.
    pub fn slide(&self, symbols: &Symbols) -> Option<(u64, String)> {
        let (at, names): (u64, &[&str]) = match self.hardware.arch {
            Arch::X86_64 => {
                let (_, handler) = self.field("cpu0/idt/14/handler", false).ok()?;
                (parse_address(&handler.value).ok()?, &["asm_exc_page_fault", "page_fault", "async_page_fault"])
            }
            Arch::Aarch64 => (self.system(0, "vbar_el1").ok()?, &["vectors"]),
        };
        let slide = |name: &&str| Some((at.wrapping_sub(symbols.address(name)?), (*name).to_owned()));
        names.iter().filter_map(slide).find(|(slide, _)| slide % 4096 == 0)
    }

    pub fn find(&self, text: &str, most: usize) -> Result<Vec<Entry>> {
        let word = text.trim().to_lowercase();
        ensure!(!word.is_empty(), "Say what to look for.");
        let mut found = Vec::new();
        let add = |found: &mut Vec<Entry>, path: String, name: &str, about: String| {
            if found.len() < most && !found.iter().any(|e: &Entry| e.path == path) {
                found.push(Entry { path, name: name.to_owned(), about });
            }
        };
        if found.len() == most {
            return Ok(found);
        }
        if let Ok(address) = self.evaluate(0, text) {
            add(&mut found, format!("cpu0/at/{address:#x}"), text.trim(), format!("the address {address:#x}"));
        }
        if found.len() == most {
            return Ok(found);
        }
        let words_of: Vec<&str> = word.split_whitespace().collect();
        let has = |text: &str| {
            let text = text.to_lowercase();
            words_of.iter().all(|word| text.contains(word))
        };
        let is_pc = self.hardware.arch == Arch::X86_64;
        for control in if is_pc { &PC[..] } else { &ARM[..] } {
            let path = if is_pc { format!("cpu0/{}", control.name) } else { format!("cpu0/{}_el1", control.name) };
            if has(control.name) || has(control.title) {
                add(&mut found, path.clone(), control.name, control.title.into());
            }
            for bits in control.table.iter().filter(|b| describes(b, &has)) {
                add(&mut found, format!("{path}/{}", bits.name), bits.name, words(bits));
            }
        }
        if is_pc {
            for (index, name) in
                bits::EXCEPTIONS.iter().enumerate().filter(|(_, n)| has(n) && !n.starts_with("Reserved"))
            {
                add(&mut found, format!("cpu0/idt/{index}"), name, "exception".into());
            }
        }
        for bits in (if is_pc { &bits::RFLAGS[..] } else { &bits::PSTATE[..] }).iter().filter(|b| describes(b, &has)) {
            add(&mut found, format!("cpu0/flags/{}", bits.name), bits.name, words(bits));
        }
        for bits in
            (if is_pc { &bits::X86_PAGE[..] } else { &bits::ARM_PAGE[..] }).iter().filter(|b| describes(b, &has))
        {
            let about = format!("{} (instead of pc, any address)", words(bits));
            add(&mut found, format!("cpu0/pages/pc/{}", bits.name), bits.name, about);
        }
        if found.len() == most {
            return Ok(found);
        }
        for device in self.pci(&[])?.into_iter().flat_map(|p| p.inside).filter(|e| has(&e.about) || has(&e.name)) {
            add(&mut found, device.path, &device.name, device.about);
        }
        if found.len() == most {
            return Ok(found);
        }
        for region in self.memory()?.inside.into_iter().filter(|e| has(&e.about)) {
            add(&mut found, region.path, &region.name, region.about);
        }
        if found.len() == most {
            return Ok(found);
        }
        for library in &self.taught.libraries {
            for (name, bytes) in library.matching(&word).into_iter().take(most / 2) {
                add(&mut found, format!("structures/{name}"), name, format!("structure of {bytes} bytes"));
            }
        }
        if found.len() == most {
            return Ok(found);
        }
        for symbols in &self.taught.symbols {
            for (name, address) in symbols.matching(&word, most) {
                add(&mut found, format!("cpu0/at/{address:#x}"), name, format!("symbol at {address:#x}"));
            }
        }
        Ok(found)
    }
}

/// Names that every piece of memory has, without a structure.
fn is_plain(rest: &[&str]) -> bool {
    matches!(rest, ["u8" | "u16" | "u32" | "u64" | "text"])
}

/// The privilege of an ARM processor. Programs use the registers of the kernel.
fn level(registers: &Registers) -> u64 {
    (registers.get("PSTATE").unwrap_or(0) >> 2 & 3).max(1)
}

fn arm_control(name: &str) -> Option<&'static Control> {
    let name = name.to_ascii_lowercase();
    let (name, level) = name.split_once("_el")?;
    let found = ARM.iter().find(|c| c.name == name)?;
    matches!(level, "1" | "2" | "3").then_some(found)
}

fn exception(index: usize) -> String {
    bits::EXCEPTIONS.get(index).map_or_else(|| format!("Interrupt {index:#x}"), |e| e.to_string())
}

fn describes(bits: &Bits, has: &impl Fn(&str) -> bool) -> bool {
    // The words can be spread over the name and what is said about it.
    has(&format!("{} {}", bits.name, words(bits)))
}

/// What a field is about, or its two sides.
fn words(bits: &Bits) -> String {
    match bits.form {
        Form::Flag(off, on) if bits.about.is_empty() => format!("{off}, or {on}"),
        Form::Flag(off, on) => format!("{}: {off}, or {on}", bits.about),
        _ => bits.about.into(),
    }
}

/// A few fields of a value in one line.
fn brief(table: &[Bits], raw: u128, names: &[&str], taught: &Taught) -> String {
    let say = |name: &&str| {
        let bits = table.iter().find(|b| b.name == *name)?;
        let value = bits::extract(&bits.pieces, raw);
        let meaning = match bits.form {
            Form::Address => taught.symbol_at(value).map(|s| format!("{value:#x} {s}")).unwrap_or_default(),
            _ => bits.form.meaning(value),
        };
        Some(match bits.form {
            Form::Flag(..) | Form::Choice(_) => meaning,
            _ if meaning.is_empty() || matches!(bits.form, Form::Number) => format!("{name} {}", bits.form.show(value)),
            _ => format!("{name} {meaning}"),
        })
    };
    names.iter().filter_map(say).collect::<Vec<_>>().join(", ")
}

/// Ids and offsets of the capabilities in the configuration space of a device.
fn capabilities(config: &[u8]) -> Vec<(u8, usize)> {
    let mut found: Vec<(u8, usize)> = Vec::new();
    if config[6] & 0x10 == 0 {
        return found;
    }
    let mut at = (config[0x34] & !3) as usize;
    while (0x40..=0xF8).contains(&at) && !found.iter().any(|c| c.1 == at) {
        found.push((config[at], at));
        at = (config[at + 1] & !3) as usize;
    }
    found
}

fn capability_name(id: u8) -> Option<&'static str> {
    Some(match id {
        1 => "power management",
        9 => "capabilities of its vendor",
        13 => "the identity of its subsystem",
        16 => "PCI Express",
        18 => "SATA registers",
        20 => "enhanced allocation",
        _ => return None,
    })
}

fn vendor(id: u16) -> &'static str {
    match id {
        0x8086 => "Intel",
        0x1AF4 => "Red Hat (VirtIO)",
        0x1B36 => "Red Hat (QEMU)",
        0x1234 => "QEMU",
        0x15AD => "VMware",
        0x10EC => "Realtek",
        0x1013 => "Cirrus Logic",
        0x1022 => "AMD",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_summed_up_in_words() {
        let taught = Taught::default();
        let raw = 0x0000_0000_FFFF_FFFF_81A0_8E00_0010_0B40u128;
        assert_eq!(
            brief(&bits::GATE64, raw, &["handler", "dpl"], &taught),
            "handler 0xffffffff81a00b40, ring 0, only the kernel"
        );
        assert_eq!(brief(&bits::ROUTE, 0x1_0000, &["masked"], &taught), "held back");
    }

    #[test]
    fn the_list_of_capabilities_can_be_damaged() {
        let mut config = vec![0; 256];
        assert!(capabilities(&config).is_empty());
        config[6] = 0x10;
        config[0x34] = 0x40;
        config[0x40..0x42].copy_from_slice(&[17, 0x50]);
        config[0x50..0x52].copy_from_slice(&[5, 0x40]);
        assert_eq!(capabilities(&config), [(17, 0x40), (5, 0x50)]);
    }

    #[test]
    fn system_registers_have_a_level() {
        assert_eq!(arm_control("TTBR0_EL1").unwrap().name, "ttbr0");
        assert!(arm_control("ttbr0").is_none() && arm_control("ttbr0_el9").is_none());
        let at = |pstate| level(&Registers { text: String::new(), values: vec![("PSTATE".into(), pstate)] });
        assert_eq!((at(0), at(5), at(9)), (1, 1, 2));
    }
}
