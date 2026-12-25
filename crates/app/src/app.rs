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
use emupilot_core::vm::{Env, Event, Power, Vm};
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

    /// Whether a command applies right now, and whether it shows a check mark.
    pub fn state_of(&self, cmd: &Cmd, vm: Option<&Arc<Vm>>) -> (bool, bool) {
        let status = vm.map(|v| v.status());
        let power = status.as_ref().map(|s| s.power);
        let busy = status.as_ref().is_some_and(|s| s.is_busy());
        let live = power.is_some_and(|p| p.is_live()) && !busy;
        let off = matches!(power, Some(Power::Off)) && !busy;
        let idle = status.is_some() && !busy;
        let shown = vm.is_some_and(|v| self.shows_console(v));
        let enabled = |e| (e, false);
        match cmd {
            Cmd::Nothing => (false, false),
            Cmd::CloseTab => enabled(!self.tabs.borrow().is_empty()),
            Cmd::ExportOvf | Cmd::Rename => enabled(off),
            Cmd::Delete | Cmd::Clone => enabled(matches!(power, Some(Power::Off | Power::Suspended)) && !busy),
            Cmd::RemoveFromLibrary => enabled(matches!(power, Some(Power::Off | Power::Suspended)) && !busy),
            Cmd::ToggleFavorite => (vm.is_some(), vm.is_some_and(|v| self.prefs(|p| p.favorites.contains(&v.file)))),
            Cmd::Settings | Cmd::DeviceSettings(_) | Cmd::OpenFolder => enabled(vm.is_some()),
            Cmd::ViewLog => enabled(vm.is_some_and(|v| v.log_file().exists())),
            Cmd::PowerOn => {
                enabled(matches!(power, Some(Power::Off | Power::Suspended)) && !busy || power == Some(Power::Paused))
            }
            Cmd::PowerOnToFirmware => enabled(off),
            Cmd::PowerOff => enabled(power.is_some_and(|p| p.is_live())),
            Cmd::Suspend => enabled(live && status.as_ref().is_some_and(|s| s.state_blocker.is_none())),
            Cmd::Reset | Cmd::ShutDownGuest => enabled(live),
            Cmd::RestartGuest => {
                enabled(live && status.as_ref().is_some_and(|s| s.guest.tools.is_some() || s.guest.agent))
            }
            Cmd::TogglePause => (live, power == Some(Power::Paused)),
            Cmd::SendCad | Cmd::CaptureScreen => enabled(live),
            Cmd::InspectHardware => enabled(power.is_some_and(|p| p.is_live())),
            Cmd::GrabInput => enabled(shown && power == Some(Power::Running)),
            Cmd::FullScreen => enabled(shown),
            Cmd::ToggleGameMouse => (live, status.as_ref().is_some_and(|s| s.game_mouse)),
            Cmd::FitGuest | Cmd::FitWindow => enabled(shown && self.full_screen.get().is_none()),
            Cmd::ConsoleView => (power.is_some_and(|p| p.is_live()), shown),
            Cmd::ToggleSeamless => {
                let active = vm.is_some_and(|v| self.unity.borrow().contains_key(&v.id));
                (active || (live && status.as_ref().is_some_and(|s| s.guest.unity)), active)
            }
            Cmd::ToggleAutofit => (vm.is_some(), status.as_ref().is_some_and(|s| s.config.options.autofit_guest)),
            Cmd::ToggleLibrary => (true, self.prefs(|p| p.show_library)),
            Cmd::ToggleThumbnails => (true, self.prefs(|p| p.show_thumbnails)),
            Cmd::ToggleStatusBar => (true, self.prefs(|p| p.show_status_bar)),
            Cmd::SetStretch(s) => (true, self.prefs(|p| p.stretch == *s)),
            Cmd::Ssh => enabled(live && status.as_ref().is_some_and(|s| !s.guest.addresses.is_empty())),
            Cmd::TakeSnapshot => enabled(idle && power != Some(Power::Suspended)),
            Cmd::SnapshotManager => enabled(vm.is_some()),
            Cmd::RevertToSnapshot => {
                enabled(idle && status.as_ref().is_some_and(|s| s.config.snapshots.current.is_some()))
            }
            Cmd::GoToSnapshot(id) => (idle, status.as_ref().is_some_and(|s| s.config.snapshots.current == Some(*id))),
            Cmd::TransferFiles => enabled(live && vm.is_some_and(|v| v.reach().is_ok())),
            Cmd::InstallTools => {
                let windows = status
                    .as_ref()
                    .is_some_and(|s| catalog::guest(&s.config.guest, s.config.arch).family == Family::Windows);
                enabled(live && windows)
            }
            Cmd::ConnectMedia(..) | Cmd::ChooseMedia(_) | Cmd::SetMedia(..) | Cmd::ConnectNic(..) => enabled(idle),
            _ => enabled(true),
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
            Cmd::Suspend => self.task(&vm, "Suspend", |vm| vm.suspend()),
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
            find_configurations(&folder, 6, &mut found);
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

fn find_configurations(folder: &Path, depth: u32, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            if depth > 0 {
                find_configurations(&path, depth - 1, found);
            }
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(emupilot_core::model::CONFIG_EXTENSION)) {
            found.push(path);
        }
    }
}
