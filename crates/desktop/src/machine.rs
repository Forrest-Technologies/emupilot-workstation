use super::*;
use emupilot_core::{
    host::Accel,
    model::{AccelChoice, Adapter, DiskBus, Firmware, OnPowerOff},
    vm::{Status, explain_blocker},
};

const POWER_OFF_ACTIONS: [(OnPowerOff, &str); 3] = [
    (OnPowerOff::Nothing, "Just power off"),
    (OnPowerOff::RevertToSnapshot, "Revert to the current snapshot"),
    (OnPowerOff::TakeSnapshot, "Take a new snapshot"),
];

pub(super) fn firmware_choices(arch: Arch) -> &'static [(Firmware, &'static str)] {
    match arch {
        Arch::Aarch64 => &[(Firmware::Uefi, "UEFI")],
        Arch::X86_64 => {
            &[(Firmware::Bios, "BIOS"), (Firmware::Uefi, "UEFI"), (Firmware::UefiSecure, "UEFI with Secure Boot")]
        }
    }
}

fn changed_checkbox(ui: &mut Ui, value: bool, label: &str) -> Option<bool> {
    let mut value = value;
    ui.checkbox(&mut value, label).changed().then_some(value)
}

#[derive(PartialEq)]
struct EngineKey {
    arch: Arch,
    choice: AccelChoice,
    saved: Option<Option<String>>,
    legacy_snapshot: bool,
    qemu_dir: Option<PathBuf>,
}

pub(super) struct EnginePreview {
    key: EngineKey,
    result: std::result::Result<Accel, String>,
}

pub(super) fn restart_available(status: &Status) -> bool {
    status.guest.tools.is_some() || status.guest.agent
}

impl Desktop {
    fn virtualization_hint(&mut self, ui: &mut Ui, status: &Status) {
        let config = &status.config;
        let engine = if let Some(accel) = status.accel {
            Ok(accel)
        } else {
            let key = EngineKey {
                arch: config.arch,
                choice: config.accel,
                saved: config.saved_state.as_ref().map(|state| state.accelerator.clone()),
                legacy_snapshot: config
                    .snapshots
                    .items
                    .iter()
                    .any(|snap| snap.memory.is_some() && snap.accelerator.is_none()),
                qemu_dir: self.env.prefs.lock().unwrap().qemu_dir.clone(),
            };
            if self.engine_preview.as_ref().is_none_or(|preview| preview.key != key) {
                let result = self.env.qemu().and_then(|qemu| {
                    #[cfg(unix)]
                    return self.env.host.resolve_config_accel(config, &qemu);
                    #[cfg(windows)]
                    self.env.host.resolve_accel(config.accel, config.arch, &qemu)
                });
                self.engine_preview = Some(EnginePreview { key, result: result.map_err(|error| format!("{error:#}")) });
            }
            self.engine_preview.as_ref().unwrap().result.clone()
        };
        match engine {
            Ok(accel) => {
                let prefix = if status.accel.is_some() { "Current engine" } else { "Engine at next power-on" };
                ui.small(format!("{prefix}: {}", accel.label()));
                let impact = if let Some(blocker) = &status.state_blocker {
                    explain_blocker(blocker)
                } else if accel == Accel::Whpx {
                    "QEMU cannot suspend machines using Windows Hypervisor Platform.".into()
                } else if status.accel.is_some() {
                    "Suspend is available for this session.".into()
                } else {
                    "QEMU checks Suspend support when the machine starts.".into()
                };
                ui.small(impact);
            }
            Err(error) => {
                ui.small(format!("Engine unavailable: {error}"));
            }
        }
    }

    pub(super) fn controls(&mut self, ui: &mut Ui, vm: &Arc<Vm>) {
        let status = vm.status();
        let power = status.power;
        ui.horizontal_wrapped(|ui| {
            match power {
                Power::Off | Power::Suspended => {
                    if ui.button(if power == Power::Off { "Power on" } else { "Resume" }).clicked() {
                        self.page = Page::Machine;
                        self.start_machine();
                    }
                }
                Power::Running | Power::Paused => {
                    if power == Power::Running {
                        if ui.button("Pause").clicked() {
                            self.action(|v| v.pause());
                        }
                        if ui.button("Shut down").clicked() {
                            self.action(|v| v.shut_down_guest(false));
                        }
                        if ui
                            .add_enabled(restart_available(&status), Button::new("Restart"))
                            .on_disabled_hover_text("Restart needs EmuPilot Tools or the QEMU guest agent.")
                            .clicked()
                        {
                            self.action(|v| v.shut_down_guest(true));
                        }
                    } else if ui.button("Resume").clicked() {
                        self.action(|v| v.resume());
                    }
                    if ui
                        .add_enabled(status.state_blocker.is_none(), Button::new("Suspend"))
                        .on_disabled_hover_text(
                            status.state_blocker.as_deref().map(explain_blocker).unwrap_or_default(),
                        )
                        .clicked()
                    {
                        self.action(|v| v.suspend());
                    }
                    if ui.button("Power off").clicked() {
                        let v = vm.clone();
                        self.confirm = Some((
                            format!("Force {} off? Unsaved work will be lost.", v.name()),
                            Box::new(move || {
                                v.power_off()?;
                                Ok(Reply::Done)
                            }),
                        ));
                    }
                    if power == Power::Running
                        && status.state_blocker.is_some()
                        && emupilot_core::vm::hibernate_blocker(&status.guest).is_none()
                        && ui.button("Hibernate guest").clicked()
                    {
                        let v = vm.clone();
                        self.confirm = Some((
                            format!("Hibernate {}? Use Power on to continue where you left off.", v.name()),
                            Box::new(move || {
                                v.hibernate_guest()?;
                                Ok(Reply::Done)
                            }),
                        ));
                    }
                }
                _ => {
                    ui.spinner();
                }
            }
            for (page, title) in
                [(Page::Machine, "Machine"), (Page::Snapshots, "Snapshots"), (Page::Inspector, "Hardware Inspector")]
            {
                ui.selectable_value(&mut self.page, page, title);
            }
            if ui.selectable_label(self.page == Page::Settings, "Settings").on_hover_text("Ctrl+D").clicked() {
                self.engine_preview = None;
                self.page = Page::Settings;
            }
            if power.is_live() {
                let access = vm.reach();
                if ui
                    .add_enabled(access.is_ok(), SelectableLabel::new(self.page == Page::Files, "Files"))
                    .on_disabled_hover_text(access.err().map(|error| error.to_string()).unwrap_or_default())
                    .clicked()
                {
                    self.page = Page::Files;
                    self.list_files(vm.clone(), self.guest_folder.clone());
                }
                let active = self.seamless.lock().unwrap().id == Some(vm.id);
                if (active || vm.status().guest.unity) && ui.selectable_label(active, "Seamless").clicked() {
                    self.toggle_seamless(vm);
                }
                ui.menu_button("Devices", |ui| {
                    self.devices(ui, vm);
                    self.integration_devices(ui, &status);
                    if ui.button("Send Ctrl+Alt+Del").clicked() {
                        self.action(|v| v.send_keys(&["ctrl", "alt", "delete"]));
                    }
                    let state = vm.status();
                    if ui
                        .add_enabled(
                            state.guest.tools.is_some() && state.config.options.copy_paste,
                            Button::new("Send clipboard image to guest"),
                        )
                        .on_disabled_hover_text("Requires EmuPilot Tools and clipboard sharing")
                        .clicked()
                    {
                        self.action(|v| {
                            ensure!(v.status().config.options.copy_paste, "Clipboard sharing is disabled.");
                            let png = clipboard::host_image().context("No supported image on the clipboard.")?;
                            v.send_tools(&HostMessage::Clipboard { kind: ClipboardKind::Image }, &png)
                        });
                        ui.close_menu();
                    }
                    if ui.button("Save screenshot").clicked()
                        && let Some(path) = FileDialog::new().set_file_name("screen.png").save_file()
                    {
                        self.action(move |v| v.screenshot(&path));
                    }
                    if ui.button("Send files to guest").clicked()
                        && let Some(paths) = FileDialog::new().pick_files()
                    {
                        self.action(move |v| v.send_files(&paths).map(|_| ()));
                    }
                });
            }
        });
    }
    pub(super) fn export_ovf(&mut self, parent: PathBuf) {
        self.action(move |v| {
            let name = v.name();
            validate_name(&name)?;
            let target = parent.join(name);
            fs::create_dir(&target)?;
            v.export_ovf(&target).map(|_| ())
        });
    }
    fn list_files(&mut self, vm: Arc<Vm>, folder: String) {
        self.run(move || {
            let folder = if folder.is_empty() { vm.guest_desktop()? } else { folder };
            let files = vm.list_guest_folder(false, &folder)?;
            Ok(Reply::Files(folder, files))
        });
    }
    fn guest_files(&mut self, ui: &mut Ui, vm: Arc<Vm>) {
        ui.heading("Guest files");
        ui.label("Requires EmuPilot Tools or a connected guest agent.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Desktop").clicked() {
                self.list_files(vm.clone(), String::new());
            }
            if ui.text_edit_singleline(&mut self.guest_folder).changed() {
                self.files.clear();
            }
            if ui.button("Open folder").clicked() {
                self.list_files(vm.clone(), self.guest_folder.clone());
            }
            if ui.add_enabled(!self.guest_folder.is_empty(), Button::new("Send files")).clicked()
                && let Some(paths) = FileDialog::new().pick_files()
            {
                let folder = self.guest_folder.clone();
                let vm = vm.clone();
                self.run(move || {
                    let mut pairs = vec![];
                    for path in paths {
                        let name = path.file_name().and_then(|n| n.to_str()).context("Invalid file name")?.to_owned();
                        ensure!(emupilot_tools_proto::is_plain_name(&name), "Invalid guest file name");
                        pairs.push((path, name));
                    }
                    vm.copy_into_folder(&folder, &pairs, &|_| Ok(()))?;
                    let files = vm.list_guest_folder(false, &folder)?;
                    Ok(Reply::Files(folder, files))
                });
            }
        });
        ui.separator();
        for i in 0..self.files.len() {
            let file = &self.files[i];
            if !emupilot_tools_proto::is_plain_name(&file.name) {
                continue;
            }
            let from = emupilot_core::remote::join_guest(&self.guest_folder, &file.name);
            if file.folder {
                if ui.link(format!("{}/", file.name)).clicked() {
                    self.list_files(vm.clone(), from);
                }
            } else if ui.button(format!("{}    {} bytes    Save as…", file.name, file.size)).clicked()
                && let Some(path) = FileDialog::new().set_file_name(&file.name).save_file()
            {
                self.action(move |v| {
                    ensure!(!path.exists(), "Choose a new local file.");
                    v.copy_from_guest(false, &from, &path, &|_| Ok(())).map(|_| ())
                });
            }
        }
    }

    fn devices(&mut self, ui: &mut Ui, vm: &Vm) {
        let config = vm.status().config;
        for d in config.drives {
            ui.horizontal(|ui| {
                ui.label(&d.id);
                if ui.button("Choose image").clicked()
                    && let Some(p) = FileDialog::new().pick_file()
                {
                    let id = d.id.clone();
                    self.action(move |v| v.set_media(&id, Media::Image(p.display().to_string()), true));
                }
                if ui.button("Eject").clicked() {
                    self.action(move |v| v.set_media(&d.id, Media::None, false));
                }
            });
            if let Media::Image(path) = d.media {
                ui.small(path);
            }
        }
        for n in config.nics {
            let mut connected = n.connect_at_power_on;
            if ui.checkbox(&mut connected, format!("{} · {}", n.id, n.network.label())).changed() {
                self.action(move |v| v.set_nic_connected(&n.id, connected));
            }
        }
    }
    pub(super) fn machine(&mut self, ui: &mut Ui, vm: Arc<Vm>) {
        let s = vm.status();
        let c = &s.config;
        ui.heading(&c.name);
        self.controls(ui, &vm);
        ui.separator();
        match self.page {
            Page::Files => match vm.reach() {
                Ok(_) => self.guest_files(ui, vm),
                Err(error) => {
                    ui.label(error.to_string());
                }
            },
            Page::Snapshots => {
                ui.heading("Snapshots");
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.label).hint_text("Snapshot name"));
                    if ui.add_enabled(!self.label.trim().is_empty(), Button::new("Take snapshot")).clicked() {
                        let name = std::mem::take(&mut self.label);
                        self.action(move |v| v.take_snapshot(&name, "", false));
                    }
                });
                for snap in &c.snapshots.items {
                    ui.horizontal_wrapped(|ui| {
                        if c.snapshots.current == Some(snap.id) {
                            ui.colored_label(MINT, "Current");
                        }
                        ui.strong(&snap.name);
                        ui.label(snap.created.date().to_string());
                        let id = snap.id;
                        if ui.button("Restore").clicked() {
                            let v = vm.clone();
                            self.confirm = Some((
                                format!("Return to {} and discard later changes?", snap.name),
                                Box::new(move || {
                                    v.go_to_snapshot(id)?;
                                    Ok(Reply::Done)
                                }),
                            ));
                        }
                        if ui.button("Delete").clicked() {
                            let v = vm.clone();
                            self.confirm = Some((
                                format!("Permanently delete snapshot {}?", snap.name),
                                Box::new(move || {
                                    v.delete_snapshot(id)?;
                                    Ok(Reply::Done)
                                }),
                            ));
                        }
                        if ui.add_enabled(!self.label.trim().is_empty(), Button::new("Rename")).clicked() {
                            let name = std::mem::take(&mut self.label);
                            let desc = snap.description.clone();
                            self.action(move |v| v.rename_snapshot(id, &name, &desc));
                        }
                    });
                    ui.label(&snap.description);
                }
                ui.separator();
                self.snapshot_schedule(ui, &s);
            }
            Page::Inspector => {
                ui.heading("Hardware Inspector");
                if !s.power.is_live() {
                    ui.label("Power on the machine to inspect its hardware.");
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    for (name, command) in [
                        ("Registers", "info registers"),
                        ("Processors", "info cpus"),
                        ("Devices", "info qtree"),
                        ("PCI", "info pci"),
                        ("Memory map", "info mtree"),
                        ("Disks", "info block"),
                        ("Network", "info network"),
                    ] {
                        if ui.button(name).clicked() {
                            let v = vm.clone();
                            self.run(move || Ok(Reply::Inspection(v.hardware()?.ask_monitor(None, command)?)));
                        }
                    }
                });
                self.inspect(ui, &vm);
                ui.monospace(&self.inspection);
            }
            _ => {
                ui.label(format!(
                    "{}    {}    {} CPUs    {} MiB",
                    c.guest,
                    c.arch.label(),
                    c.cpu.total(),
                    c.memory_mib
                ));
                ui.small(vm.file.display().to_string());
                ui.label(&c.description);
                ui.heading("Options");
                if let Some(value) =
                    changed_checkbox(ui, c.options.full_screen_on_power_on, "Enter full screen after powering on")
                {
                    self.action(move |v| v.edit(false, |c| c.options.full_screen_on_power_on = value));
                }
                if let Some(value) =
                    changed_checkbox(ui, c.options.close_tab_on_power_off, "Close the tab after powering off")
                {
                    self.action(move |v| v.edit(false, |c| c.options.close_tab_on_power_off = value));
                }
                if let Some(value) =
                    changed_checkbox(ui, c.options.copy_paste, "Share text and images with EmuPilot Tools")
                {
                    self.action(move |v| v.edit(false, |c| c.options.copy_paste = value));
                }
                if let Some(value) =
                    changed_checkbox(ui, c.options.autofit_guest, "Fit the guest desktop to the window")
                {
                    self.action(move |v| v.edit(false, |c| c.options.autofit_guest = value));
                }
                if let Some(value) = changed_checkbox(
                    ui,
                    c.options.match_scaling,
                    "Give the guest the same display scaling as this computer",
                ) {
                    self.action(move |v| v.edit(false, |c| c.options.match_scaling = value));
                }
                let mut after = c.options.on_power_off;
                ComboBox::from_label("When powering off")
                    .selected_text(POWER_OFF_ACTIONS.iter().find(|a| a.0 == after).unwrap().1)
                    .show_ui(ui, |ui| {
                        for (choice, label) in POWER_OFF_ACTIONS {
                            ui.selectable_value(&mut after, choice, label);
                        }
                    });
                if after != c.options.on_power_off {
                    self.action(move |v| v.edit(false, |c| c.options.on_power_off = after));
                }
                self.devices(ui, &vm);
                ui.add_enabled_ui(s.power.is_editable(), |ui| {
                    ui.heading("Hardware");
                    ui.horizontal_wrapped(|ui| {
                        for delta in [-1, 1] {
                            if ui.button(format!("{delta:+} CPU")).clicked() {
                                self.action(move |v| {
                                    v.edit(true, |c| c.cpu.cores = c.cpu.cores.saturating_add_signed(delta).max(1))
                                });
                            }
                        }
                        for delta in [-256, 256] {
                            if ui.button(format!("{delta:+} MiB")).clicked() {
                                self.action(move |v| {
                                    v.edit(true, |c| c.memory_mib = c.memory_mib.saturating_add_signed(delta).max(64))
                                });
                            }
                        }
                        let mut sound = c.sound;
                        if ui.checkbox(&mut sound, "Sound").changed() {
                            self.action(move |v| v.edit(true, |c| c.sound = sound));
                        }
                    });
                    let mut accel = c.accel;
                    ComboBox::from_label("Virtualization engine")
                        .selected_text(match accel {
                            AccelChoice::Auto => "Automatic",
                            AccelChoice::Hardware => "Hardware acceleration only",
                            AccelChoice::Emulated => "Software emulation",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut accel, AccelChoice::Auto, "Automatic");
                            ui.add_enabled_ui(c.arch == Arch::HOST || accel == AccelChoice::Hardware, |ui| {
                                ui.selectable_value(&mut accel, AccelChoice::Hardware, "Hardware acceleration only");
                            });
                            ui.selectable_value(&mut accel, AccelChoice::Emulated, "Software emulation");
                        });
                    if accel != c.accel {
                        self.action(move |v| v.edit(true, |c| c.accel = accel));
                    }
                    self.virtualization_hint(ui, &s);
                    let mut adapter = c.display.adapter;
                    ComboBox::from_label("Graphics adapter").selected_text(adapter.label()).show_ui(ui, |ui| {
                        for choice in Adapter::choices(c.arch) {
                            ui.selectable_value(&mut adapter, *choice, choice.label());
                        }
                    });
                    if adapter != c.display.adapter {
                        self.action(move |v| v.edit(true, |c| c.display.adapter = adapter));
                    }
                    ui.label(format!("Display at power on   {} × {}", c.display.width, c.display.height));
                    let mut firmware = c.firmware;
                    ComboBox::from_label("Firmware")
                        .selected_text(
                            firmware_choices(c.arch).iter().find(|f| f.0 == firmware).map_or("Unknown", |f| f.1),
                        )
                        .show_ui(ui, |ui| {
                            for (choice, label) in firmware_choices(c.arch) {
                                ui.selectable_value(&mut firmware, *choice, *label);
                            }
                        });
                    if firmware != c.firmware {
                        self.action(move |v| v.edit(true, |c| c.firmware = firmware));
                    }
                    if c.arch == Arch::X86_64 {
                        let ide = c.disks.iter().any(|disk| disk.bus == DiskBus::Ide);
                        let mut old_pc = c.is_old_pc();
                        if ui
                            .add_enabled(!ide, Checkbox::new(&mut old_pc, "Older PC hardware (Intel 440FX with IDE)"))
                            .changed()
                        {
                            self.action(move |v| v.edit(true, |c| c.options.board.old_pc = old_pc));
                        }
                    }
                    for disk in &c.disks {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(&disk.file);
                            let id = disk.id.clone();
                            if disk.compressed.is_some() {
                                if ui.button("Decompress").clicked() {
                                    self.action(move |v| v.decompress_disk(&id));
                                }
                            } else if ui.button("Compress").clicked() {
                                self.action(move |v| v.compress_disk(&id));
                            }
                            if ui.button("Export").clicked()
                                && let Some(path) = FileDialog::new().set_file_name("disk.qcow2").save_file()
                            {
                                let id = disk.id.clone();
                                self.action(move |v| {
                                    ensure!(!path.exists(), "Choose a new file for the exported disk.");
                                    v.export_disk(&id, &path)
                                });
                            }
                        });
                    }
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Export to OVF").clicked()
                            && let Some(parent) = FileDialog::new().pick_folder()
                        {
                            self.export_ovf(parent);
                        }
                        if ui.button("Delete from disk").clicked() {
                            let v = vm.clone();
                            self.confirm = Some((
                                format!("Permanently delete {} and its disks from {}?", v.name(), v.folder().display()),
                                Box::new(move || {
                                    v.delete_from_disk()?;
                                    Ok(Reply::Deleted(v.id))
                                }),
                            ));
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.add(TextEdit::singleline(&mut self.label).hint_text("Clone name"));
                        ui.checkbox(&mut self.linked, "Linked");
                        if ui.add_enabled(!self.label.trim().is_empty(), Button::new("Clone")).clicked() {
                            let (name, linked, root) = (self.label.clone(), self.linked, self.machine_folder());
                            self.run(move || Ok(Reply::Open(vm.clone_to(None, linked, &name, &root)?)));
                        }
                    });
                });
                self.integration_settings(ui, &s);
            }
        }
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn firmware_choices_match_each_architecture() {
        assert_eq!(firmware_choices(Arch::Aarch64), &[(Firmware::Uefi, "UEFI")]);
        assert_eq!(firmware_choices(Arch::X86_64).len(), 3);
        assert!(firmware_choices(Arch::X86_64).iter().any(|f| f.0 == Firmware::UefiSecure));
    }

    #[test]
    fn power_off_choices_cover_every_action() {
        assert_eq!(POWER_OFF_ACTIONS.len(), 3);
        assert!(POWER_OFF_ACTIONS.iter().any(|a| a.0 == OnPowerOff::Nothing));
        assert!(POWER_OFF_ACTIONS.iter().any(|a| a.0 == OnPowerOff::RevertToSnapshot));
        assert!(POWER_OFF_ACTIONS.iter().any(|a| a.0 == OnPowerOff::TakeSnapshot));
    }
}
