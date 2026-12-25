//! Programs that unpack themselves. Whatever they do to hide it, in the end they run code that was not there
//! before, and an emulated processor has to translate that code first. QEMU tells when it does, so nothing has
//! to be known about the program, and the guest has nothing to notice: no breakpoint and no changed page. The
//! processor is held while it tells, so it is stopped before it runs the first of these instructions.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::super::gdb::Trap;
use super::super::paging::PAGE;
use super::super::tap::Listener;
use super::super::{Hardware, Kind, Space};
use super::Eyes;
use super::calls;
use super::source::{Hole, Source};
use crate::model::Arch;

/// What is remembered of memory is one number for so many bytes. Code and the variables next to it have to be
/// told apart.
const LINE: usize = 64;
const LINES: usize = PAGE as usize / LINE;
/// The most that is watched.
const MOST: u64 = 16 << 30;
/// Up to so much is watched byte by byte.
const MOST_EXACT: u64 = 64 << 20;
/// Code is new if at least `NEW` of its first `HEAD` bytes are. A variable that follows right behind a short piece of
/// code changes fewer of them.
const HEAD: usize = 8;
const NEW: usize = 3;
/// How far from the top of the stack the code is that was only put there for a moment.
const STACK: u64 = 0x400;
/// The longest wait for the next thing that was translated.
const PATIENCE: Duration = Duration::from_millis(50);
/// Until QEMU has told a processor to stop, while that is held.
const NOTICE: Duration = Duration::from_millis(20);
/// How long to trust what was found out about where a page is.
const TRUST: Duration = Duration::from_millis(100);
/// Code that begins to run this many pages from what has run before belongs to it.
const BESIDE: u64 = 4;
/// Written places this close to each other are one.
const NEAR: u64 = 4 * PAGE;
/// How much of an unpacker is looked through for the ways out of it, and how many are too many to be true.
const UNPACKER: usize = 16 << 10;
const MOST_EXITS: usize = 8;
/// The longest that one takes.
const INTERRUPT: Duration = Duration::from_millis(500);
/// The event that says so.
const EVENT: &str = "translate_block";

/// Code that was made while the guest ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fresh {
    /// The first of its instructions that ran, which for a packed program is where the original one begins.
    pub entry: u64,
    /// The written memory around it.
    pub start: u64,
    pub length: u64,
    /// Everything that was written in the watched range, from the first to the last address of each piece.
    pub written: Vec<(u64, u64)>,
    /// Which processor is in there now, if one still is, and where.
    pub at: Option<(u32, u64)>,
    /// It is only a few instructions that the program has put on its stack, as some compilers do to call others.
    pub is_on_stack: bool,
    /// The stack is as empty as it was when the program began to run.
    pub is_level: bool,
    /// Address of what was put on the stack last.
    pub stack: Option<u64>,
    /// It could not be stopped in time, and has run some of the code.
    pub is_late: bool,
}

/// One number for each line of a page.
type Print = [u32; LINES];

fn print_of(page: &[u8]) -> Print {
    let mut print = [0; LINES];
    for (number, line) in print.iter_mut().zip(page.as_chunks::<LINE>().0) {
        *number = crc32fast::hash(line);
    }
    print
}

struct Old {
    print: Box<Print>,
    /// Only if not too much is watched.
    bytes: Option<Box<[u8]>>,
}

impl Old {
    fn new(page: &[u8; PAGE as usize], is_exact: bool) -> Self {
        Self { print: Box::new(print_of(page)), bytes: is_exact.then(|| (*page).into()) }
    }
}

/// What the watched memory was like at the start, with nothing for pages that were not there.
struct Before {
    start: u64,
    pages: Vec<Option<Old>>,
    /// What the system fills from files, if that is known.
    from_file: Vec<Hole>,
    /// Pages that have come from files since, as they were when something ran there first.
    later: RefCell<HashMap<usize, Old>>,
    is_exact: bool,
    gap: Range<u64>,
}

impl Before {
    fn index(&self, address: u64) -> Option<usize> {
        let index = (address.checked_sub(self.start)? / PAGE) as usize;
        (index < self.pages.len()).then_some(index)
    }

    /// Whether the code at an address was written since.
    fn is_fresh(&self, eyes: &Eyes, address: u64) -> bool {
        let offset = (address % PAGE) as usize;
        let Some(index) = self.index(address) else { return false };
        let later = self.later.borrow();
        let old = self.pages[index].as_ref().or_else(|| later.get(&index));
        let mut page = [0; PAGE as usize];
        if let Some(old) = old.and_then(|o| o.bytes.as_ref()) {
            let range = offset..(offset + HEAD).min(PAGE as usize);
            return eyes.page(address & !(PAGE - 1), &mut page) && is_other_code(&old[range.clone()], &page[range]);
        }
        let is_known = old.is_some();
        drop(later);
        let changed = self.changed(eyes, address);
        if !is_known && changed == 0 && eyes.page(address & !(PAGE - 1), &mut page) {
            self.later.borrow_mut().insert(index, Old::new(&page, self.is_exact));
        }
        changed >> (offset / LINE) & 1 == 1
    }

    /// The lines of a page that are different now, as one bit each.
    fn changed(&self, eyes: &Eyes, address: u64) -> u64 {
        let Some(index) = self.index(address).filter(|_| !self.gap.contains(&address)) else { return 0 };
        let mut page = [0; PAGE as usize];
        let Some((_, steps)) = eyes.way(address & !(PAGE - 1)) else { return 0 };
        if !eyes.page(address & !(PAGE - 1), &mut page) {
            return 0;
        }
        let later = self.later.borrow();
        let Some(old) = self.pages[index].as_ref().or_else(|| later.get(&index)) else {
            // It has come since. Systems load programs only when they need them, and that is not writing. But a
            // program can also write somewhere else and put the result here.
            let was_written = eyes.scheme.as_ref().zip(steps.last()).is_none_or(|(s, step)| s.was_written(step));
            let is_foreign =
                !self.from_file.is_empty() && !self.from_file.iter().any(|f| (f.0..=f.1).contains(&address));
            return if was_written || is_foreign { u64::MAX } else { 0 };
        };
        let new = print_of(&page);
        (0..LINES).filter(|i| old.print[*i] != new[*i]).fold(0, |all, i| all | 1 << i)
    }
}

fn is_other_code(old: &[u8], new: &[u8]) -> bool {
    old.iter().zip(new).filter(|(a, b)| a != b).count() >= NEW.min(new.len())
}

/// Whether what is at the top of the stack is an address of code, and not of the program at `own`.
fn returns_outside(source: &Source, own: Range<u64>, stack: u64, pointer: usize) -> bool {
    source.number(stack, pointer).is_some_and(|back| back != 0 && !own.contains(&back) && source.is_code(back))
}

/// Whether an interrupt came right before the instruction at `place`, in the way of the first processors: they leave
/// on the stack where they go on afterwards.
fn is_interrupted(source: &Source, stack: u64, place: u64) -> bool {
    /// What handles it can have put its registers there since.
    const MOST: u64 = 24;
    let word = |at: u64| source.number(stack + at * 2, 2);
    (0..MOST).any(|at| word(at).zip(word(at + 1)).is_some_and(|(offset, code)| code * 16 + offset == place))
}

/// The addresses in lines like `translate_block tb:0x7f.., pc:0x1000, tb_code:0x7f..`, each as soon as it is there.
#[derive(Default)]
struct Blocks {
    line: String,
    is_known: bool,
}

impl Blocks {
    fn read(&mut self, text: &[u8]) -> Vec<u64> {
        let mut found = Vec::new();
        for byte in text {
            match byte {
                b'\n' => {
                    self.line.clear();
                    self.is_known = false;
                }
                b',' if !self.is_known && self.line.contains(EVENT) => {
                    let address = self.line.split_once(" pc:0x").and_then(|(_, a)| u64::from_str_radix(a, 16).ok());
                    self.is_known = address.is_some();
                    found.extend(address);
                    self.line.push(',');
                }
                _ => self.line.push(*byte as char),
            }
        }
        found
    }
}

/// Puts pieces together that are near each other.
fn joined(pieces: impl Iterator<Item = Hole>, near: u64) -> Vec<Hole> {
    let mut all: Vec<Hole> = Vec::new();
    for (first, last) in pieces {
        match all.last_mut() {
            Some(piece) if first - piece.1 <= near => piece.1 = last,
            _ => all.push((first, last)),
        }
    }
    all
}

/// Hears what is translated. Ends that whatever happens.
struct Watch<'a> {
    hardware: &'a Hardware,
    tap: Listener,
}

impl<'a> Watch<'a> {
    fn begin(hardware: &'a Hardware) -> Result<Self> {
        Ok(Self { hardware, tap: Listener::new(hardware.tap_event(EVENT)?) })
    }

    /// Pauses the guest. A processor that is held does not run what it has just translated.
    fn halt(&mut self) -> Result<()> {
        let qmp = &self.hardware.session.qmp;
        // On a busy computer the part of QEMU that listens can take long to wake up. After an answer it is awake.
        qmp.execute("query-status", serde_json::Value::Null)?;
        self.tap.hold();
        std::thread::scope(|scope| {
            let halt = scope.spawn(|| qmp.execute("stop", serde_json::Value::Null).map(drop));
            std::thread::sleep(NOTICE);
            self.tap.meanwhile(|| halt.join().unwrap())
        })
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        let _ = self.tap.meanwhile(|| self.hardware.stop_events());
    }
}

/// Places at which QEMU stops the guest by itself, however busy the computer is. Ends that whatever happens.
struct Exits<'a> {
    hardware: &'a Hardware,
    places: Vec<u64>,
}

impl<'a> Exits<'a> {
    /// The guest is paused while this is called.
    fn begin(hardware: &'a Hardware, places: Vec<u64>) -> Result<Self> {
        let mut exits = Self { hardware, places: Vec::new() };
        if !places.is_empty() {
            let mut debugger = hardware.debugger()?;
            for place in places {
                debugger.set_trap(Trap::Run, place, 1)?;
                exits.places.push(place);
            }
        }
        Ok(exits)
    }

    /// The processors that are at one of them, if the guest was stopped.
    fn reached(&self) -> Result<Vec<(u32, u64)>> {
        if self.places.is_empty() || !self.hardware.is_paused()? {
            return Ok(Vec::new());
        }
        let positions: Result<Vec<_>> =
            (0..self.hardware.cpus()).map(|cpu| Ok((cpu, self.hardware.registers(cpu)?.position()))).collect();
        Ok(positions?.into_iter().filter(|(_, at)| self.places.contains(at)).collect())
    }
}

impl Drop for Exits<'_> {
    fn drop(&mut self) {
        if let Some(mut debugger) = (!self.places.is_empty()).then(|| self.hardware.debugger().ok()).flatten() {
            for place in &self.places {
                let _ = debugger.clear_trap(Trap::Run, *place, 1);
            }
        }
    }
}

/// How long the guest may run before the next look at it, if it runs nothing new.
const PULSE: Duration = Duration::from_millis(50);
/// How long looking may take all at once.
const SPARE: Duration = Duration::from_millis(500);

/// ARM processors only say what is in their system registers while they are paused. This remembers those that a system
/// sets once.
struct Steady<'a>(&'a Hardware);

impl<'a> Steady<'a> {
    fn begin(hardware: &'a Hardware) -> Result<Self> {
        if hardware.arch == Arch::Aarch64 {
            let read = |name: &str| Ok((name.to_owned(), hardware.system_register(0, name)?));
            let was_paused = hardware.is_paused()?;
            hardware.halt()?;
            let known: Result<HashMap<_, _>> = ["SCTLR_EL1", "TCR_EL1", "TTBR1_EL1"].into_iter().map(read).collect();
            if !was_paused {
                hardware.go_on()?;
            }
            // Every program has its own one there.
            *hardware.session.bench.steady.lock().unwrap() =
                known?.into_iter().chain([("TTBR0_EL1".into(), 0)]).collect();
        }
        Ok(Self(hardware))
    }
}

impl Drop for Steady<'_> {
    fn drop(&mut self) {
        self.0.session.bench.steady.lock().unwrap().clear();
    }
}

/// Follows a program while it unpacks itself, from one piece of code that it has made to the next.
pub struct Chase<'a> {
    hardware: &'a Hardware,
    space: Space,
    start: u64,
    end: u64,
    /// What the system fills from files, if that is known. Whatever else comes is new, no matter how.
    from_file: Vec<Hole>,
    /// Where the program begins to run, and where the end of its stack was then. The original one begins with the same
    /// stack, but functions that its unpacker calls do not.
    begin: Option<u64>,
    level: Option<u64>,
    /// Bytes of an address of the program, if its system calls it as a function.
    pointer: Option<usize>,
    /// How everything was at first.
    origin: Option<Rc<Before>>,
    /// Whether the unpacker ran last, and nothing that it has made.
    is_unpacker: bool,
    /// Pages with code it has made that have been run already. A layer can be made long before it is used.
    ran: HashSet<u64>,
    /// What does not count.
    gap: Range<u64>,
}

impl<'a> Chase<'a> {
    pub fn new(hardware: &'a Hardware, space: Space, start: u64, length: u64) -> Result<Self> {
        ensure!(
            hardware.has_debugger(),
            "Seeing what is executed needs an emulated processor. In the virtual machine's settings, set hardware \
             acceleration to emulation."
        );
        let end = start.checked_add(length).context("This goes beyond the last address.")?;
        ensure!(length > 0 && length <= MOST, "Watch between 1 byte and {} GB.", MOST >> 30);
        let (from_file, begin, level, pointer, origin) = (Vec::new(), None, None, None, None);
        Ok(Self {
            hardware,
            space,
            start,
            end,
            from_file,
            begin,
            level,
            pointer,
            origin,
            is_unpacker: true,
            ran: HashSet::new(),
            gap: 0..0,
        })
    }

    /// Leaves out what is in there but belongs to others.
    pub fn without(self, gap: Range<u64>) -> Self {
        Self { gap, ..self }
    }

    /// `begin` is where the packed program begins to run, and `from_file` says what comes from its file. `pointer` is
    /// how many bytes an address of it has, if its system calls it as a function.
    pub fn of_program(self, begin: Option<u64>, from_file: Vec<Hole>, pointer: Option<usize>) -> Self {
        Self { begin, from_file, pointer, ..self }
    }

    /// Whether a program begins here, and is not a function that its unpacker calls. The unpacker can have begun before
    /// anybody looked, and then nobody knows how full the stack was. But whoever called it is still on the stack, and
    /// that is its system and not the program itself.
    fn is_entered(&self, eyes: &Eyes, stack: u64) -> bool {
        if let Some(level) = self.level {
            return level == stack;
        }
        self.pointer.is_some_and(|pointer| returns_outside(&eyes.source(), self.start..self.end, stack, pointer))
    }

    /// Lets a program that is still being loaded go on until its first instruction. QEMU keeps what it has translated,
    /// so it does not tell when the same program begins once more. Nothing happens if it can have begun already.
    pub fn reach_begin(&mut self, timeout: Duration) -> Result<()> {
        let (Some(begin), Some(_)) = (self.begin, self.pointer) else { return Ok(()) };
        let eyes = Eyes::whole(self.hardware, self.space, self.start)?;
        // Systems load a page when it is needed.
        if eyes.way(begin & !(PAGE - 1)).is_some() {
            return Ok(());
        }
        // It could also make something before it begins.
        self.origin = Some(Rc::new(self.remember(&eyes)));
        let deadline = Instant::now() + timeout;
        while let Some(stop) =
            self.hardware.run_until(&[begin], &[], deadline.saturating_duration_since(Instant::now()))?
        {
            // Other programs can have the same addresses.
            if self.hardware.runner(&eyes, self.start, begin)? == Some(stop.cpu) {
                self.level = Some(self.hardware.registers(stop.cpu)?.stack());
                break;
            }
        }
        Ok(())
    }

    /// Lets the guest run until it executes code in the range that was written there since the last time, or until the
    /// unpacker jumps to what it has made. Then the guest is paused. Without that within `timeout`, it goes on as it was.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Fresh>> {
        let _alone = self.hardware.debugging();
        let was_paused = self.hardware.is_paused()?;
        self.hardware.halt()?;
        let result = self.wait(timeout);
        if !was_paused && !matches!(result, Ok(Some(_))) {
            self.hardware.go_on()?;
        }
        result
    }

    /// Where the unpacker can jump to when it is done, if it says so in plain sight as most do.
    fn exits(&self, eyes: &Eyes) -> Vec<u64> {
        let (Some(begin), Some(pointer)) = (self.begin, self.pointer) else { return Vec::new() };
        if self.hardware.arch != Arch::X86_64 {
            return Vec::new();
        }
        let code = eyes.source().known(begin, UNPACKER).0;
        let mut exits = calls::exits(&code, begin, pointer == 8, self.start..self.end);
        exits.retain(|at| !self.ran.contains(&(at / PAGE)) && !self.gap.contains(at));
        if exits.len() > MOST_EXITS { Vec::new() } else { exits }
    }

    fn remember(&self, eyes: &Eyes) -> Before {
        let first = self.start & !(PAGE - 1);
        let mut page = [0; PAGE as usize];
        // Whatever begins to run is compared the same way if it was not there at first.
        let is_exact = self.end - first <= MOST_EXACT;
        let pages = (first..self.end).step_by(PAGE as usize).map(|at| {
            let is_there = !self.gap.contains(&at) && eyes.page(at, &mut page);
            is_there.then(|| Old::new(&page, at - first <= MOST_EXACT))
        });
        let (from_file, later) = (self.from_file.clone(), RefCell::default());
        Before { start: first, pages: pages.collect(), from_file, later, is_exact, gap: self.gap.clone() }
    }

    fn wait(&mut self, timeout: Duration) -> Result<Option<Fresh>> {
        let hardware = self.hardware;
        // The tables of the program that runs now are followed, also while another one runs.
        let mut eyes = Eyes::whole(hardware, self.space, self.start)?;
        let before = Rc::new(self.remember(&eyes));
        let is_whole = self.space == Space::Physical;
        ensure!(
            !is_whole || before.pages.iter().any(Option::is_some),
            "There is no memory between {:#x} and {:#x}.",
            self.start,
            self.end
        );
        let origin = self.origin.get_or_insert_with(|| before.clone()).clone();
        let exits = Exits::begin(hardware, self.exits(&eyes))?;
        let mut watch = Watch::begin(hardware)?;
        let mut blocks = Blocks::default();
        let mut places = Places { since: Instant::now(), known: HashMap::new() };
        let deadline = Instant::now() + timeout;
        hardware.go_on()?;
        let (entry, is_jump) = 'watching: loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                watch.halt()?;
                return Ok(None);
            }
            let said = watch.tap.read(left.min(PATIENCE))?;
            if said.is_empty() {
                let reached = exits.reached()?;
                for (cpu, at) in &reached {
                    eyes.atlas.view()?.look_again();
                    let stack = hardware.registers(*cpu)?.stack();
                    if hardware.runner(&eyes, self.start, *at)? == Some(*cpu) && self.is_entered(&eyes, stack) {
                        self.is_unpacker = false;
                        self.ran.insert(at / PAGE);
                        break 'watching (*at, true);
                    }
                    // It is another program, or a function that has the same beginning.
                    watch.tap.meanwhile(|| hardware.debugger()?.step(*cpu))?;
                }
                if !reached.is_empty() {
                    hardware.go_on()?;
                }
            }
            for block in blocks.read(&said) {
                let place = if is_whole { places.of(hardware, &eyes, block) } else { Some(block) };
                let is_watched = |p: &u64| (self.start..self.end).contains(p) && !self.gap.contains(p);
                let Some(place) = place.filter(is_watched) else { continue };
                // The page tables can have changed as well.
                eyes.atlas.view()?.look_again();
                let is_begin = self.level.is_none() && self.begin == Some(block);
                let is_new = before.is_fresh(&eyes, place);
                // Only the change from one to the other matters.
                let can_enter = self.level.is_some() || self.pointer.is_some();
                let is_made = is_new || can_enter && origin.is_fresh(&eyes, place);
                let page = block / PAGE;
                let is_first = is_made && !(page.saturating_sub(BESIDE)..=page + BESIDE).any(|p| self.ran.contains(&p));
                let is_change = can_enter && (is_made == self.is_unpacker || is_first);
                if !is_begin && !is_new && !is_change {
                    if is_made {
                        self.ran.insert(page);
                    }
                    continue;
                }
                // Asking takes longer than the processor can be held, so what it says would be from later.
                watch.halt()?;
                // Another program can have other code at the same addresses.
                if let Some(cpu) = hardware.runner(&eyes, self.start, block)? {
                    let registers = hardware.registers(cpu)?;
                    // Somewhere else the stack says nothing about this place.
                    let stack = (registers.position() == block).then_some(registers.stack());
                    if is_begin {
                        self.level = stack;
                    }
                    self.is_unpacker = !is_made;
                    if is_made {
                        self.ran.insert(page);
                    }
                    if is_new || is_made && stack.is_some_and(|stack| self.is_entered(&eyes, stack)) {
                        break 'watching (block, !is_new);
                    }
                }
                hardware.go_on()?;
            }
        };
        drop(watch);
        drop(exits);
        eyes = Eyes::whole(hardware, self.space, self.start)?;
        if hardware.cpus() == 1 {
            let registers = hardware.registers(0)?;
            let is_short = registers.get("EIP").is_some() && registers.code_segment().is_none();
            if is_short && registers.position() != entry && is_interrupted(&eyes.source(), registers.stack(), entry) {
                hardware.finish_interrupt(entry)?;
            }
        }
        let before = if is_jump { origin } else { before };
        let changed = (0..before.pages.len()).flat_map(|index| {
            let page = before.start + index as u64 * PAGE;
            let lines = before.changed(&eyes, page);
            (0..LINES as u64).filter(move |i| lines >> i & 1 == 1).map(move |i| {
                let line = page + i * LINE as u64;
                (line, line + LINE as u64 - 1)
            })
        });
        let written = joined(changed, LINE as u64);
        let place = if is_whole { hardware.place_of(entry).unwrap_or(entry) } else { entry };
        let around = joined(written.iter().copied(), NEAR).into_iter().find(|p| (p.0..=p.1).contains(&place));
        let (from, to) = around.unwrap_or((place & !(PAGE - 1), place | (PAGE - 1)));
        let positions = (0..hardware.cpus()).filter_map(|cpu| Some((cpu, hardware.registers(cpu).ok()?.position())));
        let inside = |at: u64| {
            let at = if is_whole { hardware.place_of(at) } else { Some(at) };
            at.is_some_and(|at| (from..=to).contains(&at))
        };
        let mut positions: Vec<_> = positions.filter(|(_, position)| inside(*position)).collect();
        positions.sort_by_key(|(_, position)| *position != entry);
        let at = positions.first().copied();
        let stack = at.and_then(|(cpu, _)| Some(hardware.registers(cpu).ok()?.stack()));
        let is_on_stack = stack.is_some_and(|s| (s..s.saturating_add(STACK)).contains(&entry));
        let is_late = at.is_none_or(|(_, position)| position != entry);
        let is_level = !is_late && stack.is_some_and(|stack| self.is_entered(&eyes, stack));
        let length = to - from + 1;
        Ok(Some(Fresh { entry, start: from, length, written, at, is_on_stack, is_level, stack, is_late }))
    }
}

/// Where the pages of code are in the machine's memory, for a moment.
struct Places {
    since: Instant,
    known: HashMap<u64, Option<u64>>,
}

impl Places {
    fn of(&mut self, hardware: &Hardware, eyes: &Eyes, address: u64) -> Option<u64> {
        if self.since.elapsed() > TRUST {
            *self = Self { since: Instant::now(), known: HashMap::new() };
        }
        let page = address & !(PAGE - 1);
        let place = (*self.known.entry(page).or_insert_with(|| hardware.place_of(page)))? + address % PAGE;
        // Firmware in a chip is commanded by writing to it, which changes nothing in it.
        eyes.region(place).is_some_and(|r| r.kind == Kind::Ram).then_some(place)
    }
}

impl Hardware {
    /// Lets the guest run until it executes code in a range that it has written there since. Then it is paused.
    /// Without that within `timeout`, it goes on as it was.
    pub fn run_until_fresh(&self, space: Space, start: u64, length: u64, timeout: Duration) -> Result<Option<Fresh>> {
        Chase::new(self, space, start, length)?.next(timeout)
    }

    /// Calls `look` whenever the guest begins to run something that it has not run before, until that finds something.
    /// Then the guest is paused, before it runs that. Without anything within `timeout`, it goes on as it was.
    pub fn run_until_found<T>(
        &self,
        timeout: Duration,
        mut look: impl FnMut() -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let _alone = self.debugging();
        // The guest is not paused, only held for a moment now and then. It would lose what somebody types meanwhile.
        let _steady = Steady::begin(self)?;
        let mut watch = Watch::begin(self)?;
        let mut blocks = Blocks::default();
        let mut pages = HashSet::new();
        let start = Instant::now();
        let (mut last, mut spent) = (start, Duration::ZERO);
        while start.elapsed() < timeout {
            let mut is_new = false;
            for block in blocks.read(&watch.tap.read(PULSE)?) {
                // Most systems keep themselves in the upper half.
                is_new |= block >> 63 == 0 && pages.insert(block / PAGE);
            }
            let is_due = last.elapsed() > PULSE;
            // The guest has at least half of the time, but after a quiet while there is some to spare.
            if !is_new && !is_due || spent > SPARE + start.elapsed() / 2 {
                continue;
            }
            if is_due {
                // Another program can have the same addresses.
                pages.clear();
            }
            last = Instant::now();
            // A processor that is held can keep QEMU from answering. Holding it for long would not help then.
            let found = watch.tap.briefly(&mut look)?;
            if found.is_some() {
                watch.halt()?;
                return Ok(found);
            }
            spent += last.elapsed();
        }
        Ok(None)
    }

    /// Lets the interrupt end that came before the instruction at `place`. The guest is paused before and after.
    fn finish_interrupt(&self, place: u64) -> Result<()> {
        let exits = Exits::begin(self, vec![place])?;
        self.go_on()?;
        let deadline = Instant::now() + INTERRUPT;
        while exits.reached()?.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.halt()
    }

    /// The processor that uses the watched page tables right now. One that is at `place` comes first.
    fn runner(&self, eyes: &Eyes, start: u64, place: u64) -> Result<Option<u32>> {
        // The kernel is in all address spaces, and so is everything while there are no page tables.
        let Some(scheme) = eyes.scheme.as_ref().filter(|_| start >> 63 == 0) else { return Ok(Some(0)) };
        // Some kernels have two tables for each program, next to each other. Those of 32 bits with three levels are
        // smaller than a page.
        let is_same = |table: u64| match scheme.root % PAGE == 0 && table.is_multiple_of(PAGE) {
            true => scheme.root & !0x1FFF == table & !0x1FFF,
            false => scheme.root == table,
        };
        let atlas = self.atlas(false)?;
        let mut first = None;
        for cpu in 0..self.cpus() {
            if atlas.scheme(cpu, start)?.is_some_and(|s| is_same(s.root)) {
                if self.registers(cpu)?.position() == place {
                    return Ok(Some(cpu));
                }
                first = first.or(Some(cpu));
            }
        }
        Ok(first)
    }

    /// Where an address of whichever processor knows it is in the machine's memory.
    fn place_of(&self, address: u64) -> Option<u64> {
        (0..self.cpus()).find_map(|cpu| {
            let answer = self.monitor(Some(cpu), &format!("gva2gpa {address:#x}")).ok()?;
            u64::from_str_radix(answer.strip_prefix("gpa: 0x")?.trim(), 16).ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::source::tests::of;
    use super::*;

    #[test]
    fn blocks_are_read_as_they_come() {
        let mut blocks = Blocks::default();
        let line = "translate_block tb:000002038010e700, pc:0x2fec504, tb_code:000002038010e7c0\n";
        assert_eq!(blocks.read(format!("{line}other pc:0x1,\n{}", &line[..40]).as_bytes()), [0x2FEC504]);
        assert_eq!(blocks.read(&line.as_bytes()[40..50]), [0x2FEC504], "it is known before the line has ended");
        assert!(blocks.read(&line.as_bytes()[50..]).is_empty(), "each counts once");
    }

    #[test]
    fn a_program_is_called_by_its_system_and_its_functions_by_itself() {
        let own = 0x40_0000..0x50_0000;
        for pointer in [4, 8] {
            let stack = [0x7FF0_1234u64, 0x40_1234, 0x6000_0000, 0, 3];
            let stack: Vec<u8> = stack.iter().flat_map(|n| n.to_le_bytes()[..pointer].to_vec()).collect();
            let source = of(vec![(0x9000, stack), (0x40_1000, vec![0x90; 0x1000]), (0x7FF0_1000, vec![0x90; 0x1000])]);
            let is_entry = |n: u64| returns_outside(&source, own.clone(), 0x9000 + n * pointer as u64, pointer);
            assert_eq!([0, 1, 2, 3, 4].map(is_entry), [true, false, false, false, false]);
            assert!(!returns_outside(&source, own.clone(), 0xA000, pointer), "there is no stack");
        }
    }

    #[test]
    fn an_interrupt_says_where_it_goes_back_to() {
        // Two registers, then offset, segment and flags.
        let stack: Vec<u8> = [0x1234u16, 0x40, 0x100, 0x22C2, 0x202].iter().flat_map(|w| w.to_le_bytes()).collect();
        let source = of(vec![(0x9_0000, stack)]);
        assert!(is_interrupted(&source, 0x9_0000, 0x2_2D20));
        assert!(!is_interrupted(&source, 0x9_0000, 0x2_2D22) && !is_interrupted(&source, 0x9_0006, 0x2_2D20));
    }

    #[test]
    fn a_variable_behind_code_does_not_make_it_new() {
        // The end of a division in a program for DOS, and then the segment that it keeps in its code.
        let code = [0x92, 0x33, 0xD2, 0xEB, 0xED, 0, 0, 0x8F];
        assert!(!is_other_code(&code, &[0x92, 0x33, 0xD2, 0xEB, 0xED, 0xDB, 0x24, 0x8F]));
        assert!(is_other_code(&[0; 8], &code) && is_other_code(&[0], &[0xC3]), "one instruction at the end of a page");
    }

    #[test]
    fn a_change_only_marks_its_own_line() {
        let mut page = vec![0; PAGE as usize];
        let old = print_of(&page);
        page[LINE * 3 + 5] = 1;
        let new = print_of(&page);
        assert_eq!((0..LINES).filter(|i| old[*i] != new[*i]).collect::<Vec<_>>(), [3]);
        assert_eq!(joined([(0, 63), (64, 127), (0x1000, 0x103F)].into_iter(), 64), [(0, 127), (0x1000, 0x103F)]);
        assert_eq!(joined([(0, 63), (0x1000, 0x103F)].into_iter(), NEAR), [(0, 0x103F)]);
    }
}
