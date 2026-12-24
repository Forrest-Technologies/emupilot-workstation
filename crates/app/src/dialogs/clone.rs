//! Cloning a virtual machine.

use std::sync::Arc;

use emupilot_core::library::free_name;
use emupilot_core::model::validate_name;
use emupilot_core::vm::{Power, Vm};
use uuid::Uuid;

use super::path_from;
use crate::app::App;
use crate::form::{Event, Form, Id, OK, run};
use crate::win::*;

const CURRENT: Id = 10;
const SNAPSHOT: Id = 11;
const SNAPSHOTS: Id = 12;
const LINKED: Id = 13;
const FULL: Id = 14;
const NAME: Id = 15;
const FOLDER: Id = 16;
const BROWSE: Id = 17;

pub fn show(app: &App, vm: &Arc<Vm>, snapshot: Option<Uuid>) {
    let config = vm.status().config;
    let snapshots: Vec<_> = config.snapshots.items.iter().rev().filter(|s| !s.deleting).collect();
    let can_use_current = vm.power() == Power::Off;
    if !can_use_current && snapshots.is_empty() {
        let detail = "Power it off, or take a snapshot to clone from.";
        return show_error(app.hwnd.get(), "This virtual machine cannot be cloned right now", detail);
    }
    let parent = app.prefs(|p| p.vm_folder());

    let mut form = Form::new("Clone Virtual Machine", 290, 214);
    form.group("Clone from", 8, 6, 274, 50)
        .radio(CURRENT, "The &current state of the virtual machine", true, 16, 18, 250)
        .radio(SNAPSHOT, "An existing &snapshot:", false, 16, 34, 90)
        .combo(SNAPSHOTS, 110, 32, 164)
        .group("Clone type", 8, 62, 274, 62)
        .radio(
            LINKED,
            "&Linked clone. Uses little disk space, but needs this virtual machine to stay.",
            true,
            16,
            74,
            262,
        )
        .label("Requires a snapshot.", 27, 85, 240, 9)
        .radio(FULL, "&Full clone. An independent copy that takes longer to create.", false, 16, 100, 262)
        .label("&Name:", 8, 132, 60, 9)
        .edit(NAME, 8, 142, 274)
        .label("L&ocation:", 8, 160, 60, 9)
        .edit(FOLDER, 8, 170, 216)
        .button(BROWSE, "B&rowse...", 230, 169, 52)
        .ok_cancel("Clone");

    let mut request = None;
    run(app.hwnd.get(), &form, &mut |d, e| {
        let sync = || {
            let from_snapshot = d.checked(SNAPSHOT);
            d.enable(SNAPSHOTS, from_snapshot);
            d.enable(LINKED, from_snapshot);
            if !from_snapshot {
                d.set_radio(&[LINKED, FULL], 1);
            }
        };
        match e {
            Event::Init => {
                let chosen =
                    snapshot.or(config.snapshots.current).and_then(|id| snapshots.iter().position(|s| s.id == id));
                d.fill_combo(
                    SNAPSHOTS,
                    snapshots.iter().map(|s| &s.name),
                    chosen.or((!snapshots.is_empty()).then_some(0)),
                );
                d.enable(CURRENT, can_use_current);
                d.enable(SNAPSHOT, !snapshots.is_empty());
                d.set_radio(&[CURRENT, SNAPSHOT], (snapshot.is_some() || !can_use_current) as usize);
                d.set_radio(&[LINKED, FULL], 0);
                d.set_text(NAME, &free_name(&parent, &format!("Clone of {}", config.name)));
                d.set_text(FOLDER, &parent.to_string_lossy());
                sync();
                d.focus(NAME);
                return true;
            }
            Event::Click(CURRENT | SNAPSHOT) => sync(),
            Event::Click(BROWSE) => {
                if let Some(folder) = pick_one(d.hwnd, "Choose a Folder for the Clone", Pick::Folder, Some(&parent)) {
                    d.set_text(FOLDER, &folder.to_string_lossy());
                }
            }
            Event::Click(OK) => {
                let name = d.text(NAME).trim().to_owned();
                if let Err(e) = validate_name(&name) {
                    d.complain(NAME, &e.to_string());
                    return true;
                }
                let folder = match path_from(&d.text(FOLDER)) {
                    Ok(folder) if !folder.join(&name).exists() => folder,
                    Ok(_) => {
                        d.complain(NAME, "A folder with this name already exists there.");
                        return true;
                    }
                    Err(e) => {
                        d.complain(FOLDER, &e.to_string());
                        return true;
                    }
                };
                let from = if d.checked(SNAPSHOT) { d.selected(SNAPSHOTS).map(|i| snapshots[i].id) } else { None };
                request = Some((from, d.checked(LINKED), name, folder));
                return false;
            }
            _ => return false,
        }
        true
    });
    if let Some((from, linked, name, folder)) = request {
        app.task_then(
            vm,
            "The virtual machine could not be cloned",
            move |vm| vm.clone_to(from, linked, &name, &folder),
            |file| crate::app::app().open_new(&file),
        );
    }
}
