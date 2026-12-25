//! The machine by names instead of numbers: looking around, changing what a name stands for, and learning more names.

use anyhow::{Context, Result, ensure};
use emupilot_core::hardware::atlas::{Change, Slide};
use emupilot_core::hardware::{Hardware, parse_address};
use schemars::JsonSchema;
use serde::Deserialize;

use super::hardware::{loose, paused};
use super::{Call, Effect, Reply, Tool, tool};

/// Fields and places that are written out, unless more are asked for.
const USUAL: u32 = 60;

pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "explore",
            "Look around in the machine by names",
            "The easiest way to see and understand the virtual hardware and the memory of a guest. Everything has a \
             path, says what each part means in words, and names where it leads. Begin with look and no path.\n\
             `cpu0/idt/#PF/handler`, `cpu0/cr4`, `cpu0/pages/<address>` (who can read, write and run it), \
             `cpu0/pages/writable-code`, `cpu0/gdt/2`, `pci/net0/command`, `ioapic/4`, `memory`, `physical/0x1000`.\n\
             Addresses can be sums of numbers, registers and symbols, such as `cpu0/at/rsp+0x10`. A structure behind \
             an address reads memory as one: `cpu0/at/init_task/task_struct/comm`, `.../parent/pid` follows pointers, \
             and `.../tasks/each` lists all of a list. teach adds symbols and structures.\n\
             find looks for a word. mark remembers how things are, and compare tells what the guest has changed since \
             then. changes lists what was changed from outside, by whom and why.",
            Effect::Looks,
            explore,
        )
        .below(),
        tool(
            "adjust",
            "Change the machine by names",
            "Changes fields that explore shows, such as `cpu0/pages/0x7f001000/writable` to `on` or \
             `cpu0/at/init_task/task_struct/comm` to `idle`. Values are numbers, symbols, sums of them, or the words \
             that explore uses. Several changes are made together while the guest stands still: all of them or none. \
             Each is read back, processors forget what they had cached about page tables, and undo takes it back.\n\
             preview says what would change and what depends on it. Registers can only be changed on emulated \
             processors (change_vm, emulate).",
            Effect::Destroys,
            adjust,
        )
        .below(),
        tool(
            "teach",
            "Teach names of a system",
            "Makes explore understand the system in a guest. symbols reads an ELF file with symbols, System.map, or \
             the output of `nm` or `cat /proc/kallsyms`, and finds out by itself where a Linux kernel was loaded. \
             linux takes all structures of a running Linux from its memory. types reads them from an ELF file with \
             BTF. structures takes declarations as in C, for a system of your own; comments behind members are shown \
             with them. It is kept until EmuPilot Workstation is closed.",
            Effect::Changes,
            teach,
        )
        .below(),
    ]
}

// ---- Looking -------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Explore {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    #[serde(default)]
    action: ExploreAction,
    /// For look: the place, such as `cpu0/pages/rip`. The whole machine when left out.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    path: Option<String>,
    /// For find: a word such as `page fault` or `write`, or part of a symbol. For look: only fields with this in
    /// them.
    text: Option<String>,
    /// For mark and compare: name of the mark.
    #[serde(default = "usual_mark")]
    name: String,
    /// For mark: the places to remember. Control registers, descriptors, page tables, devices and interrupts when
    /// left out.
    #[serde(default)]
    paths: Vec<String>,
    /// For look: also read registers of devices, which can change the device.
    #[serde(default)]
    touch: bool,
    /// The most lines of each kind.
    #[serde(default = "usual")]
    limit: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ExploreAction {
    #[default]
    Look,
    Find,
    Mark,
    Compare,
    Changes,
}

fn usual() -> u32 {
    USUAL
}

fn usual_mark() -> String {
    "mark".into()
}

fn explore(call: &Call, input: Explore) -> Result<Reply> {
    use ExploreAction::*;
    let path = input.path.unwrap_or_default();
    let what = match input.action {
        Look if !path.is_empty() => format!("Looking at {path}"),
        _ => "Examining the machine".into(),
    };
    let vm = call.board(input.vm.as_deref(), &what, input.touch)?;
    let hardware = vm.hardware()?;
    let limit = input.limit.clamp(1, 1000) as usize;
    Ok(Reply::text(match input.action {
        Look => {
            let mut place = hardware.look(&path, input.touch)?;
            if let Some(text) = &input.text {
                place.filter(text);
            }
            place.text(limit)
        }
        Find => {
            let text = input.text.context("Say what to look for in `text`.")?;
            let found = hardware.find(&text, limit)?;
            let lines: Vec<_> = found.iter().map(|e| format!("{}  {}  {}", e.path, e.name, e.about)).collect();
            if lines.is_empty() { format!("Nothing has to do with '{text}'.") } else { lines.join("\n") }
        }
        Mark => {
            let count = hardware.mark(&input.name, &input.paths)?;
            format!("{count} values are remembered as '{}'.", input.name)
        }
        Compare => {
            let all = hardware.compare(&input.name)?;
            let side = |text: &Option<String>| text.clone().unwrap_or_else(|| "(nothing)".into());
            let line = |d: &emupilot_core::hardware::atlas::Difference| {
                format!("{}: {} -> {}", d.path, side(&d.was), side(&d.now))
            };
            let mut lines: Vec<_> = all.iter().take(limit).map(line).collect();
            if all.len() > limit {
                lines.push(format!("... and {} more.", all.len() - limit));
            }
            if lines.is_empty() { "Nothing has changed.".into() } else { lines.join("\n") }
        }
        Changes => {
            let all = hardware.changes();
            let lines: Vec<_> = all.iter().rev().take(limit).map(describe).collect();
            if lines.is_empty() { "Nothing was changed from outside.".into() } else { lines.join("\n") }
        }
    }))
}

fn describe(change: &Change) -> String {
    let was = if change.was.is_empty() { "(unknown)" } else { &change.was };
    let mut text = format!("{}. {}: {was} -> {}, by {}", change.id, change.path, change.now, change.who);
    if !change.why.is_empty() {
        text += &format!(": {}", change.why);
    }
    match change.undone_by {
        Some(by) => text + &format!(" (taken back by {by})"),
        None if !change.can_undo() => text + " (cannot be taken back)",
        None => text,
    }
}

// ---- Changing ------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Adjust {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: AdjustAction,
    /// For preview and set: what to change.
    #[serde(default)]
    changes: Vec<Wanted>,
    /// For set: the reason in a few words. The user sees it next to the change.
    why: Option<String>,
    /// For undo: the number of a change, as set and explore (changes) tell it.
    id: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Wanted {
    /// The field, such as `cpu0/idt/14/handler`.
    path: String,
    /// Its new value.
    #[serde(deserialize_with = "loose")]
    #[schemars(with = "String")]
    value: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum AdjustAction {
    Preview,
    Set,
    Undo,
}

fn adjust(call: &Call, input: Adjust) -> Result<Reply> {
    use AdjustAction::*;
    let what = match (input.action, input.changes.as_slice()) {
        (Undo, _) => "Taking back a change".to_owned(),
        (Preview, _) => "Preparing a change".into(),
        (Set, [one]) => format!("Changing {}", one.path),
        (Set, all) => format!("Changing {} places", all.len()),
    };
    let vm = call.board(input.vm.as_deref(), &what, input.action != Preview)?;
    let hardware = vm.hardware()?.signed(&call.caller.name);
    if input.action == Undo {
        let change = hardware.undo(input.id.context("`id` is missing.")?)?;
        return Ok(Reply::text(describe(&change)));
    }
    ensure!(!input.changes.is_empty(), "Say what to change in `changes`.");
    let wanted = input.changes.into_iter().map(|w| {
        let value = w.value.with_context(|| format!("{} needs a `value`.", w.path))?;
        Ok((w.path, value))
    });
    let wanted: Vec<_> = wanted.collect::<Result<_>>()?;
    if input.action == Preview {
        return preview(&hardware, &wanted);
    }
    let why = input.why.filter(|w| !w.trim().is_empty()).context("Say in `why` what this is for.")?;
    let made = hardware.change(&wanted, &why)?;
    let mut text = made.iter().map(describe).collect::<Vec<_>>().join("\n");
    let note = paused(&vm);
    if !note.is_empty() {
        text += &format!("\n{note}");
    }
    Ok(Reply::text(text))
}

fn preview(hardware: &Hardware, wanted: &[(String, String)]) -> Result<Reply> {
    let mut lines = Vec::new();
    for (path, value) in wanted {
        let plan = hardware.plan(path, value)?;
        let was = if plan.was.is_empty() { "(unknown)" } else { &plan.was };
        lines.push(format!("{}: {was} -> {}", plan.path, plan.now));
        if !plan.risk.is_empty() {
            lines.push(format!("  {}", plan.risk));
        }
    }
    lines.push("Nothing was changed yet.".into());
    Ok(Reply::text(lines.join("\n")))
}

// ---- Learning ------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Teach {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: TeachAction,
    /// For symbols and types: a file on this computer.
    file: Option<String>,
    /// For structures: the declarations, such as `struct task { u32 pid; char name[16]; struct task *next; };`. For
    /// symbols: lines such as `ffffffff81000000 T _text` instead of a file.
    text: Option<String>,
    /// What to call this, to replace or forget it. For forget: what to forget.
    name: Option<String>,
    /// For symbols: how far from where it was built for the system was loaded. Found out for Linux when left out.
    #[serde(default, deserialize_with = "loose")]
    #[schemars(with = "Option<String>")]
    slide: Option<String>,
    /// For symbols, instead of `slide`: a symbol whose address is known, such as `_start=0x100000`.
    anchor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum TeachAction {
    Symbols,
    Structures,
    Types,
    Linux,
    List,
    Forget,
}

fn teach(call: &Call, input: Teach) -> Result<Reply> {
    use TeachAction::*;
    let vm = call.board(input.vm.as_deref(), "Learning about the system", false)?;
    let file = || call.local(input.file.as_deref().context("Name a file in `file`.")?, false);
    let learned = |what: String| Ok(Reply::text(format!("Learned {what}.")));
    match input.action {
        Symbols => {
            let slide = match (&input.slide, &input.anchor) {
                (Some(slide), _) => Slide::By(parse_address(slide)?),
                (_, Some(anchor)) => {
                    let (name, at) = anchor.split_once('=').context("Write `anchor` like _start=0x100000.")?;
                    Slide::Anchor(name.trim().to_owned(), parse_address(at)?)
                }
                _ => Slide::Find,
            };
            let hardware = vm.hardware()?;
            learned(match &input.text {
                Some(text) => hardware.teach_symbol_lines(input.name.as_deref().unwrap_or("symbols"), text, slide)?,
                None => hardware.teach_symbols(&file()?, slide)?,
            })
        }
        Structures => {
            let text = input.text.as_deref().context("Give the declarations in `text`.")?;
            learned(vm.teach_structures(input.name.as_deref().unwrap_or("structures"), text)?)
        }
        Types => learned(vm.teach_types(&file()?)?),
        Linux => {
            call.tell("Looking for the kernel in memory");
            learned(vm.hardware()?.teach_linux()?)
        }
        List => {
            let all: Vec<_> = vm.taught().into_iter().map(|(name, what)| format!("{name}: {what}")).collect();
            Ok(Reply::text(if all.is_empty() { "Nothing was taught.".into() } else { all.join("\n") }))
        }
        Forget => {
            let name = input.name.context("`name` is missing.")?;
            vm.forget(&name)?;
            Ok(Reply::text(format!("'{name}' is forgotten.")))
        }
    }
}
