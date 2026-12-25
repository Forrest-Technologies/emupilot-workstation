//! Taking things out of a guest's memory as files, also those that only appear while the guest runs.

use std::fmt::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use emupilot_core::hardware::extract::{Extracted, FORMS, Form, Fresh, Nature, Wanted};
use emupilot_core::hardware::running::{Running, System, Unpacked};
use emupilot_core::hardware::{Hardware, Space, parse_address};
use schemars::JsonSchema;
use serde::Deserialize;

use super::hardware::{loose, paused};
use super::{Call, Effect, Reply, Tool, shortened, size, tool};

/// Text that is shown in the answer. More goes to a file.
const MOST_SHOWN: usize = 16 << 10;

pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "extract",
            "Take programs and data out of memory",
            "Makes files of what is in a guest's memory, unnoticed by the guest, whatever system that runs.\n\
             programs lists what runs in the guest, or with `program` the images that this one has loaded or made.\n\
             unpack does all of it for a packed program: waits until `program` starts (start it after this call, or \
             before), follows it while it unpacks itself, and saves the original with its headers, imports and entry \
             point, and what else it had hidden. The guest goes on afterwards. A program that runs already is saved \
             as it is now.\n\
             identify says what is at an address (programs, compressed data, tables, pictures, text) and where it \
             ends, also from the middle of a program.\n\
             save takes it out as a file. As a program, a loaded PE or ELF image gets its headers, sections and \
             import table repaired, so that disassemblers open it. unpacked decompresses gzip, zlib, Zstandard, XZ, \
             LZMA and LZ4. Known things need no length. Pages that are not in memory are named.\n\
             catch does one step of unpacking, for full control. It lets the guest run until it executes code in the \
             range that was written since then, reports where that code begins and what was written, and leaves the \
             guest paused. Without address or program, all memory is watched, which suits boot code. Needs emulated \
             processors (change_vm, emulate), and unpack needs them to find the entry point.",
            Effect::Changes,
            extract,
        )
        .below(),
    ]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Extract {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: Action,
    /// Program in the guest that is meant: its name, number or page table.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    program: Option<String>,
    /// Where, such as `0x140000000`, `pc` or `rsp+0x20`. Where `program` begins when left out.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    address: Option<String>,
    /// How many bytes. Up to its end when left out, if it is known what is there.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    length: Option<String>,
    /// Whether the address is a physical one, and not one of what `cpu` is running.
    #[serde(default)]
    physical: bool,
    /// Processor whose virtual addresses are meant.
    #[serde(default)]
    cpu: u32,

    /// For save: the kind of file. What suits it best when left out.
    #[serde(rename = "as")]
    form: Option<As>,
    /// For save as program: where it begins, if it was packed.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    entry: Option<String>,
    /// For save: name of the file.
    name: Option<String>,
    /// For catch and unpack: how long to wait.
    #[serde(default = "minute")]
    timeout_seconds: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Programs,
    Unpack,
    Identify,
    Save,
    Catch,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum As {
    Program,
    Unpacked,
    Raw,
    Dump,
    Hex,
    C,
    Rust,
    Python,
    Base64,
    Strings,
    Code,
}

impl As {
    /// Both lists have the same order, which a test makes sure of.
    fn form(self) -> Form {
        FORMS[self as usize].form
    }
}

fn minute() -> u32 {
    60
}

fn extract(call: &Call, input: Extract) -> Result<Reply> {
    let what = match input.action {
        Action::Programs => "Looking at what is running",
        Action::Unpack => "Unpacking a program",
        Action::Identify => "Examining memory",
        Action::Save => "Taking something out of memory",
        Action::Catch => "Waiting for code to be unpacked",
    };
    let vm = call.board(input.vm.as_deref(), what, matches!(input.action, Action::Catch | Action::Unpack))?;
    let hardware = vm.hardware()?.signed(&call.caller.name);
    let cpu = input.cpu;
    let place = |text: &Option<String>| text.as_deref().map(|t| hardware.evaluate(cpu, t)).transpose();
    let timeout = Duration::from_secs(input.timeout_seconds.clamp(1, 600) as u64);
    match (input.action, input.program.as_deref()) {
        (Action::Programs, None) => return Ok(Reply::text(listed(&hardware.programs()?))),
        (Action::Programs, Some(program)) => return Ok(Reply::text(images(&hardware, &hardware.program(program)?)?)),
        (Action::Unpack, program) => {
            let program = program.context("`program` is missing. Its name is enough, also before it starts.")?;
            let unpacked = hardware.unpack(program, timeout, &|step| call.tell(&step))?;
            return Ok(Reply::text(unpacked_text(&unpacked)));
        }
        _ => {}
    }
    let mut address = place(&input.address)?;
    let space = match &input.program {
        Some(program) if !input.physical => {
            if address.is_none() {
                address = hardware.program(program)?.image;
            }
            hardware.space_of(program, cpu)?
        }
        _ if input.physical => Space::Physical,
        _ => Space::Virtual { cpu, table: None },
    };
    let length = input.length.as_deref().map(parse_address).transpose().context("`length` is not a number")?;
    match input.action {
        Action::Programs | Action::Unpack => unreachable!(),
        Action::Identify => {
            let address = address.context("`address` is missing.")?;
            Ok(Reply::text(described(&hardware, space, address)?))
        }
        Action::Save => {
            let start = address.context("`address` is missing.")?;
            let form = match (input.form, length) {
                (Some(form), _) => form.form(),
                (None, Some(_)) => Form::Raw,
                (None, None) => hardware.examine(space, start)?.form(),
            };
            call.tell("Taking it out of memory");
            let wanted = Wanted { space, start, length, form, entry: place(&input.entry)? };
            let extracted = hardware.extract(&wanted)?;
            let file = hardware.keep(input.name.as_deref(), &extracted)?;
            Ok(Reply::text(saved(&extracted, form, &file.display().to_string())))
        }
        Action::Catch => {
            let (space, start, length) = match address {
                Some(address) => {
                    let (start, length) = watched(&hardware, space, address, length)?;
                    (space, start, length)
                }
                None if length.is_some() => bail!("`address` is missing."),
                None => {
                    let map = hardware.map(false)?;
                    let ram = map.iter().filter(|r| r.kind == emupilot_core::hardware::Kind::Ram);
                    let main = ram.max_by_key(|r| r.last - r.start).context("There is no memory.")?;
                    // A PC has the first of its memory in several pieces.
                    let start = if main.start < 1 << 20 { 0 } else { main.start };
                    (Space::Physical, start, main.last - start + 1)
                }
            };
            let caught = hardware.run_until_fresh(space, start, length, timeout)?;
            Ok(Reply::text(match caught {
                Some(fresh) => caught_text(&hardware, &fresh) + paused(&vm),
                None => format!(
                    "No code that was written between {start:#x} and {:#x} was executed within {} seconds.",
                    start + length - 1,
                    timeout.as_secs()
                ),
            }))
        }
    }
}

/// One line for each program.
fn listed(system: &System) -> String {
    let mut text = format!("{}. Number or page table, name, and how it was started:\n", system.name);
    for program in &system.programs {
        let now = program.cpu.map(|c| format!("  (on processor {c} now)")).unwrap_or_default();
        let _ = writeln!(text, "{}  {}  {}{now}", program.key(), program.name, program.command);
    }
    text
}

fn images(hardware: &Hardware, program: &Running) -> Result<String> {
    let mut text = format!("{} has these programs and libraries in memory:\n", program.name);
    for image in hardware.images(program)? {
        let made = if image.is_made { ", which it has made itself" } else { "" };
        let _ = writeln!(text, "{:#x}  {:#x}  {}{made}", image.thing.start, image.thing.length, image.thing.what);
    }
    Ok(text)
}

fn unpacked_text(unpacked: &Unpacked) -> String {
    let mut text = String::new();
    for kept in &unpacked.kept {
        let entry = kept.entry.map(|e| format!(", original entry point {e:#x}")).unwrap_or_default();
        let (file, length) = (kept.file.display(), size(kept.length));
        let _ =
            writeln!(text, "{} from {:#x}, {length}{entry}\nsaved to {file} on this computer", kept.what, kept.start);
        for note in &kept.notes {
            let _ = writeln!(text, "{note}");
        }
    }
    if !unpacked.stages.is_empty() {
        let _ = writeln!(text, "{} ran code that it had made:", unpacked.program.name);
    }
    for stage in &unpacked.stages {
        let section = if stage.section.is_empty() { String::new() } else { format!(" in {}", stage.section) };
        let _ = writeln!(text, "  at {:#x}{section}, after {:.1} s", stage.entry, stage.after.as_secs_f32());
    }
    text
}

/// The program at an address if no length is given, as it is in memory.
fn watched(hardware: &Hardware, space: Space, address: u64, length: Option<u64>) -> Result<(u64, u64)> {
    if let Some(length) = length {
        return Ok((address, length));
    }
    let thing = hardware.examine(space, address)?.thing;
    let program = thing.filter(|t| matches!(&t.nature, Nature::Program(p) if p.is_loaded));
    let program = program.context("No program is recognized there. Say how much to watch with `length`.")?;
    Ok((program.start, program.length))
}

fn described(hardware: &Hardware, space: Space, address: u64) -> Result<String> {
    let found = hardware.examine(space, address)?;
    let mut text = match &found.thing {
        Some(thing) => {
            let mut text = format!("{}\nfrom {:#x}, {}\n", thing.what, thing.start, size(thing.length));
            for (what, at) in &thing.inside {
                let _ = writeln!(text, "{what}: {at:#x}");
            }
            if let Nature::Program(program) = &thing.nature {
                for (name, start, length) in &program.sections {
                    let _ = writeln!(text, "  {start:#x}  {length:#x}  {name}");
                }
            }
            let _ = writeln!(text, "Best saved as {}.", found.form().about().name);
            text
        }
        None => "Nothing that is known by its form begins here.\n".to_owned(),
    };
    text += "Ends to choose from:\n";
    for end in &found.ends {
        let from = if end.start == address { String::new() } else { format!(" from {:#x}", end.start) };
        let _ = writeln!(text, "  length {:#x}{from}: {}", end.length, end.what);
    }
    Ok(text)
}

fn saved(extracted: &Extracted, form: Form, file: &str) -> String {
    let mut text = format!(
        "{} from {:#x} saved as {} to {file} on this computer ({}).\n",
        size(extracted.length),
        extracted.start,
        form.about().label.to_lowercase(),
        size(extracted.bytes.len() as u64)
    );
    for note in &extracted.notes {
        let _ = writeln!(text, "{note}");
    }
    if form.is_text() {
        let content = String::from_utf8_lossy(&extracted.bytes);
        text += &shortened(&content, MOST_SHOWN);
    }
    text
}

fn caught_text(hardware: &Hardware, fresh: &Fresh) -> String {
    let mut text = format!(
        "New code began to run at {:#x}. It is in {} that were written from {:#x} on.\n",
        fresh.entry,
        size(fresh.length),
        fresh.start
    );
    text += "Written since:\n";
    for (first, last) in fresh.written.iter().take(20) {
        let _ = writeln!(text, "  {first:#x} to {last:#x}, {}", size(last - first + 1));
    }
    if fresh.written.len() > 20 {
        let _ = writeln!(text, "  and {} more pieces", fresh.written.len() - 20);
    }
    let next = |cpu: u32| hardware.disassemble(Space::Virtual { cpu, table: None }, fresh.entry, 8);
    match fresh.at {
        Some((cpu, at)) => {
            let _ = writeln!(text, "Processor {cpu} has got to {at:#x} since. At the start of the new code:");
            text += &next(cpu).map(|t| t.trim_end().to_owned() + "\n").unwrap_or_default();
        }
        None => text += "No processor is in it any more.\n",
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_know_all_forms_by_name() {
        for (index, about) in FORMS.iter().enumerate() {
            let form: As = serde_json::from_value(about.name.into()).unwrap();
            assert_eq!((form as usize, form.form()), (index, about.form));
        }
    }
}
