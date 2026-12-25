//! Unpacking in one go: wait for a program, let it unpack itself, and save what it was before somebody packed it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::super::extract::calls;
use super::super::extract::{
    Chase, Extracted, Eyes, Form, Fresh, Hole, Program, Source, Wanted, from_file, recognize_quickly, start_of,
};
use super::super::paging::PAGE;
use super::super::{Hardware, Kind, Space};
use super::{Running, System, dos, extender, spaces};

/// Layers of a packed program that are followed. More than that is a program that makes code all the time.
const MOST_STAGES: usize = 32;
/// How often the program may do something that is no layer before it counts as one.
const MOST_LOOKS: usize = 200;
/// Programs that a program has hidden in its memory and that are saved with it.
const MOST_HIDDEN: usize = 16;
/// How long nothing new may run before the program counts as unpacked.
const QUIET: Duration = Duration::from_secs(4);
/// How often to look whether a program has started, where nothing tells what the guest runs.
const PULSE: Duration = Duration::from_millis(20);
/// How often to look at all programs, where that takes longer than looking at those that run now.
const FULL_LOOK: Duration = Duration::from_secs(1);

/// How long a system may need to load a program.
const TO_BEGIN: Duration = Duration::from_secs(30);
/// How long an unpacker may need for its last few instructions.
const LAST_STEPS: Duration = Duration::from_secs(2);
/// The memory in which DOS starts programs.
const SHARED: u64 = 640 << 10;

/// A moment at which the program ran code that it had just made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    pub entry: u64,
    pub start: u64,
    pub length: u64,
    /// Since the program was seen: when it started, or when the watch began if it was running already.
    pub after: Duration,
    /// The section of the program it is in.
    pub section: String,
    /// The stack was as empty as when the program began to run.
    pub is_level: bool,
    /// How many functions of libraries the code calls through places in the program that hold their addresses.
    pub outward: usize,
}

/// A file that was made.
#[derive(Debug, Clone)]
pub struct Kept {
    pub file: PathBuf,
    pub what: String,
    /// Where it was in memory.
    pub start: u64,
    pub length: u64,
    /// Where the original program begins, if that was seen.
    pub entry: Option<u64>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Unpacked {
    pub program: Running,
    pub stages: Vec<Stage>,
    /// The program itself comes first, then what it had hidden.
    pub kept: Vec<Kept>,
}

/// What is watched.
struct Target {
    space: Space,
    start: u64,
    length: u64,
    /// Without one, whatever was made is saved as it is.
    program: Option<Program>,
    /// Which pages its system fills from the file, if that is known.
    from_file: Vec<Hole>,
}

impl Target {
    /// Reads the headers again. Some programs come with the original ones, and others erase theirs.
    fn renew(&mut self, hardware: &Hardware) -> Result<()> {
        if let Some(program) = recognize_quickly(&Eyes::whole(hardware, self.space, self.start)?.source(), self.start) {
            self.length = program.length;
            self.program = Some(program);
        }
        Ok(())
    }

    fn section(&self, address: u64) -> String {
        let sections = self.program.iter().flat_map(|p| &p.sections);
        let found = sections.into_iter().find(|(_, start, length)| (*start..start + length).contains(&address));
        found.map(|s| s.0.clone()).unwrap_or_default()
    }
}

/// Which stage is the original program: the last time that a section was entered which had never run before. What
/// comes later in there is the program at work. An unpacker can call functions of the program before that, but it
/// jumps to the program itself with an empty stack. Layers of the unpacker look up few functions for themselves, and
/// for the program they fill in all it needs, so code that uses few of them is a layer.
fn original(stages: &[Stage]) -> Option<usize> {
    let most = stages.iter().map(|s| s.outward).max().unwrap_or(0);
    let all: Vec<_> = (0..stages.len()).filter(|i| stages[*i].outward * 4 >= most).collect();
    let has_level = all.iter().any(|i| stages[*i].is_level);
    let all: Vec<_> = all.into_iter().filter(|i| stages[*i].is_level || !has_level).collect();
    let is_first = |n: &usize| all[..*n].iter().all(|i| stages[*i].section != stages[all[*n]].section);
    match stages.iter().all(|s| s.section.is_empty()) {
        true => all.last().copied(),
        false => (0..all.len()).rev().find(is_first).map(|n| all[n]),
    }
}

impl Hardware {
    /// Saves what the program `wanted` unpacks, as a file that other tools open. If it is not running yet, this waits
    /// for it. The guest goes on afterwards as it was. `tell` is called with what is going on.
    pub fn unpack(&self, wanted: &str, timeout: Duration, tell: &dyn Fn(String)) -> Result<Unpacked> {
        let began = Instant::now();
        let deadline = began + timeout;
        let was_paused = self.is_paused()?;
        let has = |system: &System| system.programs.iter().any(|p| p.is_called(wanted));
        let result = (|| {
            let system = self.programs();
            let is_new = !system.as_ref().is_ok_and(has);
            let (program, mut target) = if is_new {
                ensure!(!was_paused, "No program '{wanted}' is running. The guest is paused, so none can start.");
                tell(format!("Waiting for {wanted} to start"));
                self.await_program(wanted, system.is_ok_and(|s| s.name == dos::NAME), deadline)?.with_context(|| {
                    let quick = " It may have ended too soon to be seen. Emulation, in the settings of the virtual machine, \
                                 can catch it.";
                    let quick = if self.has_debugger() { "" } else { quick };
                    format!("No program '{wanted}' has started. Waited {} seconds for it.{quick}", timeout.as_secs())
                })?
            } else {
                let program = system?.pick(wanted)?;
                let target = self.target(&program)?;
                (program, target)
            };
            tell(format!("Watching {}", program.name));
            // What comes later counts from here, and not from when the wait for it began.
            let seen = Instant::now();
            let (stages, kept) = self.follow(&program, &mut target, is_new, seen, deadline, tell)?;
            Ok(Unpacked { program, stages, kept })
        })();
        if !was_paused {
            self.go_on()?;
        }
        result
    }

    /// Pauses the guest as soon as a program called `wanted` has started.
    fn await_program(&self, wanted: &str, is_shared: bool, deadline: Instant) -> Result<Option<(Running, Target)>> {
        let mut seen: Option<Running> = None;
        let mut looked = Instant::now();
        let mut find = || {
            // Once it waits for something, it is not among those that run now.
            let is_time = looked.elapsed() > FULL_LOOK;
            if is_time {
                looked = Instant::now();
            }
            let Some(program) = self.started(wanted, is_time)?.or_else(|| seen.clone()) else { return Ok(None) };
            // While it starts, its system may not have said everything about it yet.
            let target = self.target(&program);

            Ok(target.ok().map(|target| (program.clone(), target)).or_else(|| {
                seen = Some(program);
                None
            }))
        };
        let left = || deadline.saturating_duration_since(Instant::now());
        if self.has_debugger() && !is_shared {
            return self.run_until_found(left(), find);
        }
        while !left().is_zero() {
            if is_shared {
                // Whatever is loaded there is new code when it starts, so this stops at its first instructions.
                self.run_until_fresh(Space::Physical, 0, SHARED, left())?;
            } else {
                std::thread::sleep(PULSE);
            }
            if let Some(found) = find()? {
                return Ok(Some(found));
            }
            self.go_on()?;
        }
        Ok(None)
    }

    /// Whether a program that shares its addresses with others is still there.
    fn is_left(&self, running: &Running) -> Result<bool> {
        let Some((start, _)) = running.part else { return Ok(true) };
        Ok(dos::loaded(&Eyes::new(self, running.space, start)?.source(), start).is_some())
    }

    /// Whether a program has not ended. While it ends, its system still lists it, but has given up its memory.
    fn is_running(&self, running: &Running) -> bool {
        // Some unpackers tell the program that it is somewhere else, but it is not nowhere.
        let has_memory = |p: &Running| p.image.is_some() || running.image.is_none();
        let is_same = |p: &Running| p.key() == running.key() && p.name == running.name && has_memory(p);
        self.programs().is_ok_and(|system| system.programs.iter().any(is_same))
    }

    /// The memory in which a program would unpack itself.
    fn target(&self, running: &Running) -> Result<Target> {
        let space = running.space;
        if let Some((start, length)) = running.part {
            let eyes = Eyes::new(self, space, start)?;
            let program = recognize_quickly(&eyes.source(), start);
            return Ok(Target { space, start, length, program, from_file: Vec::new() });
        }
        let eyes = Eyes::whole(self, space, 0)?;
        let source = eyes.source();
        if let Some(image) = running.image.or_else(|| spaces::main_image(&eyes, &source)) {
            // Systems load a page when it is needed, and the program may never need its headers. But its system has
            // read them.
            let head = running.entry.and_then(|entry| {
                let page = source.bytes(image, PAGE as usize);
                let known = page.and_then(|page| Some((start_of(&page, image, entry)?, page)));
                known.or_else(|| self.head_of(image, entry))
            });
            let image = head.as_ref().map_or(image, |h| h.0);
            let source = Source::new(|at, bytes| match &head {
                Some((_, head)) if at == image => {
                    bytes.copy_from_slice(head);
                    true
                }
                _ => source.copy_page(at, bytes),
            });
            let program = recognize_quickly(&source, image);
            let program = program.with_context(|| format!("The headers of {} are not in memory.", running.name))?;
            let from_file = from_file(&source, image);
            return Ok(Target {
                space,
                start: program.start,
                length: program.length,
                program: Some(program),
                from_file,
            });
        }
        ensure!(running.table().is_none(), "{} has no program with headers in memory.", running.name);
        // All of memory belongs to everybody there.
        let length = self.memory_end()?;
        Ok(Target { space: Space::Physical, start: 0, length, program: None, from_file: Vec::new() })
    }

    fn memory_end(&self) -> Result<u64> {
        let regions = self.map(false)?;
        let memory = regions.iter().filter(|r| r.kind == Kind::Ram);
        Ok(memory.map(|r| r.last).max().context("There is no memory.")? + 1)
    }

    /// The first page of the file of a program, which its system still has somewhere, and where the program begins.
    fn head_of(&self, image: u64, entry: u64) -> Option<(u64, Vec<u8>)> {
        const MOST_FILES: usize = 1 << 16;
        let eyes = Eyes::new(self, Space::Physical, 0).ok()?;
        let physical = eyes.source();
        let places = self.search(b"\x7FELF", 0..u64::MAX, MOST_FILES).ok()?;
        let mut pages =
            places.into_iter().filter(|at| at % PAGE == 0).filter_map(|at| physical.bytes(at, PAGE as usize));
        pages.find_map(|page| Some((start_of(&page, image, entry)?, page)))
    }

    fn follow(
        &self,
        running: &Running,
        target: &mut Target,
        is_new: bool,
        began: Instant,
        deadline: Instant,
        tell: &dyn Fn(String),
    ) -> Result<(Vec<Stage>, Vec<Kept>)> {
        let mut stages: Vec<Stage> = Vec::new();
        let mut best = None;
        let can_follow = self.has_debugger();
        if !can_follow {
            best = Some((self.settled(running, target, is_new, deadline)?, None));
        }
        let has_table = running.table().is_some();
        // Where the headers of the packed program say that it begins.
        let packed = target.program.as_ref().map(|p| p.entry);
        let pointer = target.program.as_ref().and_then(|p| p.pointer);
        // The end of everything it has written.
        let mut reach = target.start;
        let mut looks = 0;
        // A program for DOS can load a larger one above the first megabyte.
        let above = running.part.map(|(start, length)| (start + length)..extender::ABOVE);
        let chase = || match &above {
            Some(gap) => Ok(Chase::new(self, Space::Physical, target.start, self.memory_end()? - target.start)?
                .without(gap.clone())),
            None => Chase::new(self, target.space, target.start, target.length),
        };
        // That one, when it has its own code back, and what started it.
        let (mut large, mut larger) = (None, Vec::new());
        let stub = if is_new { self.beginning(running, target) } else { None };
        let mut chase = if can_follow { Some(chase()?) } else { None }.map(|c| {
            c.of_program(packed.filter(|_| has_table), target.from_file.clone(), pointer.filter(|_| has_table))
        });
        if let Some(chase) = chase.as_mut().filter(|_| is_new) {
            chase.reach_begin(deadline.saturating_duration_since(Instant::now()).min(TO_BEGIN))?;
        }
        while let Some(chase) = chase.as_mut().filter(|_| stages.len() < MOST_STAGES) {
            let left = deadline.saturating_duration_since(Instant::now());
            // The first layer of a program that has just started can take long.
            let patience = if stages.is_empty() && is_new { left } else { left.min(QUIET + began.elapsed() / 4) };
            if patience.is_zero() {
                break;
            }
            let Some(mut fresh) = chase.next(patience)? else { break };
            if !self.is_left(running)? {
                // Something else is in its memory now, such as the rest of the shell that DOS loads again.
                break;
            }
            looks += 1;
            if fresh.is_on_stack && looks < MOST_LOOKS {
                continue;
            }
            let (entry, start, length) = (fresh.entry, fresh.start, fresh.length);
            if entry >= extender::ABOVE && running.part.is_some() {
                let after = began.elapsed();
                let first = larger.first().map_or(fresh.stack, |s: &(Stage, _)| s.1);
                let (section, is_level) = ("above the first megabyte".to_owned(), first == fresh.stack);
                larger.push((Stage { entry, start, length, after, section, is_level, outward: 0 }, fresh.stack));
                tell(format!("{} runs a 32-bit program at {entry:#x}", running.name));
                if is_level {
                    large = Some((self.large_part(stub.as_deref(), &fresh)?, Some(entry)));
                }
                if larger.len() >= MOST_STAGES {
                    break;
                }
                continue;
            }
            reach = fresh.written.last().map_or(reach, |(_, last)| reach.max(last + 1));
            if running.table().is_some() {
                target.renew(self)?;
            }
            let (section, is_level, outward) =
                (target.section(entry), fresh.is_level, self.outward(target, start, length)?);
            stages.push(Stage { entry, start, length, after: began.elapsed(), section, is_level, outward });
            tell(format!("{} runs code it has made, at {entry:#x}", running.name));
            // Some unpackers bring back the original headers too, and those say where it begins. What ran now can be
            // the last piece of the unpacker, which removes the rest of it.
            let said =
                target.program.as_ref().map(|p| p.entry).filter(|e| Some(*e) != packed && running.table().is_some());
            let is_sure = match said {
                Some(said) if said != entry => {
                    let is_there = self.run_until(&[said], &[], LAST_STEPS)?.is_some();
                    self.halt()?;
                    if is_there {
                        let (section, after) = (target.section(said), began.elapsed());
                        stages.push(Stage { entry: said, start, length, after, section, is_level, outward });
                        fresh.entry = said;
                    }
                    is_there
                }
                said => said.is_some(),
            };
            // Now it is all there, and the program has not changed any of it yet.
            if is_sure || original(&stages) == Some(stages.len() - 1) {
                best = Some(self.taken(target, &fresh, reach - target.start)?);
            }

            if is_sure {
                break;
            }
        }
        if large.is_some() {
            best = large;
            stages.extend(larger.into_iter().map(|s| s.0));
            stages.sort_by_key(|s| s.after);
        }
        // Without anything to see, it can have been too late, and what it unpacked is there already.
        let has_program = target.program.is_some();
        if best.is_none() && has_program {
            self.halt()?;
            let mut extracted = self.whole(target).with_context(|| {
                format!(
                    "{} has ended, and it ran no code that it had made. It does not seem to be packed.",
                    running.name
                )
            })?;
            extracted.notes.push(
                "It ran no new code while it was watched. Either it is not packed, or it was unpacked already. Then the \
                 entry in its headers is the one of its unpacker. To get the original one, unpack it while it starts."
                    .into(),
            );
            best = Some((extracted, None));
        }
        let (extracted, entry) =
            best.with_context(|| format!("{} made no code while it was watched.", running.name))?;
        tell("Saving what it unpacked".into());
        let mut kept = Vec::new();
        let mut keep = |stem: &str, what: String, extracted: Extracted, entry| -> Result<()> {
            let file = self.keep(Some(&self.free_name(stem, extracted.extension)?), &extracted)?;
            let (start, length) = (extracted.start, extracted.length);
            kept.push(Kept { file, what, start, length, entry, notes: extracted.notes });
            Ok(())
        };
        let stem = running.name.rsplit_once('.').map_or(running.name.as_str(), |n| n.0);
        let what = target.program.as_ref().map_or_else(|| "Code it has made".into(), |p| p.what.clone());
        keep(&format!("{stem}-unpacked"), what, extracted, entry)?;
        if has_program && running.table().is_some() {
            self.halt()?;
            // It can have ended since. What was its memory belongs to others then, and is no part of it.
            let hidden = if self.is_running(running) { self.images(running) } else { Ok(Vec::new()) };
            let hidden = hidden.unwrap_or_default();
            // The kernel's half is the same for every program.
            let is_own = |start: u64| start >> 63 == target.start >> 63 && start != target.start;
            let hidden = hidden.into_iter().filter(|i| i.is_made && is_own(i.thing.start)).take(MOST_HIDDEN);
            for image in hidden {
                let start = image.thing.start;
                let wanted = Wanted { space: target.space, start, length: None, form: Form::Program, entry: None };
                // One that is damaged is no reason to give up the others.
                if let Ok(extracted) = self.extract(&wanted) {
                    keep(&format!("{stem}-hidden-{start:x}"), image.thing.what, extracted, None)?;
                }
            }
        }
        Ok((stages, kept))
    }

    /// A program for DOS as a file, if it is about to run its first instruction.
    fn beginning(&self, running: &Running, target: &Target) -> Option<Vec<u8>> {
        let (start, length) = running.part?;
        let entry = self.registers(0).ok()?.position();
        let entry = Some((start..start + length).contains(&entry).then_some(entry)?);
        let (space, form) = (target.space, Form::Program);
        Some(self.extract(&Wanted { space, start, length: None, form, entry }).ok()?.bytes)
    }

    /// How many functions of others the code there calls.
    fn outward(&self, target: &Target, start: u64, length: u64) -> Result<usize> {
        let Some((program, pointer)) = target.program.as_ref().and_then(|p| Some((p, p.pointer?))) else {
            return Ok(0);
        };
        let own = program.start..program.start + program.length;
        let eyes = Eyes::whole(self, target.space, start)?;
        Ok(calls::outward(&eyes.source(), start, length, own, pointer))
    }

    /// What a program has in memory after a while, where nothing tells when it has unpacked itself. It may be gone
    /// soon, so this looks more than once and keeps the last that was there.
    fn settled(&self, running: &Running, target: &mut Target, is_new: bool, deadline: Instant) -> Result<Extracted> {
        const WAITS: [Duration; 3] = [Duration::from_millis(300), Duration::from_secs(1), Duration::from_millis(2500)];
        ensure!(
            target.program.is_some() && running.table().is_some(),
            "Seeing what {} unpacks needs an emulated processor. In the virtual machine's settings, set hardware \
             acceleration to emulation.",
            running.name
        );
        let mut last = None;
        for wait in if is_new { &WAITS[..] } else { &[] } {
            self.go_on()?;
            std::thread::sleep((*wait).min(deadline.saturating_duration_since(Instant::now())));
            self.halt()?;
            let taken = if self.is_running(running) { self.whole(target).ok() } else { None };
            if taken.is_none() {
                break;
            }
            last = taken;
        }
        let mut extracted = match last {
            Some(extracted) => extracted,
            None => self.whole(target).with_context(|| {
                format!(
                    "{} has ended too soon. Emulation, in the settings of the virtual machine, can catch it.",
                    running.name
                )
            })?,
        };
        extracted.notes.push(
            "This guest runs on the real processor, so nothing could tell when it had unpacked itself. This is what it had \
             in memory after a while. The entry in its headers can be the one of its unpacker. To get the original one, \
             set hardware acceleration to emulation and unpack it while it starts."
                .into(),
        );
        Ok(extracted)
    }

    /// The program as it is in memory now.
    fn whole(&self, target: &mut Target) -> Result<Extracted> {
        target.renew(self)?;
        self.extract(&Wanted {
            space: target.space,
            start: target.start,
            length: None,
            form: Form::Program,
            entry: None,
        })
    }

    fn taken(&self, target: &Target, fresh: &Fresh, used: u64) -> Result<(Extracted, Option<u64>)> {
        let entry = Some(fresh.entry);
        // Late means that its system can have written elsewhere meanwhile, in memory that all share.
        let around = (fresh.start + fresh.length).saturating_sub(target.start);
        let used = if fresh.is_late && target.program.as_ref().is_some_and(Program::needs_segments) {
            used.min(around)
        } else {
            used
        };
        let wanted = match target.program {
            Some(_) => {
                Wanted { space: target.space, start: target.start, length: Some(used), form: Form::Program, entry }
            }
            None => Wanted {
                space: target.space,
                start: fresh.start,
                length: Some(fresh.length),
                form: Form::Raw,
                entry: None,
            },
        };
        let mut extracted = self.extract(&wanted)?;
        if fresh.is_late {
            let note = "The computer was too busy to stop the program right where it begins, so it has run a little of \
                        it. Its variables can be different from the start, and its beginning can be wrong. To be sure, \
                        unpack it again.";
            extracted.notes.push(note.into());
        }
        Ok((extracted, entry))
    }

    /// A name in the VM's folder that is not taken yet.
    fn free_name(&self, stem: &str, extension: &str) -> Result<String> {
        let folder = self.vm.capture_folder()?;
        let is_plain = |c: char| c.is_alphanumeric() || "-_ ".contains(c);
        let stem: String = stem.chars().map(|c| if is_plain(c) { c } else { '-' }).take(64).collect();
        let stem = stem.trim_matches([' ', '-']);
        let stem = if stem.is_empty() { "program" } else { stem };
        let names =
            std::iter::once(format!("{stem}.{extension}")).chain((2..).map(|n| format!("{stem}-{n}.{extension}")));
        Ok(names.into_iter().find(|n| !folder.join(n).exists()).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stages(sections: &[&str]) -> Vec<Stage> {
        let of = |(i, s): (usize, &&str)| Stage {
            entry: i as u64,
            start: 0,
            length: 0,
            after: Duration::ZERO,
            section: s.trim_end_matches('!').to_string(),
            is_level: s.ends_with('!'),
            outward: 0,
        };
        sections.iter().enumerate().map(of).collect()
    }

    #[test]
    fn the_original_program_is_the_last_section_to_come_alive() {
        assert_eq!(original(&stages(&["UPX0"])), Some(0));
        assert_eq!(original(&stages(&[".pack", ".pack", ".text", ".text", ".pack"])), Some(2));
        assert_eq!(original(&stages(&["", "", ""])), Some(2), "layers in a program without sections");
        assert_eq!(original(&stages(&["UPX0", "UPX0!"])), Some(1), "the unpacker has called a function first");
        assert_eq!(original(&stages(&["", "!", ""])), Some(1));
        assert_eq!(original(&[]), None);
        // The last layer only jumps back to the program, or it is a bit of code that the program makes.
        let mut stages = stages(&["", ".text!", ".tail!"]);
        for (stage, outward) in stages.iter_mut().zip([3, 80, 2]) {
            stage.outward = outward;
        }
        assert_eq!(original(&stages), Some(1));
    }
}
