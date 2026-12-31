use super::*;
use emupilot_core::{cloud, download, setup};
use icons::Icon;
impl Desktop {
    pub(super) fn shortcuts(&mut self, ctx: &Context) {
        let (m, key) = ctx.input(|i| (i.modifiers, i.keys_down.iter().copied().find(|k| i.key_pressed(*k))));
        let command = m.command || m.ctrl;
        if command && key == Some(Key::Tab) && !self.console.captured() {
            self.cycle(!m.shift);
            return;
        }
        if m.ctrl && m.alt {
            self.console.release();
            match key {
                Some(Key::Insert) if self.selected.is_some() => {
                    self.action(|v| v.send_keys(&["ctrl", "alt", "delete"]))
                }
                Some(Key::Enter) => self.fullscreen(ctx),
                Some(Key::ArrowLeft | Key::ArrowRight) => {
                    self.cycle(key == Some(Key::ArrowRight));
                }
                _ => (),
            }
        } else if !self.console.captured() {
            match key {
                Some(Key::W) if command => {
                    if let Some(vm) = self.vm() {
                        self.request_close(ctx, closing::Target::Tab(vm.id));
                    }
                }
                Some(Key::P) if command && m.shift => {
                    if let Some(vm) = self.vm() {
                        match vm.power() {
                            Power::Running => self.action(|v| v.pause()),
                            Power::Paused => self.action(|v| v.resume()),
                            _ => (),
                        }
                    }
                }
                Some(Key::P) if command => self.page = Page::Preferences,
                Some(Key::D) if command && self.selected.is_some() => self.page = Page::Settings,
                Some(Key::B)
                    if command && self.vm().is_some_and(|v| matches!(v.power(), Power::Off | Power::Suspended)) =>
                {
                    self.page = Page::Machine;
                    self.start_machine();
                }
                Some(Key::G) if command && self.page == Page::Machine => self.console.grab = true,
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
    pub(super) fn network_editor(&mut self, ui: &mut Ui) {
        use emupilot_core::prefs::{Networks, Subnet};
        ui.heading("Virtual Network Editor");
        ui.label("Changes apply when machines next power on.");
        let fields = self.networks.get_or_insert_with(|| {
            let prefs = self.env.prefs.lock().unwrap();
            let n = &prefs.networks;
            [
                n.nat.base.to_string(),
                n.nat.dhcp_first.to_string(),
                n.host_only.base.to_string(),
                n.host_only.dhcp_first.to_string(),
                n.segments.join(", "),
            ]
        });
        for (i, name) in [(0, "NAT"), (2, "Host-only")] {
            ui.heading(name);
            ui.horizontal_wrapped(|ui| {
                ui.label("Subnet");
                ui.add(TextEdit::singleline(&mut fields[i]).desired_width(146.));
                ui.label("First DHCP host");
                ui.add(TextEdit::singleline(&mut fields[i + 1]).desired_width(55.));
            });
        }
        ui.label("LAN segments (comma separated)");
        ui.text_edit_singleline(&mut fields[4]);
        if ui.button("Apply").clicked() {
            let save = || -> Result<()> {
                let nat = Subnet::parse(&fields[0], &fields[1])?;
                let host_only = Subnet::parse(&fields[2], &fields[3])?;
                ensure!(nat.base != host_only.base, "Choose different subnets for NAT and host-only.");
                let mut segments = vec![];
                for name in fields[4].split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    validate_name(name)?;
                    if !segments.iter().any(|old| old == name) {
                        segments.push(name.to_owned());
                    }
                }
                let mut prefs = self.env.prefs.lock().unwrap();
                let mut next = prefs.clone();
                next.networks = Networks { nat, host_only, segments };
                next.save(&self.root.join(".preferences.json"))?;
                *prefs = next;
                Ok(())
            };
            match save() {
                Ok(()) => self.status = "Network settings saved.".into(),
                Err(e) => self.report_error(e.to_string()),
            }
        }
        if ui.button("Close").clicked() {
            self.networks = None;
            self.page = Page::Home;
        }
    }
    pub(super) fn status_bar(&mut self, ctx: &Context) {
        if self.env.prefs.lock().unwrap().show_status_bar
            || !self.status.is_empty()
            || self.pending.is_some()
            || !self.errors.is_empty()
        {
            TopBottomPanel::bottom("status").frame(Frame::new().fill(PANEL).inner_margin(3)).show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.pending.is_some() {
                        ui.spinner();
                        if let Some(progress) = &self.import_progress {
                            ui.label(format!("Importing… {}%", progress.load(std::sync::atomic::Ordering::Relaxed)));
                        } else {
                            ui.label("Working…");
                        }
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
                    if let Some(error) = self.errors.first() {
                        ui.colored_label(Color32::LIGHT_RED, error);
                        if self.errors.len() > 1 {
                            ui.label(format!("({} errors)", self.errors.len()));
                        }
                        if ui.button("Dismiss").clicked() {
                            self.errors.remove(0);
                        }
                    } else {
                        ui.label(&self.status);
                    }
                });
            });
        }
    }
    fn cycle(&mut self, forward: bool) {
        let len = self.tabs.len() + 1;
        let active = self.vm().and_then(|vm| self.tabs.iter().position(|id| *id == vm.id)).map_or(0, |i| i + 1);
        let next = (active + if forward { 1 } else { len - 1 }) % len;
        self.select(next.checked_sub(1).and_then(|i| self.machines.iter().position(|vm| vm.id == self.tabs[i])));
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
                    self.request_close(ui.ctx(), closing::Target::Tab(id));
                }
            });
        }
    }
    pub(super) fn chrome(&mut self, ctx: &Context, enabled: bool) {
        TopBottomPanel::top("bar").frame(Frame::new().fill(PANEL).inner_margin(3)).show(ctx, |ui| {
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
                    if ui.button("Scan for Virtual Machines...").clicked() {
                        ui.close_menu();
                        if let Some(folder) = FileDialog::new().set_directory(&self.root).pick_folder() {
                            self.run(move || {
                                let mut paths = vec![];
                                emupilot_core::library::find_configurations(&folder, 6, &mut paths);
                                Ok(Reply::Scanned(paths))
                            });
                        }
                    }
                    if ui.button("Import a machine").clicked() {
                        self.choose(true);
                        ui.close_menu();
                    }
                    if ui
                        .add_enabled(
                            self.vm().is_some_and(|vm| vm.power() == Power::Off),
                            Button::new("Export to OVF..."),
                        )
                        .clicked()
                    {
                        ui.close_menu();
                        if let Some(parent) = FileDialog::new().pick_folder() {
                            self.export_ovf(parent);
                        }
                    }
                    if ui.button("Connect an AI agent...").clicked() {
                        self.page = Page::Agents;
                        ui.close_menu();
                    }
                    if ui.add_enabled(self.selected.is_some(), Button::new("Close Tab    Ctrl+W")).clicked() {
                        if let Some(vm) = self.vm() {
                            self.request_close(ctx, closing::Target::Tab(vm.id));
                        }
                        ui.close_menu();
                    }
                    if ui.button("Refresh library").clicked() {
                        if let Err(e) = self.refresh() {
                            self.report_error(e.to_string());
                        }
                        ui.close_menu();
                    }
                    if ui.button("Exit").clicked() {
                        self.request_close(ctx, closing::Target::App);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    if ui.button("Virtual Network Editor...").clicked() {
                        self.page = Page::Networks;
                        ui.close_menu();
                    }
                    if ui.button("Preferences    Ctrl+P").clicked() {
                        self.page = Page::Preferences;
                        ui.close_menu();
                    }
                });
                ui.menu_button("View", |ui| {
                    ui.checkbox(&mut self.sidebar, "Machines     F9");
                    ui.checkbox(&mut self.tabs_visible, "Tabs");
                    ui.checkbox(&mut self.env.prefs.lock().unwrap().show_status_bar, "Status Bar");
                    if let Some(vm) = self.vm()
                        && vm.session().is_some()
                    {
                        if ui.button("Console View").clicked() {
                            self.leave_seamless();
                            self.page = Page::Machine;
                            ui.close_menu();
                        }
                        if vm.status().guest.unity && ui.button("Seamless").clicked() {
                            self.toggle_seamless(&vm);
                            ui.close_menu();
                        }
                        if ui.button("Fit Guest Now").clicked() {
                            self.console.fit = true;
                            ui.close_menu();
                        }
                        if ui.button("Fit Window Now").clicked() {
                            self.console.fit_window = true;
                            ui.close_menu();
                        }
                        let mut auto = vm.status().config.options.autofit_guest;
                        if ui.checkbox(&mut auto, "Autofit Guest").changed() {
                            self.action(move |vm| vm.edit(false, |c| c.options.autofit_guest = auto));
                        }
                    }
                    ui.menu_button("Stretch Guest", |ui| {
                        use emupilot_core::prefs::Stretch;
                        let mut prefs = self.env.prefs.lock().unwrap();
                        ui.selectable_value(&mut prefs.stretch, Stretch::None, "One pixel per pixel");
                        ui.selectable_value(&mut prefs.stretch, Stretch::KeepAspect, "Keep aspect ratio");
                        ui.selectable_value(&mut prefs.stretch, Stretch::Free, "Fill window");
                    });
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
                ui.menu_button("Tabs", |ui| {
                    self.tabs(ui);
                    if ui.button("Next Tab    Ctrl+Tab").clicked() {
                        self.cycle(true);
                        ui.close_menu();
                    }
                    if ui.button("Previous Tab    Ctrl+Shift+Tab").clicked() {
                        self.cycle(false);
                        ui.close_menu();
                    }
                });
                ui.menu_button("Help", |ui| {
                    if ui.button("Review Log").clicked() {
                        self.page = Page::LogReview;
                        ui.close_menu();
                    }
                    ui.separator();
                    ui.label(format!("EmuPilot Workstation {}", emupilot_core::update::VERSION));
                    #[cfg(unix)]
                    if ui.button("Check for updates").clicked() {
                        self.check_updates(true);
                        ui.close_menu();
                    }
                    ui.hyperlink_to("Release notes and downloads", emupilot_core::update::PAGE);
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
                if icons::button(ui, Icon::Tabs, "Show or hide tabs", false) {
                    self.tabs_visible = !self.tabs_visible;
                }
                if icons::button(ui, Icon::Settings, "Preferences", self.page == Page::Preferences) {
                    self.page = Page::Preferences;
                }
            });
        });
        self.status_bar(ctx);
        if self.sidebar {
            SidePanel::right("machines").default_width(230.).width_range(150. ..=350.).show(ctx, |ui| {
                if !enabled {
                    ui.disable();
                }
                ui.horizontal(|ui| {
                    ui.strong("MACHINES");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(Button::new("×").frame(false)).clicked() {
                            self.sidebar = false;
                        }
                    });
                });
                Frame::new().stroke(Stroke::new(1_f32, rgb(0x35465e))).inner_margin(4).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(14.), Sense::hover());
                        let stroke = Stroke::new(1.4_f32, DIM);
                        ui.painter().circle_stroke(r.center() - Vec2::splat(2.), 4., stroke);
                        ui.painter().line_segment([r.center() + Vec2::splat(1.), r.max], stroke);
                        ui.add(
                            TextEdit::singleline(&mut self.search)
                                .background_color(PANEL)
                                .hint_text(RichText::new("Type here to search").color(DIM))
                                .desired_width(f32::INFINITY),
                        );
                    });
                });
                let list = ui.available_rect_before_wrap();
                ui.painter().rect_filled(list.expand2(vec2(8., 0.)), 0, Color32::BLACK);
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
        TopBottomPanel::bottom("tabs").frame(Frame::new().fill(rgb(0x0c121c)).inner_margin(2)).show(ctx, |ui| {
            if !enabled {
                ui.disable();
            }
            ScrollArea::horizontal().show(ui, |ui| {
                ui.visuals_mut().selection.bg_fill = BG;
                ui.horizontal(|ui| self.tabs(ui));
            });
        });
    }
    pub(super) fn home(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().show(ui, |ui| {
            ui.add_space((ui.available_height() * 0.08).clamp(8., 56.));
            ui.vertical_centered(|ui| {
                ui.set_max_width(emupilot_workspace_ui::WIDTH);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.colored_label(MINT, emupilot_workspace_ui::BRAND);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(emupilot_workspace_ui::TITLE).size(if ui.available_width() < 380. {
                            26.
                        } else {
                            36.
                        }));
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
                    ui.add_space(3.);
                    ui.spacing_mut().item_spacing.y = 5.;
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
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.link(RichText::new("Review permissions").color(MINT)).clicked() {
                                self.page = Page::Agents;
                            }
                        });
                    });
                    ui.separator();
                    for line in self.qemu.lines() {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(16.), Sense::hover());
                            ui.painter().circle_filled(r.center(), 6.5, MINT);
                            ui.painter().text(r.center(), Align2::CENTER_CENTER, "i", FontId::proportional(12.), BG);
                            ui.label(line);
                        });
                    }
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
                drop(prefs);
                self.report_error(format!("Could not save preferences: {e:#}"));
            }
        } else {
            ui.heading("Preferences");
            #[cfg(unix)]
            self.update_options(ui);
            {
                let mut prefs = self.env.prefs.lock().unwrap();
                let before =
                    (prefs.reopen_tabs, prefs.on_close, prefs.grab_on_motion, prefs.grab_on_click, prefs.grab_on_key);
                ui.checkbox(&mut prefs.reopen_tabs, "Open the tabs from last time when the app starts");
                use emupilot_core::prefs::OnClose;
                ui.label("When closing with virtual machines still running");
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut prefs.on_close, OnClose::Ask, "Ask me");
                    ui.selectable_value(&mut prefs.on_close, OnClose::RunInBackground, "Run in Background");
                    ui.selectable_value(&mut prefs.on_close, OnClose::PowerOff, "Power Off");
                });
                if prefs.on_close == OnClose::PowerOff {
                    ui.label("Closing will force power off. Unsaved work will be lost.");
                }
                ui.heading("Input");
                ui.checkbox(&mut prefs.grab_on_motion, "Give the guest the keyboard while the pointer is over it");
                ui.checkbox(&mut prefs.grab_on_click, "Give the guest keyboard and pointer on mouse click");
                ui.checkbox(&mut prefs.grab_on_key, "Give the guest the keyboard on key press");
                ui.label("Press Ctrl+Alt to release input. Press Ctrl+G to capture it.");
                if before
                    != (prefs.reopen_tabs, prefs.on_close, prefs.grab_on_motion, prefs.grab_on_click, prefs.grab_on_key)
                    && let Err(e) = prefs.save(&self.root.join(".preferences.json"))
                {
                    drop(prefs);
                    self.report_error(format!("Could not save preferences: {e:#}"));
                }
            }
            ui.heading("Locations");
            let folder = self.machine_folder();
            ui.label(format!("Default location for new virtual machines   {}", folder.display()));
            if ui.button("Choose machine folder").clicked()
                && let Some(dir) = FileDialog::new().set_directory(folder).pick_folder()
            {
                self.env.prefs.lock().unwrap().vm_folder = Some(dir);
                if let Err(e) = self.save_workspace() {
                    self.report_error(format!("{e:#}"));
                }
            }
            ui.label(&self.qemu);
            if ui.button("Choose QEMU folder").clicked()
                && let Some(dir) = FileDialog::new().pick_folder()
            {
                match emupilot_core::host::Qemu::locate(Some(&dir)) {
                    Ok(_) => {
                        self.env.prefs.lock().unwrap().qemu_dir = Some(dir);
                        self.qemu = Self::probe(&self.env);
                        if let Err(e) = self.save_workspace() {
                            self.report_error(format!("{e:#}"));
                        }
                    }
                    Err(e) => self.report_error(format!("{e:#}")),
                }
            }
        }
    }
    pub(super) fn create(&mut self, ui: &mut Ui) {
        ui.heading("Create a machine");
        let root = self.machine_folder();
        let vm = &mut self.draft;
        ComboBox::from_label("Guest OS")
            .selected_text(format!("{} · {}", vm.guest.name, vm.guest.arch.label()))
            .show_ui(ui, |ui| {
                for g in GUESTS {
                    if ui.selectable_label(g.id == vm.guest.id, format!("{} · {}", g.name, g.arch.label())).clicked() {
                        change_guest(vm, g, self.env.host.cpus());
                        vm.memory_mib = self.env.host.suits(g);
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
        egui::ComboBox::from_label("Disk controller").selected_text(vm.disk_bus.label()).show_ui(ui, |ui| {
            for &bus in emupilot_core::model::DiskBus::choices(vm.guest.arch) {
                ui.selectable_value(&mut vm.disk_bus, bus, bus.label());
            }
        });
        ui.checkbox(&mut vm.compressed, "Compress disk");
        ui.horizontal(|ui| {
            ui.label("Network");
            ui.selectable_value(&mut vm.network, None, "None");
            ui.selectable_value(&mut vm.network, Some(Network::Nat), "NAT");
            ui.selectable_value(&mut vm.network, Some(Network::HostOnly), "Host-only");
            if ui.selectable_label(matches!(vm.network, Some(Network::Bridged(_))), "Bridged").clicked()
                && !matches!(vm.network, Some(Network::Bridged(_)))
            {
                vm.network = Some(Network::Bridged(String::new()));
            }
            if ui.selectable_label(matches!(vm.network, Some(Network::LanSegment(_))), "LAN segment").clicked() {
                vm.network = Some(Network::LanSegment("Private".into()));
            }
        });
        ui.horizontal(|ui| {
            if let Some(Network::Bridged(name)) = &mut vm.network {
                ui.label(if cfg!(target_os = "macos") {
                    "Network interface (e.g. en0)"
                } else {
                    "Bridged TAP (e.g. tap0)"
                });
                ui.text_edit_singleline(name);
            }
            if let Some(Network::LanSegment(name)) = &mut vm.network {
                ui.label("Segment name");
                ui.text_edit_singleline(&mut *name);
                let prefs = self.env.prefs.lock().unwrap();
                if !prefs.networks.segments.is_empty() {
                    ui.menu_button("Saved segments", |ui| {
                        for segment in &prefs.networks.segments {
                            if ui.button(segment).clicked() {
                                name.clone_from(segment);
                                ui.close_menu();
                            }
                        }
                    });
                }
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
                self.suggested = emupilot_core::iso::volume_label(&path)
                    .as_deref()
                    .and_then(emupilot_core::catalog::detect)
                    .or_else(|| path.file_name()?.to_str().and_then(emupilot_core::catalog::suggest));
                vm.media = Media::Image(path.display().to_string());
            }
            if let Media::Image(path) = &vm.media {
                ui.label(path);
                if let Some(guest) = self.suggested {
                    if guest.id != vm.guest.id && ui.button(format!("Use {} defaults", guest.name)).clicked() {
                        change_guest(vm, guest, self.env.host.cpus());
                        vm.memory_mib = self.env.host.suits(guest);
                    }
                } else {
                    ui.label("Unknown disc. Choose a guest OS or a generic profile above.");
                }
                if ui.button("Remove ISO").clicked() {
                    self.suggested = None;
                    vm.media = Media::None;
                }
            }
        }
        if ui.button("Create machine").clicked() {
            let mut spec = vm.clone();
            let env = self.env.clone();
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

fn change_guest(vm: &mut NewVm, guest: &'static emupilot_core::catalog::Guest, cores: u32) {
    let name = if vm.name == vm.guest.name { guest.name } else { &vm.name };
    let mut next = NewVm::recommended(guest, name, vm.folder.clone(), cores);
    next.media = vm.media.clone();
    *vm = next;
}

#[test]
fn guest_defaults_keep_the_selected_disc_and_custom_name() {
    let mut vm = NewVm::recommended(&GUESTS[0], "My machine", PathBuf::new(), 4);
    vm.media = Media::Image("setup.iso".into());
    for guest in GUESTS {
        change_guest(&mut vm, guest, 4);
        assert_eq!(vm.media, Media::Image("setup.iso".into()));
        assert_eq!(vm.name, "My machine");
        assert_eq!(vm.disk_bus, guest.disk_bus);
        assert_eq!(vm.guest.id, guest.id);
    }
}
