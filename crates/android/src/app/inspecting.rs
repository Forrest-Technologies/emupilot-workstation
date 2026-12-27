//! The Inspector: a machine that runs, looked at below its system. Everything that has a name is a page, and pages lead
//! to each other like those of a browser. What is on the screen follows the machine by itself where that costs the
//! guest nothing.

use super::{
    AMBER, Action, App, Choice, Command, DIM, LINE, Live, Look, MINT, PANEL, Painter, RAISED, Screen, Scroller, Sheet,
    TEXT, Then,
};
use crate::{
    canvas::{Align, Rect},
    inspect::{self, Finding, Line, PHYSICAL, Place, Probe, Row, Seen, Spot},
};
use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};
use uuid::Uuid;

/// How long a value that changed is marked.
const GLOW: Duration = Duration::from_millis(2500);
/// It is not looked again more often than this, and what takes long is looked at less often.
const REST: Duration = Duration::from_millis(1200);
const SHARE: u32 = 10;
/// A list with more than this can be narrowed down.
const LONG: usize = 24;
/// How many pages it goes back.
const MOST_PAGES: usize = 40;

/// What can be done in the Inspector.
#[derive(Clone, Debug, PartialEq)]
pub enum Inspect {
    Open(Uuid),
    See(Spot),
    /// The same, but not a step to come back from.
    Turn(Spot),
    Again,
    /// Shows all about a row, or no longer.
    Unfold(String),
    Pause(bool),
    /// Everything that can be done with the page.
    More,
    /// Offers the processors.
    Processors,
    /// Offers what can be done with an address. There may be another one in it.
    Address {
        of: String,
        at: u64,
        text: String,
        target: Option<u64>,
    },
    /// Offers the values of a row, or asks for one.
    Choose(String),
    /// What is to be done, which others may have to wait for.
    Do(Probe),
}

/// What a text is for that was typed in the Inspector.
#[derive(Clone, Debug, PartialEq)]
pub enum Typed {
    Find,
    /// An address, or the path of a place.
    Goto,
    Only,
    Mark,
    /// The value of a path, which is this one now.
    Value(String, String),
}

/// Something that was looked at.
struct Page {
    spot: Spot,
    seen: Option<Result<Seen, String>>,
    /// How far down.
    by: f32,
}

/// What is on the screen of the Inspector, and how one got there.
pub(super) struct Inspector {
    pub id: Uuid,
    pages: Vec<Page>,
    /// The row that shows all of itself.
    unfolded: String,
    /// Only what has this in it is shown.
    only: String,
    /// What changed, and when.
    lit: HashMap<String, Duration>,
    /// What the registers were the last time, of whom.
    registers: (String, Vec<(String, u64)>),
    /// Those that are different since then.
    moved: Vec<(String, u64)>,
    /// Since when an answer is awaited.
    asked: Option<Duration>,
    next: VecDeque<Probe>,
    /// When it was looked the last time, and how long that took.
    looked: (Duration, Duration),
    was_paused: bool,
    /// It was opened from the window of the machine.
    from_window: bool,
}

fn does(what: Inspect) -> Action {
    Action::Inspect(what)
}

fn see(spot: Spot) -> Action {
    does(Inspect::See(spot))
}

fn asks(what: Typed) -> Action {
    Action::Ask(Then::Inspect(what))
}

/// Whose memory a place is in, and where.
fn address_of(path: &str) -> Option<(String, u64)> {
    let parts: Vec<&str> = path.split('/').collect();
    let number = |text: &str| u64::from_str_radix(text.strip_prefix("0x")?, 16).ok();
    match parts[..] {
        [PHYSICAL, at, ..] => Some((PHYSICAL.into(), number(at)?)),
        ["programs", key, "at", at, ..] => Some((format!("programs/{key}"), number(at)?)),
        [cpu, "at", at, ..] => Some((cpu.into(), number(at)?)),
        _ => None,
    }
}

/// What a typed text leads to from where one is.
fn destination(text: &str, from: &Spot) -> Spot {
    const NAMES: [&str; 8] = ["programs", "memory", "pci", "ioapic", "serial", "symbols", "structures", "firmware"];
    let first = text.split('/').next().unwrap_or_default();
    let is_cpu = first.strip_prefix("cpu").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if text.eq_ignore_ascii_case("firmware") {
        return Spot::Firmware;
    }
    if text.contains('/') || is_cpu || NAMES.contains(&text) {
        return Spot::place(text);
    }
    let at = text.to_owned();
    match from {
        Spot::Code { of, .. } => Spot::Code { of: of.clone(), at: Some(at), up: false },
        Spot::Bytes { of, .. } => Spot::Bytes { of: of.clone(), at },
        Spot::Place { path, .. } if path.starts_with(PHYSICAL) => Spot::place(format!("{PHYSICAL}/{at}")),
        Spot::Place { path, .. } => {
            let of = address_of(path).map_or("cpu0".into(), |(of, _)| of);
            Spot::place(format!("{of}/at/{at}"))
        }
        _ => Spot::place(format!("cpu0/at/{at}")),
    }
}

/// What a value says when it is copied.
fn whole(row: &Row) -> String {
    if row.meaning.is_empty() || row.meaning == row.value {
        row.value.clone()
    } else {
        format!("{} ({})", row.value, row.meaning)
    }
}

/// `Bits 3 to 5.`
fn bits_of(row: &Row) -> String {
    let part = |(from, width): &(u32, u32)| match width {
        1 => from.to_string(),
        _ => format!("{from} to {}", from + width - 1),
    };
    match row.bits[..] {
        [] => String::new(),
        [(_, 1)] => format!("Bit {}.", part(&row.bits[0])),
        _ => format!("Bits {}.", row.bits.iter().map(part).collect::<Vec<_>>().join(" and ")),
    }
}

/// The name of a register as code has it: `x2` for `X02`.
fn plain(register: &str) -> String {
    let name = register.to_lowercase();
    match name.strip_prefix("x0") {
        Some(number) if number.len() == 1 => format!("x{number}"),
        _ => name,
    }
}

/// Registers that are not what they were.
fn moved(before: &[(String, u64)], now: &[(String, u64)]) -> Vec<(String, u64)> {
    let was = |name: &str| before.iter().find(|(n, _)| n == name).map(|(_, value)| *value);
    now.iter().filter(|(name, value)| was(name).is_some_and(|was| was != *value)).cloned().collect()
}

/// What of a page can glow when it changes, by a name that stays.
fn values(seen: &Seen) -> HashMap<String, String> {
    match seen {
        Seen::Place(place) => {
            let rows = place.rows.iter().map(|row| (row.name.clone(), whole(row)));
            rows.chain(place.inside.iter().map(|e| (e.path.clone(), e.about.clone()))).collect()
        }
        Seen::Bytes(seen) => {
            let at = |i: usize| format!("{:x}", seen.start + i as u64);
            seen.bytes.iter().enumerate().map(|(i, byte)| (at(i), byte.to_string())).collect()
        }
        _ => HashMap::new(),
    }
}

/// When something was, for a list.
fn ago(when: std::time::SystemTime) -> String {
    super::watching::ago(when.elapsed().unwrap_or_default())
}

impl Inspector {
    fn new(id: Uuid) -> Self {
        Self {
            id,
            pages: Vec::new(),
            unfolded: String::new(),
            only: String::new(),
            lit: HashMap::new(),
            registers: Default::default(),
            moved: Vec::new(),
            asked: None,
            next: VecDeque::new(),
            looked: Default::default(),
            was_paused: false,
            from_window: false,
        }
    }

    fn spot(&self) -> Spot {
        self.pages.last().map_or(Spot::place(""), |page| page.spot.clone())
    }

    /// The processor that the page is about.
    fn cpu(&self) -> u32 {
        let of = match self.spot() {
            Spot::Code { of, .. } | Spot::Bytes { of, .. } => of,
            Spot::Place { path, .. } => path.split('/').next().unwrap_or_default().to_owned(),
            _ => String::new(),
        };
        of.strip_prefix("cpu").and_then(|n| n.parse().ok()).unwrap_or(0)
    }

    /// Whether to look again without being asked. The system registers of ARM processors can only be read while they
    /// stand still, so looking at those is left to whoever wants it.
    fn is_due(&self, x64: bool, now: Duration) -> bool {
        let Some(page) = self.pages.last() else { return false };
        let is_free = match &page.spot {
            Spot::Place { touch, path } => !touch && (x64 || !path.starts_with("cpu") && !path.is_empty()),
            Spot::Bytes { .. } | Spot::Changes => true,
            Spot::Code { .. } | Spot::Found(_) | Spot::Firmware | Spot::Since(_) => false,
        };
        let (since, took) = self.looked;
        let is_good = page.seen.as_ref().is_some_and(Result::is_ok);
        is_free && is_good && self.asked.is_none() && now.saturating_sub(since) > REST.max(took * SHARE)
    }

    /// Takes in what was seen, unless somebody went on meanwhile.
    fn take(&mut self, spot: &Spot, seen: Result<Seen, String>, took: Duration, now: Duration) {
        self.looked = (now, took);
        let Some(page) = self.pages.last_mut().filter(|page| page.spot == *spot) else { return };
        self.lit.retain(|_, since| now.saturating_sub(*since) < GLOW);
        if let (Some(Ok(before)), Ok(after)) = (&page.seen, &seen) {
            let before = values(before);
            for (name, value) in values(after) {
                if before.get(&name).is_some_and(|was| *was != value) {
                    self.lit.insert(name, now);
                }
            }
        }
        if let (Ok(Seen::Code(code)), Spot::Code { of, .. }) = (&seen, spot) {
            let is_same = self.registers.0 == *of;
            let moved = if is_same { moved(&self.registers.1, &code.registers) } else { Vec::new() };
            // Looking twice at the same place does not make the last step undone.
            if !is_same || !moved.is_empty() {
                self.moved = moved;
            }
            self.registers = (of.clone(), code.registers.clone());
        }
        page.seen = Some(seen);
    }
}

impl App {
    /// Whether the Inspector is what somebody looks at.
    fn inspects(&self) -> bool {
        self.screen == Screen::Inspect && self.front.is_none()
    }

    /// Asks the machine for something, after everything that was asked before.
    fn probe(&mut self, probe: Probe) {
        let Some(inspector) = &mut self.inspector else { return };
        if inspector.asked.is_some() {
            if matches!(probe, Probe::See(_)) {
                // Only the last page is of interest.
                inspector.next.retain(|next| !matches!(next, Probe::See(_)));
            }
            inspector.next.push_back(probe);
            return;
        }
        inspector.asked = Some(self.now);
        self.commands.push(Command::Inspect(inspector.id, probe));
    }

    fn look(&mut self) {
        let Some(spot) = self.inspector.as_ref().map(|i| i.spot()) else { return };
        self.probe(Probe::See(spot));
    }

    /// Goes to a page, with a way back unless it takes the place of the one before.
    fn visit(&mut self, spot: Spot, is_step: bool) {
        let by = self.list.by;
        let Some(inspector) = &mut self.inspector else { return };
        if let Some(page) = inspector.pages.last_mut() {
            page.by = by;
        }
        if !is_step {
            inspector.pages.pop();
        }
        if inspector.pages.last().is_none_or(|page| page.spot != spot) {
            inspector.pages.push(Page { spot, seen: None, by: 0.0 });
        }
        if inspector.pages.len() > MOST_PAGES {
            inspector.pages.remove(0);
        }
        self.settle_page();
    }

    fn settle_page(&mut self) {
        let Some(inspector) = &mut self.inspector else { return };
        inspector.unfolded.clear();
        inspector.only.clear();
        inspector.lit.clear();
        self.list = Scroller { by: inspector.pages.last().map_or(0.0, |page| page.by), ..Scroller::default() };
        self.look();
    }

    /// One page back, or out of the Inspector.
    pub(super) fn leave_page(&mut self) {
        let Some(inspector) = &mut self.inspector else {
            self.screen = Screen::Library;
            return;
        };
        let (id, from_window) = (inspector.id, inspector.from_window);
        if !inspector.only.is_empty() {
            inspector.only.clear();
        } else if inspector.pages.len() > 1 {
            inspector.pages.pop();
            self.settle_page();
        } else {
            (self.screen, self.list.by) = (Screen::Machine(id), 0.0);
            if from_window {
                self.front = self.runs(id);
            }
        }
    }

    /// Keeps the page up to date.
    pub(super) fn follow(&mut self, now: Duration) {
        if !self.inspects() || self.busy.is_some() {
            return;
        }
        let Some(id) = self.inspector.as_ref().map(|i| i.id) else { return };
        let Some(at) = self.runs(id) else {
            self.say("The machine does not run any more.");
            (self.screen, self.inspector, self.sheet, self.list.by) = (Screen::Machine(id), None, None, 0.0);
            return;
        };
        let is_paused = self.windows[at].console.guest.is_paused();
        let x64 = self.library.machine(id).is_some_and(|m| m.x64);
        let Some(inspector) = &mut self.inspector else { return };
        self.dirty |= !inspector.lit.is_empty() || inspector.asked.is_some();
        inspector.lit.retain(|_, since| now.saturating_sub(*since) < GLOW);
        let changed = std::mem::replace(&mut inspector.was_paused, is_paused) != is_paused;
        // Nothing moves in a machine that stands still, except by hand.
        let is_due = !is_paused && self.sheet.is_none() && inspector.is_due(x64, now);
        if changed || is_due {
            self.look();
        }
    }

    pub(super) fn inspected(&mut self, id: Uuid, finding: Finding) {
        let now = self.now;
        let Some(inspector) = self.inspector.as_mut().filter(|inspector| inspector.id == id) else { return };
        inspector.asked = None;
        match finding {
            Finding::Seen(spot, seen, took) => inspector.take(&spot, *seen, took, now),
            Finding::Planned { path, value, was, now, risk } => {
                let was = if was.is_empty() { String::new() } else { format!("It is {was}.\n") };
                let risk = if risk.is_empty() { String::new() } else { format!("\n\n{risk}") };
                self.sheet = Some(Sheet::Confirm {
                    title: format!("Change {}?", path.rsplit('/').next().unwrap_or_default()),
                    text: format!("{was}It would be {now}.{risk}"),
                    yes: "Change".into(),
                    action: does(Inspect::Do(Probe::Change { path, value })),
                });
            }
            Finding::Done(text) => {
                // Devices are read once for each time that somebody asks for it.
                if let Some(Page { spot: Spot::Place { touch, .. }, .. }) = inspector.pages.last_mut() {
                    *touch = false;
                }
                if !text.is_empty() {
                    self.say(&text);
                }
                self.look();
            }
            Finding::Failed(text) => {
                self.message("That did not work", &text);
                self.look();
            }
            Finding::Saved(file, notes) => {
                let notes = if notes.is_empty() { String::new() } else { format!("\n\n{notes}") };
                self.message("It is a file now", &format!("{}{notes}", super::left_in_shared(&file)));
            }
        }
        let next = self.inspector.as_mut().filter(|i| i.asked.is_none()).and_then(|i| i.next.pop_front());
        if let Some(next) = next {
            self.probe(next);
        }
    }

    /// Whatever was asked will not be answered.
    pub(super) fn forget_probes(&mut self) {
        if let Some(inspector) = &mut self.inspector {
            inspector.asked = None;
            inspector.next.clear();
        }
    }

    pub(super) fn act_inspect(&mut self, what: Inspect) {
        match what {
            Inspect::Open(id) => {
                let from_window = self.front.is_some();
                if self.inspector.as_ref().is_none_or(|inspector| inspector.id != id) {
                    self.inspector = Some(Inspector::new(id));
                }
                (self.sheet, self.front, self.typing, self.screen) = (None, None, false, Screen::Inspect);
                let Some(inspector) = &mut self.inspector else { return };
                inspector.from_window = from_window;
                if inspector.pages.is_empty() { self.visit(Spot::place(""), true) } else { self.settle_page() }
            }
            Inspect::See(spot) => {
                self.sheet = None;
                self.visit(spot, true);
            }
            Inspect::Turn(spot) => {
                self.sheet = None;
                self.visit(spot, false);
            }
            Inspect::Again => self.look(),
            Inspect::Unfold(name) => {
                if let Some(inspector) = &mut self.inspector {
                    inspector.unfolded = if inspector.unfolded == name { String::new() } else { name };
                }
            }
            Inspect::Pause(pause) => {
                if let Some(inspector) = &self.inspector {
                    let live = if pause { Live::Pause } else { Live::Resume };
                    self.commands.push(Command::Live(inspector.id, live));
                }
            }
            Inspect::More => self.offer_more(),
            Inspect::Processors => self.offer_processors(),
            Inspect::Address { of, at, text, target } => self.offer_address(&of, at, text, target),
            Inspect::Choose(name) => self.offer_values(&name),
            Inspect::Do(probe) => {
                self.sheet = None;
                // Whoever goes on wants to see where the processor is, not where they looked before.
                if let (Probe::Step(..) | Probe::Run(_), Some(Page { spot: Spot::Code { at, up, .. }, .. })) =
                    (&probe, self.inspector.as_mut().and_then(|i| i.pages.last_mut()))
                {
                    if at.is_some() {
                        self.list.by = 0.0;
                    }
                    (*at, *up) = (None, false);
                }
                if let Probe::Run(address) = probe {
                    self.say(&format!("Running until something comes to {address:#x}."));
                }
                self.probe(probe);
            }
        }
    }

    fn offer(&mut self, title: &str, options: Vec<Choice>) {
        self.options = Scroller::default();
        self.sheet = Some(Sheet::Choice { title: title.into(), options });
    }

    fn offer_more(&mut self) {
        let Some(inspector) = &self.inspector else { return };
        let id = inspector.id;
        let count = self.library.machine(id).map_or(1, |m| m.cpus);
        let option = |label: &str, detail: &str, action: Action| (label.to_owned(), detail.to_owned(), action);
        let mut options = vec![
            option("Look again", "", does(Inspect::Again)),
            option("Find", "Whatever has to do with a word.", asks(Typed::Find)),
            option("Go to", "An address, a register, a name, or the path of a place.", asks(Typed::Goto)),
        ];
        if count > 1 {
            options.push(option("Another processor", "", does(Inspect::Processors)));
        }
        options.extend([
            option("Firmware", "What it remembers, and its tables.", see(Spot::Firmware)),
            option("Remember this moment", "To see later what is different.", asks(Typed::Mark)),
            option(
                "Learn from its Linux",
                "Most kernels describe their structures. Memory is then shown with their names.",
                does(Inspect::Do(Probe::Learn)),
            ),
            option("Its window", "", Action::Start(id)),
        ]);
        self.offer("Inspector", options);
    }

    fn offer_processors(&mut self) {
        let Some(inspector) = &self.inspector else { return };
        let (spot, chosen) = (inspector.spot(), inspector.cpu());
        let count = self.library.machine(inspector.id).map_or(1, |m| m.cpus);
        let option = |cpu: u32| {
            let of = format!("cpu{cpu}");
            let spot = match &spot {
                Spot::Bytes { at, .. } => Spot::Bytes { of, at: at.clone() },
                Spot::Place { path, .. } if path.starts_with("cpu") => {
                    Spot::place(path.split_once('/').map_or(of.clone(), |(_, rest)| format!("{of}/{rest}")))
                }
                _ => Spot::Code { of, at: None, up: false },
            };
            let mark = if cpu == chosen { "\t" } else { "" };
            (format!("{mark}Processor {cpu}"), String::new(), does(Inspect::Turn(spot)))
        };
        self.offer("Which processor?", (0..count).map(option).collect());
    }

    fn offer_address(&mut self, of: &str, at: u64, text: String, target: Option<u64>) {
        let option = |label: String, detail: &str, action: Action| (label, detail.to_owned(), action);
        let whose = || of.to_owned();
        let is_code = matches!(self.inspector.as_ref().map(|i| i.spot()), Some(Spot::Code { .. }));
        let here = Some(format!("{at:#x}"));
        let mut options = Vec::new();
        if let Some(target) = target {
            let there = format!("{target:#x}");
            let spot = match is_code {
                true => Spot::Code { of: whose(), at: Some(there), up: false },
                false => Spot::Bytes { of: whose(), at: there },
            };
            options.push(option(format!("Follow {target:#x}"), "The address that is in it.", see(spot)));
        }
        options.push(option("What is this?".into(), "Its parts, and changing them.", see(Spot::at(of, at))));
        if is_code {
            let bytes = Spot::Bytes { of: whose(), at: format!("{at:#x}") };
            options.push(option("As bytes".into(), "", see(bytes)));
            if of.starts_with("cpu") {
                let run = does(Inspect::Do(Probe::Run(at)));
                options.push(option("Run to here".into(), "It stops when a processor comes here.", run));
            }
        } else {
            let spot = Spot::Code { of: whose(), at: here, up: false };
            options.push(option("As instructions".into(), "", see(spot)));
        }
        let save = does(Inspect::Do(Probe::Save { of: whose(), at }));
        options.push(option("Save it as a file".into(), "The whole program, if this is part of one.", save));
        let copy = Action::Space(super::Act::CopyText(format!("{at:#x}  {text}")));
        options.push(option("Copy".into(), "", copy));
        self.offer(&text, options);
    }

    fn offer_values(&mut self, name: &str) {
        let Some(Seen::Place(place)) = self.page() else { return };
        let Some(row) = place.rows.iter().find(|row| row.name == name).cloned() else { return };
        let path = if place.path.is_empty() { row.name.clone() } else { format!("{}/{}", place.path, row.name) };
        let ask = asks(Typed::Value(path.clone(), row.value.clone()));
        if row.choices.is_empty() {
            return self.act(ask);
        }
        let option = |choice: &String| {
            let mark = if *choice == row.value || *choice == row.meaning { "\t" } else { "" };
            let plan = Probe::Plan { path: path.clone(), value: choice.clone() };
            (format!("{mark}{choice}"), String::new(), does(Inspect::Do(plan)))
        };
        let mut options: Vec<Choice> = row.choices.iter().map(option).collect();
        options.push(("Another value".into(), "A number, or a sum of names and numbers.".into(), ask));
        self.offer(name, options);
    }

    fn page(&self) -> Option<&Seen> {
        self.inspector.as_ref()?.pages.last()?.seen.as_ref()?.as_ref().ok()
    }

    /// What the question for a text says.
    pub(super) fn ask_inspect(&self, what: &Typed) -> (String, String, String) {
        let (title, hint, value) = match what {
            Typed::Find => ("Find", "Part of the name of a place, a symbol, a structure or a program.", ""),
            Typed::Goto => {
                ("Go to", "0xffff800081000000, sp, pc+16, a name that was learned, or a path such as cpu0/pages.", "")
            }
            Typed::Only => ("Show only", "Lines that have this in them.", ""),
            Typed::Mark => {
                let hint = "Its control registers, page tables, memory map and devices. General registers always change,                      so they are left out.";
                ("Name of this moment", hint, "Before")
            }
            Typed::Value(path, was) => {
                let hint = "A number, a name, or a sum of them. You see what it means before anything changes.";
                return (format!("New value of {path}"), hint.into(), was.clone());
            }
        };
        (title.into(), hint.into(), value.into())
    }

    pub(super) fn answer_inspect(&mut self, what: Typed, text: &str) -> Result<(), String> {
        let Some(inspector) = &mut self.inspector else { return Ok(()) };
        if text.is_empty() && what != Typed::Only {
            return Err("Enter something.".into());
        }
        let text = text.to_owned();
        match what {
            Typed::Find => self.visit(Spot::Found(text), true),
            Typed::Goto => {
                let spot = destination(&text, &inspector.spot());
                self.visit(spot, true);
            }
            Typed::Only => (inspector.only, self.list.by) = (text, 0.0),
            Typed::Mark => self.probe(Probe::Mark(text)),
            Typed::Value(path, _) => self.probe(Probe::Plan { path, value: text }),
        }
        Ok(())
    }

    pub(super) fn paint_inspector(&mut self, p: &mut Painter, area: Rect) {
        let Some(inspector) = &self.inspector else { return };
        let Some(page) = inspector.pages.last() else { return };
        let name = self.library.machine(inspector.id).map_or("Inspector".to_owned(), |m| m.name.clone());
        let is_paused = inspector.was_paused;
        let pause = match is_paused {
            true => ("Continue", Look::Primary, does(Inspect::Pause(false))),
            false => ("Pause", Look::Plain, does(Inspect::Pause(true))),
        };
        let place = p.header(area, &name, true, vec![("More", Look::Plain, does(Inspect::More)), pause]);
        let of = format!("cpu{}", inspector.cpu());
        let tabs = [
            ("Machine", Spot::place("")),
            ("Programs", Spot::place("programs")),
            ("Code", Spot::Code { of: of.clone(), at: None, up: false }),
            ("Memory", Spot::Bytes { of, at: "sp".into() }),
            ("Devices", Spot::place("pci")),
            ("Changes", Spot::Changes),
        ];
        let current = match &page.spot {
            Spot::Place { path, .. } if path.starts_with("programs") => 1,
            Spot::Code { .. } => 2,
            Spot::Bytes { .. } => 3,
            Spot::Place { path, .. } if path.starts_with("pci") => 4,
            Spot::Changes | Spot::Since(_) => 5,
            _ => 0,
        };
        let strip = Rect::new(place.x, place.y, place.w, p.u(44.0));
        p.c.fill(strip, PANEL);
        let inner = strip.inset(p.u(3.0));
        // Longer words get more of the line, so that the letters of all of them have one size.
        let size = p.u(12.5);
        let words = tabs.each_ref().map(|(label, _)| p.c.fonts.width(label, size));
        let room = (inner.w - words.iter().sum::<i32>()).max(0);
        let mut left = 0;
        for (i, (label, spot)) in tabs.into_iter().enumerate() {
            let look = if i == current { Look::On } else { Look::Flat };
            let ends = words[..=i].iter().sum::<i32>() + room * (i as i32 + 1) / words.len() as i32;
            let tab = Rect::new(inner.x + left, inner.y, ends.min(inner.w) - left, inner.h);
            left = tab.right() - inner.x;
            p.button(tab.inset(p.u(1.5)), label, look, see(spot));
        }
        // A line that moves says that an answer is on its way.
        let line = Rect::new(strip.x, strip.bottom(), strip.w, p.u(2.0));
        p.c.fill(line, LINE);
        if let Some(since) = inspector.asked
            && self.now.saturating_sub(since) > Duration::from_millis(350)
        {
            let part = (self.now.as_millis() / 8 % 125) as i32;
            p.c.fill(Rect::new(line.x + line.w * part / 100 - line.w / 4, line.y, line.w / 4, line.h).both(line), MINT);
        }
        let place = Rect::new(place.x, line.bottom(), place.w, place.bottom() - line.bottom());
        let around = Around { inspector, now: self.now, spot: &page.spot, paused: is_paused };
        match &page.seen {
            None => {
                let middle = Rect::new(place.x, place.y + place.h / 3, place.w, p.u(40.0));
                p.c.text("Looking", middle, p.u(15.0), DIM, Align::Center);
                let waits = inspector.asked.map_or(Duration::ZERO, |since| self.now.saturating_sub(since));
                if waits > Duration::from_secs(2) {
                    let why = "The first time, the kernel in its memory has to be found.";
                    let below = Rect::new(place.x, middle.bottom(), place.w, p.u(30.0));
                    p.c.text(why, below, p.u(12.5), DIM, Align::Center);
                }
            }
            Some(seen) => Self::scrolled(p, &mut self.list, place, |p, at| around.paint(p, at, seen) - at.y),
        }
    }
}

/// What the pages need besides what was seen.
struct Around<'a> {
    inspector: &'a Inspector,
    now: Duration,
    spot: &'a Spot,
    paused: bool,
}

/// How wide a letter of code is for its size.
fn mono(size: i32) -> i32 {
    (size as f32 * 0.6).round().max(1.0) as i32
}

/// A line of code or bytes, whose letters are all as wide as each other.
fn write(p: &mut Painter, text: &str, r: Rect, size: i32, color: u32) {
    let wide = mono(size);
    let before = p.c.clip(r.both(p.within));
    for (i, sign) in text.chars().enumerate().take((r.w / wide + 1) as usize) {
        if sign != ' ' {
            p.c.cell(sign, Rect::new(r.x + i as i32 * wide, r.y, wide, r.h), size, color);
        }
    }
    p.c.clip(before);
}

impl Around<'_> {
    fn glows(&self, name: &str) -> bool {
        self.inspector.lit.get(name).is_some_and(|since| self.now.saturating_sub(*since) < GLOW)
    }

    /// Draws a page, and says where it ends.
    fn paint(&self, p: &mut Painter, at: Rect, seen: &Result<Seen, String>) -> i32 {
        let pad = p.u(16.0);
        let end = match seen {
            Err(why) => {
                let y = at.y + p.u(12.0);
                let y = y + p.note(Rect::new(at.x + pad, y, at.w - 2 * pad, 0), why, AMBER) + p.u(12.0);
                let again = Rect::new(at.x + pad, y, p.u(140.0), p.u(44.0));
                p.button(again, "Look again", Look::Plain, does(Inspect::Again));
                again.bottom()
            }
            Ok(Seen::Place(place)) => self.place(p, at, place),
            Ok(Seen::Found(all)) => {
                let words = match all.len() {
                    0 => "Nothing has that in its name.".to_owned(),
                    1 => "One thing has that in its name.".into(),
                    n => format!("{n} things have that in their names."),
                };
                let mut y = self.words(p, at, at.y + p.u(12.0), &words, DIM);
                for entry in all {
                    y = self.entry(p, at, y, &entry.path, &entry.about, see(Spot::place(&entry.path)), &entry.path);
                }
                y
            }
            Ok(Seen::Code(code)) => self.code(p, at, code),
            Ok(Seen::Bytes(bytes)) => self.bytes(p, at, bytes),
            Ok(Seen::Changes(made, marks)) => self.changes(p, at, made, marks),
            Ok(Seen::Since(all)) => {
                let words = match all.len() {
                    0 => "Nothing is different.".to_owned(),
                    1 => "One value is different.".into(),
                    n => format!("{n} values are different."),
                };
                let mut y = self.words(p, at, at.y + p.u(12.0), &words, DIM);
                for one in all {
                    let side = |value: &Option<String>| value.clone().unwrap_or("not there".into());
                    let text = format!("{} → {}", side(&one.was), side(&one.now));
                    y = self.entry(p, at, y, &one.path, &text, see(Spot::place(&one.path)), "");
                }
                y
            }
        };
        end + p.u(24.0)
    }

    /// A text over the whole width. Says where it ends.
    fn words(&self, p: &mut Painter, at: Rect, y: i32, text: &str, color: u32) -> i32 {
        let pad = p.u(16.0);
        let r = Rect::new(at.x + pad, y, at.w - 2 * pad, i32::MAX / 4);
        y + p.c.paragraph(text, r, p.u(13.0), color) + p.u(8.0)
    }

    /// Something that leads on, with what is known about it.
    #[allow(clippy::too_many_arguments)]
    fn entry(&self, p: &mut Painter, at: Rect, y: i32, name: &str, about: &str, action: Action, lit: &str) -> i32 {
        let pad = p.u(16.0);
        let r = Rect::new(at.x, y, at.w, p.u(if about.is_empty() { 46.0 } else { 56.0 }));
        if r.both(p.within).h > 0 {
            if p.is_pressed(r) {
                p.c.fill(r.both(p.within), RAISED);
            }
            p.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
            let arrow = p.u(18.0);
            p.c.text("›", Rect::new(r.right() - pad - arrow, r.y, arrow, r.h), p.u(20.0), DIM, Align::Right);
            let mut line = Rect::new(r.x + pad, r.y + p.u(7.0), r.w - 2 * pad - arrow, p.u(23.0));
            if about.is_empty() {
                line = Rect::new(line.x, r.y, line.w, r.h);
            }
            p.c.text(name, line, p.u(15.0), TEXT, Align::Left);
            let below = Rect::new(line.x, line.bottom(), line.w, p.u(19.0));
            if !about.is_empty() {
                p.c.text(about, below, p.u(12.5), if self.glows(lit) { AMBER } else { DIM }, Align::Left);
            }
            p.hit(r, action);
        }
        r.bottom()
    }

    /// The path of a place, whose parts lead back to where they begin.
    fn crumbs(&self, p: &mut Painter, at: Rect, path: &str) -> i32 {
        let size = p.u(13.0);
        let mut parts = vec![("Machine".to_owned(), String::new())];
        let mut so_far = String::new();
        for part in path.split('/').filter(|part| !part.is_empty()) {
            so_far = if so_far.is_empty() { part.to_owned() } else { format!("{so_far}/{part}") };
            parts.push((part.to_owned(), so_far.clone()));
        }
        // `at` alone is no place.
        parts.retain(|(name, path)| name != "at" && path != PHYSICAL);
        let between = p.u(16.0);
        let room = at.w - p.u(24.0);
        let wide = |p: &Painter, parts: &[(String, String)]| -> i32 {
            parts.iter().map(|(name, _)| p.c.fonts.width(name, size) + between).sum()
        };
        while parts.len() > 2 && wide(p, &parts) > room {
            parts.remove(1);
        }
        let mut x = at.x + p.u(8.0);
        for (i, (name, to)) in parts.iter().enumerate() {
            let is_last = i + 1 == parts.len();
            let r = Rect::new(x, at.y + p.u(4.0), (p.c.fonts.width(name, size) + between).min(room), p.u(34.0));
            if !is_last && p.is_pressed(r) {
                p.c.round(r, p.u(8.0), RAISED);
            }
            p.c.text(name, r.inset(p.u(2.0)), size, if is_last { TEXT } else { MINT }, Align::Center);
            if !is_last {
                p.hit(r, see(Spot::place(to)));
            }
            x = r.right();
        }
        at.y + p.u(42.0)
    }

    fn place(&self, p: &mut Painter, at: Rect, place: &Place) -> i32 {
        let pad = p.u(16.0);
        let mut y = if place.path.is_empty() { at.y + p.u(12.0) } else { self.crumbs(p, at, &place.path) };
        let inner = Rect::new(at.x + pad, y, at.w - 2 * pad, 0);
        if !place.title.is_empty() {
            p.c.text(&place.title, Rect::new(inner.x, y, inner.w, p.u(28.0)), p.u(18.0), TEXT, Align::Left);
            y += p.u(30.0);
        }
        if !place.about.is_empty() {
            y = self.words(p, at, y, &place.about, DIM);
        }
        if let Some((raw, width)) = place.raw {
            let text = format!("0x{raw:0digits$x}", digits = (width as usize).div_ceil(4));
            let r = Rect::new(inner.x, y, inner.w, p.u(36.0));
            let size = p.u(14.0).min(inner.w * 5 / 3 / text.len().max(1) as i32);
            write(p, &text, r, size, MINT);
            p.hit(r, Action::Space(super::Act::CopyText(text)));
            y = r.bottom() + p.u(4.0);
        }
        for note in &place.notes {
            y += p.note(Rect::new(inner.x, y, inner.w, 0), note, DIM) + p.u(8.0);
        }
        y = self.ways(p, at, y, place);
        let only = self.inspector.only.to_lowercase();
        if place.rows.len() + place.inside.len() > LONG || !only.is_empty() {
            let r = Rect::new(at.x, y, at.w, p.u(46.0));
            let value = if only.is_empty() { "Everything" } else { &self.inspector.only };
            p.row(r, "Show only", value, Some(asks(Typed::Only)));
            y = r.bottom();
        }
        let has = |texts: &[&str]| only.is_empty() || texts.iter().any(|text| text.to_lowercase().contains(&only));
        for row in place.rows.iter().filter(|row| has(&[&row.name, &row.value, &row.meaning])) {
            y = self.row(p, at, y, row);
        }
        for entry in place.inside.iter().filter(|entry| has(&[&entry.name, &entry.about])) {
            let action = see(Spot::place(&entry.path));
            // People know programs by their names, and nobody knows their numbers.
            let (name, about) = match entry.about.split_once(", ") {
                Some((name, rest)) if place.path == "programs" => (name, format!("{}, {rest}", entry.name)),
                None if place.path == "programs" => (&entry.about[..], entry.name.clone()),
                _ => (&entry.name[..], entry.about.clone()),
            };
            y = self.entry(p, at, y, name, &about, action, &entry.path);
        }
        y
    }

    /// Other ways to look at the same place.
    fn ways(&self, p: &mut Painter, at: Rect, y: i32, place: &Place) -> i32 {
        let mut ways = Vec::new();
        if let Some((of, address)) = address_of(&place.path) {
            let at = format!("{address:#x}");
            ways.push(("Bytes", see(Spot::Bytes { of: of.clone(), at: at.clone() })));
            ways.push(("Instructions", see(Spot::Code { of, at: Some(at), up: false })));
        }
        // Whoever reads a register of a device may change it.
        if place.rows.iter().any(|row| row.value == "not read") {
            let spot = Spot::Place { path: place.path.clone(), touch: true };
            ways.push(("Read the device", does(Inspect::Turn(spot))));
        }
        if ways.is_empty() {
            return y;
        }
        let bar = Rect::new(at.x + p.u(12.0), y, at.w - p.u(24.0), p.u(46.0));
        let count = ways.len() as i32;
        for (i, (label, action)) in ways.into_iter().enumerate() {
            p.button(bar.column(i as i32, count).inset(p.u(4.0)), label, Look::Plain, action);
        }
        bar.bottom() + p.u(4.0)
    }

    /// A value with its meaning. All about it is below when it is unfolded.
    fn row(&self, p: &mut Painter, at: Rect, y: i32, row: &Row) -> i32 {
        let pad = p.u(16.0);
        let is_open = self.inspector.unfolded == row.name;
        // Nothing more is known about some, which only lead on.
        let says_more = row.can_change || !row.about.is_empty() || !row.risk.is_empty() || !row.fixed.is_empty();
        let meaning = if row.meaning == row.value { "" } else { &row.meaning };
        let r = Rect::new(at.x, y, at.w, p.u(if meaning.is_empty() { 44.0 } else { 60.0 }));
        let action = match &row.link {
            Some(link) if !says_more => see(Spot::place(link)),
            _ => does(Inspect::Unfold(row.name.clone())),
        };
        if r.both(p.within).h > 0 {
            if p.is_pressed(r) || is_open {
                p.c.fill(r.both(p.within), if is_open { PANEL } else { RAISED });
            }
            if !is_open {
                p.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
            }
            let line = if meaning.is_empty() { r } else { Rect::new(r.x, r.y + p.u(6.0), r.w, p.u(26.0)) };
            let wide = r.w - 2 * pad;
            let (size, gap) = (p.u(14.5), p.u(10.0));
            let (name, value) = (p.c.fonts.width(&row.name, size) + 1, p.c.fonts.width(&row.value, size) + 1);
            // Whichever is short leaves its room to the other.
            let name = if name + gap + value <= wide { name } else { name.min((wide - gap - value).max(wide * 2 / 5)) };
            p.c.text(&row.name, Rect::new(r.x + pad, line.y, name, line.h), size, TEXT, Align::Left);
            let rest = Rect::new(r.x + pad + name + gap, line.y, wide - name - gap, line.h);
            let color = if self.glows(&row.name) {
                AMBER
            } else if row.can_change || row.link.is_some() {
                MINT
            } else {
                DIM
            };
            p.c.text(&row.value, rest, size, color, Align::Right);
            if !meaning.is_empty() {
                let below = Rect::new(r.x + pad, line.bottom(), wide, p.u(20.0));
                p.c.text(meaning, below, p.u(12.5), DIM, Align::Left);
            }
            p.hit(r, action);
        }
        if is_open { self.unfolded(p, at, r.bottom(), row) } else { r.bottom() }
    }

    fn unfolded(&self, p: &mut Painter, at: Rect, y: i32, row: &Row) -> i32 {
        let pad = p.u(16.0);
        let size = p.u(13.0);
        let room = at.w - 2 * pad;
        let fixed = if row.fixed.is_empty() { String::new() } else { format!("It cannot be changed. {}", row.fixed) };
        let texts = [
            (whole(row), TEXT),
            (row.about.clone(), DIM),
            (bits_of(row), DIM),
            (if row.can_change { row.risk.clone() } else { String::new() }, AMBER),
            (fixed, DIM),
        ];
        let texts: Vec<_> = texts.into_iter().filter(|(text, _)| !text.is_empty()).collect();
        let high = |text: &str| p.c.fonts.wrap(text, size, room).len() as i32 * (size * 3 / 2) + p.u(6.0);
        let words: i32 = texts.iter().map(|(text, _)| high(text)).sum();
        let panel = Rect::new(at.x, y, at.w, words + p.u(60.0));
        p.c.fill(panel.both(p.within), PANEL);
        let mut line = Rect::new(at.x + pad, y, room, i32::MAX / 4);
        for (text, color) in &texts {
            line.y += p.c.paragraph(text, line, size, *color) + p.u(6.0);
        }
        let mut buttons = Vec::new();
        if let Some(link) = &row.link {
            buttons.push(("Open", Look::Primary, see(Spot::place(link))));
        }
        if row.can_change {
            buttons.push(("Change", Look::Plain, does(Inspect::Choose(row.name.clone()))));
        }
        buttons.push(("Copy", Look::Plain, Action::Space(super::Act::CopyText(whole(row)))));
        let bar = Rect::new(at.x + p.u(12.0), panel.bottom() - p.u(54.0), at.w - p.u(24.0), p.u(46.0));
        for (i, (label, look, action)) in buttons.into_iter().enumerate() {
            p.button(bar.column(i as i32, 3).inset(p.u(4.0)), label, look, action);
        }
        panel.bottom()
    }

    /// A button over the whole width that leads further in one direction.
    fn further(&self, p: &mut Painter, at: Rect, y: i32, label: &str, spot: Spot) -> i32 {
        let r = Rect::new(at.x + p.u(16.0), y + p.u(4.0), at.w - p.u(32.0), p.u(40.0));
        p.button(r, label, Look::Flat, does(Inspect::Turn(spot)));
        r.bottom() + p.u(4.0)
    }

    fn code(&self, p: &mut Painter, at: Rect, code: &inspect::Code) -> i32 {
        let pad = p.u(16.0);
        let Spot::Code { of, .. } = self.spot else { return at.y };
        let mut y = at.y + p.u(6.0);
        let cpu = self.inspector.cpu();
        if of.starts_with("cpu") {
            let bar = Rect::new(at.x + p.u(12.0), y, at.w - p.u(24.0), p.u(46.0));
            let step = |count| does(Inspect::Do(Probe::Step(cpu, count)));
            let look = if self.paused { Look::Primary } else { Look::Plain };
            let now = does(Inspect::Turn(Spot::Code { of: of.clone(), at: None, up: false }));
            let buttons =
                [("Step", look, step(1)), ("10 steps", Look::Plain, step(10)), ("Where it is", Look::Plain, now)];
            for (i, (label, look, action)) in buttons.into_iter().enumerate() {
                p.button(bar.column(i as i32, 3).inset(p.u(4.0)), label, look, action);
            }
            y = bar.bottom();
        }
        let who = match of.strip_prefix("cpu") {
            Some(number) => format!("Processor {number}"),
            None => of.clone(),
        };
        let place = if code.place.is_empty() { format!("{:#x}", code.at) } else { code.place.clone() };
        y = self.words(p, at, y + p.u(6.0), &format!("{who} at {place}"), TEXT);
        if code.now.is_some() {
            let value = match self.inspector.moved.len() {
                0 => String::new(),
                1 => "1 changed".into(),
                n => format!("{n} changed"),
            };
            let r = Rect::new(at.x, y, at.w, p.u(44.0));
            p.row(r, "Registers", &value, Some(see(Spot::place(format!("cpu{cpu}/registers")))));
            y = r.bottom();
            for (name, value) in self.inspector.moved.iter().take(6) {
                let r = Rect::new(at.x + pad, y, at.w - 2 * pad, p.u(24.0));
                write(p, &format!("{:<7}{value:#x}", plain(name)), r, p.u(13.0), AMBER);
                y = r.bottom();
            }
        }
        let first = code.lines.first().map_or(code.at, |line| line.address);
        let turn = |address: u64, up| Spot::Code { of: of.clone(), at: Some(format!("{address:#x}")), up };
        y = self.further(p, at, y, "Earlier", turn(first, true));
        for line in &code.lines {
            y = self.line(p, at, y, line, code, of);
        }
        let last = code.lines.last().map_or(code.at, |line| line.address);
        self.further(p, at, y, "Later", turn(last, false))
    }

    fn line(&self, p: &mut Painter, at: Rect, y: i32, line: &Line, code: &inspect::Code, of: &str) -> i32 {
        let pad = p.u(16.0);
        let size = p.u(12.5);
        let mut y = y;
        if !line.label.is_empty() {
            let r = Rect::new(at.x + pad, y + p.u(4.0), at.w - 2 * pad, p.u(24.0));
            p.c.text(&line.label, r, p.u(13.5), MINT, Align::Left);
            y = r.bottom();
        }
        let r = Rect::new(at.x, y, at.w, p.u(if line.name.is_empty() { 30.0 } else { 44.0 }));
        if r.both(p.within).h <= 0 {
            return r.bottom();
        }
        let is_now = code.now == Some(line.address);
        if p.is_pressed(r) || is_now || line.address == code.at {
            p.c.fill(r.both(p.within), if p.is_pressed(r) || is_now { RAISED } else { PANEL });
        }
        if is_now {
            p.c.fill(Rect::new(r.x, r.y, p.u(4.0), r.h).both(p.within), MINT);
        }
        let row = Rect::new(r.x + pad, r.y, r.w - 2 * pad, p.u(30.0));
        // The end of an address tells lines apart. All of it is above, and where one touches.
        write(p, &format!("{:06x}", line.address & 0xFF_FFFF), row, size, DIM);
        let text = Rect::new(row.x + 7 * mono(size), row.y, row.w - 7 * mono(size), row.h);
        write(p, &line.text, text, size, TEXT);
        if !line.name.is_empty() {
            let name = Rect::new(text.x, row.bottom() - p.u(6.0), text.w, p.u(18.0));
            p.c.text(&line.name, name, p.u(12.0), MINT, Align::Left);
        }
        let (of, text) = (of.to_owned(), line.text.clone());
        p.hit(r, does(Inspect::Address { of, at: line.address, text, target: line.target }));
        r.bottom()
    }

    fn bytes(&self, p: &mut Painter, at: Rect, seen: &inspect::Bytes) -> i32 {
        let pad = p.u(16.0);
        let Spot::Bytes { of, .. } = self.spot else { return at.y };
        let who = match (of.strip_prefix("cpu"), of == PHYSICAL) {
            (Some(number), _) => format!("As processor {number} sees it"),
            (_, true) => "Memory of the machine".into(),
            _ => format!("As {of} sees it"),
        };
        let mut y = self.words(p, at, at.y + p.u(12.0), &format!("{:#x}\n{who}", seen.start), TEXT);
        if of != PHYSICAL {
            let r = Rect::new(at.x, y, at.w, p.u(56.0));
            let there = Spot::Bytes { of: PHYSICAL.into(), at: format!("{:#x}", seen.physical) };
            p.row(r, &seen.name, &format!("{:#x}", seen.physical), Some(see(there)));
            y = r.bottom();
        }
        if seen.is_device {
            let text = "This is a device. Reading its registers can change it, so that is left to you.";
            y = self.words(p, at, y + p.u(8.0), text, AMBER);
            let r = Rect::new(at.x, y, at.w, p.u(52.0));
            p.row(r, "Its registers", "Look", Some(see(Spot::at(PHYSICAL, seen.physical))));
            return r.bottom();
        }
        let turn = |address: u64| Spot::Bytes { of: of.clone(), at: format!("{address:#x}") };
        y = self.further(p, at, y, "Earlier", turn(seen.start.saturating_sub(inspect::BYTES as u64)));
        // An address, the bytes, and what they are as letters.
        let room = at.w - 2 * pad;
        let count = if room >= 72 * p.u(8.0) { 16 } else { 8 };
        let cells = 8 + 4 * count as i32;
        let wide = (room / cells).min(p.u(10.0)).max(1);
        let size = (wide as f32 / 0.6) as i32;
        let high = p.u(27.0);
        for (row, bytes) in seen.bytes.chunks(count).enumerate() {
            let r = Rect::new(at.x + pad, y + row as i32 * high, room, high);
            if r.both(p.within).h <= 0 {
                continue;
            }
            let start = seen.start + (row * count) as u64;
            for (i, sign) in format!("{:06x}", start & 0xFF_FFFF).chars().enumerate() {
                p.c.cell(sign, Rect::new(r.x + i as i32 * wide, r.y, wide, high), size, DIM);
            }
            for (i, byte) in bytes.iter().enumerate() {
                let address = start + i as u64;
                let cell = Rect::new(r.x + (7 + 3 * i as i32) * wide, r.y, 2 * wide, high);
                let whole = Rect::new(cell.x - wide / 2, r.y, 3 * wide, high);
                let is_lit = self.glows(&format!("{address:x}"));
                if p.is_pressed(whole) || is_lit {
                    p.c.fill(whole.both(p.within), RAISED);
                }
                let color = if is_lit {
                    AMBER
                } else if *byte == 0 {
                    LINE
                } else {
                    TEXT
                };
                for (j, sign) in format!("{byte:02x}").chars().enumerate() {
                    p.c.cell(sign, Rect::new(cell.x + j as i32 * wide, r.y, wide, high), size, color);
                }
                let letter = if byte.is_ascii_graphic() || *byte == b' ' { *byte as char } else { '·' };
                let column = 7 + 3 * count as i32 + i as i32;
                let color = if letter == '·' { LINE } else { DIM };
                p.c.cell(letter, Rect::new(r.x + column * wide, r.y, wide, high), size, color);
                let (of, text) = (of.clone(), format!("{byte:#04x} at {address:#x}"));
                p.hit(whole, does(Inspect::Address { of, at: address, text, target: pointer(seen, address) }));
            }
        }
        y += seen.bytes.len().div_ceil(count) as i32 * high;
        if seen.bytes.len() < inspect::BYTES {
            y = self.words(p, at, y + p.u(8.0), "Something else follows, or nothing at all.", DIM);
        }
        self.further(p, at, y, "Later", turn(seen.start + inspect::BYTES as u64))
    }

    fn changes(&self, p: &mut Painter, at: Rect, made: &[inspect::Made], marks: &[String]) -> i32 {
        let pad = p.u(16.0);
        let mut y = at.y + p.u(4.0);
        let r = Rect::new(at.x, y, at.w, p.u(52.0));
        p.row(r, "Remember this moment", "", Some(asks(Typed::Mark)));
        y = r.bottom();
        for mark in marks {
            let r = Rect::new(at.x, y, at.w, p.u(52.0));
            p.row(r, &format!("Since '{mark}'"), "What is different", Some(see(Spot::Since(mark.clone()))));
            y = r.bottom();
        }
        let words = match made.len() {
            0 => {
                "Nobody has changed anything by hand since it was powered on. What you or an agent change here is \
                  listed, and can mostly be taken back."
            }
            _ => "Changed by hand since it was powered on:",
        };
        y = self.words(p, at, y + p.u(12.0), words, DIM);
        for change in made {
            let r = Rect::new(at.x, y, at.w, p.u(82.0));
            let button = Rect::new(r.right() - pad - p.u(76.0), r.y + p.u(20.0), p.u(76.0), p.u(42.0));
            if r.both(p.within).h > 0 {
                p.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
                let wide = button.x - r.x - pad - p.u(8.0);
                let mut line = Rect::new(r.x + pad, r.y + p.u(8.0), wide, p.u(24.0));
                p.c.text(&change.path, line, p.u(14.5), TEXT, Align::Left);
                line.y = line.bottom();
                line.h = p.u(21.0);
                p.c.text(&format!("{} → {}", change.was, change.now), line, p.u(12.5), MINT, Align::Left);
                line.y = line.bottom();
                let why = if change.why.is_empty() { String::new() } else { format!(": {}", change.why) };
                p.c.text(&format!("{}, {}{why}", change.who, ago(change.when)), line, p.u(12.5), DIM, Align::Left);
                p.hit(r, see(Spot::place(&change.path)));
                if change.can_undo {
                    p.button(button, "Undo", Look::Plain, does(Inspect::Do(Probe::Undo(change.id))));
                } else if change.undone_by.is_some() {
                    p.c.text("Undone", button, p.u(12.5), DIM, Align::Center);
                }
            }
            y = r.bottom();
        }
        y
    }
}

/// The address in the eight bytes that `address` is in, if they look like one.
fn pointer(seen: &inspect::Bytes, address: u64) -> Option<u64> {
    let at = (address & !7).checked_sub(seen.start)? as usize;
    let value = u64::from_le_bytes(seen.bytes.get(at..at + 8)?.try_into().ok()?);
    let top = value >> 47;
    (value >= 0x1000 && (top == 0 || top == 0x1_FFFF)).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::super::{
        Pick, Report,
        tests::{MS, Phone, save},
    };
    use super::*;
    use crate::{
        inspect::{Bytes, Code, Made},
        model::ALPINE,
    };
    use emupilot_core::hardware::atlas::{Difference, Entry};
    use std::time::SystemTime;

    fn entry(path: &str, about: &str) -> Entry {
        let name = path.rsplit('/').next().unwrap().to_owned();
        Entry { path: path.into(), name, about: about.into() }
    }

    fn row(name: &str, value: &str, meaning: &str) -> Row {
        Row { name: name.into(), value: value.into(), meaning: meaning.into(), ..Row::default() }
    }

    fn root() -> Seen {
        Seen::Place(Place {
            title: "The machine".into(),
            about: "Everything in it has a place with a name. Touch one to look inside.".into(),
            inside: vec![
                entry("cpu0", "in vfs_read+0x10"),
                entry("cpu1", "waits"),
                entry("programs", "what runs in the guest, each with its own memory"),
                entry("memory", "125 regions with 1024 MB of memory"),
                entry("pci", "8 devices"),
                entry("symbols", "none were taught"),
            ],
            ..Place::default()
        })
    }

    fn control(value: &str) -> Seen {
        Seen::Place(Place {
            path: "cpu0/cr0".into(),
            title: "Control register 0".into(),
            about: "How the processor works: protection, paging and caches.".into(),
            raw: Some((0x8005_0033, 64)),
            rows: vec![
                Row {
                    about: "Whether the kernel, too, may not write to memory that is read-only.".into(),
                    risk: "Without it, a fault in the kernel can damage what is shared.".into(),
                    can_change: true,
                    choices: vec!["off".into(), "on".into()],
                    bits: vec![(16, 1)],
                    ..row("write_protect", value, "")
                },
                Row { link: Some("physical/0x1000".into()), ..row("table", "0x1000", "the page table") },
                Row { fixed: "Only the hardware sets it.".into(), ..row("numeric_error", "on", "") },
            ],
            notes: vec!["What is changed here is written into the list of changes.".into()],
            ..Place::default()
        })
    }

    fn code(now: u64, x2: u64) -> Seen {
        let start = 0xffff_8000_8100_0000;
        let line = |i: u64, text: &str| Line { address: start + i * 4, text: text.into(), ..Line::default() };
        let mut lines = vec![
            Line { label: "vfs_read".into(), ..line(0, "paciasp") },
            line(1, "stp x29, x30, [sp, #-0x60]!"),
            line(2, "mrs x4, sp_el0"),
            line(3, "ldr x2, [x19, #0x10]"),
            Line { target: Some(start + 0x400), name: "rw_verify_area".into(), ..line(4, "bl 0xffff800081000400") },
            line(5, "cbz x0, 0xffff800081000024"),
        ];
        lines.extend((6..40).map(|i| line(i, "nop")));
        Seen::Code(Code {
            lines,
            at: start + now * 4,
            place: format!("vfs_read+{:#x}", now * 4),
            now: Some(start + now * 4),
            registers: vec![("X02".into(), x2), ("X03".into(), 5), ("PC".into(), start + now * 4)],
        })
    }

    fn bytes(first: u8) -> Seen {
        let mut all = vec![0; 512];
        all[..8].copy_from_slice(&0xffff_8000_8100_0010_u64.to_le_bytes());
        all[16..29].copy_from_slice(b"Linux version");
        all[40] = first;
        Seen::Bytes(Bytes {
            start: 0xffff_8000_8000_0000,
            bytes: all,
            physical: 0x4020_0000,
            name: "mach-virt.ram".into(),
            is_device: false,
        })
    }

    /// Lets time go by.
    fn wait(phone: &mut Phone, ms: u64) {
        phone.time += ms;
        phone.app.tick(MS(phone.time));
        phone.draw();
    }

    /// What the app has just asked the machine for.
    fn asked(phone: &mut Phone) -> Vec<Probe> {
        let of = |command| if let Command::Inspect(_, probe) = command { Some(probe) } else { None };
        phone.app.take_commands().into_iter().filter_map(of).collect()
    }

    fn find(phone: &mut Phone, finding: Finding) {
        phone.app.report(Report::Inspected(ALPINE, Box::new(finding)));
        phone.draw();
    }

    /// Answers the question for a page, which has to be there.
    fn shows(phone: &mut Phone, spot: Spot, seen: Seen) {
        assert_eq!(asked(phone), [Probe::See(spot.clone())]);
        find(phone, Finding::Seen(spot, Box::new(Ok(seen)), MS(20)));
    }

    /// A phone with the Inspector for a machine that runs.
    fn open() -> Phone {
        let mut phone = Phone::new();
        phone.runs(ALPINE);
        phone.app.act(Action::Start(ALPINE));
        phone.draw();
        phone.tap(Action::Pick(Pick::Power));
        phone.tap(does(Inspect::Open(ALPINE)));
        shows(&mut phone, Spot::place(""), root());
        phone
    }

    #[test]
    fn pages_lead_to_each_other_and_back() {
        let mut phone = open();
        save(&mut phone, "40-inspector");
        phone.tap(see(Spot::place("cpu0")));
        shows(&mut phone, Spot::place("cpu0"), Seen::Place(Place { path: "cpu0".into(), ..Place::default() }));
        phone.app.act(asks(Typed::Goto));
        phone.write("cpu0/cr0");
        phone.app.act(Action::Accept);
        shows(&mut phone, Spot::place("cpu0/cr0"), control("on"));
        // The way back is short, because what was there is still known, and is looked at again.
        phone.key(4);
        phone.draw();
        assert!(phone.app.page().is_some());
        shows(&mut phone, Spot::place("cpu0"), Seen::Place(Place::default()));
        phone.key(4);
        shows(&mut phone, Spot::place(""), root());
        // It was opened in the window of the machine, so that is where it ends.
        phone.key(4);
        assert!(phone.app.front.is_some() && phone.app.screen != Screen::Inspect);
        // The same page is there the next time.
        phone.app.act(does(Inspect::Open(ALPINE)));
        assert_eq!(asked(&mut phone), [Probe::See(Spot::place(""))]);
    }

    #[test]
    fn values_change_after_a_look_at_what_that_means() {
        let mut phone = open();
        phone.app.act(see(Spot::place("cpu0/cr0")));
        shows(&mut phone, Spot::place("cpu0/cr0"), control("on"));
        // One that only leads somewhere goes there at once. The others say more first.
        assert!(phone.app.hits.iter().any(|(_, action)| *action == see(Spot::place("physical/0x1000"))));
        phone.tap(does(Inspect::Unfold("write_protect".into())));
        save(&mut phone, "41-value");
        phone.tap(does(Inspect::Choose("write_protect".into())));
        let (path, value) = ("cpu0/cr0/write_protect".to_owned(), "off".to_owned());
        phone.tap(does(Inspect::Do(Probe::Plan { path: path.clone(), value: value.clone() })));
        assert_eq!(asked(&mut phone), [Probe::Plan { path: path.clone(), value: value.clone() }]);
        let (was, now, risk) = ("on".to_owned(), "off".to_owned(), "It can do damage.".to_owned());
        find(&mut phone, Finding::Planned { path: path.clone(), value: value.clone(), was, now, risk });
        save(&mut phone, "42-change");
        assert!(matches!(&phone.app.sheet, Some(Sheet::Confirm { text, .. }) if text.contains("It is on.")));
        assert_eq!(asked(&mut phone), []);
        phone.tap(Action::Accept);
        assert_eq!(asked(&mut phone), [Probe::Change { path, value }]);
        find(&mut phone, Finding::Done("cpu0/cr0/write_protect is off now.".into()));
        shows(&mut phone, Spot::place("cpu0/cr0"), control("off"));
        // What is different is marked for a while.
        assert!(phone.app.inspector.as_ref().unwrap().lit.contains_key("write_protect"));
        wait(&mut phone, 3000);
        assert!(phone.app.inspector.as_ref().unwrap().lit.is_empty());

        // A row without words for its values asks for one.
        phone.app.act(asks(Typed::Value("cpu0/registers/x2".into(), "0x5".into())));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Text { value, .. }) if value == "0x5"));
        phone.app.act(Action::Close);

        phone.app.act(see(Spot::Changes));
        let made = Made {
            id: 3,
            path: "cpu0/cr0/write_protect".into(),
            was: "on".into(),
            now: "off".into(),
            who: "the user".into(),
            why: String::new(),
            when: SystemTime::now(),
            can_undo: true,
            undone_by: None,
        };
        let undone = Made { id: 2, who: "Claude".into(), can_undo: false, undone_by: Some(4), ..made.clone() };
        shows(&mut phone, Spot::Changes, Seen::Changes(vec![made, undone], vec!["Before".into()]));
        save(&mut phone, "43-changes");
        phone.tap(does(Inspect::Do(Probe::Undo(3))));
        assert_eq!(asked(&mut phone), [Probe::Undo(3)]);
        find(&mut phone, Finding::Done(String::new()));
        asked(&mut phone);
        find(
            &mut phone,
            Finding::Seen(Spot::Changes, Box::new(Ok(Seen::Changes(vec![], vec!["Before".into()]))), MS(5)),
        );
        phone.tap(see(Spot::Since("Before".into())));
        let one = Difference { path: "cpu0/cr3".into(), was: Some("0x1000".into()), now: None };
        shows(&mut phone, Spot::Since("Before".into()), Seen::Since(vec![one]));
        assert!(phone.app.hits.iter().any(|(_, action)| *action == see(Spot::place("cpu0/cr3"))));
    }

    #[test]
    fn a_processor_goes_step_by_step() {
        let mut phone = open();
        let here = Spot::Code { of: "cpu0".into(), at: None, up: false };
        phone.tap(see(here.clone()));
        shows(&mut phone, here.clone(), code(2, 1));
        phone.tap(does(Inspect::Do(Probe::Step(0, 1))));
        assert_eq!(asked(&mut phone), [Probe::Step(0, 1)]);
        find(&mut phone, Finding::Done(String::new()));
        shows(&mut phone, here.clone(), code(3, 0x40));
        let changed = &phone.app.inspector.as_ref().unwrap().moved;
        assert_eq!(changed.iter().map(|(name, _)| &name[..]).collect::<Vec<_>>(), ["X02", "PC"]);
        save(&mut phone, "44-code");

        // An instruction leads to where it goes. From there, a step comes back to where the processor is.
        let start = 0xffff_8000_8100_0000;
        let call = Inspect::Address {
            of: "cpu0".into(),
            at: start + 16,
            text: "bl 0xffff800081000400".into(),
            target: Some(start + 0x400),
        };
        phone.tap(does(call));
        save(&mut phone, "45-instruction");
        let there = Spot::Code { of: "cpu0".into(), at: Some("0xffff800081000400".into()), up: false };
        phone.tap(see(there.clone()));
        shows(&mut phone, there, code(1, 0x40));
        phone.tap(does(Inspect::Do(Probe::Step(0, 10))));
        asked(&mut phone);
        find(&mut phone, Finding::Done(String::new()));
        assert_eq!(asked(&mut phone), [Probe::See(here)]);
    }

    #[test]
    fn bytes_lead_to_what_they_are() {
        let mut phone = open();
        let spot = Spot::Bytes { of: "cpu0".into(), at: "sp".into() };
        phone.tap(see(spot.clone()));
        shows(&mut phone, spot.clone(), bytes(1));
        // Memory is followed by itself, and says what changed.
        wait(&mut phone, 2000);
        shows(&mut phone, spot.clone(), bytes(2));
        save(&mut phone, "46-bytes");
        assert!(phone.app.inspector.as_ref().unwrap().lit.contains_key("ffff800080000028"));
        let first = Inspect::Address {
            of: "cpu0".into(),
            at: 0xffff_8000_8000_0000,
            text: "0x10 at 0xffff800080000000".into(),
            target: Some(0xffff_8000_8100_0010),
        };
        phone.tap(does(first));
        phone.tap(see(Spot::place("cpu0/at/0xffff800080000000")));
        assert_eq!(asked(&mut phone), [Probe::See(Spot::place("cpu0/at/0xffff800080000000"))]);
        let why = Finding::Seen(Spot::place("cpu0/at/0xffff800080000000"), Box::new(Err("Not there.".into())), MS(1));
        find(&mut phone, why);
        phone.tap(does(Inspect::Again));
        // What holds the guest is not done by itself, and neither is what did not work.
        find(&mut phone, Finding::Failed("Its processor is busy.".into()));
        phone.app.act(Action::Close);
        asked(&mut phone);
        wait(&mut phone, 9000);
        assert_eq!(asked(&mut phone), []);
    }

    #[test]
    fn only_what_costs_nothing_is_looked_at_again() {
        let page = |spot: Spot| {
            let mut inspector = Inspector::new(ALPINE);
            inspector.pages.push(Page { spot, seen: Some(Ok(Seen::Found(Vec::new()))), by: 0.0 });
            inspector.looked = (MS(1000), MS(400));
            inspector
        };
        let mut cr0 = page(Spot::place("cpu0/cr0"));
        assert!(!cr0.is_due(true, MS(3000)) && cr0.is_due(true, MS(5500)));
        assert!(!cr0.is_due(false, MS(5500)));
        assert!(page(Spot::place("pci/00:01.0")).is_due(false, MS(5500)));
        assert!(!page(Spot::Place { path: "pci/00:01.0".into(), touch: true }).is_due(true, MS(5500)));
        cr0.asked = Some(MS(5000));
        assert!(!cr0.is_due(true, MS(5500)));
    }

    #[test]
    fn whoever_goes_on_does_not_wait_for_what_they_left() {
        let mut phone = open();
        phone.app.act(see(Spot::place("cpu0/pages")));
        phone.app.act(see(Spot::place("memory")));
        phone.app.act(see(Spot::place("pci")));
        assert_eq!(asked(&mut phone), [Probe::See(Spot::place("cpu0/pages"))]);
        let late = Seen::Place(Place { title: "Late".into(), ..Place::default() });
        find(&mut phone, Finding::Seen(Spot::place("cpu0/pages"), Box::new(Ok(late)), MS(900)));
        assert!(phone.app.page().is_none());
        assert_eq!(asked(&mut phone), [Probe::See(Spot::place("pci"))]);
        // If the machine cannot even be asked, that does not stop the next question.
        phone.app.report(Report::Failed("No home.".into()));
        phone.app.act(does(Inspect::Again));
        assert_eq!(asked(&mut phone), [Probe::See(Spot::place("pci"))]);

        // It ends with the machine.
        phone.app.machines_run(Vec::new());
        phone.app.tick(MS(phone.time));
        assert!(phone.app.screen == Screen::Machine(ALPINE) && phone.app.inspector.is_none());
    }

    #[test]
    fn long_lists_can_be_narrowed_down() {
        let mut phone = open();
        phone.app.act(see(Spot::place("programs")));
        let inside =
            (0..40).map(|i| entry(&format!("programs/{i}"), if i == 30 { "sshd, sshd -D" } else { "sh" })).collect();
        let all = Place { path: "programs".into(), title: "Programs".into(), inside, ..Place::default() };
        shows(&mut phone, Spot::place("programs"), Seen::Place(all));
        save(&mut phone, "47-programs");
        phone.tap(asks(Typed::Only));
        phone.write("ssh");
        phone.tap(Action::Accept);
        let shown = |phone: &Phone| {
            let is_program = |action: &Action| matches!(action, Action::Inspect(Inspect::See(Spot::Place { path, .. })) if path.contains("/"));
            phone.app.hits.iter().filter(|(_, action)| is_program(action)).count()
        };
        assert_eq!(shown(&phone), 1);
        phone.key(4);
        assert!(shown(&phone) > 5 && phone.app.screen == Screen::Inspect);
    }

    #[test]
    fn typed_texts_lead_somewhere() {
        let from = Spot::place("programs/12/at/0x1000/page");
        assert_eq!(destination("cpu0/pages", &from), Spot::place("cpu0/pages"));
        assert_eq!(destination("cpu1", &from), Spot::place("cpu1"));
        assert_eq!(destination("Firmware", &from), Spot::Firmware);
        assert_eq!(destination("libc+0x10", &from), Spot::place("programs/12/at/libc+0x10"));
        assert_eq!(destination("sp", &Spot::Changes), Spot::place("cpu0/at/sp"));
        let bytes = Spot::Bytes { of: PHYSICAL.into(), at: "0x0".into() };
        assert_eq!(destination("0x4000", &bytes), Spot::Bytes { of: PHYSICAL.into(), at: "0x4000".into() });
        assert_eq!(address_of("cpu1/at/0x10/task_struct"), Some(("cpu1".into(), 0x10)));
        assert_eq!(address_of("physical/0x10"), Some((PHYSICAL.into(), 0x10)));
        assert_eq!(address_of("cpu1/idt/14"), None);
        let many = Row { bits: vec![(3, 1), (12, 4)], ..Row::default() };
        assert_eq!(bits_of(&many), "Bits 3 and 12 to 15.");
        assert_eq!(["X02", "X10", "RAX", "PC"].map(plain), ["x2", "x10", "rax", "pc"]);
    }
}
