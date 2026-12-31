//! Workstation for Linux and macOS. All machine operations belong to the same engine as the Windows app.
#[cfg(unix)]
mod agents;
mod clipboard;
mod closing;
mod console;
mod icons;
mod import;
mod inspector;
mod integration;
mod log_review;
mod machine;
mod schedule;
mod seamless;
#[cfg(test)]
mod tests;
#[cfg(unix)]
mod updates;
mod workspace;

use anyhow::{Context as _, Result, ensure};
use eframe::egui::{self, *};
use emupilot_core::{
    catalog::GUESTS,
    host::Host,
    library::{NewDisk, NewVm},
    model::{Arch, Media, Network, validate_name},
    ovf::Import,
    packed::server,
    prefs::Prefs,
    vm::{Env, Event as VmEvent, Power, Vm},
};
use emupilot_tools_proto::{ClipboardKind, GuestMessage, HostMessage};
use rfd::FileDialog;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use uuid::Uuid;

const fn rgb(color: u32) -> Color32 {
    Color32::from_rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}
const BG: Color32 = rgb(emupilot_workspace_ui::PAGE);
const PANEL: Color32 = rgb(emupilot_workspace_ui::BAR);
const MINT: Color32 = rgb(emupilot_workspace_ui::ACCENT);
const DIM: Color32 = rgb(emupilot_workspace_ui::MUTED);

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [flag, folder] = args.as_slice()
        && flag == server::ARGUMENT
    {
        return server::run(Path::new(folder));
    }
    let _ = server::PROGRAM.set(std::env::current_exe()?);
    let home = PathBuf::from(
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).context("Missing home directory")?,
    );
    #[cfg(unix)]
    let control = home.join(".emupilot-workstation");
    #[cfg(unix)]
    if matches!(args.as_slice(),[cmd] if cmd=="mcp") {
        return agents::relay_to_app(&control);
    }
    let mut app = Desktop::new(home.join("EmuPilot"))?;
    #[cfg(unix)]
    {
        app.listen(&control)?;
        app.start_updates(control)?;
    }
    match args.as_slice() {
        [] => (),
        [path] => app.open(path.into())?,
        [flag, path] if flag == "-x" => {
            app.open(path.into())?;
            app.start_machine();
        }
        _ => anyhow::bail!("Usage: emupilot-workstation [-x] [machine.ftvm]"),
    }
    let icon = image::load_from_memory_with_format(include_bytes!("../../app/res/app.ico"), image::ImageFormat::Ico)?
        .into_rgba8();
    let icon = IconData { width: icon.width(), height: icon.height(), rgba: icon.into_raw() };
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_icon(icon)
            .with_inner_size([1180., 780.])
            .with_min_inner_size([680., 460.]),
        ..Default::default()
    };
    eframe::run_native(
        "EmuPilot Workstation",
        options,
        Box::new(move |cc| {
            theme(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(target_os = "macos")]
fn host_acceleration() -> bool {
    std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.hv_support"])
        .output()
        .is_ok_and(|o| o.status.success() && o.stdout.trim_ascii() == b"1")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn host_acceleration() -> bool {
    true
}

fn theme(ctx: &Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.override_text_color = Some(Color32::from_rgb(236, 242, 252));
    v.selection.bg_fill = Color32::from_rgb(46, 85, 102);
    v.widgets.inactive.bg_fill = Color32::from_rgb(34, 48, 70);
    v.widgets.hovered.bg_fill = v.selection.bg_fill;
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.interact_size.y = 28.;
        s.spacing.item_spacing = vec2(8., 6.);
        s.text_styles.insert(TextStyle::Body, FontId::proportional(15.));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(15.));
    });
}

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Home,
    Create,
    Agents,
    Preferences,
    Machine,
    Settings,
    Networks,
    Snapshots,
    Inspector,
    LogReview,
    Files,
}
enum Reply {
    Done,
    Notice(String),
    Scheduled(Vec<String>),
    Started(Uuid),
    Stopped(closing::Target),
    Open(PathBuf),
    Review(Box<Import>),
    Scanned(Vec<PathBuf>),
    Deleted(Uuid),
    Inspection(String),
    Files(String, Vec<emupilot_tools_proto::FileEntry>),
}
type Clipboard = Arc<Mutex<Option<(Uuid, clipboard::Content)>>>;
type Job = Box<dyn FnOnce() -> Result<Reply> + Send>;
struct Desktop {
    #[cfg(unix)]
    bridge: agents::Bridge,
    #[cfg(unix)]
    updates: updates::Updates,
    root: PathBuf,
    env: Arc<Env>,
    machines: Vec<Arc<Vm>>,
    selected: Option<usize>,
    tabs: Vec<Uuid>,
    page: Page,
    sidebar: bool,
    tabs_visible: bool,
    search: String,
    fullscreen: bool,
    networks: Option<[String; 5]>,
    qemu: String,
    draft: NewVm,
    suggested: Option<&'static emupilot_core::catalog::Guest>,
    import: Option<import::Review>,
    import_progress: Option<Arc<std::sync::atomic::AtomicU32>>,
    ready: bool,
    account: emupilot_core::setup::Account,
    label: String,
    linked: bool,
    inspector: inspector::Inspector,
    inspection: String,
    log_review: log_review::Review,
    guest_folder: String,
    files: Vec<emupilot_tools_proto::FileEntry>,
    status: String,
    errors: Vec<String>,
    next_snapshot_check: Instant,
    integration: integration::Integration,
    engine_preview: Option<machine::EnginePreview>,
    issues: mpsc::Receiver<String>,
    stopped: mpsc::Receiver<(Uuid, bool)>,
    clipboard: Clipboard,
    tools_ready: mpsc::Receiver<Uuid>,
    pending: Option<mpsc::Receiver<Result<Reply>>>,
    confirm: Option<(String, Job)>,
    closing: Option<closing::Target>,
    exit_after_stop: bool,
    console: console::Console,
    seamless: seamless::Shared,
}
fn library(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = vec![];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if let Ok(children) = fs::read_dir(entry.path()) {
                files.extend(children.flatten().map(|e| e.path()));
            }
        } else {
            files.push(entry.path());
        }
    }
    files.retain(|p| p.extension().is_some_and(|x| x == "ftvm") && p.is_file());
    files.sort();
    Ok(files)
}
impl Desktop {
    fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)?;
        let run_dir = std::env::temp_dir().join(format!("ep-{}", Uuid::new_v4().simple()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&run_dir)?;
        }
        #[cfg(windows)]
        fs::create_dir(&run_dir)?;
        let clipboard = Arc::new(Mutex::new(None));
        let incoming = clipboard.clone();
        let seamless = seamless::Shared::default();
        let windows = seamless.clone();
        let (tx, issues) = mpsc::channel();
        let (off, stopped) = mpsc::channel();
        let (hello, tools_ready) = mpsc::channel();
        let mut prefs = Prefs::load(&root.join(".preferences.json"));
        prefs.vm_folder.get_or_insert_with(|| root.clone());
        if let Some(dir) = std::env::var_os("EMUPILOT_QEMU_BIN") {
            prefs.qemu_dir = Some(dir.into());
        }
        let sidebar = prefs.show_library;
        let reopen = if prefs.reopen_tabs { prefs.open_tabs.clone() } else { vec![] };
        let remembered = prefs.library.clone();
        let env = Arc::new(Env {
            #[cfg(unix)]
            host: Host,
            #[cfg(windows)]
            host: Host::probe(),
            #[cfg(windows)]
            switch_exe: std::env::current_exe()?,
            run_dir,
            prefs: Mutex::new(prefs),
            sink: Box::new(move |e| match e {
                VmEvent::PoweredOff(id, asked) => {
                    let _ = off.send((id, asked));
                }
                VmEvent::DiskGrowth(_, message) => {
                    let _ = tx.send(message);
                }
                VmEvent::Problem { title, detail, .. } => {
                    let _ = tx.send(format!("{title}: {detail}"));
                }
                VmEvent::Tools(id, GuestMessage::Clipboard { kind }, payload) => {
                    if let Some(text) = clipboard::decode(kind, payload) {
                        *incoming.lock().unwrap() = Some((id, text));
                    }
                }
                VmEvent::Tools(id, message, _) => {
                    if matches!(&message, GuestMessage::Hello { .. }) {
                        let _ = hello.send(id);
                    }
                    seamless::receive(&windows, id, message);
                }
                _ => (),
            }),
        });
        let guest = GUESTS.iter().find(|g| g.arch == Arch::HOST && g.id.starts_with("alpine")).unwrap_or(&GUESTS[0]);
        let draft = NewVm::for_host(guest, guest.name, root.clone(), &env.host);
        let mut app = Self {
            #[cfg(unix)]
            bridge: Default::default(),
            #[cfg(unix)]
            updates: Default::default(),
            networks: None,
            qemu: Self::probe(&env),
            env,
            root,
            machines: vec![],
            selected: None,
            tabs: vec![],
            page: Page::Home,
            sidebar,
            tabs_visible: true,
            search: String::new(),
            fullscreen: false,
            draft,
            suggested: None,
            import: None,
            import_progress: None,
            ready: false,
            account: Default::default(),
            label: String::new(),
            linked: false,
            inspector: Default::default(),
            inspection: String::new(),
            log_review: Default::default(),
            guest_folder: String::new(),
            files: vec![],
            status: String::new(),
            errors: vec![],
            next_snapshot_check: Instant::now() + schedule::CHECK_INTERVAL,
            integration: Default::default(),
            engine_preview: None,
            issues,
            stopped,
            clipboard,
            tools_ready,
            pending: None,
            confirm: None,
            closing: None,
            exit_after_stop: false,
            console: Default::default(),
            seamless,
        };
        app.refresh()?;
        for file in remembered.into_iter().filter(|p| p.is_file()) {
            if let Err(e) = app.add(file) {
                app.report_error(format!("{e:#}"));
            }
        }
        for file in reopen {
            if let Some(vm) = app.machines.iter().find(|vm| vm.file == file)
                && !app.tabs.contains(&vm.id)
            {
                app.tabs.push(vm.id);
            }
        }
        Ok(app)
    }
    fn probe(env: &Env) -> String {
        match env.qemu() {
            Ok(q) => {
                let status = format!("QEMU {} is installed.", q.version_text());
                #[cfg(unix)]
                if env.host.resolve_accel(emupilot_core::model::AccelChoice::Hardware, Arch::HOST, &q).is_ok()
                    && std::process::Command::new(q.system_binary(Arch::HOST))
                        .args(["-accel", "help"])
                        .output()
                        .is_ok_and(|o| {
                            o.status.success()
                                && String::from_utf8_lossy(&o.stdout)
                                    .lines()
                                    .any(|line| line.trim() == if cfg!(target_os = "macos") { "hvf" } else { "kvm" })
                        })
                    && host_acceleration()
                {
                    return format!("{status}\n{} acceleration available", Arch::HOST.label());
                }
                status
            }
            Err(e) => e.to_string(),
        }
    }
    fn machine_folder(&self) -> PathBuf {
        self.env.prefs.lock().unwrap().vm_folder()
    }
    fn refresh(&mut self) -> Result<()> {
        for path in library(&self.root)? {
            if let Err(e) = self.add(path) {
                self.report_error(format!("{e:#}"));
            }
        }
        Ok(())
    }
    fn add(&mut self, path: PathBuf) -> Result<usize> {
        let path = path.canonicalize()?;
        if let Some(i) = self.machines.iter().position(|vm| vm.file == path) {
            return Ok(i);
        }
        let vm = Vm::open(self.env.clone(), &path)?;
        ensure!(!self.machines.iter().any(|v| v.id == vm.id), "Another machine has this ID");
        self.machines.push(vm);
        Ok(self.machines.len() - 1)
    }
    fn open(&mut self, path: PathBuf) -> Result<()> {
        let i = self.add(path)?;
        self.select(Some(i));
        Ok(())
    }
    fn save_workspace(&self) -> Result<()> {
        let mut prefs = self.env.prefs.lock().unwrap();
        prefs.show_library = self.sidebar;
        prefs.library = self.machines.iter().map(|vm| vm.file.clone()).collect();
        prefs.open_tabs = self
            .tabs
            .iter()
            .filter_map(|id| self.machines.iter().find(|v| v.id == *id).map(|v| v.file.clone()))
            .collect();
        prefs.save(&self.root.join(".preferences.json"))
    }
    fn close_tab(&mut self, id: Uuid) {
        self.tabs.retain(|tab| *tab != id);
        if self.vm().is_some_and(|v| v.id == id) {
            self.select(None);
        }
    }
    fn forget(&mut self, id: Uuid) {
        self.tabs.retain(|tab| *tab != id);
        if let Some(i) = self.machines.iter().position(|v| v.id == id) {
            self.machines.remove(i);
            if self.selected == Some(i) {
                self.select(None);
            } else if let Some(index) = self.selected
                && index > i
            {
                self.selected = Some(index - 1);
            }
        }
    }
    fn select(&mut self, index: Option<usize>) {
        self.leave_seamless();
        self.console.release();
        self.selected = index;
        if let Some(i) = index
            && !self.tabs.contains(&self.machines[i].id)
        {
            self.tabs.push(self.machines[i].id);
        }
        self.label.clear();
        self.inspector = Default::default();
        self.inspection.clear();
        self.guest_folder.clear();
        self.files.clear();
        self.integration = Default::default();
        self.engine_preview = None;
        self.page = if index.is_some() { Page::Machine } else { Page::Home };
    }
    fn vm(&self) -> Option<Arc<Vm>> {
        self.selected.map(|i| self.machines[i].clone())
    }
    fn report_error(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.errors.contains(&message) {
            self.errors.push(message);
        }
    }

    fn run(&mut self, job: impl FnOnce() -> Result<Reply> + Send + 'static) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.status.clear();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
    }
    fn action(&mut self, f: impl FnOnce(Arc<Vm>) -> Result<()> + Send + 'static) {
        if let Some(vm) = self.vm() {
            self.run(move || {
                f(vm)?;
                Ok(Reply::Done)
            });
        }
    }
    fn start_machine(&mut self) {
        if let Some(vm) = self.vm() {
            self.run(move || {
                vm.power_on(false)?;
                Ok(Reply::Started(vm.id))
            });
        }
    }
    fn process_stops(&mut self, ctx: &Context) {
        use emupilot_core::model::OnPowerOff;
        while self.pending.is_none() {
            let Ok((id, asked)) = self.stopped.try_recv() else { break };
            let Some(vm) = self.machines.iter().find(|v| v.id == id).cloned() else { continue };
            if vm.power().is_live() {
                continue;
            }
            if self.vm().is_some_and(|v| v.id == id) {
                self.leave_seamless();
                if self.fullscreen {
                    self.fullscreen(ctx);
                }
            }
            if !asked || vm.power() != Power::Off {
                continue;
            }
            let config = vm.status().config;
            if config.options.close_tab_on_power_off {
                self.close_tab(id);
            }
            match config.options.on_power_off {
                OnPowerOff::RevertToSnapshot => {
                    if let Some(snapshot) = config.snapshots.current {
                        self.run(move || {
                            vm.go_to_snapshot(snapshot)?;
                            Ok(Reply::Done)
                        });
                    }
                }
                OnPowerOff::TakeSnapshot => {
                    let name = config.snapshots.suggest_name();
                    self.run(move || {
                        vm.take_snapshot(&name, "", false)?;
                        Ok(Reply::Done)
                    });
                }
                OnPowerOff::Nothing => {}
            }
        }
    }
    fn poll(&mut self, ctx: &Context) -> Result<()> {
        if let Some(rx) = &self.pending {
            let reply = rx.try_recv();
            if !matches!(reply, Err(mpsc::TryRecvError::Empty)) {
                self.pending = None;
                self.import_progress = None;
                match reply?? {
                    Reply::Stopped(target) => match target {
                        closing::Target::Tab(id) => self.close_tab(id),
                        closing::Target::App => self.exit_after_stop = true,
                    },
                    Reply::Started(id) => {
                        if !self.fullscreen
                            && self.vm().is_some_and(|v| {
                                v.id == id && v.power().is_live() && v.status().config.options.full_screen_on_power_on
                            })
                        {
                            self.fullscreen(ctx);
                        }
                    }
                    Reply::Done => self.status = "Done".into(),
                    Reply::Notice(message) => self.status = message,
                    Reply::Scheduled(errors) => {
                        for error in errors {
                            self.report_error(error);
                        }
                    }
                    Reply::Scanned(paths) => {
                        let before = self.machines.len();
                        for path in paths {
                            let _ = self.add(path);
                        }
                        self.status = match self.machines.len() - before {
                            0 => "No new virtual machines were found".into(),
                            1 => "Added 1 virtual machine to the library".into(),
                            n => format!("Added {n} virtual machines to the library"),
                        };
                    }
                    Reply::Review(source) => self.import = Some(import::Review::new(*source, &self.machine_folder())),
                    Reply::Open(path) => self.open(path)?,
                    Reply::Deleted(id) => self.forget(id),
                    Reply::Inspection(text) => self.inspection = text,
                    Reply::Files(folder, items) => {
                        self.guest_folder = folder;
                        self.files = items;
                    }
                }
            }
        }
        Ok(())
    }
    fn choose(&mut self, import: bool) {
        let picker = FileDialog::new().set_directory(&self.root);
        if import {
            let mut formats = emupilot_core::ovf::DISK_EXTENSIONS.to_vec();
            formats.extend(["vmx", "ovf", "ova"]);
            if let Some(path) = picker.add_filter("Virtual machines and disks", &formats).pick_file() {
                self.read_import(path);
            }
        } else if let Some(path) = picker.add_filter("Machine", &["ftvm"]).pick_file()
            && let Err(e) = self.open(path)
        {
            self.report_error(format!("{e:#}"));
        }
    }
    fn fullscreen(&mut self, ctx: &Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
    }
    fn draw(&mut self, ctx: &Context) {
        if let Err(e) = self.poll(ctx) {
            self.exit_after_stop = false;
            self.report_error(format!("{e:#}"));
        }
        self.process_stops(ctx);
        while let Ok(id) = self.tools_ready.try_recv() {
            if let Some(vm) = self.machines.iter().find(|vm| vm.id == id)
                && let Err(error) = integration::announce_shared_folders(vm)
            {
                self.report_error(format!("Could not update shared folders for {}: {error:#}", vm.name()));
            }
        }
        if self.exit_after_stop && self.pending.is_none() {
            self.exit_after_stop = false;
            if self.machines.iter().all(|v| matches!(v.power(), Power::Off | Power::Suspended)) {
                self.request_close(ctx, closing::Target::App);
            }
        }
        while let Ok(issue) = self.issues.try_recv() {
            self.report_error(issue);
        }
        if let Some((id, text)) = self.clipboard.lock().unwrap().take()
            && self.console.captured()
            && ctx.input(|i| i.focused)
            && self.vm().is_some_and(|v| v.id == id && v.status().config.options.copy_paste)
        {
            text.copy(ctx);
        }
        let busy = self.pending.is_some();
        if ctx.input(|i| i.viewport().close_requested()) {
            if busy || self.machines.iter().any(|v| !matches!(v.power(), Power::Off | Power::Suspended)) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.request_close(ctx, closing::Target::App);
            } else if let Err(e) = self.save_workspace() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.report_error(e.to_string());
            }
        }
        ctx.request_repaint_after(Duration::from_millis(if self.vm().is_some_and(|v| v.power().is_live()) {
            33
        } else {
            250
        }));
        #[cfg(unix)]
        self.agent_requests(ctx);
        let enabled = !busy && self.confirm.is_none() && self.import.is_none() && self.closing.is_none();
        #[cfg(unix)]
        let enabled = enabled && !self.awaiting_permission();
        if enabled {
            self.shortcuts(ctx);
            let paths: Vec<_> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
            if !paths.is_empty() {
                if self.page == Page::Machine && self.vm().is_some_and(|v| v.power() == Power::Running) {
                    self.action(move |vm| vm.send_files(&paths).map(|_| ()));
                } else if paths.len() == 1 && paths[0].extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ftvm")) {
                    if let Err(e) = self.open(paths[0].clone()) {
                        self.report_error(format!("{e:#}"));
                    }
                } else if paths.len() == 1 {
                    self.read_import(paths[0].clone());
                } else {
                    self.report_error("Drop one machine or disk here, or drop files onto a running guest.");
                }
            }
        }
        if enabled && !ctx.input(|i| i.viewport().close_requested()) {
            self.scheduled_snapshots();
        }
        if !self.fullscreen || self.page != Page::Machine {
            self.chrome(ctx, enabled && self.pending.is_none());
        } else if !self.errors.is_empty() {
            self.status_bar(ctx);
        }
        let enabled = enabled && self.pending.is_none();
        CentralPanel::default().show(ctx, |ui| {
            if !enabled {
                ui.disable();
            }
            match self.page {
                Page::Home => self.home(ui),
                Page::Networks => self.network_editor(ui),
                Page::Machine if self.vm().is_some_and(|v| v.session().is_some()) => {
                    let vm = self.vm().unwrap();
                    self.controls(ui, &vm);
                    if let Some(s) = vm.session() {
                        {
                            let prefs = self.env.prefs.lock().unwrap();
                            self.console.stretch = prefs.stretch;
                            self.console.grab_on_click = prefs.grab_on_click;
                            self.console.grab_on_key = prefs.grab_on_key;
                            self.console.grab_on_motion = prefs.grab_on_motion;
                        }
                        self.console.show(ui, &vm, s, &self.seamless);
                    }
                }
                _ => {
                    ScrollArea::vertical().show(ui, |ui| match self.page {
                        Page::Create => self.create(ui),
                        Page::LogReview => self.log_review.show(ui),
                        Page::Agents | Page::Preferences => self.preferences(ui),
                        _ => {
                            if let Some(vm) = self.vm() {
                                self.machine(ui, vm);
                            }
                        }
                    });
                }
            }
        });
        if self.page != Page::Machine || self.vm().is_none_or(|vm| vm.session().is_none()) {
            self.leave_seamless();
            self.console.release();
        } else if !enabled {
            self.console.ungrab();
        }
        self.close_dialog(ctx);
        self.review_import(ctx);
        if let Some((message, _)) = &self.confirm {
            let message = message.clone();
            Window::new("Confirm").collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, Vec2::ZERO).show(
                ctx,
                |ui| {
                    ui.label(message);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.confirm = None;
                        }
                        if ui.button("Continue").clicked()
                            && let Some((_, job)) = self.confirm.take()
                        {
                            self.run(job);
                        }
                    });
                },
            );
        }
    }
}
impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.draw(ctx);
        #[cfg(unix)]
        self.poll_updates();
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.env.run_dir);
    }
}
