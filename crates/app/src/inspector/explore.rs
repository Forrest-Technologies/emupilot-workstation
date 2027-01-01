//! The machine in words, as agents see it too: places with a path, what their parts mean, and what was changed
//! about them by whom.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use emupilot_core::hardware::atlas::{Change, Difference, Field, Place, Plan, Slide};
use emupilot_core::hardware::running::Baseline;
use emupilot_core::hardware::{Hardware, mapped_size, parse_address};
use emupilot_core::model::Arch;

use super::hex::GLOW;
use super::{Inspector, ONLY_LOOKS, Page, engine};
use crate::dialogs::prompt;
use crate::win::{Pick, pick_one};

const MOST_FOUND: usize = 200;

/// Where the user is in the machine, and what waits to be changed.
pub(super) struct Explorer {
    /// Paths the user went along.
    trail: Vec<String>,
    /// The one on display.
    step: usize,
    pub place: Option<Place>,
    /// One pinned map per inspector. Compute differences on refresh, not on every repaint.
    baseline: Option<Baseline>,
    pub coverage: String,
    /// Why there is nothing to see.
    pub problem: String,
    /// The place is a list of what was found.
    is_result: bool,
    /// Registers of a device were read for it, which does not happen again by itself.
    was_touched: bool,
    /// The field that is explained.
    pub chosen: Option<String>,
    pub lit: HashMap<String, Instant>,
    pub plans: Vec<Plan>,
    /// When the last look ended, and how long it took.
    looked: (Instant, Duration),
    pub changes: Vec<Change>,
    pub marks: Vec<String>,
    /// What is different from a mark.
    pub compared: Option<(String, Vec<Difference>)>,
}

impl Default for Explorer {
    fn default() -> Self {
        Self {
            trail: vec![String::new()],
            step: 0,
            place: None,
            baseline: None,
            coverage: String::new(),
            problem: String::new(),
            is_result: false,
            was_touched: false,
            chosen: None,
            lit: HashMap::new(),
            plans: Vec::new(),
            looked: (Instant::now(), Duration::ZERO),
            changes: Vec::new(),
            marks: Vec::new(),
            compared: None,
        }
    }
}

impl Explorer {
    pub fn path(&self) -> &str {
        &self.trail[self.step]
    }

    pub fn can_go(&self, back: bool) -> bool {
        if back { self.step > 0 || self.is_result } else { self.step + 1 < self.trail.len() }
    }

    fn go(&mut self, path: &str) {
        if path != self.path() || self.is_result {
            self.trail.truncate(self.step + 1);
            self.trail.push(path.to_owned());
            self.step += 1;
        }
        self.leave();
    }

    /// Drops what is only true about the place on display.
    fn leave(&mut self) {
        (self.place, self.chosen) = (None, None);
        (self.is_result, self.was_touched) = (false, false);
        self.problem.clear();
        self.lit.clear();
        self.coverage.clear();
    }

    /// Takes in what is there now. What was different before starts to glow.
    fn take(&mut self, place: Place, now: Instant) {
        self.lit.retain(|_, since| now.duration_since(*since) < GLOW);
        if let Some(old) = self.place.as_ref().filter(|p| p.path == place.path) {
            let fields = place.fields.iter().zip(&old.fields).filter(|(a, b)| a.name == b.name && a.value != b.value);
            let inside = place.inside.iter().zip(&old.inside).filter(|(a, b)| a.path == b.path && a.about != b.about);
            self.lit.extend(fields.map(|(f, _)| (f.name.clone(), now)));
            self.lit.extend(inside.map(|(e, _)| (e.path.clone(), now)));
        }
        // It can have been asked for by a shorter name.
        self.trail[self.step] = place.path.clone();
        self.place = Some(place);
        self.compare_coverage();
        self.problem.clear();
    }

    pub fn has_baseline(&self) -> bool {
        self.baseline.is_some()
    }

    pub fn pin_baseline(&mut self) {
        let Some(sample) = self.place.as_ref().and_then(|p| p.footprint.as_ref()) else { return };
        if let Some(base) = Baseline::pin(sample) {
            self.baseline = Some(base);
            self.compare_coverage();
        }
    }

    pub fn clear_baseline(&mut self) {
        self.baseline = None;
        self.coverage.clear();
    }

    fn compare_coverage(&mut self) {
        self.coverage.clear();
        let Some(current) = self.place.as_ref().and_then(|p| p.footprint.as_ref()) else { return };
        let Some(base) = &mut self.baseline else { return };
        let changes = base.observe(current);
        self.coverage = coverage_text(base.mapped(), base.peak(), current.footprint.partial, changes);
    }

    pub fn field(&self) -> Option<&Field> {
        let chosen = self.chosen.as_ref()?;
        self.place.as_ref()?.fields.iter().find(|f| f.name == *chosen)
    }

    /// The change that waits for a field of the place on display.
    pub fn planned(&self, field: &str) -> Option<&Plan> {
        let place = &self.place.as_ref()?.path;
        self.plans.iter().find(|p| p.path.strip_prefix(place.as_str()).and_then(|p| p.strip_prefix('/')) == Some(field))
    }

    /// Whether to look again now without being asked. What takes long to find out is looked at less often.
    pub fn is_due(&self, arch: Arch, now: Instant) -> bool {
        // The system registers of ARM processors can only be read while they stand still.
        let is_passive = arch == Arch::X86_64 || !self.path().starts_with("cpu") && !self.path().is_empty();
        let (since, took) = self.looked;
        !self.is_result && !self.was_touched && is_passive && now.saturating_duration_since(since) > took * 8
    }

    /// What was read from a device stays until the user asks for something else.
    pub fn has_read_device(&self) -> bool {
        self.was_touched
    }

    pub fn is_glowing(&self, now: Instant) -> bool {
        self.lit.values().any(|t| now.saturating_duration_since(*t) < GLOW)
    }

    /// Memory that the place on display is about, as an address and the processor that sees it there.
    pub fn memory(&self) -> Option<(u64, Option<u32>)> {
        let parts: Vec<&str> = self.path().split('/').collect();
        match parts[..] {
            ["physical", at, ..] => Some((parse_address(at).ok()?, None)),
            [cpu, "at", at, ..] => Some((parse_address(at).ok()?, Some(cpu.strip_prefix("cpu")?.parse().ok()?))),
            _ => None,
        }
    }
}

fn coverage_text(mapped: u128, peak: u128, partial: bool, changes: Option<(u128, u128)>) -> String {
    if partial {
        return "Comparison paused until a complete map is available.".into();
    }
    let Some((added, removed)) = changes else {
        return "The current program does not match the baseline.".into();
    };
    format!(
        "Baseline {}   ·   Peak {}   ·   Added {}   ·   Removed {}",
        mapped_size(mapped),
        mapped_size(peak),
        mapped_size(added),
        mapped_size(removed)
    )
}

/// The parts of a path with the path up to each.
pub(super) fn crumbs(path: &str) -> Vec<(&str, &str)> {
    let ends = path.match_indices('/').map(|(at, _)| at).chain([path.len()]);
    let mut start = 0;
    let mut all = vec![("Machine", "")];
    for end in ends.filter(|_| !path.is_empty()) {
        all.push((&path[start..end], &path[..end]));
        start = end + 1;
    }
    all
}

/// The place around a field, and the field's name. Alone it would say little.
fn surroundings(place: &Place) -> Option<(String, String)> {
    let [field] = &place.fields[..] else { return None };
    let (parent, name) = place.path.rsplit_once('/')?;
    let is_alone = place.raw.is_none() && place.inside.is_empty() && name.eq_ignore_ascii_case(&field.name);
    is_alone.then(|| (parent.to_owned(), field.name.clone()))
}

/// Shows a place, and which field of it was asked for.
fn show(hardware: &Hardware, path: &str) -> Result<(Place, Option<String>)> {
    let (place, selected) = hardware.look_in_context(path)?;
    if selected.is_some() {
        return Ok((place, selected));
    }
    let Some((parent, name)) = surroundings(&place) else { return Ok((place, None)) };
    // It can be behind a pointer.
    let whole = [parent.clone(), format!("{parent}/*")]
        .into_iter()
        .find_map(|p| hardware.look(&p, false).ok().filter(|place| place.fields.iter().any(|f| f.name == name)));
    Ok(whole.map_or((place, None), |whole| (whole, Some(name))))
}

/// Learns whatever a file has to say: names of addresses, structures, or both.
fn learn(vm: &std::sync::Arc<emupilot_core::vm::Vm>, file: &Path) -> Result<String> {
    let bytes = std::fs::read(file).with_context(|| format!("{} cannot be read.", file.display()))?;
    ensure!(!bytes.is_empty(), "The file is empty.");
    let symbols = || engine(vm)?.teach_symbols(file, Slide::Find);
    if bytes.starts_with(b"\x7FELF") {
        return match (symbols(), vm.teach_types(file)) {
            (Ok(names), Ok(types)) => Ok(format!("Learned {names}, and {types}.")),
            (Ok(one), Err(_)) | (Err(_), Ok(one)) => Ok(format!("Learned {one}.")),
            (Err(e), Err(_)) => Err(e),
        };
    }
    let text = std::str::from_utf8(&bytes).unwrap_or("");
    let is_code = text.contains('{') && (text.contains("struct") || text.contains("union"));
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let what = if is_code { vm.teach_structures(&name, text)? } else { symbols()? };
    Ok(format!("Learned {what}."))
}

impl Inspector {
    pub(super) fn look_at_place(&self) {
        let path = {
            let s = self.state.borrow();
            if s.explorer.is_result {
                return;
            }
            s.explorer.path().to_owned()
        };
        self.look_at(
            move |vm| {
                let start = Instant::now();
                Ok((show(&engine(vm)?, &path), start.elapsed()))
            },
            |s, (place, took)| {
                s.explorer.looked = (Instant::now(), took);
                match place {
                    Ok((place, field)) => {
                        s.explorer.take(place, Instant::now());
                        s.explorer.chosen = field.or(s.explorer.chosen.take());
                    }
                    Err(e) => {
                        s.explorer.leave();
                        s.explorer.problem = format!("{e:#}");
                    }
                }
            },
        );
    }

    pub(super) fn look_at_changes(&self) {
        self.look_at(
            |vm| {
                let hardware = engine(vm)?;
                Ok((hardware.changes(), hardware.marks()))
            },
            |s, (changes, marks)| (s.explorer.changes, s.explorer.marks) = (changes, marks),
        );
    }

    pub(super) fn visit(&self, path: &str) {
        self.state.borrow_mut().explorer.go(path);
        self.show_page(Page::Explore);
    }

    pub(super) fn go_along(&self, back: bool) {
        {
            let mut s = self.state.borrow_mut();
            if !s.explorer.can_go(back) {
                return;
            }
            // From a list of what was found, the way back is to where it was asked for.
            if !(back && s.explorer.is_result) {
                s.explorer.step = if back { s.explorer.step - 1 } else { s.explorer.step + 1 };
            }
            s.explorer.leave();
        }
        self.show_page(Page::Explore);
    }

    pub(super) fn ask_for_place(&self) {
        let label = "Path, register, symbol or address (cr0, idt/#PF):";
        let check = |text: &str| {
            ensure!(!text.is_empty(), "Enter where to go.");
            Ok(())
        };
        if let Some(text) = prompt(self.hwnd(), "Go to Place", label, "", check) {
            self.visit(text.trim_matches('/'));
        }
    }

    pub(super) fn find_places(&self) {
        let check = |text: &str| {
            ensure!(!text.is_empty(), "Enter what to look for.");
            Ok(())
        };
        let label = "Words, such as 'write protect' or the name of a function:";
        let Some(text) = prompt(self.hwnd(), "Find in the Machine", label, "", check) else { return };
        let about = format!("For '{text}'.");
        self.act(
            "Searching",
            move |vm| engine(vm)?.find(&text, MOST_FOUND),
            move |s, found| {
                let count = found.len();
                if count == 0 {
                    return "Nothing has a name or meaning like that.".into();
                }
                let mut place = Place::default();
                (place.title, place.about, place.inside) = ("Found".into(), about, found);
                s.explorer.leave();
                (s.explorer.place, s.explorer.is_result) = (Some(place), true);
                (s.scroll, s.skipped) = (0, 0);
                format!("{count} place{} found.", if count == 1 { "" } else { "s" })
            },
        );
    }

    /// Shows what a page of bytes has under its cursor in words.
    pub(super) fn explain(&self) {
        let path = {
            let s = self.state.borrow();
            match s.page {
                Page::Memory if s.virtually => {
                    let eyes =
                        s.seen.as_ref().map_or_else(|| format!("cpu{}", s.cpu), |p| format!("programs/{}", p.key));
                    format!("{eyes}/at/{:#x}", s.memory.cursor)
                }
                Page::Memory => format!("physical/{:#x}", s.memory.cursor),
                Page::Devices => match s.devices.get(s.device) {
                    Some(device) => format!("pci/{}", device.place),
                    None => return,
                },
                Page::Processor => format!("cpu{}", s.cpu),
                _ => return,
            }
        };
        self.visit(&path);
    }

    /// The other way around: the bytes of what is explained.
    pub(super) fn show_bytes(&self) {
        let place = self.state.borrow().explorer.memory();
        let Some((address, cpu)) = place else { return };
        if let Some(cpu) = cpu {
            let mut s = self.state.borrow_mut();
            if s.cpu != cpu {
                (s.cpu, s.registers, s.code_at) = (cpu, None, None);
                s.memory.clear();
            }
        }
        self.show_memory(address, cpu.is_some());
    }

    pub(super) fn touch(&self) {
        let path = self.state.borrow().explorer.path().to_owned();
        self.act(
            "Reading the device",
            move |vm| engine(vm)?.look(&path, true),
            |s, place| {
                s.explorer.take(place, Instant::now());
                s.explorer.was_touched = true;
                "Read the device once.".into()
            },
        );
    }

    pub(super) fn choose(&self, name: String) {
        let mut s = self.state.borrow_mut();
        let is_same = s.explorer.chosen.as_ref() == Some(&name);
        s.explorer.chosen = (!is_same).then_some(name);
    }

    /// Moves the choice up or down the fields. Returns false if there are none.
    pub(super) fn choose_next(&self, down: bool) -> bool {
        let mut s = self.state.borrow_mut();
        let Some(place) = s.explorer.place.as_ref().filter(|p| !p.fields.is_empty()) else { return false };
        let names: Vec<_> = place.fields.iter().map(|f| f.name.clone()).collect();
        let now = names.iter().position(|n| s.explorer.chosen.as_ref() == Some(n));
        let next = match now {
            None => 0,
            Some(i) if down => (i + 1).min(names.len() - 1),
            Some(i) => i.saturating_sub(1),
        };
        // Keep it in sight.
        s.scroll = s.scroll.max((next + 1).saturating_sub(self.other_rows.get().max(1))).min(next);
        s.explorer.chosen = Some(names[next].clone());
        true
    }

    /// Asks for a value of the chosen field.
    pub(super) fn ask_for_value(&self) {
        let (name, value) = {
            let s = self.state.borrow();
            let Some(field) = s.explorer.field().filter(|f| f.can_change()) else { return };
            let planned = s.explorer.planned(&field.name).map(|p| p.now.clone());
            (field.name.clone(), planned.unwrap_or_else(|| field.value.clone()))
        };
        let label = format!("New value of {name}, as a number, symbol or word:");
        let check = |text: &str| {
            ensure!(!text.is_empty(), "Enter a value.");
            Ok(())
        };
        if let Some(text) = prompt(self.hwnd(), "Change Value", &label, &value, check) {
            self.stage(text);
        }
    }

    pub(super) fn pick_value(&self, index: usize) {
        let value = self.state.borrow().explorer.field().and_then(|f| f.choices().get(index).cloned());
        if let Some(value) = value {
            self.stage(value);
        }
    }

    /// Has a change of the chosen field checked, and keeps it until all of them are written together.
    fn stage(&self, value: String) {
        let path = {
            let mut s = self.state.borrow_mut();
            let (Some(place), Some(name)) = (&s.explorer.place, &s.explorer.chosen) else { return };
            let path = format!("{}/{name}", place.path);
            if !s.is_ready() {
                return;
            }
            s.busy = Some("Checking".into());
            path
        };
        self.repaint();
        let known = path.clone();
        self.ask(
            move |vm| engine(vm)?.plan(&path, &value),
            move |i, result| {
                let mut s = i.state.borrow_mut();
                s.busy = None;
                s.explorer.plans.retain(|p| p.path != known);
                match result {
                    Ok(_) if !s.unlocked => s.say(ONLY_LOOKS),
                    Ok(plan) => {
                        s.say(if plan.risk.is_empty() { "Nothing is written yet." } else { &plan.risk });
                        s.explorer.plans.push(plan);
                    }
                    Err(e) => s.complain(format!("{e:#}")),
                }
            },
        );
    }

    pub(super) fn write_plans(&self) {
        let plans = self.state.borrow().explorer.plans.clone();
        if plans.is_empty() {
            return;
        }
        self.act(
            "Writing",
            move |vm| engine(vm)?.apply(&plans, ""),
            |s, made| {
                s.explorer.plans.clear();
                let what = match &made[..] {
                    [one] => format!("{} is {} now.", one.path, one.now),
                    all => format!("Made {} changes.", all.len()),
                };
                what + " It can be undone on the Changes page."
            },
        );
    }

    pub(super) fn undo(&self, id: u32) {
        self.act("Undoing", move |vm| engine(vm)?.undo(id), |_, c| format!("{} is {} again.", c.path, c.now));
    }

    /// Remembers what the machine is like, to find out later what has changed.
    pub(super) fn mark(&self) {
        let name = {
            let s = self.state.borrow();
            let names = (1..).map(|n| format!("Mark {n}"));
            names.into_iter().find(|n| !s.explorer.marks.contains(n)).unwrap_or_default()
        };
        let said = name.clone();
        self.act(
            "Remembering the machine",
            move |vm| engine(vm)?.mark(&name, &[]),
            move |s, count| {
                s.explorer.compared = None;
                format!("Remembered {count} values as {said}. Choose it later to see what is different.")
            },
        );
    }

    pub(super) fn compare(&self, name: String) {
        let mark = name.clone();
        self.act(
            "Comparing",
            move |vm| engine(vm)?.compare(&mark),
            move |s, all| {
                let count = all.len();
                (s.explorer.compared, s.scroll) = (Some((name, all)), 0);
                format!("{count} difference{}.", if count == 1 { "" } else { "s" })
            },
        );
    }

    pub(super) fn learn_from_file(&self) {
        let filters = [
            (
                "Symbols, kernels and structures",
                "*.map;*.sym;*.txt;*.h;*.c;*.elf;*.debug;vmlinux*;System.map*;kallsyms*",
            ),
            ("All files", "*.*"),
        ];
        if let Some(file) = pick_one(self.hwnd(), "Teach Names and Structures", Pick::Open(&filters), None) {
            self.teach(file);
        }
    }

    pub fn teach(&self, file: std::path::PathBuf) {
        self.act("Learning", move |vm| learn(vm, &file), |_, said| said);
    }

    pub(super) fn learn_linux(&self) {
        self.act(
            "Looking for the types of Linux in memory",
            |vm| engine(vm)?.teach_linux(),
            |_, count| format!("Learned {count}. Read memory as one of them with address/structure."),
        );
    }
}

#[cfg(test)]
impl Inspector {
    /// The path on display, and its fields as name and value.
    pub fn place(&self) -> (String, Vec<(String, String)>) {
        let s = self.state.borrow();
        let fields = s.explorer.place.iter().flat_map(|p| &p.fields);
        (s.explorer.path().to_owned(), fields.map(|f| (f.name.clone(), f.value.clone())).collect())
    }

    pub fn coverage(&self) -> String {
        self.state.borrow().explorer.coverage.clone()
    }

    pub fn plans(&self) -> usize {
        self.state.borrow().explorer.plans.len()
    }

    /// The changes on display, as who made them and where.
    pub fn changes(&self) -> Vec<(u32, String, String)> {
        self.state.borrow().explorer.changes.iter().map(|c| (c.id, c.who.clone(), c.path.clone())).collect()
    }

    pub fn differences(&self) -> Vec<String> {
        self.state.borrow().explorer.compared.iter().flat_map(|c| &c.1).map(|d| d.path.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use emupilot_core::hardware::atlas::Entry;

    use super::*;

    fn place(path: &str, value: &str, about: &str) -> Place {
        let mut place = Place::default();
        place.path = path.into();
        let mut field = Field::default();
        (field.name, field.value) = ("a".into(), value.into());
        place.fields.push(field);
        place.inside.push(Entry { path: "x/y".into(), name: "y".into(), about: about.into() });
        place
    }

    #[test]
    fn baseline_distinguishes_churn_from_missing_comparisons() {
        assert_eq!(
            coverage_text(8192, 16384, false, Some((4096, 4096))),
            "Baseline 8 KiB   ·   Peak 16 KiB   ·   Added 4 KiB   ·   Removed 4 KiB"
        );
        assert!(coverage_text(8192, 16384, false, Some((1, 0))).contains("Added 1 B   ·   Removed 0 B"));
        assert!(coverage_text(8192, 16384, true, None).contains("paused"));
        assert!(coverage_text(8192, 16384, false, None).contains("does not match"));
        assert!(coverage_text(1 << 64, 1 << 64, false, Some((0, 0))).contains("16 EiB"));
    }

    #[test]
    fn paths_are_split_into_what_can_be_visited() {
        assert_eq!(crumbs(""), [("Machine", "")]);
        assert_eq!(
            crumbs("cpu0/idt/14"),
            [("Machine", ""), ("cpu0", "cpu0"), ("idt", "cpu0/idt"), ("14", "cpu0/idt/14")]
        );
    }

    #[test]
    fn a_field_is_shown_with_what_is_around_it() {
        let mut alone = place("cpu0/cr0/a", "1", "");
        assert_eq!(surroundings(&alone), None);
        alone.inside.clear();
        assert_eq!(surroundings(&alone), Some(("cpu0/cr0".into(), "a".into())));
        alone.path = "cpu0/cr0".into();
        assert_eq!(surroundings(&alone), None);
    }

    #[test]
    fn the_way_back_and_forth_is_remembered() {
        let mut e = Explorer::default();
        assert!(!e.can_go(true));
        e.go("cr0");
        // It was asked for by a short name.
        e.take(place("cpu0/cr0", "1", ""), Instant::now());
        e.go("cpu0/cr3");
        e.go("cpu0/cr3");
        assert_eq!(e.trail, ["", "cpu0/cr0", "cpu0/cr3"]);
        e.step = 1;
        assert!(e.can_go(true) && e.can_go(false));
        e.go("memory");
        assert_eq!((e.path(), e.can_go(false)), ("memory", false));
    }

    #[test]
    fn what_is_different_glows_at_the_same_place_only() {
        let (mut e, now) = (Explorer::default(), Instant::now());
        e.take(place("x", "1", "one"), now);
        assert!(e.lit.is_empty());
        e.take(place("x", "2", "one"), now);
        assert!(e.lit.contains_key("a") && e.lit.len() == 1);
        e.take(place("x", "2", "two"), now);
        assert!(e.lit.contains_key("x/y") && e.is_glowing(now) && !e.is_glowing(now + GLOW));
        e.leave();
        e.take(place("z", "3", ""), now);
        assert!(e.lit.is_empty());
    }

    #[test]
    fn slow_places_are_looked_at_less_often() {
        let (mut e, now) = (Explorer::default(), Instant::now());
        e.go("cpu0/pages");
        e.looked = (now, Duration::from_millis(500));
        assert!(!e.is_due(Arch::X86_64, now + Duration::from_secs(3)));
        assert!(e.is_due(Arch::X86_64, now + Duration::from_secs(5)));
        assert!(!e.is_due(Arch::Aarch64, now + Duration::from_secs(5)));
        e.go("pci/00:01.0");
        assert!(e.is_due(Arch::Aarch64, now + Duration::from_secs(5)));
        e.was_touched = true;
        assert!(!e.is_due(Arch::X86_64, now + Duration::from_secs(5)));
    }

    #[test]
    fn the_bytes_of_a_place_can_be_found() {
        let mut e = Explorer::default();
        for (path, memory) in [
            ("physical/0x1000/page", Some((0x1000, None))),
            ("cpu1/at/0xffff0000", Some((0xFFFF_0000, Some(1)))),
            ("cpu0/cr0", None),
            ("", None),
        ] {
            e.go(path);
            assert_eq!(e.memory(), memory, "{path}");
        }
    }
}
