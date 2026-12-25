//! The programs that run in the guest, by name: what each has in memory, and what one unpacks.

use std::time::{Duration, Instant};

use emupilot_core::hardware::Space;
use emupilot_core::hardware::extract::{Form, Image, Wanted};
use emupilot_core::hardware::running::{Running, System, Unpacked};

use super::extract::{Destination, Offer, Sheet};
use super::paint::size_text;
use super::{Inspector, Page, State, engine, find};
use crate::dialogs::prompt;
use crate::win::{on_ui, reveal_in_explorer};

/// How long a program gets to start and to unpack itself.
const PATIENCE: Duration = Duration::from_secs(120);
/// How often the list is brought up to date.
const PULSE: Duration = Duration::from_secs(2);

/// Whose memory is on display, if it is not that of what a processor runs right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Seen {
    pub name: String,
    /// What the engine calls it.
    pub key: String,
    pub table: u64,
}

#[derive(Default)]
pub(super) struct Programs {
    pub system: System,
    /// Whether this is the list of what runs, and not one from before.
    pub is_known: bool,
    /// When that was found out, and how long it took.
    looked: Option<(Instant, Duration)>,
    /// The one whose parts are listed.
    pub chosen: Option<Running>,
    pub images: Vec<Image>,
    pub unpacked: Option<Unpacked>,
}

impl Programs {
    pub fn list(&self) -> &[Running] {
        &self.system.programs
    }

    /// Whether it is time to look again. Some systems have to be searched for, which should not keep the guest busy.
    pub fn is_due(&self) -> bool {
        self.looked.is_some_and(|(when, took)| when.elapsed() > PULSE.max(took * 20))
    }
}

impl State {
    /// How the memory on display is seen.
    pub(super) fn space(&self) -> Space {
        match &self.seen {
            _ if !self.virtually => Space::Physical,
            seen => Space::Virtual { cpu: self.cpu, table: seen.as_ref().map(|s| s.table) },
        }
    }

    fn open_programs(&mut self, offer: Offer) {
        self.sheet = Some(Sheet { offer, picked: 0, first: 0 });
    }

    /// Takes a new list. Programs come and go, and the chosen row stays the same one.
    fn take_programs(&mut self, system: System) {
        let picked = self.sheet.filter(|s| s.offer == Offer::Programs);
        let key = picked.and_then(|s| self.programs.list().get(s.picked)).map(Running::key);
        self.programs.system = system;
        self.programs.is_known = true;
        let place = key.and_then(|key| self.programs.list().iter().position(|p| p.key() == key));
        let last = self.programs.list().len().saturating_sub(1);
        match &mut self.sheet {
            Some(sheet) if sheet.offer == Offer::Programs => sheet.picked = place.unwrap_or(sheet.picked).min(last),
            sheet => *sheet = Some(Sheet { offer: Offer::Programs, picked: 0, first: 0 }),
        }
    }
}

fn plural(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

/// What to say once a program has been taken apart.
fn summary(unpacked: &Unpacked) -> String {
    let Some(first) = unpacked.kept.first() else { return format!("{} left nothing.", unpacked.program.name) };
    let entry = first.entry.map(|e| format!(" It really begins at {e:#x}.")).unwrap_or_default();
    let notes = first.notes.iter().map(|n| format!(" {n}")).collect::<String>();
    format!("Saved {} of {}.{entry}{notes}", plural(unpacked.kept.len(), "file"), unpacked.program.name)
}

impl Inspector {
    /// Opens the page, or goes back to its list.
    pub(super) fn show_programs(&self) {
        let is_here = self.state.borrow().page == Page::Programs;
        if !is_here {
            return self.show_page(Page::Programs);
        }
        {
            let mut s = self.state.borrow_mut();
            let place = s.programs.chosen.as_ref().map(Running::key);
            let picked = place.and_then(|key| s.programs.list().iter().position(|p| p.key() == key)).unwrap_or(0);
            // The painter brings it in sight.
            s.sheet = Some(Sheet { offer: Offer::Programs, picked, first: picked });
        }
        self.look(true);
    }

    pub(super) fn look_at_programs(&self, asked: bool) {
        {
            let mut s = self.state.borrow_mut();
            // What was found about one of them stays as it is.
            if s.sheet.is_some_and(|sheet| sheet.offer != Offer::Programs) {
                return;
            }
            if asked && s.sheet.is_none() && s.programs.is_known {
                s.open_programs(Offer::Programs);
            }
        }
        self.look_at(
            |vm| {
                let began = Instant::now();
                Ok((engine(vm)?.programs()?, began.elapsed()))
            },
            |s, (system, took)| {
                s.programs.looked = Some((Instant::now(), took));
                // The user may have chosen one in the meantime.
                if s.sheet.is_none_or(|sheet| sheet.offer == Offer::Programs) {
                    s.take_programs(system);
                }
            },
        );
    }

    /// Lists what one of the programs has in memory.
    pub(super) fn show_images(&self, index: usize) {
        let running = self.state.borrow().programs.list().get(index).cloned();
        let Some(running) = running else { return };
        let (name, chosen) = (running.name.clone(), Some(running.clone()));
        self.act(
            format!("Looking at {name}"),
            move |vm| engine(vm)?.images(&running),
            move |s, images| {
                let said = match images.len() {
                    0 => format!("Nothing that {name} has in memory was recognized."),
                    1 => format!("{name} has one program in memory."),
                    count => format!("{name} has {count} programs and libraries in memory."),
                };
                (s.programs.images, s.programs.chosen) = (images, chosen);
                s.open_programs(Offer::Images);
                said
            },
        );
    }

    /// Shows one of these in memory, as its program sees it, and selects all of it.
    pub(super) fn show_image(&self, index: usize) {
        let (start, length, what, space, seen) = {
            let s = self.state.borrow();
            let Some(running) = s.programs.chosen.clone() else { return };
            let Some((start, length, what)) =
                s.programs.images.get(index).map(|i| (i.thing.start, i.thing.length.max(1), i.thing.what.clone()))
            else {
                return;
            };
            let seen = running.table().map(|table| Seen { key: running.key(), name: running.name.clone(), table });
            (start, length, what, running.space, seen)
        };
        self.show_in(start, space != Space::Physical, seen);
        let mut s = self.state.borrow_mut();
        // The cursor stays at the start, where the program begins.
        s.memory.mark(start.saturating_add(length - 1), start);
        s.say(format!("Selected {}. {what}.", size_text(length)));
    }

    /// Saves one of them as a file, wherever the user wants it.
    pub(super) fn save_image(&self, index: usize) {
        let (wanted, name) = {
            let mut s = self.state.borrow_mut();
            let (Some(running), Some(image), true) =
                (s.programs.chosen.clone(), s.programs.images.get(index), s.is_ready())
            else {
                return;
            };
            let (space, start) = (running.space, image.thing.start);
            s.busy = Some("Saving".into());
            let stem = running.name.rsplit_once('.').map_or(running.name.as_str(), |n| n.0).to_owned();
            (Wanted { space, start, length: None, form: Form::Program, entry: None }, format!("{stem}-{start:x}"))
        };
        self.ask(
            move |vm| engine(vm)?.extract(&wanted),
            move |i, result| i.finish(Form::Program, &name, result, Destination::File(None)),
        );
    }

    /// Unpacks one from the list, or without a place in there the one whose parts are listed.
    pub(super) fn unpack(&self, index: Option<usize>) {
        let key = {
            let s = self.state.borrow();
            let running = match index {
                Some(index) => s.programs.list().get(index),
                None => s.programs.chosen.as_ref(),
            };
            running.map(|p| (p.key(), p.name.clone()))
        };
        if let Some((key, name)) = key {
            self.unpack_called(key, name);
        }
    }

    /// Asks for the name of a program that need not have been started yet.
    pub(super) fn unpack_later(&self) {
        let label = "Name of the program. Start it in the guest once this waits:";
        let check = |text: &str| {
            anyhow::ensure!(!text.trim().is_empty(), "Enter the name of a program, such as setup.exe.");
            Ok(())
        };
        if let Some(name) = prompt(self.hwnd(), "Unpack a Program", label, "", check) {
            self.unpack_called(name.trim().to_owned(), name.trim().to_owned());
        }
    }

    pub(super) fn unpack_called(&self, key: String, name: String) {
        let serial = self.serial;
        // What is going on takes the place of this as soon as there is something to tell.
        let tell = move |step: String| {
            on_ui(move || {
                if let Some(inspector) = find(serial) {
                    if let Some(busy) = &mut inspector.state.borrow_mut().busy {
                        *busy = step;
                    }
                    inspector.repaint();
                }
            });
        };
        self.act(
            format!("Unpacking {name}"),
            move |vm| engine(vm)?.unpack(&key, PATIENCE, &tell),
            |s, unpacked| {
                let said = summary(&unpacked);
                s.programs.unpacked = Some(unpacked);
                s.open_programs(Offer::Kept);
                said
            },
        );
    }

    /// Shows a file that was made in its folder.
    pub(super) fn reveal(&self, index: usize) {
        let s = self.state.borrow();
        if let Some(kept) = s.programs.unpacked.as_ref().and_then(|u| u.kept.get(index)) {
            reveal_in_explorer(&kept.file);
        }
    }
}

#[cfg(test)]
impl Inspector {
    /// Opens the sheet as if this had been found.
    pub fn pretend(&self, system: System, images: Vec<Image>, unpacked: Option<Unpacked>) {
        {
            let mut s = self.state.borrow_mut();
            let offer = if unpacked.is_some() { Offer::Kept } else { Offer::Programs };
            // Nothing takes its place as long as nobody asks.
            s.halted = true;
            s.programs = Programs { system, images, unpacked, is_known: true, ..Programs::default() };
            s.open_programs(offer);
        }
        self.repaint();
    }

    pub fn pretend_images(&self, chosen: usize) {
        {
            let mut s = self.state.borrow_mut();
            s.programs.chosen = s.programs.list().get(chosen).cloned();
            s.open_programs(Offer::Images);
        }
        self.repaint();
    }

    pub fn last_look(&self) -> Option<Instant> {
        self.state.borrow().programs.looked.map(|l| l.0)
    }

    /// The program whose memory is on display.
    pub fn seen(&self) -> Option<String> {
        self.state.borrow().seen.as_ref().map(|s| s.name.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use emupilot_core::hardware::running::{Kept, Running};

    use super::*;

    #[test]
    fn what_was_unpacked_is_summed_up() {
        let program = Running {
            name: "setup.exe".into(),
            id: Some(4),
            space: Space::Physical,
            cpu: None,
            command: String::new(),
            image: None,
            entry: None,
            part: None,
            record: None,
        };
        let kept = |entry| Kept {
            file: PathBuf::from("a"),
            what: String::new(),
            start: 0,
            length: 1,
            entry,
            notes: vec!["2 pages are missing.".into()],
        };
        let unpacked = |kept| Unpacked { program: program.clone(), stages: Vec::new(), kept };
        let said = summary(&unpacked(vec![kept(Some(0x401000)), kept(None)]));
        assert_eq!(said, "Saved 2 files of setup.exe. It really begins at 0x401000. 2 pages are missing.");
        assert_eq!(summary(&unpacked(vec![kept(None)])), "Saved 1 file of setup.exe. 2 pages are missing.");
        assert_eq!(summary(&unpacked(Vec::new())), "setup.exe left nothing.");
    }
}
