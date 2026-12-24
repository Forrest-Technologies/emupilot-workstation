//! Importing machines from other products.

use std::path::Path;

use emupilot_core::catalog;
use emupilot_core::model::validate_name;
use emupilot_core::ovf::Import;

use super::{path_from, with_progress};
use crate::app::App;
use crate::form::{Event, Form, Id, OK, run};
use crate::shell::memory_text;
use crate::win::*;

const NAME: Id = 10;
const FOLDER: Id = 11;
const BROWSE: Id = 12;
const GUEST: Id = 13;
const SUMMARY: Id = 14;
const FIRMWARE: Id = 15;
const COMPRESS: Id = 16;

pub fn choose(app: &App) {
    let filters = [
        ("Virtual machines and disks", "*.vmx;*.ovf;*.ova;*.vmdk;*.vhdx;*.vhd;*.vdi;*.qcow2;*.raw;*.img;*.brimg"),
        ("VMware virtual machines", "*.vmx"),
        ("OVF packages", "*.ovf;*.ova"),
        ("Virtual disks", "*.vmdk;*.vhdx;*.vhd;*.vdi;*.qcow2;*.raw;*.img;*.brimg"),
    ];
    if let Some(path) = pick_one(app.hwnd.get(), "Import a Virtual Machine", Pick::Open(&filters), None) {
        show(app, &path);
    }
}

pub fn show(app: &App, path: &Path) {
    let owner = app.hwnd.get();
    let mut import = match Import::read(path) {
        Ok(import) => import,
        Err(e) => return show_error(owner, "This file cannot be imported", &format!("{e:#}")),
    };
    let parent = app.prefs(|p| p.vm_folder());
    let guests: Vec<_> = catalog::GUESTS.iter().collect();

    let mut form = Form::new("Import Virtual Machine", 300, 226);
    form.label("&Name:", 8, 8, 80, 9)
        .edit(NAME, 8, 18, 284)
        .label("&Location:", 8, 36, 80, 9)
        .edit(FOLDER, 8, 46, 226)
        .button(BROWSE, "B&rowse...", 240, 45, 52)
        .label("&Guest operating system:", 8, 64, 120, 9)
        .combo(GUEST, 8, 74, 180)
        .label("&Firmware:", 196, 64, 80, 9)
        .combo(FIRMWARE, 196, 74, 96)
        .label("Details:", 8, 94, 80, 9)
        .memo(SUMMARY, 8, 104, 284, 78)
        .check(COMPRESS, "&Keep the disks compressed to save space", 8, 187, 284)
        .ok_cancel("Import");

    let mut folder = None;
    let mut compress = false;
    let code = run(owner, &form, &mut |d, e| {
        let fill_firmware = |import: &Import| {
            let choices = super::firmware_choices(import.guest.arch);
            let chosen = choices.iter().position(|c| c.0 == import.firmware).unwrap_or(0);
            d.fill_combo(FIRMWARE, choices.iter().map(|c| c.1), Some(chosen));
        };
        match e {
            Event::Init => {
                d.set_text(NAME, &import.name);
                d.set_text(FOLDER, &parent.to_string_lossy());
                d.fill_combo(GUEST, guests.iter().map(|g| g.name), guests.iter().position(|g| g.id == import.guest.id));
                fill_firmware(&import);
                let mut text = format!(
                    "{} processors, {} memory, {} disk(s), {} network adapter(s)\n\nThe original files are not changed.",
                    import.cpu.total(),
                    memory_text(import.memory_mib),
                    import.disks.len(),
                    import.networks.len()
                );
                for note in &import.notes {
                    text += &format!("\n\n{note}");
                }
                d.set_text(SUMMARY, &text);
                d.enable(SUMMARY, true);
                crate::win::send(d.item(SUMMARY), windows::Win32::UI::Controls::EM_SETREADONLY, 1, 0);
                d.focus(NAME);
                return true;
            }
            Event::Change(GUEST) => {
                if let Some(index) = d.selected(GUEST) {
                    import.guest = guests[index];
                    if super::firmware_choices(import.guest.arch).iter().all(|c| c.0 != import.firmware) {
                        import.firmware = import.guest.firmware;
                    }
                    fill_firmware(&import);
                }
            }
            Event::Change(FIRMWARE) => {
                if let Some(index) = d.selected(FIRMWARE) {
                    import.firmware = super::firmware_choices(import.guest.arch)[index].0;
                }
            }
            Event::Click(BROWSE) => {
                if let Some(folder) = pick_one(d.hwnd, "Choose a Folder", Pick::Folder, Some(&parent)) {
                    d.set_text(FOLDER, &folder.to_string_lossy());
                }
            }
            Event::Click(OK) => {
                compress = d.checked(COMPRESS);
                import.name = d.text(NAME).trim().to_owned();
                if let Err(e) = validate_name(&import.name) {
                    d.complain(NAME, &e.to_string());
                    return true;
                }
                match path_from(&d.text(FOLDER)) {
                    Ok(path) => folder = Some(path),
                    Err(e) => {
                        d.complain(FOLDER, &e.to_string());
                        return true;
                    }
                }
                return false;
            }
            _ => return false,
        }
        true
    });
    let (1, Some(folder)) = (code, folder) else { return };
    let qemu = match app.env.qemu() {
        Ok(qemu) => qemu,
        Err(e) => return show_error(owner, "The virtual machine could not be imported", &format!("{e:#}")),
    };
    let title = format!("Importing {}", import.name);
    let result = with_progress(owner, &title, false, move |p| import.create(&qemu, &folder, compress, &|v| p.set(v)));
    match result {
        Some(Ok(file)) => app.open_new(&file),
        Some(Err(e)) => show_error(owner, "The virtual machine could not be imported", &format!("{e:#}")),
        None => {}
    }
}
