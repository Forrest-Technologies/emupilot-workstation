//! Application state and the commands behind every menu, button and shortcut.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use emupilot_core::catalog::{self, Family};
use emupilot_core::display::DisplayEvent;
use emupilot_core::host::Host;
use emupilot_core::model::{DriveKind, Media, OnPowerOff, VmConfig};
use emupilot_core::prefs::{OnClose, Prefs, Stretch};
use emupilot_core::setup::{self, Software};
use emupilot_core::vm::{Env, Event, Power, Status, Vm, explain_blocker, hibernate_blocker};
use uuid::Uuid;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::agents::Agents;
use crate::console::Console;
use crate::dialogs;
use crate::inspector::Inspector;
use crate::shell::Shell;
use crate::tray::Tray;
use crate::unity::Seamless;
use crate::updates::Updates;
use crate::win::*;
use crate::{APP_NAME, inspector, pace, seamless, shell};

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    NewVm,
    OpenVm,
    ScanFolder,
    Import,
    ExportOvf,
    CloseTab,
    Exit,
    NetworkEditor,
    Preferences,
    FullScreen,
    ToggleSeamless,
    ConsoleView,
    FitGuest,
    FitWindow,
    ToggleAutofit,
    ToggleLibrary,
    ToggleThumbnails,
    ToggleStatusBar,
    SetStretch(Stretch),
    PowerOn,
    PowerOff,
    Suspend,
    Reset,
    ShutDownGuest,
    RestartGuest,
    PowerOnToFirmware,
    TogglePause,
    SendCad,
    GrabInput,
    ToggleGameMouse,
    Ssh,
    /// Starts a program inside the guest.
    LaunchApp(String),
    TakeSnapshot,
    RevertToSnapshot,
    GoToSnapshot(Uuid),
    SnapshotManager,
    CaptureScreen,
    InspectHardware,
    Clone,
    Delete,
    InstallTools,
    TransferFiles,
    Settings,
    /// Settings opened at one device.
    DeviceSettings(String),
    ConnectMedia(String, bool),
    ChooseMedia(String),
    SetMedia(String, Media),
    ConnectNic(String, bool),
    OpenFolder,
    ViewLog,
    Rename,
    RemoveFromLibrary,
    ToggleFavorite,
    ConnectAgent,
    AgentPermissions,
    /// Brings the window back after the app has worked without one.
    Reveal,
    ShowVm(Uuid),
    /// Ends the app from the notification area.
    Quit,
    SelectTab(usize),
    NextTab,
    PreviousTab,
    Shortcuts,
    About,
    CheckForUpdates,
    /// Starts the app again, which puts the update in place.
    InstallUpdate,
    /// Text for menu entries that only inform.
    Nothing,
}

pub struct CommandState {
    pub enabled: bool,
    pub checked: bool,
    pub reason: Option<&'static str>,
}

impl CommandState {
    fn when(enabled: bool, reason: &'static str) -> Self {
        Self { enabled, checked: false, reason: (!enabled).then_some(reason) }
    }

    fn checked(checked: bool) -> Self {
        Self { enabled: true, checked, reason: None }
    }

    fn with_check(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

#[derive(Default)]
struct CommandView<'a> {
    status: Option<&'a Status>,
    shown: bool,
    full_screen: bool,
    unity_active: bool,
    log_exists: bool,
    favorite: bool,
}

impl CommandView<'_> {
    fn of(&self, cmd: &Cmd) -> CommandState {
        let unavailable = "Select a virtual machine";
        let when = CommandState::when;
        if matches!(cmd, Cmd::Nothing) {
            return CommandState { enabled: false, checked: false, reason: None };
        }
        let requires_vm = matches!(
            cmd,
            Cmd::ExportOvf
                | Cmd::Rename
                | Cmd::Delete
                | Cmd::Clone
                | Cmd::RemoveFromLibrary
                | Cmd::ToggleFavorite
                | Cmd::Settings
                | Cmd::DeviceSettings(_)
                | Cmd::OpenFolder
                | Cmd::ViewLog
                | Cmd::PowerOn
                | Cmd::PowerOnToFirmware
                | Cmd::PowerOff
                | Cmd::Suspend
                | Cmd::Reset
                | Cmd::ShutDownGuest
                | Cmd::RestartGuest
                | Cmd::TogglePause
                | Cmd::SendCad
                | Cmd::CaptureScreen
                | Cmd::InspectHardware
                | Cmd::GrabInput
                | Cmd::FullScreen
                | Cmd::ToggleGameMouse
                | Cmd::FitGuest
                | Cmd::FitWindow
                | Cmd::ConsoleView
                | Cmd::ToggleSeamless
                | Cmd::ToggleAutofit
                | Cmd::Ssh
                | Cmd::TakeSnapshot
                | Cmd::SnapshotManager
                | Cmd::RevertToSnapshot
                | Cmd::GoToSnapshot(_)
                | Cmd::TransferFiles
                | Cmd::InstallTools
                | Cmd::ConnectMedia(..)
                | Cmd::ChooseMedia(_)
                | Cmd::SetMedia(..)
                | Cmd::ConnectNic(..)
                | Cmd::LaunchApp(_)
        );
        let Some(status) = self.status else { return when(!requires_vm, unavailable) };
        let power = status.power;
        let guest = &status.guest;
        let busy = status.is_busy();
        let live = power.is_live() && !busy;
        let off = power == Power::Off && !busy;
        let stopped = matches!(power, Power::Off | Power::Suspended);
        let windows = catalog::guest(&status.config.guest, status.config.arch).family == Family::Windows;
        let wait = "Wait for the current operation";
        let start = "Power on the guest first";
        let live_reason = if busy { wait } else { start };
        let off_reason = if busy { wait } else { "Shut down the guest first" };
        let console_reason = if power.is_live() { "Show the guest console first" } else { start };
        match cmd {
            Cmd::ExportOvf | Cmd::Rename | Cmd::PowerOnToFirmware => when(off, off_reason),
            Cmd::Delete | Cmd::Clone | Cmd::RemoveFromLibrary => when(stopped && !busy, off_reason),
            Cmd::ToggleFavorite => CommandState::checked(self.favorite),
            Cmd::ViewLog => when(self.log_exists, "Start the machine to create its log"),
            Cmd::PowerOn => when(
                stopped && !busy || power == Power::Paused,
                if busy {
                    wait
                } else {
                    match power {
                        Power::Starting => "Wait for the guest to power on",
                        Power::Restarting => "Wait for the guest to restart",
                        Power::Suspending => "Wait for the guest to suspend",
                        _ => "The guest is already running",
                    }
                },
            ),
            Cmd::PowerOff | Cmd::InspectHardware => when(power.is_live(), start),
            // Suspend also opens the explanation or offers hibernation when QEMU cannot save memory.
            Cmd::Suspend => when(matches!(power, Power::Running | Power::Paused) && !busy, live_reason),
            Cmd::Reset | Cmd::ShutDownGuest | Cmd::SendCad | Cmd::CaptureScreen => when(live, live_reason),
            Cmd::RestartGuest => when(
                live && (guest.tools.is_some() || guest.agent),
                if live {
                    if windows {
                        "Install EmuPilot Tools or the QEMU guest agent, or use Reset"
                    } else {
                        "Install and start the QEMU guest agent, or use Reset"
                    }
                } else {
                    live_reason
                },
            ),
            Cmd::TogglePause => when(live, live_reason).with_check(power == Power::Paused),
            Cmd::GrabInput => when(
                self.shown && power == Power::Running,
                if self.shown && power == Power::Paused { "Unpause the guest first" } else { console_reason },
            ),
            Cmd::FullScreen => when(self.shown, console_reason),
            Cmd::ToggleGameMouse => when(live, live_reason).with_check(status.game_mouse),
            Cmd::FitGuest | Cmd::FitWindow => when(
                self.shown && !self.full_screen,
                if self.full_screen { "Leave full screen first" } else { console_reason },
            ),
            Cmd::ConsoleView => when(power.is_live(), start).with_check(self.shown),
            Cmd::ToggleSeamless => when(
                self.unity_active || live && guest.unity,
                if !live {
                    live_reason
                } else if !windows {
                    "Seamless needs a Windows guest with EmuPilot Tools"
                } else if guest.tools.is_none() {
                    "Install EmuPilot Tools in the guest"
                } else {
                    "Sign in to Windows in the guest"
                },
            )
            .with_check(self.unity_active),
            Cmd::ToggleAutofit => CommandState::checked(status.config.options.autofit_guest),
            Cmd::Ssh => when(
                live && !guest.addresses.is_empty(),
                if !live {
                    live_reason
                } else if guest.tools.is_none() && !guest.agent {
                    "Start EmuPilot Tools or the QEMU guest agent to find the guest's IP address"
                } else {
                    "Connect the guest to a network so it gets an IP address"
                },
            ),
            Cmd::TakeSnapshot => {
                when(!busy && power != Power::Suspended, if busy { wait } else { "Resume the guest first" })
            }
            Cmd::RevertToSnapshot => when(
                !busy && status.config.snapshots.current.is_some(),
                if busy { wait } else { "Take or select a current snapshot first" },
            ),
            Cmd::GoToSnapshot(id) => when(!busy, wait).with_check(status.config.snapshots.current == Some(*id)),
            Cmd::TransferFiles => when(
                live && (guest.tools.is_some() || guest.agent && !windows),
                if !live {
                    live_reason
                } else if windows {
                    "Install EmuPilot Tools in the guest"
                } else {
                    "Install and start the QEMU guest agent"
                },
            ),
            Cmd::InstallTools => when(
                live && windows,
                if !windows { "EmuPilot Tools is available for Windows guests" } else { live_reason },
            ),
            Cmd::LaunchApp(_) => when(
                live && guest.tools.is_some(),
                if live { "Install EmuPilot Tools in the guest" } else { live_reason },
            ),
            Cmd::ConnectMedia(..) | Cmd::ChooseMedia(_) | Cmd::SetMedia(..) | Cmd::ConnectNic(..) => when(!busy, wait),
            _ => CommandState::checked(false),
        }
    }
}

/// The file of the preferences in the data folder.
pub const PREFERENCES: &str = "preferences.json";

pub struct App {
    pub hwnd: Cell<HWND>,
    pub env: Arc<Env>,
    pub agents: Arc<Agents>,
    pub data_dir: PathBuf,
    pub updates: Updates,
    pub vms: RefCell<Vec<Arc<Vm>>>,
    /// Open tabs; `None` is the home page.
    pub tabs: RefCell<Vec<Option<Uuid>>>,
    pub active: Cell<usize>,
    /// Running VMs whose summary is shown instead of their console.
    pub summary: RefCell<HashSet<Uuid>>,
    pub shell: Shell,
    pub console: Console,
    pub full_screen: Cell<Option<(WINDOWPLACEMENT, i32)>>,
    pub unity: RefCell<HashMap<Uuid, Rc<Seamless>>>,
    pub inspectors: RefCell<Vec<Rc<Inspector>>>,
    closing: Cell<bool>,
    /// Since when the app works without a window.
    hidden: Cell<Option<Instant>>,
    pub tray: Tray,
}

/// What becomes of the app when its window closes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Closing {
    /// The user has decided to stay.
    Stay,
    /// There is something left to do in the background.
    Hide,
    Exit,
}

/// How long the app waits in the background for something to do.
const IDLE: Duration = Duration::from_secs(600);

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

pub fn app() -> Rc<App> {
    APP.with(|a| a.get().expect("the application has started").clone())
}

pub fn try_app() -> Option<Rc<App>> {
    APP.with(|a| a.get().cloned())
}

/// Runs `work` where the windows are and waits for what it returns.
pub fn ui<R: Send + 'static>(work: impl FnOnce(&App) -> R + Send + 'static) -> Result<R> {
    let (answer, result) = channel();
    on_ui(move || drop(answer.send(work(&app()))));
    result.recv().context("EmuPilot Workstation is closing.")
}

/// Many events can arrive between two repaints; one refresh covers them all.
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

fn refresh_soon() {
    if !REFRESH_PENDING.swap(true, Ordering::SeqCst) {
        on_ui(|| {
            REFRESH_PENDING.store(false, Ordering::SeqCst);
            app().refresh();
        });
    }
}

/// Called from engine threads.
fn on_event(event: Event) {
    match event {
        Event::Changed(_) => refresh_soon(),
        Event::Display(id, DisplayEvent::Updated) => {
            shell::picture_changed();
            pace::frame_ready(id);
        }
        Event::Display(id, event) => on_ui(move || {
            let app = app();
            app.console.on_display(id, event);
            seamless::on_display(&app, id, event);
        }),
        Event::Tools(id, message, payload) => on_ui(move || seamless::on_tools(&app(), id, message, payload)),
        Event::PoweredOff(id, asked) => on_ui(move || app().on_powered_off(id, asked)),
        Event::DiskGrowth(id, message) => on_ui(move || {
            let app = app();
            if let Some(vm) = app.vm(id).filter(|vm| vm.power() == Power::Running)
                && ask(
                    app.hwnd.get(),
                    "Disk changes are growing",
                    &message,
                    Tone::Info,
                    &["Keep running", "Shut down"],
                    0,
                ) == Some(1)
            {
                app.run(Cmd::ShutDownGuest, Some(vm));
            }
        }),
        Event::Problem { vm, title, detail } => on_ui(move || {
            let app = app();
            let buttons: &[&str] = if app.vm(vm).is_some() { &["OK", "View Log"] } else { &["OK"] };
            if ask(app.hwnd.get(), &title, &detail, Tone::Error, buttons, 0) == Some(1) {
                app.run(Cmd::ViewLog, app.vm(vm));
            }
        }),
    }
}

impl App {
    pub fn start(data_dir: PathBuf) -> Rc<App> {
        // A failure shows up as soon as something is saved there.
        let _ = std::fs::create_dir_all(&data_dir);
        let prefs = Prefs::load(&data_dir.join(PREFERENCES));
        let env = Arc::new(Env {
            host: Host::probe(),
            run_dir: data_dir.join("run"),
            switch_exe: std::env::current_exe().unwrap_or_default(),
            prefs: std::sync::Mutex::new(prefs),
            sink: Box::new(on_event),
        });
        let app = Rc::new(App {
            hwnd: Cell::default(),
            agents: Agents::new(env.clone()),
            env,
            data_dir,
            updates: Updates::default(),
            vms: RefCell::default(),
            tabs: RefCell::new(vec![None]),
            active: Cell::new(0),
            summary: RefCell::default(),
            shell: Shell::default(),
            console: Console::default(),
            full_screen: Cell::new(None),
            unity: RefCell::default(),
            inspectors: RefCell::default(),
            closing: Cell::new(false),
            hidden: Cell::new(None),
            tray: Tray::default(),
        });
        APP.with(|a| a.set(app.clone())).ok().expect("started once");
        app
    }

    pub fn prefs<R>(&self, read: impl FnOnce(&Prefs) -> R) -> R {
        read(&self.env.prefs.lock().unwrap())
    }

    pub fn change_prefs(&self, change: impl FnOnce(&mut Prefs)) {
        let prefs = {
            let mut prefs = self.env.prefs.lock().unwrap();
            change(&mut prefs);
            prefs.clone()
        };
        if let Err(e) = prefs.save(&self.data_dir.join("preferences.json")) {
            show_error(self.hwnd.get(), "Your preferences could not be saved", &format!("{e:#}"));
        }
    }

    pub fn software(&self) -> Software {
        let exe = std::env::current_exe().unwrap_or_default();
        Software {
            tools: exe.parent().unwrap_or(Path::new(".")).to_owned(),
            virtio_iso: self.data_dir.join("virtio-win.iso"),
        }
    }

    // ---- Library -------------------------------------------------------------------------------------

    /// Opens everything the library lists. Missing files stay listed, because their drive may return.
    pub fn load_library(&self) {
        let (library, tabs, reopen) = self.prefs(|p| (p.library.clone(), p.open_tabs.clone(), p.reopen_tabs));
        for file in &library {
            if let Ok(vm) = Vm::open(self.env.clone(), file) {
                let duplicate = self.vm(vm.id).is_some();
                if !duplicate {
                    vm.reattach();
                    self.vms.borrow_mut().push(vm);
                }
            }
        }
        let is_running = |vm: &Arc<Vm>| vm.power().is_live();
        let wanted: Vec<_> = self
            .vms
            .borrow()
            .iter()
            .filter(|vm| is_running(vm) || (reopen && tabs.contains(&vm.file)))
            .map(|vm| Some(vm.id))
            .collect();
        self.tabs.borrow_mut().extend(wanted);
        self.publish();
    }

    /// Tells agents which virtual machines there are.
    fn publish(&self) {
        self.agents.publish(self.vms.borrow().clone());
    }

    pub fn vm(&self, id: Uuid) -> Option<Arc<Vm>> {
        self.vms.borrow().iter().find(|vm| vm.id == id).cloned()
    }

    pub fn current_vm(&self) -> Option<Arc<Vm>> {
        let id = self.tabs.borrow().get(self.active.get()).copied().flatten()?;
        self.vm(id)
    }

    /// Adds a configuration file to the library and shows it.
    pub fn add_to_library(&self, file: &Path) -> Result<Arc<Vm>> {
        let file = std::path::absolute(file)?;
        let known = self.vms.borrow().iter().find(|v| emupilot_core::library::same_path(&v.file, &file)).cloned();
        if let Some(vm) = known {
            self.show_vm(vm.id);
            return Ok(vm);
        }
        let mut vm = Vm::open(self.env.clone(), &file)?;
        if let Some(other) = self.vm(vm.id) {
            // Two VMs with one identity would share sockets, network addresses and run records.
            let copied = ask(
                self.hwnd.get(),
                "This virtual machine looks like a copy",
                &format!(
                    "'{}' has the same identity as '{}', which is already in your library.\n\nIf you copied it, it \
                     gets a new identity and new network addresses.",
                    file.display(),
                    other.file.display()
                ),
                Tone::Warning,
                &["I Copied It", "Cancel"],
                0,
            );
            if copied != Some(0) {
                bail!("'{}' was not opened.", vm.name());
            }
            let mut config = VmConfig::load(&file)?;
            config.id = Uuid::new_v4();
            config.nics.iter_mut().for_each(|n| n.mac = emupilot_core::model::random_mac());
            config.save(&file)?;
            vm = Vm::open(self.env.clone(), &file)?;
        }
        vm.reattach();
        self.vms.borrow_mut().push(vm.clone());
        self.publish();
        self.change_prefs(|p| {
            if !p.library.contains(&file) {
                p.library.push(file.clone());
            }
        });
        self.show_vm(vm.id);
        Ok(vm)
    }

    /// Takes in what an agent has made, without getting in the way of what the user is looking at.
    pub fn adopt(&self, file: &Path) -> Result<Arc<Vm>> {
        let file = std::path::absolute(file)?;
        let vm = Vm::open(self.env.clone(), &file)?;
        self.vms.borrow_mut().push(vm.clone());
        self.tabs.borrow_mut().push(Some(vm.id));
        self.publish();
        self.change_prefs(|p| {
            p.library.push(file);
            p.agents.adopt(vm.id);
        });
        self.remember_tabs();
        self.refresh();
        Ok(vm)
    }

    /// Adds a file that may have been made by somebody else.
    fn add_foreign(&self, file: &Path) -> Result<()> {
        let known = self.vms.borrow().iter().any(|v| emupilot_core::library::same_path(&v.file, file));
        let mut config = VmConfig::load(file)?;
        let reaches = config.reaches_outside();
        if !known && !reaches.is_empty() {
            let detail = format!(
                "'{}' has settings that give it access to this computer:\n\n{}\n\nTurn them off if you did not make this \
                 virtual machine yourself.",
                config.name,
                reaches.join("\n")
            );
            let title = "Do you trust this virtual machine?";
            match ask(self.hwnd.get(), title, &detail, Tone::Warning, &["Turn Them Off", "Keep Them", "Cancel"], 0) {
                Some(0) => {
                    config.confine();
                    config.save(file)?;
                }
                Some(1) => {}
                _ => bail!("'{}' was not opened.", config.name),
            }
        }
        self.add_to_library(file).map(drop)
    }

    pub fn remove_from_library(&self, vm: &Arc<Vm>) {
        self.close_tab_of(vm.id);
        self.vms.borrow_mut().retain(|v| v.id != vm.id);
        self.publish();
        self.change_prefs(|p| {
            p.library.retain(|f| f != &vm.file);
            p.favorites.retain(|f| f != &vm.file);
            p.open_tabs.retain(|f| f != &vm.file);
            p.agents.machines.remove(&vm.id);
        });
        self.refresh();
    }

    // ---- Tabs ----------------------------------------------------------------------------------------

    pub fn show_vm(&self, id: Uuid) {
        let position = self.tabs.borrow().iter().position(|t| *t == Some(id));
        let index = position.unwrap_or_else(|| {
            self.tabs.borrow_mut().push(Some(id));
            self.tabs.borrow().len() - 1
        });
        self.select_tab(index);
    }

    pub fn select_tab(&self, index: usize) {
        let count = self.tabs.borrow().len();
        if count == 0 {
            self.tabs.borrow_mut().push(None);
        }
        self.active.set(index.min(count.saturating_sub(1)));
        self.remember_tabs();
        self.refresh();
    }

    /// Full screen only has room for consoles, so it skips the other tabs.
    fn neighbor_tab(&self, forward: bool) -> Option<usize> {
        let tabs = self.tabs.borrow();
        let count = tabs.len();
        let step = if forward { 1 } else { count.checked_sub(1)? };
        let has_console = |i: &usize| tabs[*i].and_then(|id| self.vm(id)).is_some_and(|vm| self.shows_console(&vm));
        (1..count)
            .map(|n| (self.active.get() + n * step) % count)
            .find(|i| self.full_screen.get().is_none() || has_console(i))
    }

    fn remember_tabs(&self) {
        let files: Vec<PathBuf> =
            self.tabs.borrow().iter().flatten().filter_map(|id| self.vm(*id)).map(|vm| vm.file.clone()).collect();
        if self.prefs(|p| p.open_tabs != files) {
            self.change_prefs(|p| p.open_tabs = files);
        }
    }

    pub fn close_tab(&self, index: usize) {
        let Some(tab) = self.tabs.borrow().get(index).copied() else { return };
        if let Some(vm) = tab.and_then(|id| self.vm(id))
            && vm.power().is_live()
        {
            match self.ask_about_running(std::slice::from_ref(&vm)) {
                Some(OnClose::PowerOff) => {
                    self.task(&vm, "The virtual machine could not be powered off", |vm| vm.power_off());
                }
                Some(_) => {}
                None => return,
            }
        }
        self.tabs.borrow_mut().remove(index);
        let active = self.active.get();
        self.select_tab(if index < active {
            active - 1
        } else {
            active.min(self.tabs.borrow().len().saturating_sub(1))
        });
    }

    fn close_tab_of(&self, id: Uuid) {
        let index = self.tabs.borrow().iter().position(|t| *t == Some(id));
        if let Some(index) = index {
            self.tabs.borrow_mut().remove(index);
            let active = self.active.get();
            self.select_tab(if index < active { active - 1 } else { active });
        }
    }

    /// What to do with VMs that are still running when their tab or the app closes.
    fn ask_about_running(&self, vms: &[Arc<Vm>]) -> Option<OnClose> {
        let preference = self.prefs(|p| p.on_close);
        if preference != OnClose::Ask {
            return Some(preference);
        }
        let names: Vec<_> = vms.iter().map(|v| v.name()).collect();
        let title = match names.as_slice() {
            [name] => format!("'{name}' is still running"),
            _ => format!("{} virtual machines are still running", names.len()),
        };
        let detail = "They can keep running in the background. EmuPilot Workstation stays in the notification area until then. \
                      Powering off is like pulling the plug, so shut down the guest first if you can.";
        let detail = if names.len() == 1 { detail.replace("They", "It") } else { detail.to_owned() };
        match ask(self.hwnd.get(), &title, &detail, Tone::Info, &["Run in Background", "Power Off", "Cancel"], 0) {
            Some(0) => Some(OnClose::RunInBackground),
            Some(1) => Some(OnClose::PowerOff),
            _ => None,
        }
    }

    pub fn running(&self) -> Vec<Arc<Vm>> {
        self.vms.borrow().iter().filter(|v| v.power().is_live()).cloned().collect()
    }

    /// Whether something would be cut off if the app ended now.
    pub fn is_working(&self) -> bool {
        self.agents.is_working() || self.vms.borrow().iter().any(|vm| vm.status().activity.is_some())
    }

    /// Finds out what the user wants when the window closes, and prepares it.
    pub fn closing(&self) -> Closing {
        if self.closing.replace(true) {
            return Closing::Stay;
        }
        let running = self.running();
        let choice = if running.is_empty() { None } else { Some(self.ask_about_running(&running)) };
        self.closing.set(false);
        match choice {
            None if self.is_working() => Closing::Hide,
            None => Closing::Exit,
            Some(None) => Closing::Stay,
            Some(Some(OnClose::PowerOff)) => {
                power_off_all(running);
                Closing::Exit
            }
            Some(Some(_)) => Closing::Hide,
        }
    }

    /// Closes what belongs to guests besides the main window. Guests in Seamless mode get their desktop back.
    pub fn close_guest_windows(&self) {
        let in_unity: Vec<Uuid> = self.unity.borrow().keys().copied().collect();
        in_unity.into_iter().for_each(|id| seamless::leave(self, id));
        inspector::close_all(self);
    }

    /// Continues without a window.
    pub fn hide(&self) {
        self.close_guest_windows();
        self.hidden.set(Some(Instant::now()));
        self.refresh();
        show(self.hwnd.get(), false);
        self.tray.show(self, true);
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden.get().is_some()
    }

    /// Brings the window to the front, wherever it is.
    pub fn reveal(&self) {
        let hwnd = self.hwnd.get();
        if self.hidden.take().is_some() {
            self.tray.show(self, false);
            self.shell.restore_window(self, SW_SHOWNORMAL);
            self.refresh();
        } else if unsafe { IsIconic(hwnd) }.as_bool() {
            let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        }
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }

    /// Ends the app for good, which the user can only ask for while there is no window.
    fn quit(&self) {
        let running = self.running();
        if !running.is_empty() {
            let title = "Virtual machines are still running";
            let detail = "They can run on without EmuPilot Workstation, and are found again when you open it. Until then, a \
                          virtual machine that restarts itself turns off instead, and agents cannot use it.";
            let buttons = ["Keep Them Running", "Power Off", "Cancel"];
            match ask(HWND::default(), title, detail, Tone::Info, &buttons, 0) {
                Some(0) => running.iter().for_each(|vm| vm.detach()),
                Some(1) => power_off_all(running),
                _ => return,
            }
        }
        let _ = unsafe { DestroyWindow(self.hwnd.get()) };
    }

    /// Ends the app when it works in the background and there has been nothing to do for a while. Agents start it
    /// again when they need it.
    pub fn exit_when_idle(&self) {
        let Some(since) = self.hidden.get() else { return };
        let last = self.agents.last_use().map_or(since, |t| t.max(since));
        if last.elapsed() > IDLE && self.running().is_empty() && !self.is_working() {
            let _ = unsafe { DestroyWindow(self.hwnd.get()) };
        }
    }

    // ---- Refreshing ----------------------------------------------------------------------------------

    /// Brings every visible part in line with the state of the VMs.
    pub fn refresh(&self) {
        let vm = self.current_vm();
        let name = vm.as_ref().map(|v| v.name());
        let title = name.map_or_else(|| APP_NAME.to_owned(), |n| format!("{n} - {APP_NAME}"));
        set_text(self.hwnd.get(), &title);
        let shown = vm.filter(|vm| !self.is_hidden() && self.shows_console(vm));
        if shown.is_none() && self.full_screen.get().is_some() {
            self.leave_full_screen();
        }
        self.console.attach(shown);
        seamless::sync(self);
        inspector::sync(self);
        self.shell.update(self);
        self.tray.refresh(self);
    }

    pub fn shows_console(&self, vm: &Vm) -> bool {
        vm.power().is_live() && !self.summary.borrow().contains(&vm.id)
    }

    fn on_powered_off(&self, id: Uuid, asked: bool) {
        seamless::leave(self, id);
        self.summary.borrow_mut().remove(&id);
        let Some(vm) = self.vm(id) else { return };
        let config = vm.status().config;
        if asked && vm.power() == Power::Off {
            match config.options.on_power_off {
                OnPowerOff::RevertToSnapshot => {
                    if let Some(snapshot) = config.snapshots.current {
                        self.task(&vm, "The snapshot could not be restored", move |vm| vm.go_to_snapshot(snapshot));
                    }
                }
                OnPowerOff::TakeSnapshot => {
                    let name = config.snapshots.suggest_name();
                    self.task(&vm, "The snapshot could not be taken", move |vm| vm.take_snapshot(&name, "", false));
                }
                OnPowerOff::Nothing => {}
            }
            if config.options.close_tab_on_power_off {
                self.close_tab_of(id);
            }
        }
        self.refresh();
    }

    /// Runs a VM operation on its own thread and reports failure under `title`.
    pub fn task(&self, vm: &Arc<Vm>, title: &str, work: impl FnOnce(&Arc<Vm>) -> Result<()> + Send + 'static) {
        self.task_then(vm, title, work, |_| {});
    }

    pub fn task_then<T: Send + 'static>(
        &self,
        vm: &Arc<Vm>,
        title: &str,
        work: impl FnOnce(&Arc<Vm>) -> Result<T> + Send + 'static,
        then: impl FnOnce(T) + Send + 'static,
    ) {
        let (vm, title) = (vm.clone(), title.to_owned());
        std::thread::spawn(move || {
            let result = work(&vm);
            on_ui(move || {
                app().refresh();
                match result {
                    Ok(value) => then(value),
                    Err(e) => show_error(app().hwnd.get(), &title, &format!("{e:#}")),
                }
            });
        });
    }

    // ---- Full screen ---------------------------------------------------------------------------------

    pub fn enter_full_screen(&self) {
        let hwnd = self.hwnd.get();
        if self.full_screen.get().is_some() || !self.current_vm().is_some_and(|vm| self.shows_console(&vm)) {
            return;
        }
        unsafe {
            let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(hwnd, &mut placement);
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            self.full_screen.set(Some((placement, style)));
            SetWindowLongW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as i32));
        }
        self.cover_monitor();
        mark_full_screen(hwnd, true);
        self.shell.update(self);
        self.console.focus();
        self.console.announce_full_screen();
    }

    /// Fits the full-screen window to its monitor, also after the monitor has changed.
    pub fn cover_monitor(&self) {
        if self.full_screen.get().is_none() {
            return;
        }
        let hwnd = self.hwnd.get();
        let r = monitor_info(hwnd).rcMonitor;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let _ =
            unsafe { SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, w, h, SWP_FRAMECHANGED | SWP_NOOWNERZORDER) };
    }

    pub fn leave_full_screen(&self) {
        let Some((placement, style)) = self.full_screen.take() else { return };
        let hwnd = self.hwnd.get();
        mark_full_screen(hwnd, false);
        self.console.hide_bar();
        unsafe {
            SetWindowLongW(hwnd, GWL_STYLE, style);
            let _ = SetWindowPlacement(hwnd, &placement);
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED;
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
        }
        self.shell.update(self);
    }

    // ---- Commands ------------------------------------------------------------------------------------

    pub fn state_of(&self, cmd: &Cmd, vm: Option<&Arc<Vm>>) -> (bool, bool) {
        let state = self.command_state(cmd, vm);
        (state.enabled, state.checked)
    }

    pub fn command_state(&self, cmd: &Cmd, vm: Option<&Arc<Vm>>) -> CommandState {
        let status = vm.map(|v| v.status());
        let state = CommandView {
            status: status.as_ref(),
            shown: vm.is_some_and(|v| self.shows_console(v)),
            full_screen: self.full_screen.get().is_some(),
            unity_active: vm.is_some_and(|v| self.unity.borrow().contains_key(&v.id)),
            log_exists: matches!(cmd, Cmd::ViewLog) && vm.is_some_and(|v| v.log_file().exists()),
            favorite: matches!(cmd, Cmd::ToggleFavorite)
                && vm.is_some_and(|v| self.prefs(|p| p.favorites.contains(&v.file))),
        };
        match cmd {
            Cmd::CloseTab => CommandState::when(!self.tabs.borrow().is_empty(), "Open a tab first"),
            Cmd::ToggleLibrary => CommandState::checked(self.prefs(|p| p.show_library)),
            Cmd::ToggleThumbnails => CommandState::checked(self.prefs(|p| p.show_thumbnails)),
            Cmd::ToggleStatusBar => CommandState::checked(self.prefs(|p| p.show_status_bar)),
            Cmd::SetStretch(which) => CommandState::checked(self.prefs(|p| p.stretch == *which)),
            _ => state.of(cmd),
        }
    }

    /// Runs a command for `vm`, or for the VM in the active tab.
    pub fn run(&self, cmd: Cmd, vm: Option<Arc<Vm>>) {
        let vm = vm.or_else(|| self.current_vm());
        if !self.state_of(&cmd, vm.as_ref()).0 {
            return;
        }
        let owner = self.hwnd.get();
        match cmd {
            Cmd::Nothing => {}
            Cmd::NewVm => dialogs::new_vm::show(self),
            Cmd::OpenVm => self.open_file(),
            Cmd::ScanFolder => self.scan_folder(),
            Cmd::Import => dialogs::import::choose(self),
            Cmd::CloseTab => self.close_tab(self.active.get()),
            Cmd::Exit => drop(unsafe { PostMessageW(Some(owner), WM_CLOSE, WPARAM(0), LPARAM(0)) }),
            Cmd::NetworkEditor => dialogs::networks::show(self),
            Cmd::Preferences => dialogs::preferences::show(self, 0),
            Cmd::FullScreen => match self.full_screen.get() {
                Some(_) => self.leave_full_screen(),
                None => self.enter_full_screen(),
            },
            Cmd::ToggleLibrary => self.toggle(|p| p.show_library = !p.show_library),
            Cmd::ToggleThumbnails => self.toggle(|p| p.show_thumbnails = !p.show_thumbnails),
            Cmd::ToggleStatusBar => self.toggle(|p| p.show_status_bar = !p.show_status_bar),
            Cmd::SetStretch(stretch) => {
                self.toggle(|p| p.stretch = stretch);
                self.console.layout_changed();
            }
            Cmd::SelectTab(index) => self.select_tab(index),
            Cmd::NextTab | Cmd::PreviousTab => {
                if let Some(index) = self.neighbor_tab(cmd == Cmd::NextTab) {
                    self.select_tab(index);
                }
            }
            Cmd::ConnectAgent => dialogs::agents::connect(owner),
            Cmd::AgentPermissions => dialogs::preferences::show(self, 2),
            Cmd::Reveal => self.reveal(),
            Cmd::ShowVm(id) => {
                self.reveal();
                self.show_vm(id);
            }
            Cmd::Quit => self.quit(),
            Cmd::Shortcuts => dialogs::about::shortcuts(owner),
            Cmd::About => dialogs::about::show(self),
            Cmd::CheckForUpdates => self.check_for_updates(),
            Cmd::InstallUpdate => self.restart_for_update(),
            _ => {
                if let Some(vm) = vm {
                    self.run_for(cmd, vm);
                }
            }
        }
    }

    fn suspend(&self, vm: &Arc<Vm>) {
        let status = vm.status();
        let Some(blocker) = status.state_blocker.as_deref() else {
            self.task(vm, "The virtual machine could not be suspended", |vm| vm.suspend());
            return;
        };
        self.blocked_suspend(vm, blocker);
    }

    pub(crate) fn blocked_suspend(&self, vm: &Arc<Vm>, blocker: &str) {
        let status = vm.status();
        let paused = status.power == Power::Paused;
        let alternative =
            hibernate_blocker(&status.guest).or_else(|| paused.then_some("Resume the guest before hibernating it."));
        let hibernate =
            "EmuPilot Tools can hibernate the guest to its own disk. Use Power On to continue where you left off.";
        let detail = format!(
            "{}\n\nPause keeps the guest in RAM. Turning off the virtual machine or host loses that state. Cancel leaves the guest as it is.\n\n{}",
            explain_blocker(blocker),
            alternative.unwrap_or(hibernate),
        );
        let buttons: &[&str] = if paused {
            &["Keep Paused"]
        } else if alternative.is_some() {
            &["Pause Guest", "Cancel"]
        } else {
            &["Hibernate Guest", "Pause Guest", "Cancel"]
        };
        let choice =
            ask(self.hwnd.get(), "Suspend Guest is unavailable", &detail, Tone::Warning, buttons, buttons.len() - 1)
                .map(|index| buttons[index]);
        match choice {
            Some("Hibernate Guest") => self.task(vm, "The guest could not be hibernated", |vm| vm.hibernate_guest()),
            Some("Pause Guest") => self.task(vm, "The guest could not be paused", |vm| vm.pause()),
            _ => {}
        }
    }

    fn toggle(&self, change: impl FnOnce(&mut Prefs)) {
        self.change_prefs(change);
        self.refresh();
    }

    fn run_for(&self, cmd: Cmd, vm: Arc<Vm>) {
        let owner = self.hwnd.get();
        let name = vm.name();
        match cmd {
            Cmd::PowerOn if vm.power() == Power::Paused => {
                self.task(&vm, "The virtual machine could not be resumed", |vm| vm.resume());
            }
            Cmd::PowerOn | Cmd::PowerOnToFirmware => {
                self.show_vm(vm.id);
                let firmware = cmd == Cmd::PowerOnToFirmware;
                let full = vm.status().config.options.full_screen_on_power_on;
                self.task_then(
                    &vm,
                    &format!("'{name}' could not be powered on"),
                    move |vm| vm.power_on(firmware),
                    move |_| {
                        if full {
                            app().enter_full_screen();
                        } else {
                            app().console.focus();
                        }
                    },
                );
            }
            Cmd::PowerOff => {
                let detail = "This is like pulling the plug: anything the guest has not saved is lost.";
                if confirm(owner, &format!("Power off '{name}'?"), detail, "Power Off") {
                    self.task(&vm, "The virtual machine could not be powered off", |vm| vm.power_off());
                }
            }
            Cmd::Reset => {
                let detail = "The guest restarts immediately, and anything it has not saved is lost.";
                if confirm(owner, &format!("Reset '{name}'?"), detail, "Reset") {
                    self.task(&vm, "The virtual machine could not be reset", |vm| vm.reset());
                }
            }
            Cmd::Suspend => self.suspend(&vm),
            Cmd::ShutDownGuest => self.task(&vm, "The guest could not be shut down", |vm| vm.shut_down_guest(false)),
            Cmd::RestartGuest => self.task(&vm, "The guest could not be restarted", |vm| vm.shut_down_guest(true)),
            Cmd::TogglePause => self.task(&vm, "The virtual machine did not respond", |vm| match vm.power() {
                Power::Paused => vm.resume(),
                _ => vm.pause(),
            }),
            Cmd::SendCad => self.task(&vm, "The keys could not be sent", |vm| vm.send_keys(&["ctrl", "alt", "delete"])),
            Cmd::GrabInput => self.console.focus(),
            Cmd::ToggleGameMouse => {
                let on = !vm.status().game_mouse;
                self.task_then(
                    &vm,
                    "The mouse could not be changed",
                    move |vm| vm.set_game_mouse(on),
                    move |_| {
                        let hint = "Click inside the virtual machine to play. Ctrl+Alt brings the pointer back.";
                        app().shell.say(if on {
                            hint
                        } else {
                            "The pointer moves in and out of the virtual machine again."
                        });
                    },
                );
            }
            Cmd::ConsoleView => {
                let mut summary = self.summary.borrow_mut();
                if !summary.remove(&vm.id) {
                    summary.insert(vm.id);
                }
                drop(summary);
                self.refresh();
            }
            Cmd::ToggleSeamless => seamless::toggle(self, &vm),
            Cmd::FitGuest => self.console.fit_guest(),
            Cmd::FitWindow => self.console.fit_window(self),
            Cmd::ToggleAutofit => {
                self.task(&vm, "The setting could not be saved", |vm| {
                    vm.edit(false, |c| c.options.autofit_guest = !c.options.autofit_guest)
                });
            }
            Cmd::Ssh => dialogs::about::ssh(self, &vm),
            Cmd::LaunchApp(path) => {
                let result = vm.send_tools(&emupilot_tools_proto::HostMessage::Launch { path }, &[]);
                if let Err(e) = result {
                    show_error(owner, "The program could not be started", &format!("{e:#}"));
                }
            }
            Cmd::TakeSnapshot => dialogs::snapshots::take(self, &vm),
            Cmd::RevertToSnapshot => {
                if let Some(id) = vm.status().config.snapshots.current {
                    self.go_to_snapshot(&vm, id);
                }
            }
            Cmd::GoToSnapshot(id) => self.go_to_snapshot(&vm, id),
            Cmd::SnapshotManager => dialogs::snapshots::manage(self, &vm),
            Cmd::CaptureScreen => self.capture_screen(&vm),
            Cmd::InspectHardware => inspector::open(self, &vm),
            Cmd::Clone => dialogs::clone::show(self, &vm, None),
            Cmd::ExportOvf => self.export(&vm),
            Cmd::Delete => {
                let detail = format!(
                    "Its configuration, virtual disks and snapshots in this folder are deleted and cannot be recovered:\n\n{}",
                    vm.folder().display()
                );
                if confirm(owner, &format!("Delete '{name}' from disk?"), &detail, "Delete") {
                    let id = vm.id;
                    self.task_then(
                        &vm,
                        "The virtual machine was not deleted completely",
                        |vm| vm.delete_from_disk(),
                        move |_| {
                            if let Some(vm) = app().vm(id) {
                                app().remove_from_library(&vm);
                            }
                        },
                    );
                }
            }
            Cmd::RemoveFromLibrary => self.remove_from_library(&vm),
            Cmd::ToggleFavorite => self.toggle(|p| match p.favorites.iter().position(|f| *f == vm.file) {
                Some(index) => drop(p.favorites.remove(index)),
                None => p.favorites.push(vm.file.clone()),
            }),
            Cmd::InstallTools => self.install_tools(&vm),
            Cmd::TransferFiles => dialogs::transfer::show(self, &vm),
            Cmd::Settings => dialogs::settings::show(self, &vm, None),
            Cmd::DeviceSettings(id) => dialogs::settings::show(self, &vm, Some(id)),
            Cmd::ConnectMedia(id, connect) => {
                let media = vm.status().config.drives.iter().find(|c| c.id == id).map(|c| c.media.clone());
                if let Some(media) = media {
                    self.task(&vm, "The disc drive could not be changed", move |vm| vm.set_media(&id, media, connect));
                }
            }
            Cmd::ChooseMedia(id) => {
                let drives = vm.status().config.drives;
                let (title, files) = image_files(drives.iter().any(|d| d.id == id && d.kind == DriveKind::Floppy));
                if let Some(path) = pick_one(owner, title, Pick::Open(files), None) {
                    let media = Media::Image(path.to_string_lossy().into_owned());
                    self.task(&vm, "The disc could not be inserted", move |vm| vm.set_media(&id, media, true));
                }
            }
            Cmd::SetMedia(id, media) => {
                let connected = media != Media::None;
                self.task(&vm, "The disc could not be inserted", move |vm| vm.set_media(&id, media, connected));
            }
            Cmd::ConnectNic(id, connect) => {
                self.task(&vm, "The network adapter could not be changed", move |vm| {
                    vm.set_nic_connected(&id, connect)
                });
            }
            Cmd::OpenFolder => reveal_in_explorer(&vm.file),
            Cmd::ViewLog => shell_open(owner, &vm.log_file().to_string_lossy()),
            Cmd::Rename => dialogs::about::rename(self, &vm),
            _ => {}
        }
    }

    pub fn go_to_snapshot(&self, vm: &Arc<Vm>, id: Uuid) {
        let config = vm.status().config;
        let Ok(snapshot) = config.snapshots.get(id) else { return };
        let title = format!("Go to snapshot '{}'?", snapshot.name);
        let detail = "The current state, including everything saved since that snapshot, is discarded. Take a snapshot \
                      first to keep it.";
        if confirm(self.hwnd.get(), &title, detail, "Go to Snapshot") {
            self.task(vm, "The snapshot could not be restored", move |vm| vm.go_to_snapshot(id));
        }
    }

    fn open_file(&self) {
        let filters = [
            ("Virtual machines", "*.ftvm;*.vmx;*.ovf;*.ova;*.vmdk;*.vhdx;*.vhd;*.vdi;*.qcow2;*.brimg"),
            ("EmuPilot Workstation configuration", "*.ftvm"),
            ("Other formats to import", "*.vmx;*.ovf;*.ova;*.vmdk;*.vhdx;*.vhd;*.vdi;*.qcow2;*.raw;*.img;*.brimg"),
        ];
        let start = self.prefs(|p| p.vm_folder());
        if let Some(path) = pick_one(self.hwnd.get(), "Open Virtual Machine", Pick::Open(&filters), Some(&start)) {
            self.open_path(&path);
        }
    }

    /// Opens our own files directly and offers to import everything else.
    pub fn open_path(&self, path: &Path) {
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(emupilot_core::model::CONFIG_EXTENSION)) {
            self.report_unopened(self.add_foreign(path));
        } else {
            dialogs::import::show(self, path);
        }
    }

    /// Opens a virtual machine that this app has just made.
    pub fn open_new(&self, file: &Path) {
        self.report_unopened(self.add_to_library(file).map(drop));
    }

    fn report_unopened(&self, result: Result<()>) {
        if let Err(e) = result {
            show_error(self.hwnd.get(), "The virtual machine could not be opened", &format!("{e:#}"));
        }
    }

    fn scan_folder(&self) {
        let start = self.prefs(|p| p.vm_folder());
        let Some(folder) = pick_one(self.hwnd.get(), "Scan for Virtual Machines", Pick::Folder, Some(&start)) else {
            return;
        };
        std::thread::spawn(move || {
            let mut found = Vec::new();
            emupilot_core::library::find_configurations(&folder, 6, &mut found);
            on_ui(move || {
                let app = app();
                let before = app.vms.borrow().len();
                for file in &found {
                    // Files that fail to open are skipped; a scan is a convenience, not an assertion.
                    let _ = app.add_foreign(file);
                }
                let added = app.vms.borrow().len() - before;
                let title = match added {
                    0 => "No new virtual machines were found".into(),
                    1 => "Added 1 virtual machine to the library".into(),
                    n => format!("Added {n} virtual machines to the library"),
                };
                ask(app.hwnd.get(), &title, &folder.display().to_string(), Tone::Info, &["OK"], 0);
            });
        });
    }

    fn capture_screen(&self, vm: &Arc<Vm>) {
        let format = time::macros::format_description!("[year]-[month]-[day] [hour]-[minute]-[second]");
        let stamp = local_time().format(&format).unwrap_or_default();
        let name = format!("{} {stamp}.png", vm.name());
        let kind = Pick::Save { name: &name, filter: ("PNG image", "*.png"), extension: "png" };
        if let Some(path) = pick_one(self.hwnd.get(), "Capture Screen", kind, None) {
            self.task(vm, "The screen could not be captured", move |vm| vm.screenshot(&path));
        }
    }

    fn export(&self, vm: &Arc<Vm>) {
        if let Some(folder) = pick_one(self.hwnd.get(), "Export to OVF", Pick::Folder, None) {
            self.task_then(
                vm,
                "The virtual machine could not be exported",
                move |vm| vm.export_ovf(&folder),
                |file| {
                    reveal_in_explorer(&file);
                },
            );
        }
    }

    fn install_tools(&self, vm: &Arc<Vm>) {
        let software = self.software();
        if !software.virtio_iso.is_file() && !dialogs::download::drivers(self, self.hwnd.get()) {
            return;
        }
        let config = vm.status().config;
        let guest = catalog::guest(&config.guest, config.arch);
        let detail = "A setup drive named EMUPILOT is now connected to the guest.\n\nIn the guest, open File Explorer, open \
                      the EMUPILOT drive, then the EmuPilot folder, and run 'setup'. The drive is removed when the virtual \
                      machine powers off.";
        self.task_then(
            vm,
            "EmuPilot Tools could not be offered to the guest",
            move |vm| vm.insert_drive(&setup::fat_volume("EMUPILOT", &setup::guest_software(guest, &software)?)?),
            move |_| {
                _ = ask(
                    app().hwnd.get(),
                    "Finish installing EmuPilot Tools in the guest",
                    detail,
                    Tone::Info,
                    &["OK"],
                    0,
                )
            },
        );
    }
}

fn power_off_all(vms: Vec<Arc<Vm>>) {
    let stopping: Vec<_> = vms.into_iter().map(|vm| std::thread::spawn(move || drop(vm.power_off()))).collect();
    stopping.into_iter().for_each(|t| drop(t.join()));
}

/// Title and file types for choosing what goes into a drive.
pub fn image_files(floppy: bool) -> (&'static str, &'static [(&'static str, &'static str)]) {
    if floppy { ("Choose a Floppy Image", FLOPPY_FILES) } else { ("Choose a Disc Image", DISC_FILES) }
}

const FLOPPY_FILES: &[(&str, &str)] = &[("Floppy images", "*.img;*.ima;*.flp;*.vfd;*.dsk"), ("All files", "*.*")];
pub const DISC_FILES: &[(&str, &str)] = &[("Disc images", "*.iso;*.img"), ("All files", "*.*")];

#[cfg(test)]
mod command_tests {
    use super::*;
    use emupilot_core::vm::{Activity, GuestInfo};
    use serde_json::json;

    #[test]
    fn each_unavailable_vm_command_explains_what_to_do() {
        let current = Uuid::nil();
        let commands = [
            Cmd::PowerOn,
            Cmd::PowerOff,
            Cmd::Suspend,
            Cmd::Reset,
            Cmd::ShutDownGuest,
            Cmd::RestartGuest,
            Cmd::PowerOnToFirmware,
            Cmd::TogglePause,
            Cmd::SendCad,
            Cmd::GrabInput,
            Cmd::ToggleGameMouse,
            Cmd::ConnectMedia("cd0".into(), true),
            Cmd::ChooseMedia("cd0".into()),
            Cmd::SetMedia("cd0".into(), Media::None),
            Cmd::ConnectNic("net0".into(), true),
            Cmd::Ssh,
            Cmd::TransferFiles,
            Cmd::TakeSnapshot,
            Cmd::RevertToSnapshot,
            Cmd::GoToSnapshot(current),
            Cmd::SnapshotManager,
            Cmd::CaptureScreen,
            Cmd::InspectHardware,
            Cmd::Clone,
            Cmd::ExportOvf,
            Cmd::OpenFolder,
            Cmd::ViewLog,
            Cmd::Delete,
            Cmd::InstallTools,
            Cmd::Rename,
            Cmd::ToggleFavorite,
            Cmd::RemoveFromLibrary,
            Cmd::Settings,
            Cmd::DeviceSettings("cd0".into()),
            Cmd::ToggleSeamless,
            Cmd::ConsoleView,
            Cmd::FullScreen,
            Cmd::FitGuest,
            Cmd::FitWindow,
            Cmd::ToggleAutofit,
            Cmd::LaunchApp("test.exe".into()),
        ];
        let check = |view: CommandView<'_>| {
            for cmd in &commands {
                let state = view.of(cmd);
                assert_eq!(state.reason.is_some_and(|reason| !reason.is_empty()), !state.enabled, "{cmd:?}");
            }
        };
        check(CommandView::default());

        for guest in ["windows11-arm64", "alpine-arm64"] {
            let config: VmConfig = serde_json::from_value(json!({
                "format": 1, "id": current, "name": "Test", "guest": guest, "arch": "aarch64",
                "firmware": "uefi", "cpu": { "sockets": 1, "cores": 1 }, "memory_mib": 512
            }))
            .unwrap();
            for power in [
                Power::Off,
                Power::Starting,
                Power::Running,
                Power::Paused,
                Power::Suspending,
                Power::Suspended,
                Power::Restarting,
            ] {
                for (tools, agent) in [(false, false), (false, true), (true, false), (true, true)] {
                    for busy in [false, true] {
                        let live = power.is_live() && !busy;
                        let status = Status {
                            config: config.clone(),
                            power,
                            activity: busy.then(|| Activity {
                                label: "Working".into(),
                                percent: None,
                                gives_way: false,
                            }),
                            guest: GuestInfo { tools: tools.then(|| "1".into()), agent, ..Default::default() },
                            accel: None,
                            state_blocker: Some("WHPX".into()),
                            game_mouse: false,
                        };
                        let view = CommandView { status: Some(&status), shown: power.is_live(), ..Default::default() };
                        assert_eq!(view.of(&Cmd::RestartGuest).enabled, live && (tools || agent));
                        assert_eq!(
                            view.of(&Cmd::TransferFiles).enabled,
                            live && (tools || agent && guest == "alpine-arm64")
                        );
                        assert_eq!(view.of(&Cmd::InstallTools).enabled, live && guest == "windows11-arm64");
                        assert_eq!(
                            view.of(&Cmd::Suspend).enabled,
                            !busy && matches!(power, Power::Running | Power::Paused)
                        );
                        check(view);
                    }
                }
            }
        }
    }
}
