use super::*;
use emupilot_core::{cloud, download, setup};
use icons::Icon;
impl Desktop {
    pub(super) fn shortcuts(&mut self, ctx: &Context) {
        let (m, key) = ctx.input(|i| (i.modifiers, i.keys_down.iter().copied().find(|k| i.key_pressed(*k))));
        let command = m.command || m.ctrl;
        if m.ctrl && m.alt {
            self.console.release();
            match key {
                Some(Key::Enter) => self.fullscreen(ctx),
                Some(Key::ArrowLeft | Key::ArrowRight) => {
                    let len = self.tabs.len() + 1;
                    let active =
                        self.vm().and_then(|vm| self.tabs.iter().position(|id| *id == vm.id)).map_or(0, |i| i + 1);
                    let next = (active + if key == Some(Key::ArrowRight) { 1 } else { len - 1 }) % len;
                    self.select(
                        next.checked_sub(1).and_then(|i| self.machines.iter().position(|vm| vm.id == self.tabs[i])),
                    );
                }
                _ => (),
            }
        } else if !self.console.captured() {
            match key {
                Some(Key::W) if command => {
                    if let Some(vm) = self.vm() {
                        self.close_tab(vm.id);
                    }
                }
                Some(Key::F9) => self.sidebar = !self.sidebar,
                Some(Key::N) if command => self.page = Page::Create,
                Some(Key::O) if command => self.choose(false),
                Some(Key::M) if command && self.selected.is_some() => self.page = Page::Snapshots,
                Some(Key::I) if command && self.selected.is_some() => self.page = Page::Inspector,
                Some(Key::Escape) if self.fullscreen => self.fullscreen(ctx),
                _ => (),
            }
        }
    }
    fn tabs(&mut self, ui: &mut Ui) {
        let home = ui.selectable_label(self.page == Page::Home, "      Home  ");
        icons::paint(ui.painter(), home.rect.left_center() + vec2(10., 0.), Icon::Home);
        if self.page == Page::Home {
            ui.painter().hline(home.rect.x_range(), home.rect.bottom(), Stroke::new(2_f32, MINT));
        }
        if home.clicked() {
            self.select(None);
        }
        for id in self.tabs.clone() {
            let Some(i) = self.machines.iter().position(|v| v.id == id) else { continue };
            ui.horizontal(|ui| {
                if ui.selectable_label(self.selected == Some(i), self.machines[i].name()).clicked() {
                    self.select(Some(i));
                }
                if ui.small_button("×").on_hover_text("Close tab (Ctrl+W)").clicked() {
                    self.close_tab(id);
                }
            });
        }
    }
    pub(super) fn chrome(&mut self, ctx: &Context, enabled: bool) {
        TopBottomPanel::top("bar").frame(Frame::new().fill(PANEL).inner_margin(6)).show(ctx, |ui| {
            if !enabled {
                ui.disable();
            }
            egui::menu::bar(ui, |ui| {
                if icons::button(ui, Icon::Plane, "Home", false) {
                    self.select(None);
                }
                ui.menu_button("File", |ui| {
                    if ui.button("Create a machine    Ctrl+N").clicked() {
                        self.page = Page::Create;
                        ui.close_menu();
                    }
                    if ui.button("Open a machine      Ctrl+O").clicked() {
                        self.choose(false);
                        ui.close_menu();
                    }
                    if ui.button("Import a machine").clicked() {
                        self.choose(true);
                        ui.close_menu();
                    }
                    if ui.button("Refresh library").clicked() {
                        if let Err(e) = self.refresh() {
                            self.status = e.to_string();
                        }
                        ui.close_menu();
                    }
                    if ui.button("Exit").clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    if ui.button("Preferences").clicked() {
                        self.page = Page::Preferences;
                        ui.close_menu();
                    }
                });
                ui.menu_button("View", |ui| {
                    ui.checkbox(&mut self.sidebar, "Machines     F9");
                    if ui.button("Full screen    Ctrl+Alt+Enter").clicked() {
                        self.fullscreen(ctx);
                        ui.close_menu();
                    }
                });
                ui.menu_button("VM", |ui| {
                    if let Some(vm) = self.vm() {
                        self.controls(ui, &vm);
                    } else {
                        ui.label("Select a machine first.");
                    }
                });
                ui.menu_button("Tabs", |ui| self.tabs(ui));
                ui.menu_button("Help", |ui| {
                    ui.label(concat!("EmuPilot Workstation ", env!("CARGO_PKG_VERSION")));
                    ui.label("Click the screen to type. Ctrl+Alt releases input.");
                    ui.hyperlink_to(
                        "User guide",
                        "https://github.com/Forrest-Technologies/emupilot-workstation#readme",
                    );
                });
                ui.separator();
                if icons::button(ui, Icon::Agent, "Connect an AI agent", self.page == Page::Agents) {
                    self.page = Page::Agents;
                }
                if icons::button(ui, Icon::Machines, "Machines (F9)", self.sidebar) {
                    self.sidebar = !self.sidebar;
                }
                if icons::button(ui, Icon::Tabs, "Show or hide tabs", self.tabs_visible) {
                    self.tabs_visible = !self.tabs_visible;
                }
                if icons::button(ui, Icon::Settings, "Preferences", self.page == Page::Preferences) {
                    self.page = Page::Preferences;
                }
            });
        });
        TopBottomPanel::bottom("status").frame(Frame::new().fill(PANEL).inner_margin(5)).show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if self.pending.is_some() {
                    ui.spinner();
                    ui.label("Working…");
                }
                if let Some(vm) = self.vm() {
                    let s = vm.status();
                    ui.colored_label(MINT, s.power.label());
                    if let Some(a) = s.activity {
                        ui.label(a.label);
                        if let Some(p) = a.percent {
                            ui.label(format!("{p:.0}%"));
                        }
                    }
                }
                ui.label(&self.status);
            });
        });
        if self.sidebar {
            SidePanel::right("machines").default_width(225.).width_range(150. ..=350.).show(ctx, |ui| {
                if !enabled {
                    ui.disable();
                }
                ui.horizontal(|ui| {
                    ui.strong("MACHINES");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("×").clicked() {
                            self.sidebar = false;
                        }
                    });
                });
                ui.add(
                    TextEdit::singleline(&mut self.search)
                        .hint_text("Type here to search")
                        .desired_width(f32::INFINITY),
                );
                ui.separator();
                ScrollArea::vertical().show(ui, |ui| {
                    for i in 0..self.machines.len() {
                        let vm = &self.machines[i];
                        if !vm.name().to_lowercase().contains(&self.search.to_lowercase()) {
                            continue;
                        }
                        let title = format!("{}\n{}", vm.name(), vm.power().label());
                        if ui.selectable_label(self.selected == Some(i), title).clicked() {
                            self.select(Some(i));
                        }
                    }
                });
            });
        }
        if !self.tabs_visible {
            return;
        }
        TopBottomPanel::bottom("tabs").show(ctx, |ui| {
            if !enabled {
                ui.disable();
            }
            ScrollArea::horizontal().show(ui, |ui| {
                ui.horizontal(|ui| self.tabs(ui));
            });
        });
    }
    pub(super) fn home(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().show(ui, |ui| {
            ui.add_space((ui.available_height() * 0.08).clamp(8., 60.));
            ui.vertical_centered(|ui| {
                ui.set_max_width(emupilot_workspace_ui::WIDTH);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.colored_label(MINT, emupilot_workspace_ui::BRAND);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(emupilot_workspace_ui::TITLE).size(36.));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            #[cfg(unix)]
                            let ram = self.env.host.memory_mib();
                            #[cfg(windows)]
                            let ram = self.env.host.memory_mib;
                            ui.colored_label(
                                DIM,
                                format!("{} CPUs    /    {} GB RAM", self.env.host.cpus(), ram.div_ceil(1024)),
                            );
                        });
                    });
                    ui.add_space(6.);
                    for action in emupilot_workspace_ui::HOME {
                        use emupilot_workspace_ui::Action;
                        let (title, detail, shortcut) = (action.title(), action.detail(), action.shortcut());
                        let icon = match action {
                            Action::Create => Icon::New,
                            Action::Open => Icon::Folder,
                            Action::Import => Icon::Import,
                            Action::Agent => Icon::Agent,
                        };
                        let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), 73.), Sense::click());
                        let painter = ui.painter();
                        let (fill, ink) = action.colors();
                        let (fill, ink) = (rgb(fill), rgb(ink));
                        painter.rect_filled(r, 7, if response.hovered() { fill.gamma_multiply(1.3) } else { fill });
                        let draw = |x, y, text: &str, size, color| {
                            painter.text(
                                r.min + vec2(x, y),
                                Align2::LEFT_CENTER,
                                text,
                                FontId::proportional(size),
                                color,
                            );
                        };
                        icons::paint(painter, r.left_center() + vec2(26., 0.), icon);
                        draw(52., 27., title, 16., ink);
                        draw(52., 49., detail, if r.width() < 395. { 12. } else { 14. }, DIM);
                        if r.width() > 460. && !shortcut.is_empty() {
                            painter.rect_filled(
                                Rect::from_min_size(r.min + vec2(r.width() - 103., 25.), vec2(64., 24.)),
                                4,
                                BG,
                            );
                            draw(r.width() - 94., 37., shortcut, 13., DIM);
                        }
                        draw(r.width() - 22., 37., "›", 18., DIM);
                        if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                            match action {
                                Action::Create => self.page = Page::Create,
                                Action::Open => self.choose(false),
                                Action::Import => self.choose(true),
                                Action::Agent => self.page = Page::Agents,
                            }
                        }
                    }
                    ui.add_space(8.);
                    ui.horizontal(|ui| {
                        let (dot, _) = ui.allocate_exact_size(Vec2::splat(18.), Sense::hover());
                        icons::paint(ui.painter(), dot.center(), Icon::Dot);
                        let enabled = self.env.prefs.lock().unwrap().agents.enabled;
                        ui.label(if enabled { "Agent access enabled" } else { "Agent access disabled" });
                        if ui.link("Review permissions").clicked() {
                            self.page = Page::Agents;
                        }
                    });
                    ui.separator();
                    ui.label(&self.qemu);
                });
            });
        });
    }
    pub(super) fn preferences(&mut self, ui: &mut Ui) {
        if self.page == Page::Agents {
            ui.heading("Connect an AI agent");
            ui.label("Keep Workstation open while your client connects. Agents use the machines in this window.");
            let exe = std::env::current_exe().unwrap_or_default();
            let config = serde_json::json!({"mcpServers":{"emupilot":{"command":exe,"args":["mcp"]}}});
            let text = serde_json::to_string_pretty(&config).unwrap();
            ui.code(&text);
            if ui.button("Copy configuration").clicked() {
                ui.ctx().copy_text(text);
            }
            ui.separator();
            ui.heading("Agent permissions");
            let mut prefs = self.env.prefs.lock().unwrap();
            let before = prefs.agents.clone();
            let rules = &mut prefs.agents;
            ui.checkbox(&mut rules.enabled, "Enable agent access");
            for (title, choice) in [
                ("Use machines", &mut rules.operate),
                ("Inspect and change hardware", &mut rules.hardware),
                ("Create machines", &mut rules.create),
                ("Delete machines", &mut rules.delete),
            ] {
                ui.horizontal_wrapped(|ui| {
                    ui.label(title);
                    for p in emupilot_core::agents::Permission::ALL {
                        ui.selectable_value(choice, p, p.label());
                    }
                });
            }
            if rules != &before
                && let Err(e) = prefs.save(&self.root.join(".preferences.json"))
            {
                self.status = format!("Could not save preferences: {e:#}");
            }
        } else {
            ui.heading("Preferences");
            ui.checkbox(&mut self.env.prefs.lock().unwrap().reopen_tabs, "Reopen tabs at startup");
            ui.label(format!("Machine folder   {}", self.root.display()));
            ui.label(&self.qemu);
            if ui.button("Choose QEMU folder").clicked()
                && let Some(dir) = FileDialog::new().pick_folder()
            {
                match emupilot_core::host::Qemu::locate(Some(&dir)) {
                    Ok(qemu) => {
                        self.env.prefs.lock().unwrap().qemu_dir = Some(dir);
                        self.qemu = format!("QEMU {} is installed.", qemu.version_text());
                        if let Err(e) = self.save_workspace() {
                            self.status = format!("{e:#}");
                        }
                    }
                    Err(e) => self.status = format!("{e:#}"),
                }
            }
        }
    }
    pub(super) fn create(&mut self, ui: &mut Ui) {
        ui.heading("Create a machine");
        let vm = &mut self.draft;
        ComboBox::from_label("Guest OS")
            .selected_text(format!("{} · {}", vm.guest.name, vm.guest.arch.label()))
            .show_ui(ui, |ui| {
                for g in GUESTS {
                    if ui.selectable_label(g.id == vm.guest.id, format!("{} · {}", g.name, g.arch.label())).clicked() {
                        *vm = NewVm::recommended(g, g.name, self.root.clone(), self.env.host.cpus());
                        self.ready = false;
                    }
                }
            });
        ui.horizontal(|ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut vm.name);
        });
        ui.add(Slider::new(&mut vm.cpu.cores, 1..=self.env.host.cpus().max(1)).text("CPU cores"));
        ui.add(
            Slider::new(&mut vm.memory_mib, 64..=self.env.host.max_guest_memory_mib().max(512))
                .logarithmic(true)
                .text("Memory (MiB)"),
        );
        if let NewDisk::Create { gib, .. } = &mut vm.disk {
            ui.add(Slider::new(gib, 1..=2048).logarithmic(true).text("Disk (GiB)"));
        }
        if vm.guest.arch == Arch::X86_64 {
            use emupilot_core::model::Firmware;
            ui.horizontal(|ui| {
                ui.label("Firmware");
                ui.selectable_value(&mut vm.firmware, Firmware::Bios, "BIOS");
                ui.selectable_value(&mut vm.firmware, Firmware::Uefi, "UEFI");
                ui.selectable_value(&mut vm.firmware, Firmware::UefiSecure, "Secure Boot");
            });
        }
        ui.checkbox(&mut vm.compressed, "Compress disk");
        ui.horizontal(|ui| {
            ui.label("Network");
            ui.selectable_value(&mut vm.network, None, "None");
            ui.selectable_value(&mut vm.network, Some(Network::Nat), "NAT");
            ui.selectable_value(&mut vm.network, Some(Network::HostOnly), "Host-only");
            if ui.selectable_label(matches!(vm.network, Some(Network::LanSegment(_))), "LAN segment").clicked() {
                vm.network = Some(Network::LanSegment("Private".into()));
            }
        });
        ui.horizontal(|ui| {
            if let Some(Network::LanSegment(name)) = &mut vm.network {
                ui.label("Segment name");
                ui.text_edit_singleline(name);
            }
        });
        if vm.network.is_some() {
            ComboBox::from_label("Network adapter").selected_text(vm.nic_model.label()).show_ui(ui, |ui| {
                for &model in emupilot_core::model::NicModel::choices(vm.guest.arch) {
                    ui.selectable_value(&mut vm.nic_model, model, model.label());
                }
            });
        }
        let ready = cloud::of(vm.guest.id);
        if let Some(image) = ready {
            ui.checkbox(&mut self.ready, format!("Download installed {} ({} MB)", image.name, image.megabytes));
        }
        if self.ready {
            ui.horizontal(|ui| {
                ui.label("User");
                ui.text_edit_singleline(&mut self.account.user);
            });
            ui.horizontal(|ui| {
                ui.label("Password");
                ui.add(TextEdit::singleline(&mut self.account.password).password(true));
            });
        } else {
            if ui.button("Choose installation ISO").clicked()
                && let Some(path) = FileDialog::new().add_filter("ISO", &["iso"]).pick_file()
            {
                vm.media = Media::Image(path.display().to_string());
            }
            if let Media::Image(path) = &vm.media {
                ui.label(path);
                if ui.button("Remove ISO").clicked() {
                    vm.media = Media::None;
                }
            }
        }
        if ui.button("Create machine").clicked() {
            let mut spec = vm.clone();
            let env = self.env.clone();
            let root = self.root.clone();
            let answers = self.ready.then(|| setup::Answers {
                account: std::mem::take(&mut self.account),
                locale: "en-US".into(),
                ..Default::default()
            });
            self.run(move || {
                validate_name(&spec.name)?;
                spec.folder = root.join(&spec.name);
                ensure!(!spec.folder.exists(), "Choose a new name. That folder already exists.");
                let qemu = env.qemu()?;
                if let Some(a) = &answers {
                    a.account.check(spec.guest.easy_install)?;
                    let from = ready.context("No installed image")?.get(
                        &root.join(".images"),
                        &download::download,
                        &|_| true,
                    )?;
                    let min_gib = match spec.disk {
                        NewDisk::Create { gib, .. } => gib,
                        _ => 1,
                    };
                    spec.disk = NewDisk::Copy { from, min_gib };
                    spec.media = Media::None;
                }
                Ok(Reply::Open(setup::build(spec, &qemu, answers.as_ref(), None)?))
            });
        }
    }
}
