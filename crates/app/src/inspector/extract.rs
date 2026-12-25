//! Choosing bytes and taking them out of the guest: how far something goes, as what it is saved, and waiting for
//! a program to unpack itself.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use emupilot_core::hardware::extract::{Examined, Extracted, FORMS, Form, Nature, Wanted, written};
use emupilot_core::hardware::{Kind, Space, parse_address};
use emupilot_winkit::clipboard::{self, Content};

use super::paint::size_text;
use super::{Inspector, Page, ROW, Spot, State, engine};
use crate::dialogs::prompt;
use crate::win::{Pick, pick_one};

/// How long a program gets to unpack itself.
const PATIENCE: Duration = Duration::from_secs(60);
/// More than this belongs in a file.
const MOST_COPIED: u64 = 1 << 20;

/// What a sheet over the page offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Offer {
    /// Places to select up to.
    Ends,
    /// Kinds of files.
    Forms,
    /// What runs in the guest.
    Programs,
    /// What one of these has in memory.
    Images,
    /// The files that unpacking one has made.
    Kept,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Sheet {
    pub offer: Offer,
    /// The row that Enter takes.
    pub picked: usize,
    /// The first row that is visible.
    pub first: usize,
}

/// Where a program that has unpacked itself really begins.
#[derive(Debug, Clone, Copy)]
pub(super) struct Caught {
    space: Space,
    entry: u64,
}

pub enum Destination {
    /// The user picks one if none is named.
    File(Option<PathBuf>),
    Clipboard,
}

impl State {
    /// First address and length of the selection. One byte alone is only the cursor.
    pub(super) fn selected(&self) -> Option<(u64, u64)> {
        let hex = self.shown_hex()?;
        hex.selection().map(|(first, last)| (first, (last - first).saturating_add(1)))
    }

    /// What would be extracted: the selection, or else what was recognized at the cursor.
    pub(super) fn wanted(&self) -> Option<(u64, u64)> {
        let whole = || match self.page {
            Page::Memory => self.examined.thing.as_ref().map(|t| (t.start, t.length)),
            _ => self.shown_hex().map(|h| (h.base, h.bytes.len() as u64)).filter(|w| w.1 > 0),
        };
        self.selected().or_else(whole)
    }

    /// The forms that make sense, the most useful one first.
    pub(super) fn forms(&self) -> Vec<Form> {
        let nature = self.examined.thing.as_ref().map(|t| &t.nature);
        let in_memory = self.page == Page::Memory;
        let suits = |form: Form| match form {
            Form::Program => in_memory && matches!(nature, Some(Nature::Program(_))),
            Form::Unpacked => in_memory && matches!(nature, Some(Nature::Packed(_))),
            Form::Code => in_memory,
            _ => true,
        };
        FORMS.iter().map(|f| f.form).filter(|f| suits(*f)).collect()
    }

    /// The rows of the sheet.
    pub(super) fn offers(&self) -> Vec<Spot> {
        match self.sheet.map(|s| s.offer) {
            None => Vec::new(),
            Some(Offer::Ends) => (0..self.examined.ends.len()).map(Spot::End).chain([Spot::EndAt]).collect(),
            Some(Offer::Forms) => self.forms().into_iter().map(Spot::Extract).collect(),
            Some(Offer::Programs) => (0..self.programs.list().len()).map(Spot::Images).collect(),
            Some(Offer::Images) => (0..self.programs.images.len()).map(Spot::Image).collect(),
            Some(Offer::Kept) => {
                let count = self.programs.unpacked.as_ref().map_or(0, |u| u.kept.len());
                (0..count).map(Spot::Reveal).collect()
            }
        }
    }

    fn open(&mut self, offer: Offer) {
        if offer == Offer::Forms && self.wanted().is_none() {
            let text =
                "Nothing is known about this place. Select the bytes to extract first, with the mouse or Select To.";
            return self.say(text);
        }
        self.sheet = Some(Sheet { offer, picked: 0, first: 0 });
    }

    /// Moves the choice in the sheet by some rows, of which `visible` fit, and keeps it in sight.
    pub(super) fn pick_next(&mut self, by: isize, visible: usize) {
        let last = self.offers().len().saturating_sub(1);
        let Some(sheet) = &mut self.sheet else { return };
        sheet.picked = sheet.picked.saturating_add_signed(by).min(last);
        sheet.first = sheet.first.clamp((sheet.picked + 1).saturating_sub(visible.max(1)), sheet.picked);
    }

    /// Moves the rows of the sheet, of which `visible` fit.
    pub(super) fn scroll_sheet(&mut self, by: isize, visible: usize) {
        let most = self.offers().len().saturating_sub(visible);
        let Some(sheet) = &mut self.sheet else { return };
        sheet.first = sheet.first.saturating_add_signed(by).min(most);
    }

    /// Selects bytes and shows the last of them.
    fn select(&mut self, start: u64, length: u64, rows: usize) {
        let last = start.saturating_add(length - 1);
        self.memory.mark(start, last);
        let row = ROW as u64;
        let above = (rows.max(1) as u64 - 1).min((last - start) / row) * row;
        self.at = (last & !(row - 1)).saturating_sub(above);
    }

    /// A name for a file with what is on the page.
    fn file_name(&self, start: u64) -> String {
        let name = match self.page {
            Page::Devices => self.devices.get(self.device).map(|d| format!("config-{}", d.place)),
            Page::Firmware => self.firmware.get(self.piece).map(|p| p.name.clone()),
            _ => None,
        };
        let name = name.unwrap_or_else(|| format!("memory-{start:x}"));
        name.trim().chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect()
    }
}

/// The last address someone has typed, or a length with a plus sign.
fn last_of(text: &str, start: u64) -> Result<u64> {
    let last = match text.trim().strip_prefix('+') {
        Some(length) => {
            let more = parse_address(length.trim())?.checked_sub(1).context("Enter a length of at least 1.")?;
            start.checked_add(more).context("This goes beyond the last address.")?
        }
        None => parse_address(text)?,
    };
    ensure!(last >= start, "The end is before {start:#x}, where the selection starts.");
    Ok(last)
}

impl Inspector {
    /// Finds out what is at the start of the selection or the cursor, and then offers what can be done about it.
    pub(super) fn offer(&self, offer: Offer) {
        let (at, target) = {
            let mut s = self.state.borrow_mut();
            if !s.is_ready() {
                return;
            }
            if s.page != Page::Memory {
                s.examined = Examined::default();
                return if offer == Offer::Forms {
                    s.open(offer)
                };
            }
            s.busy = Some("Finding out what is there".into());
            (s.selected().map_or(s.memory.cursor, |w| w.0), s.space())
        };
        self.ask(
            move |vm| engine(vm)?.examine(target, at),
            move |i, result| {
                let mut s = i.state.borrow_mut();
                s.busy = None;
                match result {
                    Ok(found) => {
                        s.examined = found;
                        s.say("");
                        s.open(offer);
                    }
                    Err(e) => s.complain(format!("{e:#}")),
                }
            },
        );
    }

    pub(super) fn select_end(&self, index: usize) {
        let end = self.state.borrow().examined.ends.get(index).cloned();
        let Some(end) = end else { return };
        self.select_and_show(end.start, end.length, &end.what);
    }

    fn select_and_show(&self, start: u64, length: u64, what: &str) {
        self.state.borrow_mut().select(start, length, self.rows.get());
        self.look(true);
        self.state.borrow_mut().say(format!("Selected {}. {what}.", size_text(length)));
    }

    pub(super) fn ask_for_end(&self) {
        let start = {
            let s = self.state.borrow();
            s.selected().map_or(s.memory.cursor, |w| w.0)
        };
        let label = "Last address, or a length such as +0x1000:";
        let check = |text: &str| last_of(text, start).map(drop);
        if let Some(text) = prompt(self.hwnd(), "Select To", label, "+", check)
            && let Ok(last) = last_of(&text, start)
        {
            self.select_and_show(start, (last - start).saturating_add(1), &format!("It ends at {last:#x}"));
        }
    }

    /// Goes to the start or the end of the selection, and without one to that of the memory around the cursor.
    /// `extend` selects up to there.
    pub(super) fn seek(&self, to_end: bool, extend: bool) {
        {
            let mut s = self.state.borrow_mut();
            if s.page != Page::Memory {
                let rows = self.other_rows.get();
                let Some(hex) = s.hex().filter(|h| !h.bytes.is_empty()) else { return };
                let last = hex.bytes.len() as u64 - 1;
                hex.go(if to_end { last } else { 0 }, extend);
                s.skipped = if to_end { (last as usize / ROW + 1).saturating_sub(rows) } else { 0 };
                return;
            }
            let row = ROW as u64;
            let view = |at: u64| if to_end { at.saturating_sub(row * (self.rows.get().max(1) as u64 - 1)) } else { at };
            let to = match s.memory.selection().filter(|_| !extend) {
                Some((first, last)) => {
                    if to_end {
                        last
                    } else {
                        first
                    }
                }
                None => {
                    let place = s.about.as_ref().map(|a| a.physical).filter(|_| !s.virtually);
                    let region = place.and_then(|p| s.map.iter().find(|r| r.start <= p && p <= r.last));
                    let Some((first, last)) = region.map(|r| (r.start, r.last)) else {
                        drop(s);
                        // Of virtual memory only a search can tell.
                        return self.offer(Offer::Ends);
                    };
                    let to = if to_end { last } else { first };
                    s.memory.go(to, extend);
                    to
                }
            };
            s.at = view(to & !(row - 1));
        }
        self.look(true);
    }

    pub(super) fn take(&self, form: Form, to: Destination) {
        let (local, start, length, target, entry, name) = {
            let mut s = self.state.borrow_mut();
            let Some((start, length)) = s.wanted().filter(|_| s.is_ready()) else { return };
            if matches!(to, Destination::Clipboard) && length > MOST_COPIED {
                let most = size_text(MOST_COPIED);
                return s.complain(format!("Up to {most} can be copied. Save this as a file instead."));
            }
            let thing = s.examined.thing.as_ref().filter(|_| form == Form::Program);
            let caught = s.caught.filter(|c| c.space == s.space());
            let entry = thing.zip(caught).map(|(t, c)| (t, c.entry));
            let entry = entry.filter(|(t, e)| e.checked_sub(t.start).is_some_and(|o| o < t.length)).map(|e| e.1);
            let local = (s.page != Page::Memory).then(|| {
                let hex = s.shown_hex()?;
                let from = start.checked_sub(hex.base)? as usize;
                Some(hex.bytes.get(from..from + length as usize)?.to_vec())
            });
            let is_table = s.page == Page::Firmware && s.selected().is_none() && {
                s.firmware.get(s.piece).is_some_and(|p| p.detail.starts_with("ACPI"))
            };
            let target = s.space();
            s.busy = Some("Extracting".into());
            (local.map(|l| (l.unwrap_or_default(), is_table)), start, length, target, entry, s.file_name(start))
        };
        self.repaint();
        self.ask(
            move |vm| match local {
                Some((bytes, is_table)) => {
                    let extension = if is_table && form == Form::Raw { "aml" } else { form.about().extension };
                    let bytes = written(form, &bytes, start).context("This needs to be in memory.")?;
                    Ok(Extracted { bytes, extension, start, length, notes: Vec::new() })
                }
                None => {
                    let whole = matches!(form, Form::Program | Form::Unpacked);
                    let length = (!whole).then_some(length);
                    engine(vm)?.extract(&Wanted { space: target, start, length, form, entry })
                }
            },
            move |i, result| i.finish(form, &name, result, to),
        );
    }

    /// Delivers what was extracted and says how that went.
    pub(super) fn finish(&self, form: Form, name: &str, result: Result<Extracted>, to: Destination) {
        self.state.borrow_mut().busy = None;
        let said = result.and_then(|e| self.hand_over(form, name, &e, to));
        let mut s = self.state.borrow_mut();
        match said {
            Ok(Some(text)) => s.say(text),
            Ok(None) => {}
            Err(e) => s.complain(format!("{e:#}")),
        }
    }

    /// Returns what to say, or `None` if the user has thought better of it.
    fn hand_over(&self, form: Form, name: &str, extracted: &Extracted, to: Destination) -> Result<Option<String>> {
        let label = form.about().label;
        let path = match to {
            Destination::Clipboard => {
                let text = String::from_utf8_lossy(&extracted.bytes).into_owned();
                clipboard::write(self.hwnd(), &Content::Text(text)).context("Copying did not work")?;
                return Ok(Some(format!("Copied {} as {label}.", size_text(extracted.length))));
            }
            Destination::File(Some(path)) => path,
            Destination::File(None) => {
                let extension = extracted.extension;
                let (name, pattern) = (format!("{name}.{extension}"), format!("*.{extension}"));
                let pick = Pick::Save { name: &name, filter: (label, &pattern), extension };
                match pick_one(self.hwnd(), &format!("Extract As {label}"), pick, None) {
                    Some(path) => path,
                    None => return Ok(None),
                }
            }
        };
        std::fs::write(&path, &extracted.bytes).with_context(|| format!("Writing {} did not work", path.display()))?;
        let size = size_text(extracted.bytes.len() as u64);
        let said = [format!("Saved {size} as {}.", path.display())];
        Ok(Some(said.iter().chain(&extracted.notes).map(String::as_str).collect::<Vec<_>>().join(" ")))
    }

    /// Lets the guest run until code executes that it has only just written, and selects that.
    pub(super) fn catch(&self) {
        if !self.is_emulated() {
            let text = "Seeing what is executed needs an emulated processor. Choose emulation for hardware acceleration in \
                        the virtual machine's settings.";
            return self.state.borrow_mut().say(text);
        }
        let (range, cursor, target) = {
            let s = self.state.borrow();
            (s.selected(), s.memory.cursor, s.space())
        };
        self.act(
            "Running until unpacked code begins",
            move |vm| {
                let hardware = engine(vm)?;
                let (start, length) = match range {
                    Some(range) => range,
                    None => {
                        let thing = hardware.examine(target, cursor)?.thing;
                        let program = thing.filter(|t| matches!(&t.nature, Nature::Program(p) if p.is_loaded));
                        let program = program.context(
                            "No program is recognized at the cursor. Select the memory where the code will appear.",
                        )?;
                        (program.start, program.length)
                    }
                };
                hardware.run_until_fresh(target, start, length, PATIENCE)
            },
            move |s, fresh| {
                let Some(fresh) = fresh else {
                    return format!("No newly written code was executed within {} seconds.", PATIENCE.as_secs());
                };
                let last = fresh.start + (fresh.length - 1);
                s.memory.mark(fresh.start, last);
                let is_inside = (fresh.start..=last).contains(&fresh.entry);
                s.at = if is_inside { fresh.entry } else { fresh.start } & !(ROW as u64 - 1);
                s.caught = Some(Caught { space: target, entry: fresh.entry });
                format!(
                    "Unpacked code began to run at {:#x}. The {} written around it are selected, and Extract As keeps \
                     that entry point.",
                    fresh.entry,
                    size_text(fresh.length)
                )
            },
        );
    }

    /// Whether the page has bytes that could be extracted.
    pub(super) fn can_extract(&self) -> bool {
        let s = self.state.borrow();
        match s.page {
            Page::Memory => s.about.as_ref().is_none_or(|a| a.kind != Kind::Device),
            Page::Devices | Page::Firmware => true,
            _ => false,
        }
    }
}

#[cfg(test)]
impl Inspector {
    /// First address and length of the selection.
    pub fn selection(&self) -> Option<(u64, u64)> {
        self.state.borrow().selected()
    }

    /// What the sheet offers to select up to.
    pub fn ends(&self) -> Vec<String> {
        self.state.borrow().examined.ends.iter().map(|e| e.what.clone()).collect()
    }

    pub fn save(&self, form: Form, file: PathBuf) {
        self.state.borrow_mut().sheet = None;
        self.take(form, Destination::File(Some(file)));
    }

    /// Drags the mouse from one byte to another, both on display.
    pub fn drag(&self, from: u64, to: u64) {
        use windows::Win32::UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE};
        let g = self.grid.get();
        let place = |address: u64| {
            let (line, column) = ((address - g.base) as usize / ROW, (address - g.base) as usize % ROW);
            let x = g.bytes + g.cell * (column * 3 + (column >= 8) as usize) as f32 + g.cell;
            let y = g.area.y + g.row * (line as f32 + 0.5);
            (y as isize) << 16 | x as isize
        };
        crate::win::send(self.hwnd(), WM_LBUTTONDOWN, 1, place(from));
        crate::win::send(self.hwnd(), WM_MOUSEMOVE, 1, place(to));
        crate::win::send(self.hwnd(), WM_LBUTTONUP, 0, place(to));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_is_an_address_or_a_length() {
        assert_eq!(last_of("0x1FFF", 0x1000).unwrap(), 0x1FFF);
        assert_eq!(last_of("+0x10", 0x1000).unwrap(), 0x100F);
        assert_eq!(last_of(" + 1 ", 0x1000).unwrap(), 0x1000);
        for wrong in ["", "+", "+0", "0xFFF", "+0xFFFFFFFFFFFFFFFF"] {
            assert!(last_of(wrong, 0x1000).is_err(), "{wrong:?}");
        }
    }
}
