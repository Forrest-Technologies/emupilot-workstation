use super::*;
use emupilot_core::model::AccelChoice;
impl Desktop {
    pub(super) fn controls(&mut self, ui: &mut Ui, vm: &Arc<Vm>) {
        let power = vm.power();
        ui.horizontal_wrapped(|ui| {
            match power {
                Power::Off | Power::Suspended => {
                    if ui.button(if power == Power::Off { "Power on" } else { "Resume" }).clicked() {
                        self.page = Page::Machine;
                        self.action(|v| v.power_on(false));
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
                        if ui.button("Restart").clicked() {
                            self.action(|v| v.shut_down_guest(true));
                        }
                    } else if ui.button("Resume").clicked() {
                        self.action(|v| v.resume());
                    }
                    if ui.button("Suspend").clicked() {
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
                self.page = Page::Settings;
            }
            if power.is_live() {
                if ui.selectable_label(self.page == Page::Files, "Files").clicked() {
                    self.page = Page::Files;
                    self.list_files(vm.clone(), self.guest_folder.clone());
                }
                let active = self.seamless.lock().unwrap().id == Some(vm.id);
                if (active || vm.status().guest.unity) && ui.selectable_label(active, "Seamless").clicked() {
                    self.toggle_seamless(vm);
                }
                ui.menu_button("Devices", |ui| {
                    self.devices(ui, vm);
                    if ui.button("Send Ctrl+Alt+Del").clicked() {
                        self.action(|v| v.send_keys(&["ctrl", "alt", "delete"]));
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
            Page::Files => self.guest_files(ui, vm),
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
                ui.add_enabled_ui(s.power.is_editable(), |ui| {
                    let mut share = c.options.copy_paste;
                    if ui.checkbox(&mut share, "Share text clipboard with EmuPilot Tools").changed() {
                        self.action(move |v| v.edit(false, |c| c.options.copy_paste = share));
                    }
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
                    let mut hardware = c.accel == AccelChoice::Hardware;
                    if ui
                        .add_enabled(
                            c.arch == Arch::HOST || hardware,
                            Checkbox::new(&mut hardware, "Hardware virtualization"),
                        )
                        .changed()
                    {
                        self.action(move |v| {
                            v.edit(true, |c| {
                                c.accel = if hardware { AccelChoice::Hardware } else { AccelChoice::Emulated }
                            })
                        });
                    }
                    self.devices(ui, &vm);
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
                            let (name, linked, root) = (self.label.clone(), self.linked, self.root.clone());
                            self.run(move || Ok(Reply::Open(vm.clone_to(None, linked, &name, &root)?)));
                        }
                    });
                });
            }
        }
    }
}
