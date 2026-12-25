//! Preferences for the whole application, one page per subject.

use std::path::Path;

use emupilot_core::agents::{Folder, Permission};
use emupilot_core::host::Qemu;
use emupilot_core::prefs::{OnClose, Prefs};

use super::{agents, download, path_from};
use crate::app::App;
use crate::form::{Dlg, Event, Form, Id, OK, run};
use crate::icons::Icon;
use crate::shell::size_text;
use crate::win::*;

const PAGES: Id = 9;

const FOLDER: Id = 10;
const BROWSE: Id = 11;
const REOPEN: Id = 12;
const ON_CLOSE: Id = 13;
const UPDATE: Id = 14;
const PREVIEWS: Id = 15;

const GRAB_KEY: Id = 20;
const GRAB_CLICK: Id = 21;
const GRAB_MOTION: Id = 22;

const AGENTS: Id = 30;
const CONNECT: Id = 31;
const OPERATE: Id = 32;
const HARDWARE: Id = 33;
const CREATE: Id = 34;
const DELETE: Id = 35;
const FOLDERS: Id = 36;
const FORGET: Id = 37;
const RIGHTS: [Id; 4] = [OPERATE, HARDWARE, CREATE, DELETE];

const QEMU: Id = 40;
const QEMU_BROWSE: Id = 41;
const QEMU_STATE: Id = 42;
const DRIVERS: Id = 43;
const DOWNLOAD: Id = 44;

const ON_CLOSE_CHOICES: [(OnClose, &str); 3] = [
    (OnClose::Ask, "Ask what to do"),
    (OnClose::RunInBackground, "Keep them running in the background"),
    (OnClose::PowerOff, "Power them off"),
];

const NAMES: [(Icon, &str); 4] = [
    (Icon::Home, "Workspace"),
    (Icon::Keys, "Input"),
    (Icon::Agent, "AI Agents"),
    (Icon::Settings, "QEMU and Drivers"),
];

fn form() -> Form {
    const X: i16 = 112;
    const W: i16 = 250;
    let mut form = Form::new("Preferences", 370, 238);
    form.names(PAGES, 8, 8, 96, 200);

    form.page(0)
        .group("Virtual machines", X, 6, W, 44)
        .label("Default &location for new virtual machines:", X + 8, 18, 230, 9)
        .edit(FOLDER, X + 8, 29, 176)
        .button(BROWSE, "B&rowse...", X + 190, 28, 52)
        .group("Start and end", X, 56, W, 62)
        .check(REOPEN, "Open the tabs from last time when the app &starts", X + 8, 70, 230)
        .label("&When closing with virtual machines still running:", X + 8, 86, 230, 9)
        .combo(ON_CLOSE, X + 8, 97, 150)
        .group("Updates", X, 124, W, 44)
        .check(UPDATE, "&Update the app from its releases on GitHub", X + 8, 137, 234)
        .check(PREVIEWS, "Also &get previews", X + 8, 151, 234);

    form.page(1)
        .group("Keyboard and mouse", X, 6, W, 62)
        .check(GRAB_MOTION, "Give the guest the keyboard while the &pointer is over it", X + 8, 20, 234)
        .check(GRAB_CLICK, "Give the guest keyboard and pointer on mouse &click", X + 8, 35, 234)
        .check(GRAB_KEY, "Give the guest the keyboard on &key press", X + 8, 50, 234)
        .label("Press Ctrl+Alt to give keyboard and pointer back to this computer at any time.", X, 76, W, 18);

    form.page(2)
        .check(AGENTS, "Let AI a&gents on this computer use virtual machines", X, 8, 180)
        .button(CONNECT, "Co&nnect...", X + 190, 6, 60)
        .group("What they may do", X, 26, W, 80)
        .label("&Use and change virtual machines:", X + 8, 40, 134, 9)
        .combo(OPERATE, X + 146, 38, 96)
        .label("Reach their &hardware and firmware:", X + 8, 56, 134, 9)
        .combo(HARDWARE, X + 146, 54, 96)
        .label("Create &new ones:", X + 8, 72, 134, 9)
        .combo(CREATE, X + 146, 70, 96)
        .label("&Delete them:", X + 8, 88, 134, 9)
        .combo(DELETE, X + 146, 86, 96)
        .label("Each virtual machine can have its own rules in its settings.", X, 111, W, 9)
        .label("&Files and folders of this computer they may use:", X, 126, W, 9)
        .list(FOLDERS, X, 137, W, 54)
        .button(FORGET, "&Remove", X + 190, 194, 60);

    form.page(3)
        .group("QEMU", X, 6, W, 58)
        .label("&Folder (leave empty to find it automatically):", X + 8, 18, 230, 9)
        .edit(QEMU, X + 8, 29, 176)
        .button(QEMU_BROWSE, "Br&owse...", X + 190, 28, 52)
        .text(QEMU_STATE, "", X + 8, 48, 234, 9)
        .group("Windows guest drivers", X, 70, W, 44)
        .text(DRIVERS, "", X + 8, 84, 176, 26)
        .button(DOWNLOAD, "&Download...", X + 190, 84, 52);

    form.page(None).ok_cancel("OK");
    form
}

/// `page` is the one to start with, by its place in the list.
pub fn show(app: &App, page: usize) {
    let prefs = app.prefs(|p| p.clone());
    let mut folders = prefs.agents.folders.clone();
    let previews = app.wants_previews();
    let drivers = |d: &Dlg| {
        let size = std::fs::metadata(app.software().virtio_iso).map(|m| m.len()).ok();
        let text = match size {
            Some(size) => format!("The VirtIO driver disc is ready to use ({}).", size_text(size)),
            None => {
                "The VirtIO driver disc is not on this computer yet. Automated setup and EmuPilot Tools need it.".into()
            }
        };
        d.set_text(DRIVERS, &text);
        d.enable(DOWNLOAD, size.is_none());
    };
    let sync_agents = |d: &Dlg| {
        let on = d.checked(AGENTS);
        RIGHTS.iter().for_each(|id| d.enable(*id, on));
        d.enable(FORGET, d.selected(FOLDERS).is_some());
    };
    let sync_updates = |d: &Dlg| d.enable(PREVIEWS, d.checked(UPDATE));
    // A problem has to be seen where it is.
    let complain = |d: &Dlg, page: usize, id: Id, problem: &str| {
        d.select(PAGES, page);
        d.show_page(page as u16);
        d.complain(id, problem);
    };
    run(app.hwnd.get(), &form(), &mut |d, e| {
        match e {
            Event::Init => {
                d.set_columns(PAGES, &[("", 90)]);
                d.fill_list(PAGES, &NAMES.map(|(icon, name)| (Some(icon), vec![name.to_owned()])));
                fill(d, &prefs);
                d.set_checked(PREVIEWS, previews);
                d.set_columns(FOLDERS, &[("Path", 180), ("Access", 62)]);
                fill_folders(d, &folders);
                sync_agents(d);
                sync_updates(d);
                show_qemu(d);
                drivers(d);
                d.select(PAGES, page);
                d.show_page(page as u16);
                d.focus(PAGES);
            }
            Event::Change(PAGES) => {
                if let Some(page) = d.selected(PAGES) {
                    d.show_page(page as u16);
                }
            }
            Event::Change(QEMU) => show_qemu(d),
            Event::Click(BROWSE | QEMU_BROWSE) => {
                let (id, title) = match e {
                    Event::Click(BROWSE) => (FOLDER, "Choose a Folder for Virtual Machines"),
                    _ => (QEMU, "Choose the Folder That Contains QEMU"),
                };
                let start = path_from(&d.text(id)).ok();
                if let Some(folder) = pick_one(d.hwnd, title, Pick::Folder, start.as_deref()) {
                    d.set_text(id, &folder.to_string_lossy());
                    show_qemu(d);
                }
            }
            Event::Click(DOWNLOAD) => {
                download::drivers(app, d.hwnd);
                drivers(d);
            }
            Event::Click(AGENTS) | Event::Change(FOLDERS) => sync_agents(d),
            Event::Click(UPDATE) => sync_updates(d),
            Event::Click(CONNECT) => agents::connect(d.hwnd),
            Event::Click(FORGET) => {
                if let Some(index) = d.selected(FOLDERS) {
                    folders.remove(index);
                    fill_folders(d, &folders);
                    sync_agents(d);
                }
            }
            Event::Click(OK) => {
                let folder = match path_from(&d.text(FOLDER)) {
                    Ok(folder) => folder,
                    Err(e) => {
                        complain(d, 0, FOLDER, &e.to_string());
                        return true;
                    }
                };
                let qemu = d.text(QEMU).trim().to_owned();
                let qemu = if qemu.is_empty() { None } else { Some(path_from(&qemu)) };
                let qemu = match qemu.transpose().and_then(|p| p.map(|p| Qemu::locate(Some(&p)).map(|_| p)).transpose())
                {
                    Ok(qemu) => qemu,
                    Err(e) => {
                        complain(d, 3, QEMU, &format!("{e:#}"));
                        return true;
                    }
                };
                let right = |id: Id| Permission::ALL[d.selected(id).unwrap_or(1)];
                app.change_prefs(|p| {
                    p.vm_folder = Some(folder);
                    p.qemu_dir = qemu;
                    p.on_close = ON_CLOSE_CHOICES[d.selected(ON_CLOSE).unwrap_or(0)].0;
                    p.reopen_tabs = d.checked(REOPEN);
                    p.update = d.checked(UPDATE);
                    // What the user did not touch goes on following the version in use.
                    if d.checked(PREVIEWS) != previews {
                        p.update_to_previews = Some(d.checked(PREVIEWS));
                    }
                    p.grab_on_click = d.checked(GRAB_CLICK);
                    p.grab_on_key = d.checked(GRAB_KEY);
                    p.grab_on_motion = d.checked(GRAB_MOTION);
                    let agents = &mut p.agents;
                    agents.enabled = d.checked(AGENTS);
                    [agents.operate, agents.hardware, agents.create, agents.delete] = RIGHTS.map(right);
                    // Agents may have been given more while this was open.
                    agents.folders.retain(|f| folders.contains(f) || !prefs.agents.folders.contains(f));
                });
                app.agents.start_over();
                if (d.checked(UPDATE), d.checked(PREVIEWS)) != (prefs.update, previews) {
                    app.forget_updates();
                }
                return false;
            }
            _ => return false,
        }
        true
    });
    app.refresh();
}

fn fill(d: &Dlg, prefs: &Prefs) {
    d.set_text(FOLDER, &prefs.vm_folder().to_string_lossy());
    d.set_checked(REOPEN, prefs.reopen_tabs);
    d.set_checked(UPDATE, prefs.update);
    let selected = ON_CLOSE_CHOICES.iter().position(|c| c.0 == prefs.on_close);
    d.fill_combo(ON_CLOSE, ON_CLOSE_CHOICES.iter().map(|c| c.1), selected);
    d.set_checked(GRAB_CLICK, prefs.grab_on_click);
    d.set_checked(GRAB_KEY, prefs.grab_on_key);
    d.set_checked(GRAB_MOTION, prefs.grab_on_motion);
    let agents = &prefs.agents;
    d.set_checked(AGENTS, agents.enabled);
    for (id, right) in RIGHTS.into_iter().zip([agents.operate, agents.hardware, agents.create, agents.delete]) {
        let selected = Permission::ALL.iter().position(|p| *p == right);
        d.fill_combo(id, Permission::ALL.map(Permission::label), selected);
    }
    d.set_text(QEMU, &prefs.qemu_dir.as_ref().map(|p| p.to_string_lossy()).unwrap_or_default());
}

fn fill_folders(d: &Dlg, folders: &[Folder]) {
    let access = |f: &Folder| if f.write { "Read and write" } else { "Read" }.to_owned();
    let rows: Vec<_> = folders.iter().map(|f| (None, vec![f.path.to_string_lossy().into_owned(), access(f)])).collect();
    d.fill_list(FOLDERS, &rows);
}

fn show_qemu(d: &Dlg) {
    let text = d.text(QEMU);
    let folder = path_from(&text).ok();
    let found = match (text.trim().is_empty(), &folder) {
        (true, _) => Qemu::locate(None),
        (_, Some(folder)) => Qemu::locate(Some(Path::new(folder))),
        _ => return d.set_text(QEMU_STATE, "Enter a complete path."),
    };
    let state = match found {
        Ok(qemu) => format!("QEMU {} found in {}", qemu.version_text(), qemu.dir.display()),
        Err(_) => "QEMU was not found there.".into(),
    };
    d.set_text(QEMU_STATE, &state);
}
