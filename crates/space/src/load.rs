//! Puts a program into memory in place of the kernel.
//!
//! Android lets an app map code from its storage, but not start a program from there. So the kernel is asked to start
//! the one program that it may start, the one this is part of. Before that runs a single instruction of its own, it is
//! sent to a few lines of assembler in it with a list of what to do: take the helper out of memory, put the program that
//! was meant there, and jump to its beginning. Arguments and environment have been laid out by the kernel already.

use std::{fs::File, os::fd::AsRawFd, rc::Rc};

use crate::{
    elf::{self, Elf, Load, Start},
    sys::{self, Errno, Regs, trace},
    tree::Tree,
    users::User,
};

/// A file with a program, as opened by the tracer. That way it cannot become another one before it is loaded.
pub struct Part {
    pub file: File,
    pub elf: Elf,
}

/// What a thread has asked to run.
pub struct Program {
    pub main: Part,
    pub loader: Option<Part>,
    /// Its path in the space.
    pub path: Vec<u8>,
    /// What lists of processes call it.
    pub name: Vec<u8>,
    pub user: User,
    /// The files it sees.
    pub tree: Rc<Tree>,
    /// Where it begins on the device, when that is not where the thread is already.
    pub folder: Option<Vec<u8>>,
    /// It has more rights than whoever started it.
    pub elevated: bool,
}

/// How much of the memory for texts one system call can use. Two paths fit.
pub const DESK: u64 = 2 * libc::PATH_MAX as u64;
/// Lets the filter tell the files that are opened here from those that programs open. It is where the kernel expects the
/// mode of a new file, and ignores what is there when the file is not new.
pub const OURS: u32 = 0x656d_7570;

mod aux {
    pub const HEADERS: u64 = 3;
    pub const HEADER_COUNT: u64 = 5;
    pub const LOADER: u64 = 7;
    pub const ENTRY: u64 = 9;
    pub const USER: u64 = 11;
    pub const EFFECTIVE_USER: u64 = 12;
    pub const GROUP: u64 = 13;
    pub const EFFECTIVE_GROUP: u64 = 14;
    pub const SECURE: u64 = 23;
    pub const FILE_NAME: u64 = 31;
}

/// What the lines below understand besides the numbers of system calls.
mod order {
    /// Begin at an address.
    pub const JUMP: i64 = -1;
    /// Stands for the file that was opened last.
    pub const FILE: i64 = -2;
    /// Fill an address with a number of zeros.
    pub const CLEAR: i64 = -3;
    /// Copy to an address, from another one, a number of bytes.
    pub const COPY: i64 = -4;
    /// Go on with the same lines at another address.
    pub const MOVE: i64 = -5;
}

// Each entry of the list has eight numbers: what to do, up to six arguments, and one that is not used. The lines have to
// be in one page, and use no memory but the list. When something fails, the tracer hears of it through a call that it
// looks at anyway.
std::arch::global_asm!(
    ".pushsection .text.emupilot_stub, \"ax\", @progbits",
    ".balign 512",
    ".global emupilot_stub",
    ".hidden emupilot_stub",
    "emupilot_stub:",
    "0:  ldp  x8, x0, [x19]",
    "    ldp  x1, x2, [x19, #16]",
    "    ldp  x3, x4, [x19, #32]",
    "    ldr  x5, [x19, #48]",
    "    add  x19, x19, #64",
    "    cmn  x0, #2",
    "    csel x0, x20, x0, eq",
    "    cmn  x4, #2",
    "    csel x4, x20, x4, eq",
    "    cmn  x8, #1",
    "    b.eq 1f",
    "    cmn  x8, #3",
    "    b.eq 3f",
    "    cmn  x8, #4",
    "    b.eq 4f",
    "    cmn  x8, #5",
    "    b.eq 5f",
    "    mov  x21, x8",
    "    svc  #0",
    "    cmn  x0, #4095",
    "    b.hs 6f",
    "    cmp  x21, #{openat}",
    "    csel x20, x0, x20, eq",
    "    b    0b",
    "3:  cbz  x1, 0b",
    "    strb wzr, [x0], #1",
    "    sub  x1, x1, #1",
    "    b    3b",
    "4:  cbz  x2, 0b",
    "    ldrb w9, [x1], #1",
    "    strb w9, [x0], #1",
    "    sub  x2, x2, #1",
    "    b    4b",
    "5:  br   x0",
    "6:  neg  x1, x0",
    "    mov  x0, #{subject}",
    "    mov  x8, #{prctl}",
    "    svc  #0",
    "    b    6b",
    // The kernel leaves nothing in the registers either.
    "1:  mov  x16, x0",
    "    mov  x0, xzr",
    "    mov  x1, xzr",
    "    mov  x2, xzr",
    "    mov  x3, xzr",
    "    mov  x4, xzr",
    "    mov  x5, xzr",
    "    mov  x8, xzr",
    "    mov  x9, xzr",
    "    mov  x19, xzr",
    "    mov  x20, xzr",
    "    mov  x21, xzr",
    "    br   x16",
    // An error when they do not fit any more.
    ".org emupilot_stub + 512",
    ".popsection",
    openat = const libc::SYS_openat,
    subject = const libc::PR_SET_DUMPABLE,
    prctl = const libc::SYS_prctl,
);

unsafe extern "C" {
    fn emupilot_stub();
}

/// Where those lines are in every process that the kernel has just started the helper in.
pub struct Stub {
    /// How far they are behind the headers of the program, which the kernel tells the address of.
    after_headers: u64,
    in_file: u64,
}

impl Stub {
    /// Finds them in this process, which runs the helper as well.
    pub fn find() -> std::io::Result<Self> {
        let error = std::io::Error::from_raw_os_error;
        let file = File::open("/proc/self/exe")?;
        let Start::Program(elf) = elf::read(&file).map_err(error)? else { return Err(error(libc::ENOEXEC)) };
        let after_headers = emupilot_stub as *const () as u64 - unsafe { libc::getauxval(libc::AT_PHDR) };
        let address = elf.headers + after_headers;
        let load = elf.loads.iter().find(|l| (l.address..l.address + l.in_file).contains(&address));
        let load = load.ok_or_else(|| error(libc::ENOEXEC))?;
        Ok(Self { after_headers, in_file: address - load.address + load.offset })
    }
}

/// What a process has to do before its program can begin.
struct List {
    page: u64,
    orders: Vec<[u64; 8]>,
    /// Texts that the orders are about, and where they will be.
    texts: Vec<u8>,
    texts_at: u64,
    /// The end of the memory that is free.
    top: u64,
}

fn down(at: u64, to: u64) -> u64 {
    at & !(to - 1)
}

impl List {
    /// How much of the stack the list can use. The kernel has made it larger than this.
    const SIZE: u64 = 96 << 10;
    const TEXTS: u64 = 16 << 10;

    fn add(&mut self, what: i64, args: [u64; 6]) {
        let [a, b, c, d, e, f] = args;
        self.orders.push([what as u64, a, b, c, d, e, f, 0]);
    }

    fn text(&mut self, text: &[u8]) -> u64 {
        let at = self.texts_at + self.texts.len() as u64;
        self.texts.extend(text);
        self.texts.push(0);
        at
    }

    fn up(&self, at: u64) -> u64 {
        down(at + self.page - 1, self.page)
    }

    /// Finds free memory, which `map` then has to fill.
    fn room(&mut self, length: u64, align: u64) -> u64 {
        // An empty page between things finds some mistakes in programs.
        self.top = down(self.top - self.page - length, align);
        self.top
    }

    fn map(&mut self, at: u64, length: u64, protection: i32, from: Option<u64>) {
        let (kind, file) = match from {
            Some(_) => (0, order::FILE as u64),
            None => (libc::MAP_ANONYMOUS, u64::MAX),
        };
        let flags = (libc::MAP_PRIVATE | libc::MAP_FIXED | kind) as u64;
        self.add(libc::SYS_mmap, [at, length, protection as u64, flags, file, from.unwrap_or(0)]);
    }

    fn open(&mut self, path: &str) {
        let (path, flags) = (self.text(path.as_bytes()), (libc::O_RDONLY | libc::O_CLOEXEC) as u64);
        self.add(libc::SYS_openat, [libc::AT_FDCWD as u64, path, flags, OURS.into(), 0, 0]);
    }

    fn close(&mut self) {
        self.add(libc::SYS_close, [order::FILE as u64, 0, 0, 0, 0, 0]);
    }

    /// Maps a program or a library, and says how far it is from where its file says it would be.
    fn place(&mut self, part: &Part) -> Result<u64, Errno> {
        let page = self.page;
        let loads = &part.elf.loads;
        // The descriptor of the tracer reaches the same file even if it has no name any more.
        self.open(&format!("/proc/{}/fd/{}", std::process::id(), part.file.as_raw_fd()));
        let mut bias = 0;
        if part.elf.moves {
            let align = loads.iter().map(|l| l.align).max().unwrap_or(1).clamp(page, 1 << 30);
            let first = down(loads[0].address, align);
            let length = self.up(loads.iter().map(|l| l.address + l.in_memory).max().unwrap_or(0)) - first;
            let base = self.room(length, align);
            // Keeps everything else out of the gaps between its parts.
            self.map(base, length, libc::PROT_NONE, None);
            bias = base.wrapping_sub(first);
        }
        for load in loads {
            let start = bias.wrapping_add(load.address);
            let (in_file, in_memory) = (start + load.in_file, self.up(start + load.in_memory));
            let first = down(start, page);
            if load.in_file > 0 {
                let from = load.offset.checked_sub(start - first).ok_or(libc::ENOEXEC)?;
                self.map(first, in_file - first, protection(load), Some(from));
                // What follows in the file is not meant to be seen where the program expects zeros.
                if load.write && load.in_memory > load.in_file {
                    self.add(order::CLEAR, [in_file, self.up(in_file) - in_file, 0, 0, 0, 0]);
                }
            }
            let zeros = if load.in_file > 0 { self.up(in_file) } else { first };
            if in_memory > zeros {
                self.map(zeros, in_memory - zeros, protection(load), None);
            }
        }
        self.close();
        Ok(bias)
    }
}

fn protection(load: &Load) -> i32 {
    let bit = |on: bool, bit: i32| if on { bit } else { 0 };
    bit(load.read, libc::PROT_READ) | bit(load.write, libc::PROT_WRITE) | bit(load.execute, libc::PROT_EXEC)
}

/// Where the list of facts from the kernel begins on a new stack, and what is in it.
fn facts(thread: i32, sp: u64) -> Result<(u64, Vec<[u64; 2]>), Errno> {
    let mut words = Vec::new();
    let mut at = sp;
    let mut more = |words: &mut Vec<u64>| -> Result<(), Errno> {
        let mut piece = [0; 4096];
        let n = sys::read_into(thread, at, &mut piece[..4096 - at as usize % 4096])?;
        at += n as u64;
        words.extend(piece[..n].as_chunks::<8>().0.iter().map(|w| u64::from_le_bytes(*w)));
        if n == 0 { Err(libc::EFAULT) } else { Ok(()) }
    };
    more(&mut words)?;
    // The number of arguments, those with a zero behind them, and the environment with another one.
    let mut next = words[0] as usize + 2;
    loop {
        while words.len() <= next {
            more(&mut words)?;
        }
        next += 1;
        if words[next - 1] == 0 {
            break;
        }
    }
    let mut facts = Vec::new();
    for at in (next..).step_by(2) {
        while words.len() < at + 2 {
            more(&mut words)?;
        }
        if words[at] == 0 {
            break;
        }
        facts.push([words[at], words[at + 1]]);
    }
    Ok((sp + next as u64 * 8, facts))
}

/// The memory in use, and whether it belongs to the program that the kernel has started.
fn mapped(thread: i32) -> Result<Vec<(u64, u64, bool)>, Errno> {
    let maps = std::fs::read_to_string(format!("/proc/{thread}/maps")).map_err(|_| libc::ESRCH)?;
    let mut found: Vec<(u64, u64, bool)> = Vec::new();
    for line in maps.lines() {
        let mut fields = line.split_ascii_whitespace();
        let range = fields.next().and_then(|r| r.split_once('-')).ok_or(libc::EINVAL)?;
        // The stack and what the kernel shares with every process have names in brackets.
        let own = !fields.nth(4).is_some_and(|name| name.starts_with('['));
        let number = |text| u64::from_str_radix(text, 16).map_err(|_| libc::EINVAL);
        let (from, to) = (number(range.0)?, number(range.1)?);
        match found.last_mut() {
            Some(last) if last.1 == from && last.2 == own => last.1 = to,
            _ => found.push((from, to, own)),
        }
    }
    Ok(found)
}

/// Makes a thread that is about to begin with the helper begin with the right program. Says where the memory for texts is
/// that it gave to the program. The files of the program have to stay open until it runs.
pub fn load(thread: i32, stub: &Stub, program: &Program) -> Result<u64, Errno> {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    let mut regs = trace::regs(thread)?;
    let (facts_at, mut facts) = facts(thread, regs.sp)?;
    let fact = |facts: &[[u64; 2]], key| facts.iter().find(|f| f[0] == key).map(|f| f[1]);
    let stub_at = fact(&facts, aux::HEADERS).ok_or(libc::ENOSYS)? + stub.after_headers;
    let maps = mapped(thread)?;
    // The kernel leaves most of the space where it puts libraries, and they go to the end of that.
    let gap = maps.windows(2).max_by_key(|pair| pair[1].0 - pair[0].1).ok_or(libc::ENOMEM)?;
    let base = down(regs.sp - List::SIZE, page);
    let mut list = List { page, orders: Vec::new(), texts: Vec::new(), texts_at: base, top: gap[1].0 };

    // The lines themselves have to be somewhere else before their old place can be cleared.
    let moved = list.room(page, page);
    let offset = stub.in_file % page;
    list.open("/proc/self/exe");
    list.map(moved, page, libc::PROT_READ | libc::PROT_EXEC, Some(stub.in_file - offset));
    list.close();
    list.add(order::MOVE, [moved + offset, 0, 0, 0, 0, 0]);
    for (from, to, _) in maps.iter().filter(|m| m.2) {
        list.add(libc::SYS_munmap, [*from, to - from, 0, 0, 0, 0]);
    }

    let elf = &program.main.elf;
    let bias = list.place(&program.main)?;
    let entry = bias.wrapping_add(elf.entry);
    let (loader, start) = match &program.loader {
        Some(part) => {
            let bias = list.place(part)?;
            (bias, bias.wrapping_add(part.elf.entry))
        }
        None => (0, entry),
    };

    let desks = DESK * u64::from(u64::BITS);
    let size = desks + list.up(libc::PATH_MAX as u64);
    let desk = list.room(size, page);
    list.map(desk, size, libc::PROT_READ | libc::PROT_WRITE, None);
    let path = list.text(&program.path);
    list.add(order::COPY, [desk + desks, path, program.path.len() as u64, 0, 0, 0]);
    let User { user, group, .. } = &program.user;
    for fact in &mut facts {
        fact[1] = match fact[0] {
            aux::HEADERS => bias.wrapping_add(elf.headers),
            aux::HEADER_COUNT => elf.count.into(),
            aux::LOADER => loader,
            aux::ENTRY => entry,
            aux::USER => user.real.into(),
            aux::EFFECTIVE_USER => user.effective.into(),
            aux::GROUP => group.real.into(),
            aux::EFFECTIVE_GROUP => group.effective.into(),
            aux::SECURE => program.elevated.into(),
            aux::FILE_NAME => desk + desks,
            _ => continue,
        };
    }
    let bytes: Vec<u8> = facts.iter().flatten().flat_map(|word| word.to_le_bytes()).collect();
    sys::write(thread, facts_at, &bytes)?;

    if let Some(folder) = &program.folder {
        // The device knows the way there, and nobody has to look at it.
        let (folder, flags) = (list.text(folder), (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64);
        list.add(libc::SYS_openat, [libc::AT_FDCWD as u64, folder, flags, OURS.into(), 0, 0]);
        list.add(libc::SYS_fchdir, [order::FILE as u64, 0, 0, 0, 0, 0]);
        list.close();
    }
    let name = list.text(&program.name[..program.name.len().min(15)]);
    list.add(libc::SYS_prctl, [libc::PR_SET_NAME as u64, name, 0, 0, 0, 0]);
    list.add(order::JUMP, [start, 0, 0, 0, 0, 0]);

    let orders: Vec<u8> = list.orders.iter().flatten().flat_map(|word| word.to_le_bytes()).collect();
    if list.texts.len() as u64 > List::TEXTS || orders.len() as u64 > List::SIZE - List::TEXTS {
        return Err(libc::E2BIG);
    }
    for (at, data) in [(base, &list.texts), (base + List::TEXTS, &orders)] {
        if sys::write(thread, at, data).is_err() {
            trace::poke(thread, at, 0)?;
            sys::write(thread, at, data)?;
        }
    }
    regs = Regs { pc: stub_at, ..regs };
    regs.x[19] = base + List::TEXTS;
    trace::set_regs(thread, &regs)?;
    Ok(desk)
}
