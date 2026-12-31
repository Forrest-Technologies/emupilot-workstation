//! Menu contents and how they are shown.

use std::cell::Cell;
use std::sync::Arc;

use emupilot_core::model::{DriveKind, Media, MediaDrive, Network, VmConfig};
use emupilot_core::prefs::Stretch;
use emupilot_core::vm::{Power, Vm};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, Cmd};
use crate::gfx::with_factory;
use crate::icons::Icon;
use crate::win::*;

pub const TITLES: [&str; 6] = ["File", "Edit", "View", "VM", "Tabs", "Help"];

pub enum Entry {
    Item { text: String, keys: &'static str, icon: Option<Icon>, cmd: Cmd, enabled: bool, checked: bool },
    Sub(String, Option<Icon>, Vec<Entry>),
    Separator,
}

struct Builder<'a> {
    app: &'a App,
    vm: Option<&'a Arc<Vm>>,
    entries: Vec<Entry>,
}

impl<'a> Builder<'a> {
    fn new(app: &'a App, vm: Option<&'a Arc<Vm>>) -> Self {
        Self { app, vm, entries: Vec::new() }
    }

    fn full(&mut self, text: impl Into<String>, keys: &'static str, icon: Option<Icon>, cmd: Cmd) -> &mut Self {
        let state = self.app.command_state(&cmd, self.vm);
        let mut text = text.into();
        if let Some(reason) = state.reason {
            text.push_str(" — ");
            text.push_str(&escape(reason));
        }
        self.entries.push(Entry::Item { text, keys, icon, cmd, enabled: state.enabled, checked: state.checked });
        self
    }

    fn item(&mut self, text: impl Into<String>, cmd: Cmd) -> &mut Self {
        self.full(text, "", None, cmd)
    }

    fn icon(&mut self, text: &str, icon: Icon, cmd: Cmd) -> &mut Self {
        self.full(text, "", Some(icon), cmd)
    }

    fn keys(&mut self, text: &str, keys: &'static str, cmd: Cmd) -> &mut Self {
        self.full(text, keys, None, cmd)
    }

    fn separator(&mut self) -> &mut Self {
        if !matches!(self.entries.last(), None | Some(Entry::Separator)) {
            self.entries.push(Entry::Separator);
        }
        self
    }

    fn sub(&mut self, text: &str, entries: Vec<Entry>) -> &mut Self {
        self.entries.push(Entry::Sub(text.into(), None, entries));
        self
    }

    fn done(&mut self) -> Vec<Entry> {
        std::mem::take(&mut self.entries)
    }
}

pub fn power(app: &App, vm: Option<&Arc<Vm>>) -> Vec<Entry> {
    let suspended = vm.is_some_and(|v| matches!(v.power(), Power::Suspended | Power::Paused));
    let suspend =
        if vm.is_some_and(|v| v.status().state_blocker.is_some()) { "&Suspend Guest..." } else { "&Suspend Guest" };
    Builder::new(app, vm)
        .full(if suspended { "&Resume Guest" } else { "&Power On" }, "Ctrl+B", Some(Icon::Play), Cmd::PowerOn)
        .icon("Power &Off", Icon::Stop, Cmd::PowerOff)
        .icon(suspend, Icon::Suspend, Cmd::Suspend)
        .icon("R&eset", Icon::Reset, Cmd::Reset)
        .separator()
        .item("Shut &Down Guest", Cmd::ShutDownGuest)
        .item("Res&tart Guest", Cmd::RestartGuest)
        .separator()
        .item("Power On to &Firmware", Cmd::PowerOnToFirmware)
        .done()
}

fn snapshots(app: &App, vm: Option<&Arc<Vm>>) -> Vec<Entry> {
    let mut b = Builder::new(app, vm);
    b.icon("&Take Snapshot...", Icon::SnapTake, Cmd::TakeSnapshot);
    let config = vm.map(|v| v.status().config);
    let current = config.as_ref().and_then(|c| c.snapshots.get(c.snapshots.current?).ok()).map(|s| escape(&s.name));
    let revert = current.map_or_else(|| "&Revert to Snapshot".into(), |name| format!("&Revert to Snapshot: {name}"));
    b.full(revert, "", Some(Icon::SnapRevert), Cmd::RevertToSnapshot).separator();
    if let Some(config) = &config {
        for snapshot in config.snapshots.items.iter().rev().filter(|s| !s.deleting).take(12) {
            b.item(escape(&snapshot.name), Cmd::GoToSnapshot(snapshot.id));
        }
    }
    b.separator().full("Snapshot &history", "Ctrl+M", Some(Icon::SnapManage), Cmd::SnapshotManager).done()
}

/// Every drive for discs and floppies with its icon and name.
pub fn drives(config: &VmConfig) -> impl DoubleEndedIterator<Item = (Icon, String, &MediaDrive)> {
    let mut found = [0; 2];
    let named = config.drives.iter().map(move |drive| {
        let icon = if drive.kind == DriveKind::Floppy { Icon::Floppy } else { Icon::Cd };
        let index = &mut found[drive.kind as usize];
        *index += 1;
        (icon, numbered(drive.kind.label(), *index - 1), drive)
    });
    named.collect::<Vec<_>>().into_iter()
}

/// Menu entry for one drive, shared by the VM menu and the status bar.
pub fn media_drive(app: &App, vm: &Arc<Vm>, id: &str) -> Vec<Entry> {
    let config = vm.status().config;
    let Some(cd) = config.drives.iter().find(|c| c.id == id) else { return Vec::new() };
    let mut b = Builder::new(app, Some(vm));
    let connected = cd.connect_at_power_on && cd.media != Media::None;
    match &cd.media {
        Media::None => b.item("Empty", Cmd::Nothing),
        Media::Image(path) => b.item(escape(&file_name(path)), Cmd::Nothing),
        Media::HostDrive(letter) => b.item(format!("Drive {letter}"), Cmd::Nothing),
    };
    b.separator();
    if cd.media != Media::None {
        let text = if connected { "&Disconnect" } else { "&Connect" };
        b.item(text, Cmd::ConnectMedia(id.into(), !connected));
    }
    if cd.kind == DriveKind::Floppy {
        b.item("Use &Floppy Image...", Cmd::ChooseMedia(id.into()));
    } else {
        b.item("Use &Disc Image...", Cmd::ChooseMedia(id.into()));
        for letter in host_disc_drives() {
            b.item(format!("Use Drive {letter}"), Cmd::SetMedia(id.into(), Media::HostDrive(letter)));
        }
    }
    if cd.media != Media::None {
        b.item("&Eject and Forget", Cmd::SetMedia(id.into(), Media::None));
    }
    b.separator().item("&Settings...", Cmd::DeviceSettings(id.into())).done()
}

pub fn network_adapter(app: &App, vm: &Arc<Vm>, id: &str) -> Vec<Entry> {
    let config = vm.status().config;
    let Some(nic) = config.nics.iter().find(|n| n.id == id) else { return Vec::new() };
    let mut b = Builder::new(app, Some(vm));
    b.item(escape(&nic.network.label()), Cmd::Nothing).separator();
    let text = if nic.connect_at_power_on { "&Disconnect" } else { "&Connect" };
    b.item(text, Cmd::ConnectNic(id.into(), !nic.connect_at_power_on));
    b.separator().item("&Settings...", Cmd::DeviceSettings(id.into())).done()
}

fn removable(app: &App, vm: Option<&Arc<Vm>>) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some(vm) = vm {
        let config = vm.status().config;
        for (icon, name, drive) in drives(&config) {
            entries.push(Entry::Sub(name, Some(icon), media_drive(app, vm, &drive.id)));
        }
        for (i, nic) in config.nics.iter().enumerate() {
            entries.push(Entry::Sub(
                numbered("Network Adapter", i),
                Some(Icon::Network),
                network_adapter(app, vm, &nic.id),
            ));
        }
    }
    entries
}

/// `Hard Disk`, `Hard Disk 2`, `Hard Disk 3`.
pub fn numbered(name: &str, index: usize) -> String {
    if index == 0 { name.into() } else { format!("{name} {}", index + 1) }
}

pub fn stretch(app: &App) -> Vec<Entry> {
    Builder::new(app, None)
        .item("&Keep Aspect Ratio", Cmd::SetStretch(Stretch::KeepAspect))
        .item("&Free Stretch", Cmd::SetStretch(Stretch::Free))
        .item("&Actual Size or Smaller", Cmd::SetStretch(Stretch::None))
        .done()
}

pub fn top(app: &App, index: usize) -> Vec<Entry> {
    let current = app.current_vm();
    let vm = current.as_ref();
    let mut b = Builder::new(app, vm);
    match index {
        0 => b
            .full("&Create machine...", "Ctrl+N", Some(Icon::NewVm), Cmd::NewVm)
            .full("&Open...", "Ctrl+O", Some(Icon::Open), Cmd::OpenVm)
            .item("S&can for Virtual Machines...", Cmd::ScanFolder)
            .separator()
            .icon("&Import...", Icon::Import, Cmd::Import)
            .item("&Export to OVF...", Cmd::ExportOvf)
            .separator()
            .item("Connect an AI A&gent...", Cmd::ConnectAgent)
            .separator()
            .keys("Close &Tab", "Ctrl+W", Cmd::CloseTab)
            .separator()
            .item("E&xit", Cmd::Exit)
            .done(),
        1 => b
            .item("&Virtual Network Editor...", Cmd::NetworkEditor)
            .keys("&Preferences...", "Ctrl+P", Cmd::Preferences)
            .done(),
        2 => {
            let customize = Builder::new(app, vm)
                .keys("&Library", "F9", Cmd::ToggleLibrary)
                .item("&Thumbnail Bar", Cmd::ToggleThumbnails)
                .item("&Status Bar", Cmd::ToggleStatusBar)
                .done();
            b.full("&Full Screen", "Ctrl+Alt+Enter", Some(Icon::FullScreen), Cmd::FullScreen)
                .full("&Seamless", "", Some(Icon::Seamless), Cmd::ToggleSeamless)
                .item("&Console View", Cmd::ConsoleView)
                .separator()
                .item("Fit &Guest Now", Cmd::FitGuest)
                .item("Fit &Window Now", Cmd::FitWindow)
                .item("&Autofit Guest", Cmd::ToggleAutofit)
                .sub("&Stretch Guest", stretch(app))
                .separator()
                .sub("&Customize", customize)
                .done()
        }
        3 => machine(app, vm, false),
        4 => {
            let active = app.active.get();
            let tabs = app.tabs.borrow().clone();
            for (i, tab) in tabs.iter().enumerate() {
                let name = tab.map_or_else(|| Some("Home".into()), |id| app.vm(id).map(|v| escape(&v.name())));
                let cmd = Cmd::SelectTab(i);
                let text = name.unwrap_or_default();
                b.entries.push(Entry::Item { text, keys: "", icon: None, cmd, enabled: true, checked: i == active });
            }
            b.separator()
                .keys("&Next Tab", "Ctrl+Tab", Cmd::NextTab)
                .keys("&Previous Tab", "Ctrl+Shift+Tab", Cmd::PreviousTab)
                .done()
        }
        _ => b
            .item("&Keyboard Shortcuts", Cmd::Shortcuts)
            .separator()
            .item("Check for &Updates...", Cmd::CheckForUpdates)
            .icon("&About EmuPilot Workstation", Icon::Info, Cmd::About)
            .done(),
    }
}

/// The VM menu, also used as the context menu of a library entry.
pub fn machine(app: &App, vm: Option<&Arc<Vm>>, context: bool) -> Vec<Entry> {
    let mut b = Builder::new(app, vm);
    let paused = vm.is_some_and(|v| v.power() == Power::Paused);
    b.sub("&Power", power(app, vm))
        .sub(if vm.is_some() { "&Removable Devices" } else { "&Removable Devices — Select a virtual machine" }, {
            let entries = removable(app, vm);
            if vm.is_some() && entries.is_empty() {
                vec![Entry::Item {
                    text: "Add a drive or network adapter in Settings".into(),
                    keys: "",
                    icon: None,
                    cmd: Cmd::Nothing,
                    enabled: false,
                    checked: false,
                }]
            } else {
                entries
            }
        })
        .keys(if paused { "Un&pause" } else { "&Pause" }, "Ctrl+Shift+P", Cmd::TogglePause)
        .separator()
        .full("Send Ctrl+Alt+&Del", "Ctrl+Alt+Ins", Some(Icon::Keys), Cmd::SendCad)
        .keys("&Grab Input", "Ctrl+G", Cmd::GrabInput)
        .item("Optimize &Mouse for Games", Cmd::ToggleGameMouse)
        .separator()
        .item("Connect with SS&H...", Cmd::Ssh)
        .icon("Transfer &Files...", Icon::Folder, Cmd::TransferFiles)
        .sub("&Snapshot", snapshots(app, vm))
        .item("&Capture Screen...", Cmd::CaptureScreen)
        .full("&Inspect Hardware...", "Ctrl+I", Some(Icon::Cpu), Cmd::InspectHardware)
        .separator();
    let mut manage = Builder::new(app, vm);
    manage
        .item("&Clone...", Cmd::Clone)
        .item("&Export to OVF...", Cmd::ExportOvf)
        .separator()
        .item("Open &Folder", Cmd::OpenFolder)
        .item("View &Log", Cmd::ViewLog)
        .separator()
        .item("&Delete from Disk...", Cmd::Delete);
    b.sub("&Manage", manage.done()).icon("&Install EmuPilot Tools...", Icon::Tools, Cmd::InstallTools);
    if context {
        b.separator()
            .item("Re&name...", Cmd::Rename)
            .item("Mark as &Favorite", Cmd::ToggleFavorite)
            .item("Remo&ve from Library", Cmd::RemoveFromLibrary);
    }
    b.separator().full("Se&ttings...", "Ctrl+D", Some(Icon::Settings), Cmd::Settings).done()
}

/// A literal ampersand is written twice in menus.
pub fn escape(text: &str) -> String {
    text.replace('&', "&&")
}

pub fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned()
}

pub fn host_disc_drives() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const DRIVE_CDROM: u32 = 5;
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, c)| format!("{c}:"))
        .filter(|d| unsafe { GetDriveTypeW(&HSTRING::from(format!("{d}\\"))) } == DRIVE_CDROM)
        .collect()
}

/// Owns the native menu, its bitmaps and the commands behind its identifiers.
struct Popup {
    menu: HMENU,
    bitmaps: Vec<HBITMAP>,
    commands: Vec<Cmd>,
}

impl Popup {
    fn fill(&mut self, menu: HMENU, entries: Vec<Entry>, size: i32) {
        let mut separate = false;
        for entry in entries {
            let mut info = MENUITEMINFOW { cbSize: size_of::<MENUITEMINFOW>() as u32, ..Default::default() };
            let (text, icon, faded) = match entry {
                Entry::Separator => {
                    separate = true;
                    continue;
                }
                Entry::Item { text, keys, icon, cmd, enabled, checked } => {
                    self.commands.push(cmd);
                    info.fMask = MIIM_ID | MIIM_STATE;
                    info.wID = self.commands.len() as u32;
                    if !enabled {
                        info.fState |= MFS_DISABLED;
                    }
                    if checked {
                        info.fState |= MFS_CHECKED;
                    }
                    (if keys.is_empty() { text } else { format!("{text}\t{keys}") }, icon, !enabled)
                }
                Entry::Sub(text, icon, children) => {
                    let sub = unsafe { CreatePopupMenu() }.unwrap_or_default();
                    info.fMask = MIIM_SUBMENU | MIIM_STATE;
                    if children.is_empty() {
                        info.fState = MFS_DISABLED;
                    }
                    self.fill(sub, children, size);
                    info.hSubMenu = sub;
                    (text, icon, false)
                }
            };
            if std::mem::take(&mut separate) {
                let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, None) };
            }
            let mut text = wide(&text);
            info.fMask |= MIIM_STRING;
            info.dwTypeData = PWSTR(text.as_mut_ptr());
            if let Some(icon) = icon {
                let bitmap = with_factory(|f| f.icon_bitmap(icon, size, faded));
                self.bitmaps.push(bitmap);
                info.fMask |= MIIM_BITMAP;
                info.hbmpItem = bitmap;
            }
            let _ = unsafe { InsertMenuItemW(menu, u32::MAX, true, &info) };
        }
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        let _ = unsafe { DestroyMenu(self.menu) };
        self.bitmaps.iter().for_each(|b| _ = unsafe { DeleteObject((*b).into()) });
    }
}

/// Shows a menu and returns the chosen command. `avoid` is a screen rectangle the menu must not cover.
pub fn track(hwnd: HWND, entries: Vec<Entry>, at: POINT, avoid: Option<RECT>) -> Option<Cmd> {
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    ROOT.set(menu.0 as isize);
    let mut popup = Popup { menu, bitmaps: Vec::new(), commands: Vec::new() };
    popup.fill(menu, entries, (16.0 * dpi_scale(hwnd)) as i32);
    let limits = avoid.map(|r| TPMPARAMS { cbSize: size_of::<TPMPARAMS>() as u32, rcExclude: r });
    let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_VERTICAL;
    let chosen = unsafe {
        let _ = SetForegroundWindow(hwnd);
        TrackPopupMenuEx(menu, flags.0, at.x, at.y, hwnd, limits.as_ref().map(|l| l as *const _)).0
    };
    (chosen > 0).then(|| popup.commands[chosen as usize - 1].clone())
}

/// Titles of the menu bar in screen coordinates, and what the pointer or arrow keys asked for meanwhile.
struct Bar {
    titles: Vec<RECT>,
    open: usize,
}

thread_local! {
    static BAR: Cell<Option<&'static Bar>> = const { Cell::new(None) };
    static NEXT: Cell<Option<usize>> = const { Cell::new(None) };
    static ROOT: Cell<isize> = const { Cell::new(0) };
    /// The arrow keys only change menus while no submenu is involved.
    static IN_SUBMENU: Cell<bool> = const { Cell::new(false) };
}

/// Forwarded from `WM_MENUSELECT`.
pub fn menu_selected(w: WPARAM, l: LPARAM) {
    let flags = (w.0 >> 16) as u32;
    IN_SUBMENU.set(flags != 0xFFFF && (flags & MF_POPUP.0 != 0 || l.0 != ROOT.get()));
}

/// Opens a menu of the menu bar. Moving the pointer to another title, or pressing left and right, changes
/// menus the way a native menu bar does.
pub fn track_bar(
    app: &App,
    hwnd: HWND,
    mut index: usize,
    titles: Vec<RECT>,
    on_open: impl Fn(Option<usize>),
) -> Option<Cmd> {
    loop {
        on_open(Some(index));
        let r = titles[index];
        // The hook has no context argument, so it finds the titles through a thread local.
        let bar: *mut Bar = Box::into_raw(Box::new(Bar { titles: titles.clone(), open: index }));
        // SAFETY: the pointer is cleared before the box is freed below, on this same thread.
        BAR.set(Some(unsafe { &*bar }));
        NEXT.set(None);
        IN_SUBMENU.set(false);
        let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let hook = unsafe { SetWindowsHookExW(WH_MSGFILTER, Some(filter), None, thread) };
        let chosen = track(hwnd, top(app, index), POINT { x: r.left, y: r.bottom }, Some(r));
        if let Ok(hook) = hook {
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
        BAR.set(None);
        drop(unsafe { Box::from_raw(bar) });
        match NEXT.take() {
            Some(next) if chosen.is_none() => index = next,
            _ => {
                on_open(None);
                return chosen;
            }
        }
    }
}

unsafe extern "system" fn filter(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == MSGF_MENU as i32
        && let Some(bar) = BAR.get()
    {
        let message = unsafe { &*(l.0 as *const MSG) };
        let count = bar.titles.len();
        let next = match message.message {
            WM_MOUSEMOVE => {
                let p = message.pt;
                let over = |r: &RECT| p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom;
                bar.titles.iter().position(over).filter(|i| *i != bar.open)
            }
            WM_KEYDOWN if message.wParam.0 == VK_LEFT.0 as usize && !IN_SUBMENU.get() => {
                Some((bar.open + count - 1) % count)
            }
            WM_KEYDOWN if message.wParam.0 == VK_RIGHT.0 as usize && !IN_SUBMENU.get() => Some((bar.open + 1) % count),
            _ => None,
        };
        if next.is_some() {
            NEXT.set(next);
            let _ = unsafe { EndMenu() };
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// Short description of a network for tooltips and lists.
pub fn network_summary(network: &Network) -> String {
    match network {
        Network::Bridged(tap) if tap.is_empty() => "Bridged (no adapter chosen)".into(),
        Network::Bridged(tap) => format!("Bridged ({tap})"),
        other => other.label(),
    }
}
