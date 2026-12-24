//! Looks around in a guest's folders, and copies files out of it and into it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use anyhow::{Result, bail};
use emupilot_core::remote::join_guest;
use emupilot_core::shares::is_plain_name;
use emupilot_core::transfer::{Copied, free_name};
use emupilot_core::vm::Vm;
use emupilot_tools_proto::FileEntry;
use windows::Win32::Foundation::HWND;

use super::{Progress, with_progress};
use crate::app::App;
use crate::form::{CANCEL, Dlg, Event, Form, Id, OK, run};
use crate::icons::Icon;
use crate::win::{Pick, Tone, ask, confirm, pick_files, pick_one, show_error};

const PATH: Id = 10;
const UP: Id = 11;
const FILES: Id = 12;
const HIDDEN: Id = 13;
const STATE: Id = 14;
const FETCH: Id = 15;
const SEND_FILES: Id = 16;
const SEND_FOLDER: Id = 17;

/// A folder of the guest and what is in it.
#[derive(Default)]
struct Place {
    path: String,
    entries: Vec<FileEntry>,
}

impl Place {
    fn below(&self, name: &str) -> String {
        if self.path.is_empty() { name.to_owned() } else { join_guest(&self.path, name) }
    }
}

/// The folder a folder is in. In Windows the empty path stands for all drives.
fn above(path: &str) -> String {
    let bare = path.trim_end_matches(['/', '\\']);
    match bare.rfind(['/', '\\']) {
        // Drives and the root keep their separator.
        Some(at) if at == 0 || bare[..at].ends_with(':') => bare[..=at].to_owned(),
        Some(at) => bare[..at].to_owned(),
        None if path.starts_with('/') => "/".into(),
        None => String::new(),
    }
}

fn open(vm: &Vm, path: Option<String>) -> Result<Place> {
    let path = match path {
        Some(path) => path,
        None => vm.guest_desktop()?,
    };
    if path.is_empty() {
        return Ok(Place { entries: vm.list_guest_folder(false, "")?, path });
    }
    // Knows what `~` and variables stand for.
    let entry = vm.look_at_file(false, &path)?;
    if !entry.folder {
        bail!("'{path}' is not a folder.");
    }
    Ok(Place { entries: vm.list_guest_folder(false, &entry.name)?, path: entry.name })
}

/// Shows that something is going on only if it takes a while.
fn briefly<T: Send + 'static>(
    owner: HWND,
    title: &str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (done, result) = channel();
    std::thread::spawn(move || done.send(work()));
    if let Ok(result) = result.recv_timeout(Duration::from_millis(400)) {
        return result;
    }
    let rest = with_progress(owner, title, false, move |_| result.recv()?);
    rest.unwrap_or_else(|| bail!("Cancelled."))
}

fn watch(progress: &Progress) -> impl Fn(&Copied) -> Result<()> + '_ {
    |copied: &Copied| {
        if progress.is_cancelled() {
            bail!("Cancelled.");
        }
        if !copied.name.is_empty() {
            progress.set(copied.percent());
            let number = (copied.files + 1).min(copied.total_files);
            progress.label(&format!("{number} of {}: {}", copied.total_files, copied.name));
        }
        Ok(())
    }
}

/// Most files are smaller than what the rest of the program counts in.
fn size_text(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..0x10_0000 => format!("{:.0} KB", bytes as f64 / 1024.0),
        0x10_0000..0x4000_0000 => format!("{:.1} MB", bytes as f64 / f64::from(1 << 20)),
        _ => format!("{:.1} GB", bytes as f64 / f64::from(1 << 30)),
    }
}

fn count(copied: &Copied) -> String {
    let what = if copied.files == 1 { "1 file".into() } else { format!("{} files", copied.files) };
    format!("{what} with {}", size_text(copied.bytes))
}

fn cells(entry: &FileEntry) -> (Option<Icon>, Vec<String>) {
    let icon = if entry.folder { Icon::Folder } else { Icon::File };
    let size = if entry.folder { String::new() } else { size_text(entry.size) };
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]");
    let time = time::OffsetDateTime::from_unix_timestamp(entry.modified).ok().filter(|_| entry.modified > 0);
    let time = time.and_then(|t| t.to_offset(offset).format(&format).ok()).unwrap_or_default();
    (Some(icon), vec![entry.name.clone(), size, time])
}

/// Copies what is chosen to a folder of this computer. Says how it went, or nothing if the user thought better of it.
fn fetch(owner: HWND, vm: &Arc<Vm>, place: &Place, names: &[String]) -> Option<String> {
    if let Some(name) = names.iter().find(|n| !is_plain_name(n)) {
        show_error(owner, "This cannot be copied", &format!("'{name}' is not a name that this computer can use."));
        return None;
    }
    let folder = pick_one(owner, "Copy to This Computer", Pick::Folder, None)?;
    let there: Vec<&str> = names.iter().filter(|n| folder.join(n).exists()).map(String::as_str).collect();
    if !there.is_empty() {
        let detail = format!("{} in '{}'. Files with the same name are replaced.", there.join(", "), folder.display());
        if !confirm(owner, "Replace what is there already?", &detail, "Replace") {
            return None;
        }
    }
    let pairs: Vec<_> = names.iter().map(|n| (place.below(n), folder.join(n))).collect();
    let worker = vm.clone();
    let result = with_progress(owner, "Copying to This Computer", true, move |progress| {
        worker.copy_all_from_guest(false, &pairs, &watch(progress))
    });
    finished(owner, result, &folder.display().to_string())
}

fn send(owner: HWND, vm: &Arc<Vm>, place: &Place, paths: Vec<PathBuf>) -> Option<String> {
    let mut taken: Vec<String> = place.entries.iter().map(|e| e.name.clone()).collect();
    let name = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned());
    let mut pairs: Vec<_> = paths.into_iter().filter_map(|p| name(&p).map(|n| (p, n))).collect();
    let there: Vec<&str> = pairs.iter().filter(|(_, n)| free_name(n, &taken) != *n).map(|(_, n)| n.as_str()).collect();
    if !there.is_empty() {
        let detail = format!("The folder in the guest already has {}.", there.join(", "));
        let buttons = ["Keep Both", "Replace", "Cancel"];
        match ask(owner, "Replace what is there already?", &detail, Tone::Warning, &buttons, 0) {
            Some(0) => {
                for (_, name) in &mut pairs {
                    *name = free_name(name, &taken);
                    taken.push(name.clone());
                }
            }
            Some(1) => {}
            _ => return None,
        }
    }
    if pairs.is_empty() {
        return None;
    }
    let (worker, folder) = (vm.clone(), place.path.clone());
    let result = with_progress(owner, "Copying to the Guest", true, move |progress| {
        worker.copy_into_folder(&folder, &pairs, &watch(progress))
    });
    finished(owner, result, &place.path)
}

fn finished(owner: HWND, result: Option<Result<Copied>>, to: &str) -> Option<String> {
    match result {
        None => Some("Cancelled. What was copied completely stays.".into()),
        Some(Ok(copied)) => Some(format!("{} copied to {to}.", count(&copied))),
        Some(Err(e)) => {
            show_error(owner, "Not everything could be copied", &format!("{e:#}"));
            None
        }
    }
}

pub fn show(app: &App, vm: &Arc<Vm>) {
    let mut form = Form::new(&format!("{} - Transfer files", vm.name()), 360, 268);
    form.label("&Folder in the guest:", 8, 10, 72, 9)
        .edit(PATH, 82, 8, 184)
        .button(OK, "&Open", 270, 7, 38)
        .button(UP, "&Up", 314, 7, 38)
        .files(FILES, 8, 28, 344, 176)
        .text(STATE, "", 8, 209, 262, 9)
        .check(HIDDEN, "Show &hidden", 290, 208, 62)
        .button(FETCH, "Copy to This &Computer...", 8, 244, 100)
        .button(SEND_FILES, "Send F&iles...", 114, 244, 60)
        .button(SEND_FOLDER, "&Send Folder...", 180, 244, 64)
        .label("Files can also be copied and pasted, or dropped on the guest's screen.", 8, 226, 344, 9)
        .button(CANCEL, "Close", 302, 244, 50);

    let mut place = Place::default();
    // Positions in the list, as places among the entries.
    let mut shown: Vec<usize> = Vec::new();
    run(app.hwnd.get(), &form, &mut |d, e| {
        let list = |place: &Place| -> Vec<usize> {
            let hidden = d.checked(HIDDEN);
            let shown: Vec<_> = (0..place.entries.len()).filter(|i| hidden || !place.entries[*i].hidden).collect();
            let rows: Vec<_> = shown.iter().map(|i| cells(&place.entries[*i])).collect();
            d.clear_selection(FILES);
            d.fill_list(FILES, &rows);
            shown
        };
        let chosen = |place: &Place, shown: &[usize]| -> Vec<FileEntry> {
            let rows = d.all_selected(FILES).into_iter();
            rows.filter_map(|row| shown.get(row)).map(|i| place.entries[*i].clone()).collect()
        };
        let go = |place: &mut Place, path: Option<String>| {
            let worker = vm.clone();
            match briefly(d.hwnd, "Looking into the guest", move || open(&worker, path)) {
                Ok(found) => {
                    *place = found;
                    d.set_text(PATH, &place.path);
                    d.set_text(STATE, if place.entries.is_empty() { "This folder is empty." } else { "" });
                }
                // Stays where it was, so that a wrong path can be put right.
                Err(e) => d.set_text(STATE, &format!("{e:#}")),
            }
            let shown = list(place);
            buttons(d, place, false);
            shown
        };
        let again = |place: &mut Place, report: Option<String>| {
            let here = Some(place.path.clone());
            let shown = go(place, here);
            if let Some(report) = report {
                d.set_text(STATE, &report);
            }
            shown
        };
        match e {
            Event::Init => {
                d.set_columns(FILES, &[("Name", 190), ("Size", 56), ("Modified", 80)]);
                shown = go(&mut place, None);
                d.focus(FILES);
                return true;
            }
            Event::Change(FILES) => buttons(d, &place, !d.all_selected(FILES).is_empty()),
            Event::Click(HIDDEN) => {
                shown = list(&place);
                buttons(d, &place, false);
            }
            Event::Click(UP) => {
                let path = above(&place.path);
                shown = go(&mut place, Some(path));
            }
            // Enter: a path that was typed, or the folder that is chosen.
            Event::Click(OK) => {
                let typed = d.text(PATH).trim().to_owned();
                let folder = match chosen(&place, &shown).as_slice() {
                    [one] if one.folder && typed == place.path => place.below(&one.name),
                    _ => typed,
                };
                shown = go(&mut place, Some(folder));
            }
            Event::Open(FILES) => match chosen(&place, &shown).as_slice() {
                [one] if one.folder => {
                    let path = place.below(&one.name);
                    shown = go(&mut place, Some(path));
                }
                [one] => {
                    if let Some(report) = fetch(d.hwnd, vm, &place, std::slice::from_ref(&one.name)) {
                        d.set_text(STATE, &report);
                    }
                }
                _ => {}
            },
            Event::Click(FETCH) => {
                let names: Vec<String> = chosen(&place, &shown).into_iter().map(|e| e.name).collect();
                if let Some(report) = fetch(d.hwnd, vm, &place, &names) {
                    d.set_text(STATE, &report);
                }
            }
            Event::Click(id @ (SEND_FILES | SEND_FOLDER)) => {
                let paths = match id {
                    SEND_FILES => pick_files(d.hwnd, "Send Files to the Guest"),
                    _ => pick_one(d.hwnd, "Send a Folder to the Guest", Pick::Folder, None).into_iter().collect(),
                };
                if !paths.is_empty() {
                    let report = send(d.hwnd, vm, &place, paths);
                    shown = again(&mut place, report);
                }
            }
            _ => return false,
        }
        true
    });
}

/// Drives can be opened, but neither copied nor added to.
fn buttons(d: &Dlg, place: &Place, chosen: bool) {
    let folder = !place.path.is_empty();
    d.enable(FETCH, chosen && folder);
    d.enable(SEND_FILES, folder);
    d.enable(SEND_FOLDER, folder);
    d.enable(UP, folder && above(&place.path) != place.path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_folder_leads_up_to_the_top() {
        let chain = |from: &str| {
            let mut path = from.to_owned();
            let mut all = Vec::new();
            loop {
                let next = above(&path);
                if next == path {
                    return all;
                }
                all.push(next.clone());
                path = next;
            }
        };
        assert_eq!(chain(r"C:\Users\me"), [r"C:\Users", "C:\\", ""]);
        assert_eq!(chain("/home/me/"), ["/home", "/"]);
        assert_eq!(chain(r"\\server\share\a"), [r"\\server\share", r"\\server", r"\", ""]);
        assert!(chain("").is_empty() && chain("/").is_empty());
    }

    #[test]
    fn entries_say_what_they_are() {
        let entry = |folder, size| FileEntry {
            name: "a".into(),
            folder,
            size,
            modified: 0,
            created: 0,
            read_only: false,
            hidden: false,
        };
        assert_eq!(cells(&entry(true, 5)), (Some(Icon::Folder), vec!["a".into(), String::new(), String::new()]));
        assert_eq!(cells(&entry(false, 3 << 19)).1[1], "1.5 MB");
        let place = Place { path: String::new(), entries: Vec::new() };
        assert_eq!(place.below("C:\\"), "C:\\");
    }
}
