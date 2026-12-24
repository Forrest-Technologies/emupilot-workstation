//! Taking snapshots and the Snapshot history.

use std::sync::Arc;

use emupilot_core::snapshot::{Snapshot, SnapshotTree};
use emupilot_core::vm::{Power, Vm, explain_blocker};
use time::macros::format_description;
use uuid::Uuid;
use windows::Win32::Foundation::HWND;

use super::{clone, with_vm};
use crate::app::App;
use crate::form::{CANCEL, Dlg, Event, Form, Id, OK, run};
use crate::icons::Icon;
use crate::win::*;

const NAME: Id = 10;
const DESCRIPTION: Id = 11;
const NOTE: Id = 12;

/// Name and description for a new snapshot.
fn describe(owner: HWND, vm: &Arc<Vm>) -> Option<(String, String)> {
    let status = vm.status();
    let note = match (&status.state_blocker, status.power) {
        (_, Power::Off) => "The virtual machine is off, so the snapshot holds its disks and settings.".to_owned(),
        (None, _) => "The snapshot holds the disks, the settings and the memory of the running guest.".into(),
        (Some(blocker), _) => format!(
            "The snapshot holds the disks and settings, but not the memory. Returning to it is like powering on after a \
             power failure.\n\n{}",
            explain_blocker(blocker)
        ),
    };
    let mut form = Form::new("Take Snapshot", 260, 176);
    form.icon(20, Icon::SnapTake, 10, 8, 20)
        .label(
            "A snapshot preserves the state of a virtual machine so that you can return to it later.",
            38,
            8,
            214,
            20,
        )
        .label("&Name:", 8, 36, 50, 9)
        .edit(NAME, 62, 34, 190)
        .label("&Description:", 8, 54, 50, 9)
        .memo(DESCRIPTION, 62, 52, 190, 44)
        .text(NOTE, &note, 62, 102, 190, 48)
        .ok_cancel("Take Snapshot");
    let mut result = None;
    run(owner, &form, &mut |d, e| match e {
        Event::Init => {
            d.set_text(NAME, &status.config.snapshots.suggest_name());
            d.focus(NAME);
            true
        }
        Event::Click(OK) => {
            let name = d.text(NAME).trim().to_owned();
            if name.is_empty() {
                d.complain(NAME, "Enter a name for the snapshot.");
                return true;
            }
            result = Some((name, d.text(DESCRIPTION).trim().to_owned()));
            false
        }
        _ => false,
    });
    result
}

pub fn take(app: &App, vm: &Arc<Vm>) {
    if let Some((name, description)) = describe(app.hwnd.get(), vm) {
        app.task(vm, "The snapshot could not be taken", move |vm| vm.take_snapshot(&name, &description, false));
    }
}

const TREE: Id = 10;
const TAKE: Id = 11;
const GO_TO: Id = 12;
const CLONE: Id = 13;
const DELETE: Id = 14;
const SHOW_AUTO: Id = 15;
const S_NAME: Id = 16;
const S_DESCRIPTION: Id = 17;
const CREATED: Id = 18;

/// One line of the tree; `None` is the current state of the VM.
type Row = Option<Uuid>;

/// Lists the tree depth first, with "Current state" below the snapshot the VM continues from.
fn rows(tree: &SnapshotTree, show_auto: bool) -> Vec<(usize, Icon, String, Row)> {
    fn below(
        tree: &SnapshotTree,
        parent: Option<Uuid>,
        depth: usize,
        auto: bool,
        out: &mut Vec<(usize, Icon, String, Row)>,
    ) {
        for snapshot in tree.children(parent) {
            let hidden = snapshot.auto && !auto;
            if !hidden {
                let suffix = if snapshot.deleting { " (partly deleted)" } else { "" };
                out.push((depth, Icon::Snapshot, format!("{}{suffix}", snapshot.name), Some(snapshot.id)));
            }
            below(tree, Some(snapshot.id), depth + !hidden as usize, auto, out);
        }
        if tree.current == parent {
            out.push((depth, Icon::YouAreHere, "Current state".into(), None));
        }
    }
    let mut out = Vec::new();
    below(tree, None, 0, show_auto, &mut out);
    out
}

fn details(snapshot: &Snapshot) -> String {
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let format = format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let created = snapshot.created.to_offset(offset).format(&format).unwrap_or_default();
    let memory = if snapshot.memory.is_some() { "with memory" } else { "without memory" };
    let clones = match snapshot.clones.len() {
        0 => String::new(),
        1 => ", 1 linked clone depends on it".into(),
        n => format!(", {n} linked clones depend on it"),
    };
    format!("Taken {created}, {memory}{clones}")
}

pub fn manage(app: &App, vm: &Arc<Vm>) {
    let mut tree = vm.status().config.snapshots;
    let mut show_auto = true;
    let mut shown = rows(&tree, show_auto);
    let mut editing: Row = None;
    let mut clone_from = None;

    let mut form = Form::new(&format!("{} - Snapshot history", vm.name()), 330, 264);
    form.tree(TREE, 8, 8, 314, 116)
        .button(TAKE, "&Take Snapshot...", 8, 130, 72)
        .button(GO_TO, "&Go To", 84, 130, 44)
        .button(CLONE, "&Clone...", 132, 130, 48)
        .button(DELETE, "&Delete", 184, 130, 48)
        .check(SHOW_AUTO, "Show &scheduled", 240, 132, 82)
        .group("Snapshot details", 8, 152, 314, 84)
        .label("&Name:", 16, 166, 50, 9)
        .edit(S_NAME, 68, 164, 246)
        .label("D&escription:", 16, 184, 50, 9)
        .memo(S_DESCRIPTION, 68, 182, 246, 34)
        .text(CREATED, "", 68, 220, 246, 9)
        .button(CANCEL, "Close", 272, 243, 50);

    run(app.hwnd.get(), &form, &mut |d, e| {
        // The details follow the selected line; "Current state" has none.
        let show = |d: &Dlg, tree: &SnapshotTree, row: Row| {
            let snapshot = row.and_then(|id| tree.get(id).ok());
            d.set_text(S_NAME, snapshot.map_or("", |s| &s.name));
            d.set_text(S_DESCRIPTION, snapshot.map_or("", |s| &s.description));
            d.set_text(CREATED, &snapshot.map(details).unwrap_or_default());
            let status = vm.status();
            let idle = status.activity.is_none();
            let usable = idle && snapshot.is_some_and(|s| !s.deleting);
            d.enable(S_NAME, snapshot.is_some());
            d.enable(S_DESCRIPTION, snapshot.is_some());
            d.enable(TAKE, idle && status.power != Power::Suspended);
            d.enable(GO_TO, usable);
            d.enable(CLONE, usable);
            d.enable(DELETE, idle && snapshot.is_some());
        };
        let selected = |d: &Dlg, shown: &[(usize, Icon, String, Row)]| d.selected(TREE).and_then(|i| shown[i].3);
        let save = |tree: &SnapshotTree, editing: Row| {
            let Some(old) = editing.and_then(|id| tree.get(id).ok()) else { return false };
            let (name, description) = (d.text(S_NAME).trim().to_owned(), d.text(S_DESCRIPTION).trim().to_owned());
            if name.is_empty() || (name == old.name && description == old.description) {
                return false;
            }
            if let Err(e) = vm.rename_snapshot(old.id, &name, &description) {
                show_error(d.hwnd, "The snapshot could not be renamed", &format!("{e:#}"));
            }
            true
        };
        let reload = |tree: &mut SnapshotTree, shown: &mut Vec<_>, editing: &mut Row, wanted: Row, show_auto: bool| {
            *tree = vm.status().config.snapshots;
            *shown = rows(tree, show_auto);
            let here = shown.iter().position(|r: &(usize, Icon, String, Row)| r.3.is_none()).unwrap_or(0);
            let index = wanted.and_then(|id| shown.iter().position(|r| r.3 == Some(id))).unwrap_or(here);
            let lines: Vec<_> = shown.iter().map(|r| (r.0, r.1, r.2.clone())).collect();
            d.fill_tree(TREE, &lines, index);
            *editing = shown.get(index).and_then(|r| r.3);
            show(d, tree, *editing);
        };
        match e {
            Event::Init => {
                d.set_checked(SHOW_AUTO, true);
                reload(&mut tree, &mut shown, &mut editing, None, show_auto);
                d.focus(TREE);
                return true;
            }
            Event::Change(TREE) => {
                let row = selected(d, &shown);
                if row != editing {
                    if save(&tree, editing) {
                        reload(&mut tree, &mut shown, &mut editing, row, show_auto);
                    } else {
                        editing = row;
                        show(d, &tree, row);
                    }
                }
            }
            Event::Click(SHOW_AUTO) => {
                save(&tree, editing);
                show_auto = d.checked(SHOW_AUTO);
                let row = editing;
                reload(&mut tree, &mut shown, &mut editing, row, show_auto);
            }
            Event::Click(TAKE) => {
                save(&tree, editing);
                if let Some((name, description)) = describe(d.hwnd, vm) {
                    let work = move |vm: &Arc<Vm>| vm.take_snapshot(&name, &description, false);
                    if let Err(e) = with_vm(d.hwnd, vm, "Taking snapshot", work) {
                        show_error(d.hwnd, "The snapshot could not be taken", &format!("{e:#}"));
                    }
                }
                reload(&mut tree, &mut shown, &mut editing, None, show_auto);
            }
            Event::Click(GO_TO) | Event::Open(TREE) => {
                let Some(id) = selected(d, &shown) else { return true };
                save(&tree, editing);
                let name = tree.get(id).map(|s| s.name.clone()).unwrap_or_default();
                let detail = "The current state, including everything saved since that snapshot, is discarded. Take a \
                              snapshot first to keep it.";
                if confirm(d.hwnd, &format!("Go to snapshot '{name}'?"), detail, "Go to Snapshot") {
                    if let Err(e) = with_vm(d.hwnd, vm, "Reverting to snapshot", move |vm| vm.go_to_snapshot(id)) {
                        show_error(d.hwnd, "The snapshot could not be restored", &format!("{e:#}"));
                    }
                    reload(&mut tree, &mut shown, &mut editing, None, show_auto);
                }
            }
            Event::Click(DELETE) => {
                let Some(id) = selected(d, &shown) else { return true };
                let Ok(snapshot) = tree.get(id) else { return true };
                let detail = "The current state of the virtual machine does not change, but you can no longer return to \
                              this snapshot.";
                if confirm(d.hwnd, &format!("Delete snapshot '{}'?", snapshot.name), detail, "Delete") {
                    if let Err(e) = with_vm(d.hwnd, vm, "Deleting snapshot", move |vm| vm.delete_snapshot(id)) {
                        show_error(d.hwnd, "The snapshot could not be deleted", &format!("{e:#}"));
                    }
                    reload(&mut tree, &mut shown, &mut editing, None, show_auto);
                }
            }
            Event::Click(CLONE) => {
                save(&tree, editing);
                clone_from = selected(d, &shown);
                d.end(2);
            }
            Event::Cancel => {
                save(&tree, editing);
                return false;
            }
            _ => return false,
        }
        true
    });
    app.refresh();
    if clone_from.is_some() {
        clone::show(app, vm, clone_from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(n: u128, parent: Option<u128>, auto: bool) -> serde_json::Value {
        serde_json::json!({
            "id": Uuid::from_u128(n), "name": format!("S{n}"), "created": "2026-01-01T00:00:00Z",
            "parent": parent.map(Uuid::from_u128), "auto": auto, "disks": {}, "nvram": null, "memory": null,
            "config": {
                "format": 1, "id": Uuid::nil(), "name": "x", "guest": "other-arm64", "arch": "aarch64",
                "firmware": "uefi", "cpu": { "sockets": 1, "cores": 1 }, "memory_mib": 512
            }
        })
    }

    #[test]
    fn the_tree_marks_where_the_vm_is() {
        let tree: SnapshotTree = serde_json::from_value(serde_json::json!({
            "current": Uuid::from_u128(2),
            "items": [snapshot(1, None, false), snapshot(2, Some(1), true), snapshot(3, Some(2), false)]
        }))
        .unwrap();
        let lines = |auto| rows(&tree, auto).into_iter().map(|r| (r.0, r.2)).collect::<Vec<_>>();
        let line = |d: usize, n: &str| (d, n.to_owned());
        assert_eq!(lines(true), [line(0, "S1"), line(1, "S2"), line(2, "S3"), line(2, "Current state")]);
        // Hidden snapshots pass their children up.
        assert_eq!(lines(false), [line(0, "S1"), line(1, "S3"), line(1, "Current state")]);
        assert_eq!(rows(&SnapshotTree::default(), true).len(), 1);
    }
}
