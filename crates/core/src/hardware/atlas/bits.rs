//! What the bits of registers, descriptors and tables mean, in words.

use std::sync::Arc;

/// `width` bits from bit `from` of a value, which belong at bit `to` of the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub from: u8,
    pub width: u8,
    pub to: u8,
}

const NONE: Piece = Piece { from: 0, width: 0, to: 0 };

/// A field that is the whole of a value.
pub fn whole(width: u8) -> [Piece; 4] {
    [Piece { from: 0, width, to: 0 }, NONE, NONE, NONE]
}

/// How the number in a field is to be read.
#[derive(Debug, Clone, PartialEq)]
pub enum Form {
    Number,
    Signed(u8),
    Hex,
    /// An address as the processor sees it.
    Address,
    /// An address in the memory of the machine.
    Physical,
    /// What it means while the bit is clear, and while it is set.
    Flag(&'static str, &'static str),
    Choice(&'static [(u64, &'static str)]),
    /// The same for structures that were taught.
    Named(Arc<Vec<(u64, String)>>),
}

/// A field in a register, a descriptor or a table.
#[derive(Debug, Clone, PartialEq)]
pub struct Bits {
    pub name: &'static str,
    pub pieces: [Piece; 4],
    pub form: Form,
    pub about: &'static str,
    /// What to know before changing it.
    pub risk: &'static str,
    /// Only the hardware changes it.
    pub fixed: bool,
}

const fn field(name: &'static str, from: u8, width: u8, form: Form, about: &'static str) -> Bits {
    let pieces = [Piece { from, width, to: 0 }, NONE, NONE, NONE];
    Bits { name, pieces, form, about, risk: "", fixed: false }
}

const fn flag(name: &'static str, at: u8, off: &'static str, on: &'static str) -> Bits {
    field(name, at, 1, Form::Flag(off, on), "")
}

/// An address whose lower bits are not stored, because they are zero.
const fn frame(name: &'static str, from: u8, width: u8, about: &'static str) -> Bits {
    let pieces = [Piece { from, width, to: from }, NONE, NONE, NONE];
    Bits { name, pieces, form: Form::Physical, about, risk: "", fixed: false }
}

const fn split(name: &'static str, pieces: [Piece; 4], form: Form, about: &'static str) -> Bits {
    Bits { name, pieces, form, about, risk: "", fixed: false }
}

const fn piece(from: u8, width: u8, to: u8) -> Piece {
    Piece { from, width, to }
}

impl Bits {
    /// What the manuals call it.
    const fn called(mut self, name: &'static str) -> Self {
        self.about = name;
        self
    }

    const fn risky(mut self, risk: &'static str) -> Self {
        self.risk = risk;
        self
    }

    const fn fixed(mut self) -> Self {
        self.fixed = true;
        self
    }
}

fn ones(width: u8) -> u128 {
    if width >= 128 { u128::MAX } else { (1 << width) - 1 }
}

pub fn extract(pieces: &[Piece; 4], raw: u128) -> u64 {
    pieces.iter().fold(0, |sum, p| sum | ((raw >> p.from & ones(p.width)) as u64).checked_shl(p.to.into()).unwrap_or(0))
}

/// `raw` with another number in the field, unless the field cannot hold it.
pub fn insert(pieces: &[Piece; 4], raw: u128, value: u64) -> Option<u128> {
    let mut result = raw & !mask(pieces);
    let mut left = value;
    for p in pieces.iter().filter(|p| p.width > 0) {
        let part = (value as u128 >> p.to) & ones(p.width);
        left &= !((part as u64) << p.to);
        result |= part << p.from;
    }
    (left == 0).then_some(result)
}

/// Which bits of the whole value are the field's.
pub fn mask(pieces: &[Piece; 4]) -> u128 {
    pieces.iter().fold(0, |sum, p| sum | ones(p.width) << p.from)
}

impl Form {
    pub fn show(&self, value: u64) -> String {
        match self {
            Form::Number | Form::Flag(..) | Form::Choice(_) | Form::Named(_) => value.to_string(),
            Form::Signed(bits) => (((value << (64 - bits)) as i64) >> (64 - bits)).to_string(),
            Form::Hex | Form::Address | Form::Physical => format!("{value:#x}"),
        }
    }

    pub fn meaning(&self, value: u64) -> String {
        match self {
            Form::Flag(off, on) => if value == 0 { off } else { on }.to_string(),
            Form::Choice(all) => all.iter().find(|c| c.0 == value).map_or("reserved", |c| c.1).to_owned(),
            Form::Named(all) => all.iter().find(|c| c.0 == value).map_or(String::new(), |c| c.1.clone()),
            Form::Number if value > 9 => format!("{value:#x}"),
            _ => String::new(),
        }
    }

    /// The number for something people would rather write in words.
    pub fn parse(&self, text: &str) -> Option<u64> {
        let text = text.trim();
        let same = |name: &str| name.eq_ignore_ascii_case(text);
        match self {
            Form::Flag(off, on) => match text.to_ascii_lowercase().as_str() {
                "on" | "yes" | "true" | "set" => Some(1),
                "off" | "no" | "false" | "clear" => Some(0),
                _ if same(off) => Some(0),
                _ if same(on) => Some(1),
                _ => None,
            },
            Form::Choice(all) => all.iter().find(|c| same(c.1)).map(|c| c.0),
            Form::Named(all) => all.iter().find(|c| same(&c.1)).map(|c| c.0),
            Form::Signed(bits) => {
                let value = text.parse::<i64>().ok().filter(|v| *v < 0)?;
                let least = -(1i128 << (bits - 1));
                (value as i128 >= least).then_some(value as u64 & ones(*bits) as u64)
            }
            _ => None,
        }
    }
}

// ---- PC processors -------------------------------------------------------------------------------------

const PAGING_OFF: &str = "Code that is not at the same virtual and physical address cannot go on without paging.";

pub static CR0: [Bits; 11] = [
    flag("PE", 0, "real mode", "protected mode")
        .called("Protection Enable")
        .risky("Leaving protected mode changes how all code is read."),
    flag("MP", 1, "WAIT ignores the task switch flag", "WAIT heeds the task switch flag").called("Monitor Coprocessor"),
    flag("EM", 2, "floating point instructions run", "floating point instructions fault").called("Emulation"),
    flag("TS", 3, "the floating point state is the current task's", "the next floating point instruction faults")
        .called("Task Switched"),
    flag("ET", 4, "80287", "80387 or later").called("Extension Type").fixed(),
    flag("NE", 5, "floating point errors go through the interrupt controller", "floating point errors raise #MF")
        .called("Numeric Error"),
    flag("WP", 16, "the kernel can write to read-only pages", "read-only pages are read-only for the kernel too")
        .called("Write Protect"),
    flag("AM", 18, "unaligned accesses are fine", "programs can ask for faults on unaligned accesses")
        .called("Alignment Mask"),
    flag("NW", 29, "write-back caching", "no write-through").called("Not Write-through"),
    flag("CD", 30, "caches are on", "caches are off").called("Cache Disable"),
    flag("PG", 31, "paging is off", "paging is on").called("Paging").risky(PAGING_OFF),
];

pub static CR2: [Bits; 1] = [field("address", 0, 64, Form::Address, "The address that caused the last page fault.")];

pub static CR3: [Bits; 3] = [
    flag("PWT", 3, "write-back access to the top table", "write-through access to the top table")
        .called("Page-level Write-Through"),
    flag("PCD", 4, "the top table is cached", "the top table is not cached").called("Page-level Cache Disable"),
    frame("table", 12, 40, "Where the top page table is. Another one means another address space.")
        .risky("The code that runs next has to be mapped in the new address space as well."),
];

pub static CR4: [Bits; 21] = [
    flag("VME", 0, "no virtual interrupts in virtual-8086 mode", "virtual interrupts in virtual-8086 mode")
        .called("Virtual-8086 Mode Extensions"),
    flag("PVI", 1, "no virtual interrupts in protected mode", "virtual interrupts in protected mode")
        .called("Protected-mode Virtual Interrupts"),
    flag("TSD", 2, "programs can read the time stamp counter", "only the kernel can read the time stamp counter")
        .called("Time Stamp Disable"),
    flag("DE", 3, "DR4 and DR5 mean DR6 and DR7", "debug registers can watch I/O ports").called("Debugging Extensions"),
    flag("PSE", 4, "no 4 MB pages", "4 MB pages in 32-bit paging").called("Page Size Extensions"),
    flag("PAE", 5, "32-bit page table entries", "64-bit page table entries")
        .called("Physical Address Extension")
        .risky(PAGING_OFF),
    flag("MCE", 6, "hardware errors shut the machine down", "hardware errors raise #MC").called("Machine-Check Enable"),
    flag("PGE", 7, "all translations are dropped with the address space", "global pages stay cached")
        .called("Page Global Enable"),
    flag("PCE", 8, "only the kernel can read performance counters", "programs can read performance counters")
        .called("Performance-monitoring Counter Enable"),
    flag("OSFXSR", 9, "SSE is off", "SSE is on").called("Operating System Support for FXSAVE and FXRSTOR"),
    flag("OSXMMEXCPT", 10, "SSE errors raise #UD", "SSE errors raise #XM")
        .called("Operating System Support for Unmasked SIMD Floating-point Exceptions"),
    flag("UMIP", 11, "programs can read where the GDT and IDT are", "programs cannot read where the GDT and IDT are")
        .called("User-Mode Instruction Prevention"),
    flag("LA57", 12, "4 levels of page tables", "5 levels of page tables").called("57-bit Linear Addresses").fixed(),
    flag("VMXE", 13, "Intel virtualization is off", "Intel virtualization is on")
        .called("Virtual Machine Extensions Enable"),
    flag("FSGSBASE", 16, "only the kernel sets the FS and GS bases", "programs can set the FS and GS bases")
        .called("FS and GS Base Access Instructions Enable"),
    flag("PCIDE", 17, "address spaces have no numbers", "address spaces have numbers (PCID)")
        .called("Process-Context Identifiers Enable"),
    flag("OSXSAVE", 18, "XSAVE and AVX are off", "XSAVE is on").called("XSAVE and Extended States Enable"),
    flag("SMEP", 20, "the kernel can execute pages of programs", "the kernel cannot execute pages of programs")
        .called("Supervisor Mode Execution Prevention"),
    flag(
        "SMAP",
        21,
        "the kernel can access pages of programs",
        "the kernel cannot access pages of programs by accident",
    )
    .called("Supervisor Mode Access Prevention"),
    flag("PKE", 22, "protection keys are off", "protection keys are on").called("Protection Keys Enable"),
    flag("CET", 23, "control-flow enforcement is off", "control-flow enforcement is on")
        .called("Control-flow Enforcement Technology"),
];

pub static EFER: [Bits; 5] = [
    flag("SCE", 0, "SYSCALL is off", "SYSCALL is on").called("System Call Extensions"),
    flag("LME", 8, "long mode is not wanted", "long mode begins with paging")
        .called("Long Mode Enable")
        .risky(PAGING_OFF),
    flag("LMA", 10, "long mode is not active", "long mode is active").called("Long Mode Active").fixed(),
    flag("NXE", 11, "every page can be executed", "pages can be marked as not executable")
        .called("No-Execute Enable")
        .risky("Without it, entries that use the bit are invalid."),
    flag("SVME", 12, "AMD virtualization is off", "AMD virtualization is on").called("Secure Virtual Machine Enable"),
];

pub static RFLAGS: [Bits; 16] = [
    flag("CF", 0, "no carry", "carry").called("Carry Flag"),
    flag("PF", 2, "odd parity", "even parity").called("Parity Flag"),
    flag("AF", 4, "no half carry", "half carry").called("Auxiliary Carry Flag"),
    flag("ZF", 6, "the last result was not zero", "the last result was zero").called("Zero Flag"),
    flag("SF", 7, "the last result was not negative", "the last result was negative").called("Sign Flag"),
    flag("TF", 8, "runs on", "traps after every instruction").called("Trap Flag"),
    flag("IF", 9, "interrupts are held back", "interrupts are let through").called("Interrupt Enable Flag"),
    flag("DF", 10, "string instructions go up", "string instructions go down").called("Direction Flag"),
    flag("OF", 11, "no overflow", "overflow").called("Overflow Flag"),
    field("IOPL", 12, 2, Form::Number, "The least privileged ring that can use all I/O ports."),
    flag("NT", 14, "not a nested task", "nested task").called("Nested Task"),
    flag("RF", 16, "instruction breakpoints work", "the next instruction breakpoint is ignored").called("Resume Flag"),
    flag("VM", 17, "not in virtual-8086 mode", "virtual-8086 mode").called("Virtual-8086 Mode").fixed(),
    flag("AC", 18, "no alignment checks, or SMAP in force", "alignment checks, or SMAP suspended")
        .called("Alignment Check or Access Control"),
    flag("VIP", 20, "no virtual interrupt waits", "a virtual interrupt waits").called("Virtual Interrupt Pending"),
    flag("ID", 21, "CPUID was not probed", "CPUID was probed").called("Identification Flag"),
];

const RING: Form = Form::Choice(&[
    (0, "ring 0, only the kernel"),
    (1, "ring 1 and below"),
    (2, "ring 2 and below"),
    (3, "ring 3, programs too"),
]);
const PRESENT: Bits = flag("present", 47, "not in use, using it faults", "in use");

pub static SEGMENT: [Bits; 9] = [
    split(
        "base",
        [piece(16, 24, 0), piece(56, 8, 24), NONE, NONE],
        Form::Address,
        "Where it begins. Ignored for code \
         and data in long mode.",
    ),
    split("limit", [piece(0, 16, 0), piece(48, 4, 16), NONE, NONE], Form::Hex, "The last offset, in bytes or pages."),
    field(
        "type",
        40,
        4,
        Form::Choice(&[
            (0, "data, read-only"),
            (1, "data, read-only, accessed"),
            (2, "data, writable"),
            (3, "data, writable, accessed"),
            (4, "stack, read-only"),
            (5, "stack, read-only, accessed"),
            (6, "stack, writable"),
            (7, "stack, writable, accessed"),
            (8, "code, execute only"),
            (9, "code, execute only, accessed"),
            (10, "code, readable"),
            (11, "code, readable, accessed"),
            (12, "conforming code, execute only"),
            (13, "conforming code, execute only, accessed"),
            (14, "conforming code, readable"),
            (15, "conforming code, readable, accessed"),
        ]),
        "",
    ),
    field("dpl", 45, 2, RING, "Who can use it."),
    PRESENT,
    flag("available", 52, "free for the system to use", "free for the system to use"),
    flag("long", 53, "not 64-bit code", "64-bit code"),
    flag("big", 54, "16-bit", "32-bit"),
    flag("granularity", 55, "the limit counts bytes", "the limit counts pages of 4 KB"),
];

const SYSTEM: Form = Form::Choice(&[
    (1, "free 16-bit TSS"),
    (2, "LDT"),
    (3, "busy 16-bit TSS"),
    (4, "16-bit call gate"),
    (5, "task gate"),
    (9, "free TSS"),
    (11, "TSS in use"),
    (12, "call gate"),
]);

/// Descriptors of the system take twice the room in long mode.
pub static SYSTEM_SEGMENT: [Bits; 6] = [
    split(
        "base",
        [piece(16, 24, 0), piece(56, 8, 24), piece(64, 32, 32), NONE],
        Form::Address,
        "Where the structure is.",
    ),
    split("limit", [piece(0, 16, 0), piece(48, 4, 16), NONE, NONE], Form::Hex, "The last offset, in bytes or pages."),
    field("type", 40, 4, SYSTEM, ""),
    field("dpl", 45, 2, RING, "Who can use it."),
    PRESENT,
    flag("granularity", 55, "the limit counts bytes", "the limit counts pages of 4 KB"),
];

const GATE: Form = Form::Choice(&[
    (5, "task gate"),
    (6, "16-bit interrupt gate"),
    (7, "16-bit trap gate"),
    (14, "interrupt gate, holds back interrupts while it runs"),
    (15, "trap gate, lets interrupts through while it runs"),
]);

pub static GATE64: [Bits; 6] = [
    split(
        "handler",
        [piece(0, 16, 0), piece(48, 16, 16), piece(64, 32, 32), NONE],
        Form::Address,
        "The code that runs.",
    )
    .risky("If no code is there, the next one of these resets the machine."),
    field("selector", 16, 16, Form::Hex, "The code segment it runs in."),
    field("ist", 32, 3, Form::Number, "Which of the stacks in the TSS it runs on. 0 keeps the current one."),
    field("type", 40, 4, GATE, ""),
    field("dpl", 45, 2, RING, "Who can raise it with the INT instruction."),
    PRESENT,
];

pub static GATE32: [Bits; 5] = [
    split("handler", [piece(0, 16, 0), piece(48, 16, 16), NONE, NONE], Form::Address, "The code that runs.")
        .risky("If no code is there, the next one of these resets the machine."),
    field("selector", 16, 16, Form::Hex, "The code segment it runs in."),
    field("type", 40, 4, GATE, ""),
    field("dpl", 45, 2, RING, "Who can raise it with the INT instruction."),
    PRESENT,
];

pub const EXCEPTIONS: [&str; 32] = [
    "Divide error (#DE)",
    "Debug (#DB)",
    "Non-maskable interrupt",
    "Breakpoint (#BP)",
    "Overflow (#OF)",
    "Bound range exceeded (#BR)",
    "Invalid opcode (#UD)",
    "Device not available (#NM)",
    "Double fault (#DF)",
    "Coprocessor segment overrun",
    "Invalid TSS (#TS)",
    "Segment not present (#NP)",
    "Stack fault (#SS)",
    "General protection fault (#GP)",
    "Page fault (#PF)",
    "Reserved",
    "Floating point error (#MF)",
    "Alignment check (#AC)",
    "Machine check (#MC)",
    "SIMD error (#XM)",
    "Virtualization (#VE)",
    "Control protection (#CP)",
    "Reserved",
    "Reserved",
    "Reserved",
    "Reserved",
    "Reserved",
    "Reserved",
    "Hypervisor injection (#HV)",
    "VMM communication (#VC)",
    "Security (#SX)",
    "Reserved",
];

const X86_PRESENT: Bits = flag("present", 0, "nothing is mapped, access faults", "mapped");
const X86_WRITE: Bits = flag("writable", 1, "read-only", "can be written");
const X86_USER: Bits = flag("user", 2, "only for the kernel", "programs have access");
const X86_THROUGH: Bits = flag("write_through", 3, "write-back caching", "write-through caching");
const X86_UNCACHED: Bits = flag("uncached", 4, "cached", "not cached");
const X86_ACCESSED: Bits = flag("accessed", 5, "not used since this was cleared", "was used");
const X86_DIRTY: Bits = flag("dirty", 6, "not written since this was cleared", "was written");
const X86_GLOBAL: Bits = flag("global", 8, "belongs to one address space", "the same in every address space");
const X86_KEY: Bits = field("key", 59, 4, Form::Number, "The protection key of the page.");
const X86_NX: Bits = flag("no_execute", 63, "code here can run", "code here cannot run");
const TABLE: &str = "Where the next table is.";
const PAGE: &str = "Where the page is.";

pub static X86_TABLE: [Bits; 8] =
    [X86_PRESENT, X86_WRITE, X86_USER, X86_THROUGH, X86_UNCACHED, X86_ACCESSED, frame("table", 12, 40, TABLE), X86_NX];
pub static X86_PAGE: [Bits; 11] = [
    X86_PRESENT,
    X86_WRITE,
    X86_USER,
    X86_THROUGH,
    X86_UNCACHED,
    X86_ACCESSED,
    X86_DIRTY,
    X86_GLOBAL,
    frame("frame", 12, 40, PAGE),
    X86_KEY,
    X86_NX,
];
const X86_LARGE: Bits = flag("large", 7, "leads to another table", "maps a large page").fixed();
pub static X86_PAGE_2M: [Bits; 12] = [
    X86_PRESENT,
    X86_WRITE,
    X86_USER,
    X86_THROUGH,
    X86_UNCACHED,
    X86_ACCESSED,
    X86_DIRTY,
    X86_LARGE,
    X86_GLOBAL,
    frame("frame", 21, 31, PAGE),
    X86_KEY,
    X86_NX,
];
pub static X86_PAGE_1G: [Bits; 12] = [
    X86_PRESENT,
    X86_WRITE,
    X86_USER,
    X86_THROUGH,
    X86_UNCACHED,
    X86_ACCESSED,
    X86_DIRTY,
    X86_LARGE,
    X86_GLOBAL,
    frame("frame", 30, 22, PAGE),
    X86_KEY,
    X86_NX,
];
pub static X86_TABLE_32: [Bits; 5] = [X86_PRESENT, X86_WRITE, X86_USER, X86_ACCESSED, frame("table", 12, 20, TABLE)];
pub static X86_PAGE_32: [Bits; 7] =
    [X86_PRESENT, X86_WRITE, X86_USER, X86_ACCESSED, X86_DIRTY, X86_GLOBAL, frame("frame", 12, 20, PAGE)];
pub static X86_PAGE_4M: [Bits; 8] =
    [X86_PRESENT, X86_WRITE, X86_USER, X86_ACCESSED, X86_DIRTY, X86_LARGE, X86_GLOBAL, frame("frame", 22, 10, PAGE)];

// ---- ARM processors ------------------------------------------------------------------------------------

const EXCEPTION_LEVEL: Form = Form::Choice(&[
    (0, "EL0, a program"),
    (4, "EL1 with the stack of EL0"),
    (5, "EL1, the kernel"),
    (8, "EL2 with the stack of EL0"),
    (9, "EL2, the hypervisor"),
    (12, "EL3 with the stack of EL0"),
    (13, "EL3, the secure firmware"),
]);

pub static PSTATE: [Bits; 13] = [
    field("mode", 0, 4, EXCEPTION_LEVEL, "How much the processor may do, and which stack it uses."),
    flag("F", 6, "fast interrupts are let through", "fast interrupts are held back").called("FIQ Mask"),
    flag("I", 7, "interrupts are let through", "interrupts are held back").called("IRQ Mask"),
    flag("A", 8, "system errors are let through", "system errors are held back").called("SError Mask"),
    flag("D", 9, "debug exceptions are let through", "debug exceptions are held back").called("Debug Mask"),
    flag("IL", 20, "legal state", "illegal state, the next instruction faults").called("Illegal Execution State"),
    flag("SS", 21, "no single step", "single step").called("Software Step"),
    flag(
        "PAN",
        22,
        "the kernel can access pages of programs",
        "the kernel cannot access pages of programs by accident",
    )
    .called("Privileged Access Never"),
    flag("UAO", 23, "unprivileged loads act as programs", "unprivileged loads act as the kernel")
        .called("User Access Override"),
    flag("V", 28, "no overflow", "overflow").called("Overflow"),
    flag("C", 29, "no carry", "carry").called("Carry"),
    flag("Z", 30, "the last result was not zero", "the last result was zero").called("Zero"),
    flag("N", 31, "the last result was not negative", "the last result was negative").called("Negative"),
];

pub static SCTLR: [Bits; 12] = [
    flag("M", 0, "address translation is off", "address translation is on").called("Memory Management Unit Enable"),
    flag("A", 1, "unaligned accesses are fine", "unaligned accesses fault").called("Alignment Check Enable"),
    flag("C", 2, "data is not cached", "data is cached").called("Data Cacheability Control"),
    flag("SA", 3, "the kernel's stack can be unaligned", "the kernel's stack has to be aligned")
        .called("Stack Pointer Alignment Check Enable"),
    flag("SA0", 4, "the stack of programs can be unaligned", "the stack of programs has to be aligned")
        .called("Stack Pointer Alignment Check Enable for EL0"),
    flag("I", 12, "instructions are not cached", "instructions are cached").called("Instruction Cacheability Control"),
    flag("nTWI", 16, "programs that wait for interrupts fault", "programs can wait for interrupts")
        .called("Not Trap WFI"),
    flag("nTWE", 18, "programs that wait for events fault", "programs can wait for events").called("Not Trap WFE"),
    flag("WXN", 19, "writable pages can hold code", "writable pages never hold code")
        .called("Write Permission Implies Execute-Never"),
    flag("SPAN", 23, "exceptions turn PAN on", "exceptions leave PAN alone").called("Set Privileged Access Never"),
    flag("EE", 25, "the kernel is little-endian", "the kernel is big-endian").called("Exception Endianness"),
    flag("UCI", 26, "programs cannot maintain caches", "programs can maintain caches")
        .called("User Cache Instructions"),
];

const GRANULE0: Form = Form::Choice(&[(0, "4 KB"), (1, "64 KB"), (2, "16 KB")]);
const GRANULE1: Form = Form::Choice(&[(1, "16 KB"), (2, "4 KB"), (3, "64 KB")]);
const REACH: Form =
    Form::Choice(&[(0, "4 GB"), (1, "64 GB"), (2, "1 TB"), (3, "4 TB"), (4, "16 TB"), (5, "256 TB"), (6, "4 PB")]);

pub static TCR: [Bits; 8] = [
    field("T0SZ", 0, 6, Form::Number, "64 minus this is how many bits addresses of programs have."),
    flag("EPD0", 7, "programs have page tables", "addresses of programs fault"),
    field("TG0", 14, 2, GRANULE0, "Page size of programs."),
    field("T1SZ", 16, 6, Form::Number, "64 minus this is how many bits addresses of the kernel have."),
    flag("EPD1", 23, "the kernel has page tables", "addresses of the kernel fault"),
    field("TG1", 30, 2, GRANULE1, "Page size of the kernel."),
    field("IPS", 32, 3, REACH, "How much physical memory can be reached."),
    flag("DS", 59, "page tables hold 48-bit addresses", "page tables hold 52-bit addresses"),
];

pub static TTBR: [Bits; 2] = [
    split("table", [piece(1, 47, 1), NONE, NONE, NONE], Form::Physical, "Where the top page table is."),
    field("asid", 48, 16, Form::Number, "The number of the address space, which tells cached translations apart."),
];

pub static ESR: [Bits; 3] = [
    field(
        "class",
        26,
        6,
        Form::Choice(&[
            (0, "unknown reason"),
            (1, "waited for an interrupt or event"),
            (7, "floating point is off"),
            (13, "wrong branch target"),
            (14, "illegal state"),
            (21, "system call (SVC)"),
            (22, "hypervisor call (HVC)"),
            (23, "firmware call (SMC)"),
            (24, "system register access"),
            (32, "a program ran code from a bad address"),
            (33, "the kernel ran code from a bad address"),
            (34, "misaligned instruction address"),
            (36, "a program accessed a bad address"),
            (37, "the kernel accessed a bad address"),
            (38, "misaligned stack"),
            (44, "floating point error"),
            (47, "system error"),
            (48, "a program hit a breakpoint"),
            (49, "the kernel hit a breakpoint"),
            (50, "a program was stepped"),
            (51, "the kernel was stepped"),
            (52, "a program touched a watched address"),
            (53, "the kernel touched a watched address"),
            (60, "BRK instruction"),
        ]),
        "Why the last exception was taken.",
    ),
    flag("IL", 25, "16-bit instruction", "32-bit instruction"),
    field("details", 0, 25, Form::Hex, "What they say depends on the class."),
];

pub static WHOLE_ADDRESS: [Bits; 1] = [field("address", 0, 64, Form::Address, "")];

const ARM_VALID: Bits = flag("valid", 0, "nothing is mapped, access faults", "mapped");
/// With 52-bit addresses, the last two bits are where the sharing was.
const fn wide_frame(name: &'static str, from: u8, about: &'static str) -> Bits {
    split(name, [piece(from, 50 - from, from), piece(8, 2, 50), NONE, NONE], Form::Physical, about)
}

const fn arm_table(frame: Bits) -> [Bits; 6] {
    [
        ARM_VALID,
        flag("table_entry", 1, "maps a block", "leads to another table").fixed(),
        frame,
        flag("no_kernel_execute", 59, "the pages decide", "the kernel cannot run code below here"),
        flag("no_user_execute", 60, "the pages decide", "programs cannot run code below here"),
        field(
            "limits",
            61,
            2,
            Form::Choice(&[
                (0, "none"),
                (1, "no access for programs"),
                (2, "read-only"),
                (3, "read-only for the kernel"),
            ]),
            "What no page below here allows.",
        ),
    ]
}

pub static ARM_TABLE: [Bits; 6] = arm_table(frame("table", 12, 36, TABLE));
pub static ARM_TABLE_WIDE: [Bits; 6] = arm_table(wide_frame("table", 12, TABLE));

const SHARING: Bits = field(
    "sharing",
    8,
    2,
    Form::Choice(&[(0, "not shared"), (2, "outer shareable"), (3, "inner shareable")]),
    "Who sees the same cached data.",
);

const ARM_KIND: Bits =
    field("memory_type", 2, 3, Form::Number, "Which of the eight types in MAIR_EL1 this memory has.");
const ARM_ACCESS: Bits = field(
    "access",
    6,
    2,
    Form::Choice(&[
        (0, "the kernel reads and writes"),
        (1, "everybody reads and writes"),
        (2, "the kernel reads"),
        (3, "everybody reads"),
    ]),
    "Who can do what.",
);
const ARM_ACCESSED: Bits = flag("accessed", 10, "the next access faults", "was used");
const ARM_LOCAL: Bits = flag("not_global", 11, "the same in every address space", "belongs to one address space");
const ARM_DIRTY: Bits =
    flag("dirty_tracking", 51, "the kernel keeps track of writes", "the processor keeps track of writes");
const ARM_RUN: Bits = flag("contiguous", 52, "stands alone", "one of a run that is cached together");
const ARM_PXN: Bits = flag("no_kernel_execute", 53, "the kernel can run code here", "the kernel cannot run code here");
const ARM_UXN: Bits = flag("no_user_execute", 54, "programs can run code here", "programs cannot run code here");

const fn arm_page(from: u8) -> [Bits; 11] {
    [
        ARM_VALID,
        ARM_KIND,
        ARM_ACCESS,
        SHARING,
        ARM_ACCESSED,
        ARM_LOCAL,
        frame("frame", from, 48 - from, PAGE),
        ARM_DIRTY,
        ARM_RUN,
        ARM_PXN,
        ARM_UXN,
    ]
}

pub static ARM_PAGE: [Bits; 11] = arm_page(12);
pub static ARM_BLOCK_2M: [Bits; 11] = arm_page(21);
pub static ARM_BLOCK_1G: [Bits; 11] = arm_page(30);

const fn wide_page(from: u8) -> [Bits; 10] {
    [
        ARM_VALID,
        ARM_KIND,
        ARM_ACCESS,
        ARM_ACCESSED,
        ARM_LOCAL,
        wide_frame("frame", from, PAGE),
        ARM_DIRTY,
        ARM_RUN,
        ARM_PXN,
        ARM_UXN,
    ]
}

pub static ARM_PAGE_WIDE: [Bits; 10] = wide_page(12);
pub static ARM_BLOCK_2M_WIDE: [Bits; 10] = wide_page(21);
pub static ARM_BLOCK_1G_WIDE: [Bits; 10] = wide_page(30);

// ---- Devices -------------------------------------------------------------------------------------------

pub static PCI_COMMAND: [Bits; 7] = [
    flag("io", 0, "ignores its I/O ports", "answers on its I/O ports"),
    flag("memory", 1, "ignores its memory addresses", "answers on its memory addresses")
        .risky("A driver that uses the device meanwhile reads only ones."),
    flag("bus_master", 2, "cannot access memory by itself (DMA)", "can access memory by itself (DMA)")
        .risky("What the device was about to read or write is lost."),
    flag("parity", 6, "ignores parity errors", "reports parity errors"),
    flag("system_error", 8, "does not raise system errors", "can raise system errors"),
    flag("fast", 9, "no fast back-to-back transfers", "fast back-to-back transfers"),
    flag("no_intx", 10, "can use its interrupt line", "does not use its interrupt line"),
];

pub static PCI_STATUS: [Bits; 7] = [
    flag("interrupt", 3, "no interrupt waits", "an interrupt waits on its line").fixed(),
    flag("capabilities", 4, "has no list of capabilities", "has a list of capabilities").fixed(),
    flag("target_abort", 11, "gave no access up", "gave up an access as target").fixed(),
    flag("received_target_abort", 12, "no access of it was refused", "an access of it was refused").fixed(),
    flag("received_master_abort", 13, "no access of it went nowhere", "an access of it went nowhere").fixed(),
    flag("system_error", 14, "raised no system error", "raised a system error").fixed(),
    flag("parity_error", 15, "saw no parity error", "saw a parity error").fixed(),
];

pub static MSI: [Bits; 4] = [
    flag("enabled", 0, "off, uses its interrupt line", "on, interrupts are messages"),
    field("offered", 1, 3, VECTORS, "How many vectors the device can use.").fixed(),
    field("granted", 4, 3, VECTORS, "How many it was given."),
    flag("wide", 7, "32-bit addresses", "64-bit addresses").fixed(),
];
const VECTORS: Form = Form::Choice(&[(0, "1"), (1, "2"), (2, "4"), (3, "8"), (4, "16"), (5, "32")]);

pub static MSIX: [Bits; 3] = [
    field("last", 0, 11, Form::Number, "The number of its last vector. There is one more than this.").fixed(),
    flag("masked", 14, "every vector decides for itself", "all vectors are held back"),
    flag("enabled", 15, "off, uses its interrupt line", "on, interrupts are messages"),
];

pub static ROUTE: [Bits; 9] = [
    field("vector", 0, 8, Form::Hex, "The entry of the interrupt table that is raised."),
    field(
        "delivery",
        8,
        3,
        Form::Choice(&[
            (0, "to the chosen processors"),
            (1, "to the least busy processor"),
            (2, "system management interrupt"),
            (4, "non-maskable interrupt"),
            (5, "resets the processor"),
            (7, "from the old interrupt controller"),
        ]),
        "",
    ),
    flag("logical", 11, "the destination is one processor", "the destination is a group of processors"),
    flag("pending", 12, "nothing waits", "waits to be delivered").fixed(),
    flag("active_low", 13, "high means interrupt", "low means interrupt"),
    flag("in_service", 14, "finished", "a processor is still handling it").fixed(),
    flag("level", 15, "raised by a change (edge)", "raised for as long as the line is held (level)"),
    flag("masked", 16, "let through", "held back"),
    field("destination", 56, 8, Form::Number, "Which processor or group gets it."),
];

pub static UART_IER: [Bits; 4] = [
    flag("received", 0, "silent when a character arrives", "interrupts when a character arrives"),
    flag("empty", 1, "silent when it can send", "interrupts when it can send"),
    flag("errors", 2, "silent about errors", "interrupts for errors"),
    flag("modem", 3, "silent about modem lines", "interrupts when a modem line changes"),
];
pub static UART_LCR: [Bits; 5] = [
    field(
        "length",
        0,
        2,
        Form::Choice(&[(0, "5 bits"), (1, "6 bits"), (2, "7 bits"), (3, "8 bits")]),
        "Per character.",
    ),
    flag("stop", 2, "1 stop bit", "2 stop bits"),
    field(
        "parity",
        3,
        3,
        Form::Choice(&[
            (0, "none"),
            (1, "odd"),
            (2, "none"),
            (3, "even"),
            (4, "none"),
            (5, "always 1"),
            (6, "none"),
            (7, "always 0"),
        ]),
        "",
    ),
    flag("break", 6, "sends characters", "holds the line in a break"),
    flag("divisor", 7, "the first two ports are data and interrupts", "the first two ports are the divisor"),
];
pub static UART_MCR: [Bits; 5] = [
    flag("ready", 0, "says that it is not ready (DTR)", "says that it is ready (DTR)"),
    flag("request", 1, "does not ask to send (RTS)", "asks to send (RTS)"),
    flag("out1", 2, "low", "high"),
    flag("interrupts", 3, "its interrupts go nowhere", "its interrupts reach the controller"),
    flag("loopback", 4, "connected to the outside", "hears only itself"),
];

pub static PL011_FR: [Bits; 5] = [
    flag("CTS", 0, "the other side is not ready", "the other side is ready").fixed(),
    flag("BUSY", 3, "sends nothing", "is sending").fixed(),
    flag("RXFE", 4, "characters wait to be read", "nothing was received").fixed(),
    flag("TXFF", 5, "has room to send", "cannot take more to send").fixed(),
    flag("TXFE", 7, "characters wait to be sent", "everything was sent").fixed(),
];
pub static PL011_LCR: [Bits; 4] = [
    flag("BRK", 0, "sends characters", "holds the line in a break"),
    flag("PEN", 1, "no parity", "parity"),
    flag("FEN", 4, "holds one character", "holds a queue of characters"),
    field("WLEN", 5, 2, Form::Choice(&[(0, "5 bits"), (1, "6 bits"), (2, "7 bits"), (3, "8 bits")]), "Per character."),
];
pub static PL011_CR: [Bits; 4] = [
    flag("UARTEN", 0, "the port is off", "the port is on"),
    flag("LBE", 7, "connected to the outside", "hears only itself"),
    flag("TXE", 8, "does not send", "sends"),
    flag("RXE", 9, "does not receive", "receives"),
];
pub static PL011_IMSC: [Bits; 3] = [
    flag("RXIM", 4, "silent when characters arrive", "interrupts when characters arrive"),
    flag("TXIM", 5, "silent when it can send", "interrupts when it can send"),
    flag("RTIM", 6, "silent when characters are left waiting", "interrupts when characters are left waiting"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn get(table: &[Bits], name: &str, raw: u128) -> u64 {
        extract(&table.iter().find(|b| b.name == name).unwrap().pieces, raw)
    }

    #[test]
    fn scattered_fields_are_put_together_and_taken_apart() {
        // A page fault handler at 0xffffffff81a00b40, as Linux has it.
        let raw = 0x0000_0000_FFFF_FFFF_81A0_8E00_0010_0B40u128;
        assert_eq!(get(&GATE64, "handler", raw), 0xFFFF_FFFF_81A0_0B40);
        assert_eq!((get(&GATE64, "selector", raw), get(&GATE64, "type", raw)), (0x10, 14));
        assert_eq!((get(&GATE64, "dpl", raw), get(&GATE64, "present", raw)), (0, 1));
        let handler = &GATE64[0].pieces;
        let moved = insert(handler, raw, 0x1234_5678_9ABC_DEF0).unwrap();
        assert_eq!(extract(handler, moved), 0x1234_5678_9ABC_DEF0);
        assert_eq!(moved & !mask(handler), raw & !mask(handler), "the rest stays");
        // Flat 64-bit code.
        assert_eq!(
            (get(&SEGMENT, "limit", 0x00AF_9B00_0000_FFFF), get(&SEGMENT, "long", 0x00AF_9B00_0000_FFFF)),
            (0xF_FFFF, 1)
        );
    }

    #[test]
    fn numbers_that_do_not_fit_are_refused() {
        assert_eq!(insert(&RFLAGS[9].pieces, 0, 3), Some(0x3000));
        assert_eq!(insert(&RFLAGS[9].pieces, 0, 4), None);
        // A page cannot begin in the middle of another.
        let frame = &X86_PAGE.iter().find(|b| b.name == "frame").unwrap().pieces;
        assert_eq!(insert(frame, 3, 0x5000), Some(0x5003));
        assert_eq!(insert(frame, 3, 0x5010), None);
        assert_eq!(insert(&WHOLE_ADDRESS[0].pieces, 0, u64::MAX), Some(u64::MAX as u128));
    }

    #[test]
    fn values_can_be_given_in_words() {
        let writable = Form::Flag("read-only", "can be written");
        assert_eq!(
            (writable.parse("Read-Only"), writable.parse("yes"), writable.parse("maybe")),
            (Some(0), Some(1), None)
        );
        assert_eq!(GRANULE0.parse("16 kb"), Some(2));
        assert_eq!(
            (Form::Signed(32).show(0xFFFF_FFFF), Form::Signed(32).parse("-1")),
            ("-1".into(), Some(0xFFFF_FFFF))
        );
        assert_eq!(Form::Signed(8).parse("-129"), None);
        assert_eq!(GRANULE1.meaning(0), "reserved");
    }

    #[test]
    fn no_two_fields_share_a_bit_or_a_name() {
        let tables: [(&str, &[Bits]); 33] = [
            ("CR0", &CR0),
            ("CR3", &CR3),
            ("CR4", &CR4),
            ("EFER", &EFER),
            ("RFLAGS", &RFLAGS),
            ("SEGMENT", &SEGMENT),
            ("SYSTEM_SEGMENT", &SYSTEM_SEGMENT),
            ("GATE64", &GATE64),
            ("GATE32", &GATE32),
            ("X86_TABLE", &X86_TABLE),
            ("X86_PAGE", &X86_PAGE),
            ("X86_PAGE_2M", &X86_PAGE_2M),
            ("X86_PAGE_1G", &X86_PAGE_1G),
            ("X86_PAGE_4M", &X86_PAGE_4M),
            ("PSTATE", &PSTATE),
            ("SCTLR", &SCTLR),
            ("TCR", &TCR),
            ("TTBR", &TTBR),
            ("ESR", &ESR),
            ("ARM_TABLE", &ARM_TABLE),
            ("ARM_PAGE", &ARM_PAGE),
            ("ARM_TABLE_WIDE", &ARM_TABLE_WIDE),
            ("ARM_PAGE_WIDE", &ARM_PAGE_WIDE),
            ("ARM_BLOCK_1G_WIDE", &ARM_BLOCK_1G_WIDE),
            ("PCI_COMMAND", &PCI_COMMAND),
            ("PCI_STATUS", &PCI_STATUS),
            ("MSI", &MSI),
            ("MSIX", &MSIX),
            ("ROUTE", &ROUTE),
            ("UART_IER", &UART_IER),
            ("UART_LCR", &UART_LCR),
            ("UART_MCR", &UART_MCR),
            ("PL011_CR", &PL011_CR),
        ];
        for (name, table) in tables {
            let mut used = 0;
            for (at, bits) in table.iter().enumerate() {
                assert_eq!(used & mask(&bits.pieces), 0, "{name}.{}", bits.name);
                used |= mask(&bits.pieces);
                assert!(table[..at].iter().all(|b| !b.name.eq_ignore_ascii_case(bits.name)), "{name}.{}", bits.name);
            }
        }
    }
}
