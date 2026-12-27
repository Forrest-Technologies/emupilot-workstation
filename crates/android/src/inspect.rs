//! What the Inspector finds out from a machine that runs, and what it changes there. [`crate::app`] decides what to ask
//! for and shows what comes back.

use anyhow::{Context, Result};
use emupilot_core::{
    hardware::{
        Hardware, Kind, Space,
        atlas::{self, Difference, Entry},
        extract::{Form, Wanted},
    },
    vm::Vm,
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

/// The memory of the machine as its devices see it, in place of a processor or a program.
pub const PHYSICAL: &str = "physical";
/// How many bytes are looked at together.
pub const BYTES: usize = 512;
/// The same for instructions, and how many of those before them.
const LINES: u32 = 64;
const BEFORE: u32 = 8;
/// What a search answers with.
const MOST_FOUND: usize = 200;
/// How long it runs to a place before it stops anyway.
const PATIENCE: Duration = Duration::from_secs(10);

/// Something to look at. `of` says whose addresses are meant: `cpu0`, `programs/12`, or [`PHYSICAL`].
#[derive(Clone, Debug, PartialEq)]
pub enum Spot {
    /// Something with a name, such as `cpu0/idt/14`. Devices only give away their registers with `touch`, because
    /// that can change them.
    Place {
        path: String,
        touch: bool,
    },
    /// Whatever has to do with a word.
    Found(String),
    /// Instructions, where that processor is now if no address is given.
    Code {
        of: String,
        at: Option<String>,
        /// Mostly what comes before that.
        up: bool,
    },
    Bytes {
        of: String,
        at: String,
    },
    /// What the firmware remembers, and what it tells the system.
    Firmware,
    /// What was changed by hand.
    Changes,
    /// What is different from a moment that was remembered.
    Since(String),
}

impl Spot {
    pub fn place(path: impl Into<String>) -> Self {
        Self::Place { path: path.into(), touch: false }
    }

    /// What is at an address.
    pub fn at(of: &str, address: u64) -> Self {
        let between = if of == PHYSICAL { "" } else { "/at" };
        Self::place(format!("{of}{between}/{address:#x}"))
    }
}

/// Something to do in a machine.
#[derive(Clone, Debug, PartialEq)]
pub enum Probe {
    See(Spot),
    /// Finds out what a change would do.
    Plan {
        path: String,
        value: String,
    },
    Change {
        path: String,
        value: String,
    },
    Undo(u32),
    /// Runs that many instructions of a processor, and stops again.
    Step(u32, u32),
    /// Runs until a processor comes to an address.
    Run(u64),
    /// Remembers what everything says now.
    Mark(String),
    /// Learns the structures of the Linux that runs in it.
    Learn,
    /// Makes a file of what is at an address.
    Save {
        of: String,
        at: u64,
    },
}

/// A part of a place that has a value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub name: String,
    pub value: String,
    pub meaning: String,
    pub about: String,
    pub risk: String,
    /// Where the value leads to.
    pub link: Option<String>,
    /// Why it cannot be changed. That can also be so without a reason.
    pub fixed: String,
    pub can_change: bool,
    pub choices: Vec<String>,
    /// Which bits of the number above it is: the first and how many.
    pub bits: Vec<(u32, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub path: String,
    pub title: String,
    pub about: String,
    /// The number that all rows are in, and how many bits it has.
    pub raw: Option<(u128, u32)>,
    pub rows: Vec<Row>,
    pub inside: Vec<Entry>,
    pub notes: Vec<String>,
}

impl From<atlas::Place> for Place {
    fn from(place: atlas::Place) -> Self {
        let row = |field: atlas::Field| Row {
            can_change: field.can_change(),
            choices: field.choices(),
            bits: field.bits(),
            name: field.name,
            value: field.value,
            meaning: field.meaning,
            about: field.about,
            risk: field.risk,
            link: field.link,
            fixed: field.fixed,
        };
        Self {
            path: place.path,
            title: place.title,
            about: place.about,
            raw: place.raw,
            rows: place.fields.into_iter().map(row).collect(),
            inside: place.inside,
            notes: place.notes,
        }
    }
}

/// An instruction.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub address: u64,
    pub text: String,
    /// What the address in it is called.
    pub target: Option<u64>,
    pub name: String,
    /// The function that begins here.
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Code {
    pub lines: Vec<Line>,
    /// The one that was asked for.
    pub at: u64,
    /// Where that is, in the words of whoever taught names.
    pub place: String,
    /// Where the processor is.
    pub now: Option<u64>,
    pub registers: Vec<(String, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bytes {
    pub start: u64,
    /// Fewer than usual if something else follows. None of a device.
    pub bytes: Vec<u8>,
    /// Where the first of them is in the memory of the machine, and what that is.
    pub physical: u64,
    pub name: String,
    pub is_device: bool,
}

/// A change that was made by hand.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    pub id: u32,
    pub path: String,
    pub was: String,
    pub now: String,
    pub who: String,
    pub why: String,
    pub when: SystemTime,
    pub can_undo: bool,
    /// The change that took it back.
    pub undone_by: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    Place(Place),
    Found(Vec<Entry>),
    Code(Code),
    Bytes(Bytes),
    /// Also the moments that are remembered.
    Changes(Vec<Made>, Vec<String>),
    Since(Vec<Difference>),
}

/// What came of a [`Probe`].
#[derive(Clone, Debug, PartialEq)]
pub enum Finding {
    /// Also how long it took to find out.
    Seen(Spot, Box<Result<Seen, String>>, Duration),
    /// What a value is, what it would be, and what to know before that.
    Planned {
        path: String,
        value: String,
        was: String,
        now: String,
        risk: String,
    },
    /// It is done, and other things may be different now.
    Done(String),
    Failed(String),
    /// Where the file is, and what to know about it.
    Saved(PathBuf, String),
}

/// The processor that is meant, or the first one if it is none.
fn cpu_of(of: &str) -> u32 {
    of.strip_prefix("cpu").and_then(|number| number.parse().ok()).unwrap_or(0)
}

/// Whose memory it is, and an address in it, which can be a sum of names and registers.
fn find(hardware: &Hardware, of: &str, at: &str) -> Result<(Space, u64)> {
    if let Some(key) = of.strip_prefix("programs/") {
        let running = hardware.running_as(key, 0)?;
        return Ok((running.space, hardware.address_in(&running, 0, at)?));
    }
    let cpu = cpu_of(of);
    let space = if of == PHYSICAL { Space::Physical } else { Space::Virtual { cpu, table: None } };
    Ok((space, hardware.evaluate(cpu, at)?))
}

fn code(hardware: &Hardware, of: &str, at: Option<&str>, up: bool) -> Result<Code> {
    let registers = hardware.registers(cpu_of(of))?;
    let (space, at) = find(hardware, of, at.unwrap_or("pc"))?;
    let (before, after) = if up { (LINES, BEFORE) } else { (BEFORE, LINES) };
    let rest = hardware.instructions(space, at, after)?;
    let mut all = hardware.instructions_before(space, at, before);
    all.extend(rest);
    let name = |address| hardware.symbol_at(address).unwrap_or_default();
    let line = |i: emupilot_core::hardware::Instruction| Line {
        name: i.target.map(name).unwrap_or_default(),
        // A name with a distance is one that began before.
        label: Some(name(i.address)).filter(|name| !name.contains('+')).unwrap_or_default(),
        address: i.address,
        text: i.text,
        target: i.target,
    };
    let now = of.starts_with("cpu").then(|| registers.position());
    Ok(Code { lines: all.into_iter().map(line).collect(), at, place: name(at), now, registers: registers.values })
}

fn bytes(hardware: &Hardware, of: &str, at: &str) -> Result<Bytes> {
    let (space, at) = find(hardware, of, at)?;
    let start = at & !7;
    let seen = hardware.glance(space, start, BYTES)?;
    Ok(Bytes {
        start,
        bytes: seen.bytes,
        physical: seen.physical,
        name: seen.name,
        is_device: seen.kind == Kind::Device,
    })
}

/// The start of some data, as text if that is what it is.
fn brief(data: &[u8]) -> String {
    let wide: Vec<u16> = data.as_chunks().0.iter().map(|two| u16::from_le_bytes(*two)).collect();
    let is_text = |text: &str| text.len() > 1 && text.chars().all(|c| !c.is_control());
    let narrow = std::str::from_utf8(data).map(|text| text.trim_end_matches('\0').to_owned());
    let wide = String::from_utf16(&wide).map(|text| text.trim_end_matches('\0').to_owned());
    match (narrow, wide) {
        (Ok(text), _) if is_text(&text) => format!("\"{text}\""),
        (_, Ok(text)) if is_text(&text) && text.is_ascii() => format!("\"{text}\""),
        _ => {
            let shown: Vec<_> = data.iter().take(16).map(|b| format!("{b:02x}")).collect();
            shown.join(" ") + if data.len() > 16 { " ..." } else { "" }
        }
    }
}

fn firmware(vm: &Arc<Vm>, hardware: &Hardware) -> Result<Place> {
    let about = "What the firmware remembers from one start to the next, and the tables that it gives the system.";
    let mut place = Place { title: "Firmware".into(), about: about.into(), ..Place::default() };
    match vm.firmware_variables() {
        Ok(all) => {
            for variable in all {
                place.rows.push(Row {
                    value: format!("{} bytes", variable.data.len()),
                    meaning: variable.meaning().unwrap_or_else(|| brief(&variable.data)),
                    about: format!("Belongs to {}. Access: {}.", variable.vendor, variable.access()),
                    name: variable.name,
                    ..Row::default()
                });
            }
            place.rows.sort_by(|a, b| a.name.cmp(&b.name));
        }
        Err(e) => place.notes.push(format!("No variables: {e:#}")),
    }
    match hardware.acpi_tables() {
        Ok(all) => {
            for table in all {
                place.rows.push(Row {
                    name: table.signature.clone(),
                    value: format!("{} bytes", table.content.len()),
                    meaning: format!("ACPI table by {}, revision {}", table.oem, table.revision),
                    ..Row::default()
                });
            }
        }
        Err(e) => place.notes.push(format!("No tables: {e:#}")),
    }
    Ok(place)
}

fn see(vm: &Arc<Vm>, hardware: &Hardware, spot: &Spot) -> Result<Seen> {
    Ok(match spot {
        Spot::Place { path, touch } => Seen::Place(hardware.look(path, *touch)?.into()),
        Spot::Found(text) => Seen::Found(hardware.find(text, MOST_FOUND)?),
        Spot::Code { of, at, up } => Seen::Code(code(hardware, of, at.as_deref(), *up)?),
        Spot::Bytes { of, at } => Seen::Bytes(bytes(hardware, of, at)?),
        Spot::Firmware => Seen::Place(firmware(vm, hardware)?),
        Spot::Changes => {
            let made = hardware.changes().into_iter().rev().map(|change| Made {
                can_undo: change.can_undo(),
                id: change.id,
                path: change.path,
                was: change.was,
                now: change.now,
                who: change.who,
                why: change.why,
                when: change.when,
                undone_by: change.undone_by,
            });
            Seen::Changes(made.collect(), hardware.marks())
        }
        Spot::Since(mark) => Seen::Since(hardware.compare(mark)?),
    })
}

/// Makes a file of the program at an address, or of what else is there.
fn save(hardware: &Hardware, of: &str, at: u64) -> Result<Finding> {
    let (space, _) = find(hardware, of, "0")?;
    let examined = hardware.examine(space, at)?;
    let (start, form, length) = match &examined.thing {
        Some(thing) => (thing.start, examined.form(), None),
        // Nobody knows what it is, so it is as much as was on the screen.
        None => (at, Form::Raw, Some(BYTES as u64)),
    };
    let extracted = hardware.extract(&Wanted { space, start, length, form, entry: None })?;
    let notes = extracted.notes.join(" ");
    Ok(Finding::Saved(hardware.keep(None, &extracted)?, notes))
}

fn act(vm: &Arc<Vm>, hardware: &Hardware, probe: Probe) -> Result<Finding> {
    Ok(match probe {
        Probe::See(spot) => {
            let began = Instant::now();
            let seen = see(vm, hardware, &spot).map_err(|e| format!("{e:#}"));
            Finding::Seen(spot, Box::new(seen), began.elapsed())
        }
        Probe::Plan { path, value } => {
            let plan = hardware.plan(&path, &value)?;
            Finding::Planned { path, value, was: plan.was, now: plan.now, risk: plan.risk }
        }
        Probe::Change { path, value } => {
            let made = hardware.change(&[(path, value)], "")?;
            let made = made.first().context("Nothing was changed.")?;
            Finding::Done(format!("{} is {} now.", made.path, made.now))
        }
        Probe::Undo(id) => {
            let made = hardware.undo(id)?;
            Finding::Done(format!("{} is {} again.", made.path, made.now))
        }
        Probe::Step(cpu, count) => {
            hardware.step(cpu, count)?;
            Finding::Done(String::new())
        }
        Probe::Run(address) => match hardware.run_until(&[address], &[], PATIENCE)? {
            Some(stop) => Finding::Done(format!("Processor {} came to {:#x}.", stop.cpu, stop.address)),
            None => Finding::Done(format!(
                "Nothing came to {address:#x} within {} seconds. It is paused.",
                PATIENCE.as_secs()
            )),
        },
        Probe::Mark(name) => {
            let count = hardware.mark(&name, &[])?;
            Finding::Done(format!("{count} values are remembered as '{name}'."))
        }
        Probe::Learn => Finding::Done(format!("{}.", hardware.teach_linux()?)),
        Probe::Save { of, at } => save(hardware, &of, at)?,
    })
}

/// Does something in a machine that runs, in the name of whoever holds the device.
pub fn inspect(vm: &Arc<Vm>, probe: Probe) -> Finding {
    let spot = if let Probe::See(spot) = &probe { Some(spot.clone()) } else { None };
    let finding = vm.hardware().and_then(|hardware| act(vm, &hardware.signed("the user"), probe));
    finding.unwrap_or_else(|e| match (spot, format!("{e:#}")) {
        (Some(spot), why) => Finding::Seen(spot, Box::new(Err(why)), Duration::ZERO),
        (None, why) => Finding::Failed(why),
    })
}
