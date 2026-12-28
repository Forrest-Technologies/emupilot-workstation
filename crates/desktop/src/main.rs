//! Workstation for Linux and macOS. All machine operations belong to the same engine as the Windows app.
#[cfg(unix)]
mod agents;
mod console;
mod icons;
mod inspector;
mod machine;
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
    time::Duration,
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
            app.action(|vm| vm.power_on(false));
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
    Files,
}
enum Reply {
    Done,
    Open(PathBuf),
    Scanned(Vec<PathBuf>),
    Deleted(Uuid),
    Inspection(String),
    Files(String, Vec<emupilot_tools_proto::FileEntry>),
}
type Clipboard = Arc<Mutex<Option<(Uuid, String)>>>;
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
    ready: bool,
    account: emupilot_core::setup::Account,
    label: String,
    linked: bool,
    inspector: inspector::Inspector,
    inspection: String,
    guest_folder: String,
    files: Vec<emupilot_tools_proto::FileEntry>,
    status: String,
    issues: mpsc::Receiver<String>,
    clipboard: Clipboard,
    pending: Option<mpsc::Receiver<Result<Reply>>>,
    confirm: Option<(String, Job)>,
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
        let mut prefs = Prefs::load(&root.join(".preferences.json"));
        prefs.vm_folder = Some(root.clone());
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
                VmEvent::Problem { title, detail, .. } => {
                    let _ = tx.send(format!("{title}: {detail}"));
                }
                VmEvent::Tools(id, GuestMessage::Clipboard { kind: ClipboardKind::Text }, payload) => {
                    if let Ok(text) = String::from_utf8(payload) {
                        *incoming.lock().unwrap() = Some((id, text));
                    }
                }
                VmEvent::Tools(id, message, _) => seamless::receive(&windows, id, message),
                _ => (),
            }),
        });
        let guest = GUESTS.iter().find(|g| g.arch == Arch::HOST && g.id.starts_with("alpine")).unwrap_or(&GUESTS[0]);
        let draft = NewVm::recommended(guest, guest.name, root.clone(), env.host.cpus());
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
            ready: false,
            account: Default::default(),
            label: String::new(),
            linked: false,
            inspector: Default::default(),
            inspection: String::new(),
            guest_folder: String::new(),
            files: vec![],
            status: String::new(),
            issues,
            clipboard,
            pending: None,
            confirm: None,
            console: Default::default(),
            seamless,
        };
        app.refresh()?;
        for file in remembered.into_iter().filter(|p| p.is_file()) {
            if let Err(e) = app.add(file) {
                app.status = format!("{e:#}");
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
            Ok(q) => format!("QEMU {} is installed.", q.version_text()),
            Err(e) => e.to_string(),
        }
    }
    fn refresh(&mut self) -> Result<()> {
        for path in library(&self.root)? {
            if let Err(e) = self.add(path) {
                self.status = format!("{e:#}");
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
        self.page = if index.is_some() { Page::Machine } else { Page::Home };
    }
    fn vm(&self) -> Option<Arc<Vm>> {
        self.selected.map(|i| self.machines[i].clone())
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
    fn poll(&mut self) -> Result<()> {
        if let Some(rx) = &self.pending {
            let reply = rx.try_recv();
            if !matches!(reply, Err(mpsc::TryRecvError::Empty)) {
                self.pending = None;
                match reply?? {
                    Reply::Done => self.status = "Done".into(),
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
            if let Some(path) = picker.pick_file() {
                let root = self.root.clone();
                let env = self.env.clone();
                self.run(move || Ok(Reply::Open(Import::read(&path)?.create(&env.qemu()?, &root, false, &|_| {})?)));
            }
        } else if let Some(path) = picker.add_filter("Machine", &["ftvm"]).pick_file()
            && let Err(e) = self.open(path)
        {
            self.status = format!("{e:#}");
        }
    }
    fn fullscreen(&mut self, ctx: &Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
    }
    fn draw(&mut self, ctx: &Context) {
        if let Err(e) = self.poll() {
            self.status = format!("{e:#}");
        }
        for issue in self.issues.try_iter() {
            self.status = issue;
        }
        if let Some((id, text)) = self.clipboard.lock().unwrap().take()
            && self.console.captured()
            && ctx.input(|i| i.focused)
            && self.vm().is_some_and(|v| v.id == id && v.status().config.options.copy_paste)
        {
            ctx.copy_text(text);
        }
        let busy = self.pending.is_some();
        if ctx.input(|i| i.viewport().close_requested())
            && let Err(e) = self.save_workspace()
        {
            eprintln!("Could not save workspace: {e:#}");
        }
        if ctx.input(|i| i.viewport().close_requested())
            && (busy || self.machines.iter().any(|v| !matches!(v.power(), Power::Off | Power::Suspended)))
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.status =
                "Wait for operations to finish and suspend or shut down running machines before closing.".into();
        }
        ctx.request_repaint_after(Duration::from_millis(if self.vm().is_some_and(|v| v.power().is_live()) {
            33
        } else {
            250
        }));
        #[cfg(unix)]
        self.agent_requests(ctx);
        let enabled = !busy && self.confirm.is_none();
        #[cfg(unix)]
        let enabled = enabled && !self.awaiting_permission();
        if enabled {
            self.shortcuts(ctx);
            let paths: Vec<_> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
            if !paths.is_empty() {
                if self.page == Page::Machine && self.vm().is_some_and(|v| v.power() == Power::Running) {
                    self.action(move |vm| vm.send_files(&paths).map(|_| ()));
                } else if paths.len() == 1 && paths[0].extension().is_some_and(|ext| ext == "ftvm") {
                    if let Err(e) = self.open(paths[0].clone()) {
                        self.status = format!("{e:#}");
                    }
                } else {
                    self.status = "Drop a saved machine here or drop files onto a running guest.".into();
                }
            }
        }
        if !self.fullscreen || self.page != Page::Machine {
            self.chrome(ctx, enabled);
        }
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
                        self.console.stretch = self.env.prefs.lock().unwrap().stretch;
                        self.console.show(ui, &vm, s, &self.seamless);
                    }
                }
                _ => {
                    ScrollArea::vertical().show(ui, |ui| match self.page {
                        Page::Create => self.create(ui),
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
