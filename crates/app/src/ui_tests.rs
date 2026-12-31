//! Opens every dialog for real, operates it through window messages and keeps pictures of it.
//!
//! `cargo test -p emupilot-workstation -- --ignored ui_` with `EMUPILOT_UI_SHOTS` set to a folder. Everything happens
//! on a desktop of its own, so nothing appears on the screen and no input is needed.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use emupilot_core::agents::{Folder, Permission};
use emupilot_core::catalog;
use emupilot_core::library::{NewDisk, NewVm};
use emupilot_core::model::{Arch, DriveKind, Media, VmConfig};
use emupilot_core::vm::Vm;
use emupilot_winkit::image::{Image, encode_png};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, Cmd};
use crate::dialogs;
use crate::form::{CANCEL, Id, OK};
use crate::gfx::{SKETCH, Sketch};
use crate::win::*;

mod inspect;
mod operate;

/// Includes what Direct2D draws.
const PW_RENDERFULLCONTENT: u32 = 2;

fn shots() -> PathBuf {
    let folder = std::env::var_os("EMUPILOT_UI_SHOTS")
        .map_or_else(|| std::env::temp_dir().join("emupilot-shots"), PathBuf::from);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// Works the dialogs of the user interface thread from another thread.
struct Driver {
    thread: u32,
}

impl Driver {
    fn dialogs(&self) -> Vec<HWND> {
        unsafe extern "system" fn collect(hwnd: HWND, l: LPARAM) -> BOOL {
            let mut class = [0u16; 16];
            unsafe {
                let n = GetClassNameW(hwnd, &mut class) as usize;
                if is_shown(hwnd) && String::from_utf16_lossy(&class[..n]) == "#32770" {
                    (*(l.0 as *mut Vec<HWND>)).push(hwnd);
                }
            }
            true.into()
        }
        let mut found = Vec::new();
        let _ = unsafe { EnumThreadWindows(self.thread, Some(collect), LPARAM(&mut found as *mut _ as isize)) };
        found
    }

    /// What the open dialogs say.
    fn open(&self) -> Vec<Vec<String>> {
        unsafe extern "system" fn collect(hwnd: HWND, l: LPARAM) -> BOOL {
            unsafe { (*(l.0 as *mut Vec<String>)).push(text_of(hwnd)) };
            true.into()
        }
        let say = |dialog: HWND| {
            let mut texts = vec![text_of(dialog)];
            let _ = unsafe { EnumChildWindows(Some(dialog), Some(collect), LPARAM(&mut texts as *mut _ as isize)) };
            texts.retain(|text| !text.is_empty());
            texts
        };
        self.dialogs().into_iter().map(say).collect()
    }

    /// Closes dialogs until nothing holds the other end of `shown`.
    fn close_all(&self, shown: &std::sync::mpsc::Receiver<()>) {
        while shown.recv_timeout(Duration::from_millis(200)) == Err(RecvTimeoutError::Timeout) {
            for dialog in self.dialogs().into_iter().filter(|h| unsafe { IsWindowEnabled(*h) }.as_bool()) {
                let _ = unsafe { PostMessageW(Some(dialog), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    /// The dialog that accepts input, once its title contains `title`.
    fn dialog(&self, title: &str) -> HWND {
        let start = Instant::now();
        loop {
            let ready = self
                .dialogs()
                .into_iter()
                .find(|h| unsafe { IsWindowEnabled(*h) }.as_bool() && text_of(*h).contains(title));
            if let Some(hwnd) = ready {
                // Let it finish its first drawing.
                std::thread::sleep(Duration::from_millis(150));
                return hwnd;
            }
            if start.elapsed() > Duration::from_secs(20) {
                panic!("'{title}' did not open; open: {:?}", self.open());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn shot(&self, hwnd: HWND, name: &str) {
        unsafe extern "system" fn count(hwnd: HWND, l: LPARAM) -> BOOL {
            let waiting = unsafe { is_shown(hwnd) && GetUpdateRect(hwnd, None, false).as_bool() };
            unsafe { *(l.0 as *mut usize) += waiting as usize };
            true.into()
        }
        let unpainted = || {
            let mut waiting = 0usize;
            let _ = unsafe { EnumChildWindows(Some(hwnd), Some(count), LPARAM(&mut waiting as *mut _ as isize)) };
            waiting
        };
        let finished = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(30));
            unpainted() == 0
        });
        // Windows only waits for a window to paint itself when its own thread asks for the picture.
        let (target, file) = (hwnd.0 as isize, name.to_owned());
        let (done, taken) = std::sync::mpsc::channel();
        on_ui(move || {
            capture(HWND(target as *mut _), &file);
            let _ = done.send(());
        });
        taken.recv_timeout(Duration::from_secs(10)).expect("the interface does not answer");
        assert!(finished, "{} controls in '{name}' never finish painting", unpainted());
    }

    fn item(&self, hwnd: HWND, id: Id) -> HWND {
        unsafe { GetDlgItem(Some(hwnd), id as i32) }
            .unwrap_or_else(|_| panic!("no control {id} in '{}'", text_of(hwnd)))
    }

    fn click(&self, hwnd: HWND, id: Id) {
        let _ = unsafe { PostMessageW(Some(self.item(hwnd, id)), BM_CLICK, WPARAM(0), LPARAM(0)) };
        std::thread::sleep(Duration::from_millis(120));
    }

    fn set(&self, hwnd: HWND, id: Id, text: &str) {
        set_text(self.item(hwnd, id), text);
        std::thread::sleep(Duration::from_millis(50));
    }

    fn text(&self, hwnd: HWND, id: Id) -> String {
        text_of(self.item(hwnd, id))
    }

    fn pick_in_list(&self, hwnd: HWND, id: Id, index: usize) {
        let state = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let item = LVITEMW { state, stateMask: state, ..Default::default() };
        send(self.item(hwnd, id), LVM_SETITEMSTATE, index, &item as *const _ as isize);
        std::thread::sleep(Duration::from_millis(120));
    }

    fn pick_in_combo(&self, hwnd: HWND, id: Id, index: usize) {
        let combo = self.item(hwnd, id);
        send(combo, CB_SETCURSEL, index, 0);
        let _ = unsafe {
            let changed = WPARAM((CBN_SELCHANGE as usize) << 16 | id as usize);
            PostMessageW(Some(hwnd), WM_COMMAND, changed, LPARAM(combo.0 as isize))
        };
        std::thread::sleep(Duration::from_millis(120));
    }

    fn pick_tab(&self, hwnd: HWND, id: Id, index: usize) {
        send(self.item(hwnd, id), TCM_SETCURFOCUS, index, 0);
        std::thread::sleep(Duration::from_millis(120));
    }
}

/// Whether anything is ever shown. Services and remote shells run without a display, where Windows never asks a
/// window to paint itself.
fn has_display() -> bool {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KNOWN.get_or_init(|| unsafe {
        const VISIBLE: u32 = 1;
        let mut flags = USEROBJECTFLAGS::default();
        let size = size_of::<USEROBJECTFLAGS>() as u32;
        let station = HANDLE(GetProcessWindowStation().unwrap().0);
        let into = Some(&mut flags as *mut _ as *mut _);
        GetUserObjectInformationW(station, UOI_FLAGS, into, size, None).is_err() || flags.dwFlags & VISIBLE != 0
    })
}

/// `IsWindowVisible` also asks whether the desktop is visible, which it is not without a display.
fn is_shown(hwnd: HWND) -> bool {
    (unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32) & WS_VISIBLE.0 != 0
}

/// What one of our own windows looks like, painted into memory.
fn sketch(hwnd: HWND) -> Option<Image> {
    SKETCH.set(Some(Sketch::Wanted));
    send(hwnd, WM_PAINT, 0, 0);
    match SKETCH.take() {
        Some(Sketch::Done(image)) => Some(image),
        _ => None,
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut class = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    String::from_utf16_lossy(&class[..n])
}

/// Does what Windows does when there is a display.
fn paint_all() {
    unsafe extern "system" fn collect(hwnd: HWND, l: LPARAM) -> BOOL {
        if is_shown(hwnd) && class_of(hwnd).starts_with("EmuPilot") {
            unsafe { (*(l.0 as *mut Vec<HWND>)).push(hwnd) };
        }
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    let into = LPARAM(&mut all as *mut _ as isize);
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(collect), into) };
    for window in all.clone() {
        let _ = unsafe { EnumChildWindows(Some(window), Some(collect), into) };
    }
    all.into_iter().for_each(|hwnd| drop(sketch(hwnd)));
}

fn capture(hwnd: HWND, name: &str) {
    if !has_display()
        && let Some(image) = sketch(hwnd)
    {
        return std::fs::write(shots().join(format!("{name}.png")), encode_png(&image).unwrap()).unwrap();
    }
    unsafe {
        let r = window_rect(hwnd);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bitmap.into());
        // Our own windows draw with the GPU. Dialogs do not, and would be caught half painted with this flag.
        let full = class_of(hwnd) != "#32770";
        let _ = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(if full { PW_RENDERFULLCONTENT } else { 0 }));
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut info = BITMAPINFO { bmiHeader: header, ..Default::default() };
        let mut pixels = vec![0u32; (w * h) as usize];
        SelectObject(dc, old);
        GetDIBits(dc, bitmap, 0, h as u32, Some(pixels.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        pixels.iter_mut().for_each(|p| *p |= 0xFF00_0000);
        let png = encode_png(&Image { width: w as u32, height: h as u32, pixels }).unwrap();
        std::fs::write(shots().join(format!("{name}.png")), png).unwrap();
    }
}

struct Fixture {
    app: std::rc::Rc<App>,
    folder: PathBuf,
    desktop: HDESK,
}

impl Fixture {
    fn start(name: &str) -> Self {
        Self::open(name, std::env::temp_dir().join(format!("emupilot-ui-{name}-{}", std::process::id())))
    }

    fn open(name: &str, folder: PathBuf) -> Self {
        std::fs::create_dir_all(&folder).unwrap();
        let desktop = HSTRING::from(format!("emupilot-ui-{name}-{}", std::process::id()));
        let desktop = unsafe {
            const GENERIC_ALL: u32 = 0x1000_0000;
            let desktop = CreateDesktopW(&desktop, None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL, None).unwrap();
            SetThreadDesktop(desktop).unwrap();
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
            desktop
        };
        crate::init_controls();
        if let Some(program) = std::env::var_os("EMUPILOT_DISK_SERVER") {
            let _ = emupilot_core::packed::server::PROGRAM.set(program.into());
        }
        let app = App::start(folder.join("data"));
        app.change_prefs(|p| p.vm_folder = Some(folder.join("Virtual Machines")));
        app.shell.create(&app);
        app.refresh();
        app.shell.restore_window(&app, SW_SHOWNORMAL);
        Self { app, folder, desktop }
    }

    fn add_vm(&self, guest: &str, name: &str) -> Arc<Vm> {
        let guest = catalog::guest(guest, Arch::HOST);
        let folder = self.folder.join("Virtual Machines").join(name);
        let mut new = NewVm::recommended(guest, name, folder, 4);
        new.disk = NewDisk::Create { gib: 8, preallocate: false };
        new.media = Media::Image(r"C:\Images\installer.iso".into());
        self.app.add_to_library(&new.create(&self.app.env.qemu().unwrap()).unwrap()).unwrap()
    }

    /// Runs `script` on its own thread while `show` keeps the dialog open.
    fn with<R: Send + 'static>(
        &self,
        script: impl FnOnce(&Driver) -> R + Send + 'static,
        show: impl FnOnce(&App),
    ) -> R {
        let thread = unsafe { GetCurrentThreadId() };
        let desktop = self.desktop.0 as isize;
        let (shown, finished) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            unsafe {
                let _ = SetThreadDesktop(HDESK(desktop as *mut _));
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                );
            }
            let driver = Driver { thread };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| script(&driver)));
            // Nobody else would answer a dialog that stays open, and the test would never end.
            let limit = Duration::from_secs(if result.is_ok() { 60 } else { 0 });
            let stuck = (finished.recv_timeout(limit) == Err(RecvTimeoutError::Timeout)).then(|| driver.open());
            driver.close_all(&finished);
            (result, stuck)
        });
        show(&self.app);
        drop(shown);
        let (result, stuck) = worker.join().unwrap();
        let result = result.unwrap_or_else(|problem| {
            eprintln!("still open: {stuck:?}");
            std::panic::resume_unwind(problem)
        });
        assert!(stuck.is_none(), "nothing answered {stuck:?}");
        result
    }

    /// Lets posted work happen for a moment.
    fn settle(&self, time: Duration) {
        let end = Instant::now() + time;
        let mut message = MSG::default();
        while Instant::now() < end {
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if !has_display() {
            paint_all();
        }
    }
}

impl Fixture {
    fn wait(&self, what: &str, seconds: u64, done: &dyn Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(seconds), "waiting for {what}");
            self.settle(Duration::from_millis(100));
        }
    }

    /// Waits until a dialog has saved what it changed, which happens on another thread.
    fn wait_for_config(&self, vm: &Vm, done: &dyn Fn(&VmConfig) -> bool) {
        self.wait("the settings", 20, &|| {
            let status = vm.status();
            status.activity.is_none() && done(&status.config)
        });
    }

    /// Types into the console the way Windows delivers keys when no hook is involved.
    fn type_text(&self, text: &str) {
        const ROWS: [(&str, isize); 4] =
            [("1234567890-", 0x02), ("qwertyuiop", 0x10), ("asdfghjkl;", 0x1E), ("zxcvbnm,./", 0x2C)];
        let console = self.app.console.hwnd.get();
        for c in text.chars() {
            let code = match c {
                ' ' => 0x39,
                '\n' => 0x1C,
                _ => ROWS
                    .iter()
                    .find_map(|(row, first)| Some(first + row.find(c)? as isize))
                    .expect("a key without Shift"),
            };
            for (message, flags) in [(WM_KEYDOWN, 1), (WM_KEYUP, 0xC000_0001u32 as isize)] {
                send(console, message, 0, flags | code << 16);
                self.settle(Duration::from_millis(30));
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // A test that failed leaves its guests running.
        for vm in self.app.vms.borrow().iter().filter(|vm| vm.session().is_some()) {
            let _ = vm.power_off();
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
#[ignore = "opens windows"]
fn ui_dialogs() {
    let f = Fixture::start("dialogs");
    let app = f.app.clone();
    capture(app.hwnd.get(), "main-home");
    for (width, height, name) in [(900, 620, "compact"), (1440, 900, "wide")] {
        place(app.hwnd.get(), RECT { left: 0, top: 0, right: width, bottom: height });
        f.settle(Duration::from_millis(150));
        capture(app.hwnd.get(), name);
    }

    // A frameless window still delegates the move and resize loops to Windows.
    let hwnd = app.hwnd.get();
    let hit = |window, x: i32, y: i32| {
        let r = window_rect(window);
        send(window, WM_NCHITTEST, 0, (((r.top + y) << 16) | ((r.left + x) & 0xffff)) as isize)
    };
    assert_eq!(hit(hwnd, 1, 1), HTTOPLEFT as isize);
    let scale = dpi_scale(hwnd);
    let mid = (17.0 * scale) as i32;
    assert_eq!(hit(hwnd, mid, mid), HTCAPTION as isize);
    let maximize = || {
        let x = client_rect(hwnd).right - (58.0 * scale) as i32;
        let point = ((mid << 16) | x) as isize;
        send(hwnd, WM_LBUTTONDOWN, 1, point);
        send(hwnd, WM_LBUTTONUP, 0, point);
        f.settle(Duration::from_millis(250));
    };
    // Windows makes the window smaller than asked for on a small screen.
    let before = window_rect(hwnd);
    maximize();
    assert!(unsafe { IsZoomed(hwnd).as_bool() });
    capture(hwnd, "maximized");
    maximize();
    assert!(!unsafe { IsZoomed(hwnd).as_bool() });
    assert_eq!(window_rect(hwnd), before);

    let close = |title: &'static str, name: &'static str| {
        move |d: &Driver| {
            let w = d.dialog(title);
            d.shot(w, name);
            d.click(w, OK);
        }
    };
    f.with(close("About", "about"), dialogs::about::show);
    f.with(close("Keyboard", "shortcuts"), |a| dialogs::about::shortcuts(a.hwnd.get()));
    app.change_prefs(|p| {
        let folder = |path: &str, write| Folder { path: path.into(), write };
        p.agents.folders = vec![folder(r"C:\Images", false), folder(r"C:\Projects\Website", true)];
    });
    f.with(
        |d| {
            let w = d.dialog("Preferences");
            d.shot(w, "preferences");
            d.click(w, 12);
            for (page, name) in ["input", "agents", "qemu"].iter().enumerate() {
                d.pick_in_list(w, 9, page + 1);
                d.shot(w, &format!("preferences-{name}"));
                if *name == "agents" {
                    // Creating is allowed from now on, and the first of the two folders is not any more.
                    d.pick_in_combo(w, 34, 0);
                    d.pick_in_list(w, 36, 0);
                    d.click(w, 37);
                    d.click(w, 31);
                    let c = d.dialog("Connect an AI Agent");
                    d.shot(c, "connect-agent");
                    assert!(d.text(c, 12).starts_with("claude mcp add"));
                    d.pick_in_combo(c, 10, 2);
                    assert!(d.text(c, 12).contains("[mcp_servers.emupilot-workstation]"));
                    d.click(c, OK);
                    d.dialog("Preferences");
                }
            }
            d.click(w, OK);
        },
        |app| dialogs::preferences::show(app, 0),
    );
    let agents = app.prefs(|p| {
        assert!(!p.reopen_tabs);
        p.agents.clone()
    });
    assert_eq!((agents.operate, agents.create), (Permission::Ask, Permission::Allow));
    assert!(agents.enabled && agents.folders.len() == 1 && agents.folders[0].write);

    // Dismissing a permission prompt must never choose an allow action.
    f.with(
        |d| {
            let w = d.dialog("EmuPilot Workstation");
            assert_eq!(send(w, DM_GETDEFID, 0, 0) & 0xffff, 102);
            d.shot(w, "permission");
            let bounds = window_rect(w);
            let pt = (((bounds.top + 10) << 16) | ((bounds.left + 10) & 0xffff)) as isize;
            assert_eq!(send(w, WM_NCHITTEST, 0, pt), HTCAPTION as isize);
            d.click(w, crate::form::DISMISS);
        },
        |_| {
            assert_eq!(
                ask_on_top(
                    "Allow access to Alpine?",
                    "An agent requested permission to operate this machine.",
                    Tone::Warning,
                    &["Always Allow", "Until EmuPilot Workstation Closes", "Don't Allow"],
                    2
                ),
                None
            )
        },
    );

    // Networks: add a segment and refuse a public subnet.
    f.with(
        |d| {
            let w = d.dialog("Virtual Network Editor");
            d.click(w, 15);
            let p = d.dialog("Add LAN Segment");
            d.set(p, 10, "Lab");
            d.click(p, OK);
            let w = d.dialog("Virtual Network Editor");
            d.shot(w, "networks");
            d.set(w, 10, "8.8.8.0");
            d.click(w, OK);
            let e = d.dialog("EmuPilot Workstation");
            d.shot(e, "networks-refused");
            let _ = unsafe { PostMessageW(Some(e), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            std::thread::sleep(Duration::from_millis(200));
            let w = d.dialog("Virtual Network Editor");
            d.set(w, 10, "10.7.0.0");
            d.click(w, OK);
        },
        dialogs::networks::show,
    );
    assert_eq!(
        app.prefs(|p| (p.networks.segments.clone(), p.networks.nat.base.to_string())),
        (vec!["Lab".into()], "10.7.0.0".into())
    );

    // Settings: visit every page, then change a few things.
    let vm = f.add_vm("alpine-arm64", "Alpine");
    let shown = vm.clone();
    f.with(
        |d| {
            let w = d.dialog("Machine configuration");
            for (i, name) in ["memory", "cpu", "disk", "cd", "nic", "usb", "sound", "display"].iter().enumerate() {
                d.pick_in_list(w, 11, i);
                d.shot(w, &format!("settings-{name}"));
            }
            d.pick_in_list(w, 11, 0);
            d.set(w, 20, "2048");
            d.click(w, 13);
            let a = d.dialog("Add Hardware");
            d.shot(a, "settings-add");
            d.click(a, OK);
            let n = d.dialog("Add Hard Disk");
            d.shot(n, "settings-add-disk");
            d.set(n, 11, "3");
            d.click(n, OK);
            let w = d.dialog("Machine configuration");
            d.shot(w, "settings-added");
            d.click(w, 13);
            let a = d.dialog("Add Hardware");
            d.pick_in_list(a, 10, 3);
            d.click(a, OK);
            let w = d.dialog("Machine configuration");
            d.shot(w, "settings-serial");
            d.pick_tab(w, 10, 1);
            let pages = ["general", "power", "shares", "autoprotect", "integration", "agents", "advanced"];
            for (i, name) in pages.iter().enumerate() {
                d.pick_in_list(w, 12, i);
                d.shot(w, &format!("options-{name}"));
            }
            d.pick_in_list(w, 12, 2);
            for (folder, name) in [(r"C:\Windows\Fonts", ""), ("C:\\", "System")] {
                d.click(w, 154);
                let p = d.dialog("Shared Folder Properties");
                d.set(p, 10, folder);
                d.set(p, 12, name);
                d.click(p, 14);
                d.shot(p, "share-edit");
                d.click(p, OK);
                std::thread::sleep(Duration::from_millis(200));
            }
            d.shot(w, "options-shares-added");
            d.pick_in_list(w, 12, 0);
            d.set(w, 100, "Alpine Edge");
            d.click(w, OK);
        },
        move |a| dialogs::settings::show(a, &shown, Some("memory".into())),
    );
    f.wait_for_config(&vm, &|c| c.name == "Alpine Edge");
    let config = vm.status().config;
    assert_eq!(
        (config.name.as_str(), config.memory_mib, config.disks.len(), config.serial_ports.len()),
        ("Alpine Edge", 2048, 2, 1)
    );
    let shared = config.options.shared_folders;
    let names: Vec<_> = shared.active().map(|s| (s.name.as_str(), s.path.as_str(), s.read_only)).collect();
    assert_eq!(names, [("Fonts", r"C:\Windows\Fonts", true), ("System", "C:\\", true)]);
    capture(app.hwnd.get(), "main-summary");

    // Files: a guest that is off has none, and says so instead of failing.
    let shown = vm.clone();
    assert!(!app.state_of(&Cmd::TransferFiles, Some(&vm)).0);
    f.with(
        |d| {
            let w = d.dialog("Transfer files");
            d.shot(w, "transfer");
            assert!(d.text(w, 14).contains("not powered on"), "{}", d.text(w, 14));
            for id in [11, 15, 16, 17] {
                assert!(!unsafe { IsWindowEnabled(d.item(w, id)) }.as_bool(), "{id}");
            }
            d.click(w, CANCEL);
        },
        move |a| dialogs::transfer::show(a, &shown),
    );

    // Port forwarding.
    let shown = vm.clone();
    f.with(
        |d| {
            let w = d.dialog("Machine configuration");
            d.click(w, 70);
            let p = d.dialog("Port Forwarding");
            d.click(p, 11);
            let e = d.dialog("Port Forward");
            d.set(e, 10, "2222");
            d.set(e, 12, "22");
            d.set(e, 13, "SSH");
            d.shot(e, "forward-edit");
            d.click(e, OK);
            let p = d.dialog("Port Forwarding");
            d.shot(p, "forwards");
            d.click(p, OK);
            d.click(d.dialog("Machine configuration"), OK);
        },
        move |a| dialogs::settings::show(a, &shown, Some("net0".into())),
    );
    f.wait_for_config(&vm, &|c| c.nics[0].forwards.len() == 1);

    // An older PC with its floppy drive, and rules of its own for agents.
    let old = f.add_vm("templeos", "Older PC");
    let shown = old.clone();
    f.with(
        |d| {
            let w = d.dialog("Machine configuration");
            for (i, name) in [(2, "disk"), (4, "floppy"), (6, "sound")] {
                d.pick_in_list(w, 11, i);
                d.shot(w, &format!("settings-old-{name}"));
            }
            d.click(w, 13);
            let a = d.dialog("Add Hardware");
            d.shot(a, "settings-old-add");
            d.pick_in_list(a, 10, 2);
            d.click(a, OK);
            let w = d.dialog("Machine configuration");
            d.pick_tab(w, 10, 1);
            d.pick_in_list(w, 12, 6);
            d.shot(w, "options-old-advanced");
            d.pick_in_list(w, 12, 5);
            d.pick_in_combo(w, 160, 1);
            d.pick_in_combo(w, 161, 3);
            d.shot(w, "options-old-agents");
            d.click(w, OK);
        },
        move |a| dialogs::settings::show(a, &shown, Some("memory".into())),
    );
    f.wait_for_config(&old, &|c| c.drives.len() == 3);
    let config = old.status().config;
    assert!(config.is_old_pc() && config.drives.len() == 3 && config.drives[2].kind == DriveKind::Floppy);
    let grant = app.prefs(|p| p.agents.machines[&old.id].clone());
    assert_eq!((grant.operate, grant.hardware), (Some(Permission::Allow), Some(Permission::Deny)));
    app.show_vm(old.id);
    f.settle(Duration::from_millis(1500));
    capture(app.hwnd.get(), "main-old-pc");
    app.remove_from_library(&old);
    assert!(app.prefs(|p| p.agents.machines.is_empty()));

    // Snapshots: take two, look at them, clone one.
    let shown = vm.clone();
    f.with(
        |d| {
            for name in ["Clean install", "Configured"] {
                let w = d.dialog("Snapshot history");
                d.click(w, 11);
                let t = d.dialog("Take Snapshot");
                d.set(t, 10, name);
                d.shot(t, "snapshot-take");
                d.click(t, OK);
                std::thread::sleep(Duration::from_millis(700));
            }
            let w = d.dialog("Snapshot history");
            d.shot(w, "snapshots");
            let tree = d.item(w, 10);
            let first = send(tree, TVM_GETNEXTITEM, TVGN_ROOT as usize, 0);
            send(tree, TVM_SELECTITEM, TVGN_CARET as usize, first);
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(d.text(w, 16), "Clean install");
            d.set(w, 16, "Fresh install");
            d.shot(w, "snapshots-selected");
            d.click(w, 13);
            let c = d.dialog("Clone");
            d.shot(c, "clone");
            d.click(c, OK);
        },
        move |a| dialogs::snapshots::manage(a, &shown),
    );
    f.wait("clone registration", 20, &|| app.vms.borrow().len() == 2);
    assert_eq!(vm.status().config.snapshots.items.len(), 2);
    assert!(vm.status().config.snapshots.items.iter().any(|s| s.name == "Fresh install"));
    assert_eq!(app.vms.borrow().len(), 2, "the clone is in the library");
    capture(app.hwnd.get(), "main-clone");

    f.with(
        |d| {
            let w = d.dialog("Clone");
            d.shot(w, "clone-current");
            d.click(w, CANCEL);
        },
        |a| dialogs::clone::show(a, &vm, None),
    );
}

#[test]
#[ignore = "opens windows"]
fn ui_new_vm_wizard() {
    let f = Fixture::start("wizard");
    let app = f.app.clone();
    f.with(
        |d| {
            let w = d.dialog("Create machine");
            d.shot(w, "wizard-1-start");
            d.click(w, 11);
            d.click(w, OK);
            d.shot(w, "wizard-2-source");
            d.click(w, 27);
            d.click(w, OK);
            d.shot(w, "wizard-3-system");
            d.click(w, 41);
            d.shot(w, "wizard-3-system-linux");
            d.click(w, OK);
            d.shot(w, "wizard-4-name");
            d.click(w, OK);
            d.shot(w, "wizard-5-hardware");
            d.click(w, OK);
            d.shot(w, "wizard-6-network");
            d.click(w, OK);
            d.set(w, 81, "2");
            d.shot(w, "wizard-7-disk");
            d.click(w, OK);
            d.click(w, 96);
            d.shot(w, "wizard-8-finish");
            d.click(w, OK);
        },
        dialogs::new_vm::show,
    );
    f.wait("the new machine", 20, &|| app.vms.borrow().len() == 1);
    capture(app.hwnd.get(), "main-created");

    // A system that is downloaded is not installed, but gets its user. Only its last step needs a connection.
    f.with(
        |d| {
            let w = d.dialog("Create machine");
            d.click(w, 11);
            d.click(w, OK);
            d.click(w, 28);
            d.shot(w, "wizard-ready-1-system");
            d.click(w, OK);
            for (id, text) in [(34, "Test User"), (35, "tester"), (36, "secret"), (37, "secret")] {
                d.set(w, id, text);
            }
            d.shot(w, "wizard-ready-2-account");
            (0..4).for_each(|_| d.click(w, OK));
            d.shot(w, "wizard-ready-3-disk");
            d.click(w, OK);
            d.shot(w, "wizard-ready-4-finish");
            if std::env::var_os("EMUPILOT_UI_DOWNLOAD").is_none() {
                return d.click(w, CANCEL);
            }
            d.click(w, 96);
            d.click(w, OK);
            let progress = d.dialog("Downloading");
            std::thread::sleep(Duration::from_secs(3));
            d.shot(progress, "wizard-ready-5-download");
        },
        dialogs::new_vm::show,
    );
    if std::env::var_os("EMUPILOT_UI_DOWNLOAD").is_some() {
        f.wait("the downloaded machine", 1200, &|| app.vms.borrow().len() == 2);
        let config = app.vms.borrow().last().unwrap().status().config.clone();
        assert!(config.disks.len() == 1 && config.setup_volume.is_some());
    }

    // With a disc that is recognized, and Automated setup.
    if let Some(iso) = std::env::var_os("EMUPILOT_UI_ISO") {
        let iso = iso.to_string_lossy().into_owned();
        f.with(
            move |d| {
                let w = d.dialog("Create machine");
                d.click(w, OK);
                d.set(w, 23, &iso);
                d.shot(w, "wizard-iso");
                d.click(w, OK);
                d.shot(w, "wizard-iso-next");
                d.click(w, CANCEL);
            },
            dialogs::new_vm::show,
        );
    }
}

/// Compresses a disk and turns it back, and creates and imports machines whose disks are compressed.
#[test]
#[ignore = "opens windows"]
fn ui_compressed_disks() {
    let f = Fixture::start("compressed");
    let app = f.app.clone();
    // QEMU has another idea of such a name than the app, which asks Windows for UTF-8.
    let vm = f.add_vm("alpine-arm64", "Gepäck");
    std::fs::rename(vm.folder().join(&vm.status().config.disks[0].file), vm.folder().join("Gepäck.qcow2")).unwrap();
    vm.edit(true, |c| c.disks[0].file = "Gepäck.qcow2".into()).unwrap();
    let original = vm.status().config.disks[0].clone();
    let mut packed = None;
    for (compress, name) in [(true, "compress"), (false, "decompress")] {
        let shown = vm.clone();
        let memory = if compress { 1536 } else { 2048 };
        f.with(
            move |d| {
                let w = d.dialog("Machine configuration");
                d.pick_in_list(w, 11, 2);
                d.shot(w, &format!("settings-disk-{name}"));
                assert_eq!(d.text(w, 47), if compress { "C&ompress" } else { "Dec&ompress" });
                d.click(w, 47);
                if compress {
                    let result = d.dialog("EmuPilot Workstation");
                    d.shot(result, "settings-disk-result");
                    d.click(result, 100);
                }
                let w = d.dialog("Machine configuration");
                assert_eq!(d.text(w, 47), if compress { "Dec&ompress" } else { "C&ompress" });
                // The disk is done already. This shows when the dialog has saved as well.
                d.pick_in_list(w, 11, 0);
                d.set(w, 20, &memory.to_string());
                d.click(w, OK);
            },
            move |a| dialogs::settings::show(a, &shown, Some("memory".into())),
        );
        f.wait_for_config(&vm, &|c| c.memory_mib == memory);
        let disk = vm.status().config.disks[0].clone();
        assert_eq!((disk.file == original.file, disk.compressed.is_some()), (true, compress));
        packed = disk.compressed.or(packed);
        assert_eq!(vm.folder().join(packed.as_ref().unwrap()).exists(), compress);
        vm.take_snapshot("one", "", false).unwrap();
        vm.delete_snapshot(vm.status().config.snapshots.items[0].id).unwrap();
        let disk = vm.status().config.disks[0].clone();
        assert_eq!((&disk.file, disk.compressed.is_some()), (&original.file, compress));
        assert!(vm.folder().join(&disk.file).exists() && vm.disk_info(&disk.file).is_ok());
    }

    f.with(
        |d| {
            let w = d.dialog("Create machine");
            d.click(w, 11);
            d.click(w, OK);
            d.click(w, 27);
            (0..5).for_each(|_| d.click(w, OK));
            d.click(w, 90);
            d.shot(w, "wizard-7-disk-compressed");
            d.click(w, OK);
            d.click(w, 96);
            d.shot(w, "wizard-8-finish-compressed");
            d.click(w, OK);
        },
        dialogs::new_vm::show,
    );
    f.wait("the new machine", 20, &|| app.vms.borrow().len() == 2);
    assert!(app.vms.borrow().last().unwrap().status().config.disks[0].compressed.is_some());

    let raw = f.folder.join("Given.raw");
    std::fs::write(&raw, vec![5; 3 << 20]).unwrap();
    f.with(
        |d| {
            let w = d.dialog("Import Virtual Machine");
            d.click(w, 16);
            d.shot(w, "import-compressed");
            d.click(w, OK);
        },
        move |a| dialogs::import::show(a, &raw),
    );
    f.wait("the import", 30, &|| app.vms.borrow().len() == 3);
    let vm = app.vms.borrow().last().unwrap().clone();
    assert!(vm.folder().join(vm.status().config.disks[0].compressed.as_ref().unwrap()).exists());
}

/// Boots a real guest from the disc in `EMUPILOT_UI_ISO` and works with it.
#[test]
#[ignore = "opens windows and boots a guest"]
fn ui_running_guest() {
    let Some(iso) = std::env::var_os("EMUPILOT_UI_ISO") else { return };
    let f = Fixture::start("guest");
    let app = f.app.clone();
    let vm = f.add_vm("alpine-arm64", "Alpine");
    vm.edit(true, |c| c.drives[0].media = Media::Image(iso.to_string_lossy().into_owned())).unwrap();
    let main = app.hwnd.get();
    app.run(Cmd::ToggleThumbnails, None);
    app.run(Cmd::PowerOn, Some(vm.clone()));
    let wait = |what: &str, limit: u64, done: &dyn Fn() -> bool| f.wait(what, limit, done);
    wait("power on", 30, &|| vm.power() == emupilot_core::vm::Power::Running);
    f.settle(Duration::from_millis(1500));
    capture(main, "guest-boot");
    f.settle(Duration::from_secs(20));
    capture(main, "guest-console");
    assert!(app.console.has_input(), "the console takes the keyboard after power on");

    f.type_text("root\n");
    f.settle(Duration::from_secs(3));
    f.type_text("uname -a\n");
    f.settle(Duration::from_secs(1));
    capture(main, "guest-typed");

    // Leaving with Ctrl+Alt gives the keyboard back.
    let console = app.console.hwnd.get();
    send(console, WM_KEYDOWN, 0, 1 | 0x1D << 16);
    send(console, WM_KEYDOWN, 0, 1 | 0x38 << 16);
    send(console, WM_KEYUP, 0, 1 | 0x38 << 16);
    f.settle(Duration::from_millis(300));
    assert!(!app.console.has_input());
    capture(main, "guest-released");

    app.run(Cmd::ConsoleView, None);
    f.settle(Duration::from_millis(600));
    capture(main, "guest-summary");
    app.run(Cmd::ConsoleView, None);

    app.run(Cmd::FullScreen, None);
    f.settle(Duration::from_millis(800));
    capture(main, "guest-full-screen");
    capture(app.console.bar().hwnd(), "guest-bar");
    app.run(Cmd::FullScreen, None);
    f.settle(Duration::from_millis(300));

    // Settings of a running VM can only change some things.
    let shown = vm.clone();
    f.with(
        |d| {
            let w = d.dialog("Machine configuration");
            d.shot(w, "guest-settings");
            d.pick_in_list(w, 11, 3);
            d.click(w, 51);
            d.shot(w, "guest-settings-cd");
            d.click(w, OK);
        },
        move |a| dialogs::settings::show(a, &shown, None),
    );
    wait("the disc to be ejected", 10, &|| vm.status().config.drives[0].media == Media::None);

    app.run(Cmd::TogglePause, None);
    wait("pause", 5, &|| vm.power() == emupilot_core::vm::Power::Paused);
    f.settle(Duration::from_millis(300));
    capture(main, "guest-paused");
    app.run(Cmd::TogglePause, None);
    wait("resume", 5, &|| vm.power() == emupilot_core::vm::Power::Running);

    let shown = vm.clone();
    f.with(
        |d| {
            let w = d.dialog("Take Snapshot");
            d.shot(w, "guest-snapshot");
            d.click(w, OK);
        },
        move |a| dialogs::snapshots::take(a, &shown),
    );
    wait("the snapshot", 20, &|| vm.status().config.snapshots.items.len() == 1 && vm.status().activity.is_none());
    vm.power_off().unwrap();
    wait("power off", 10, &|| vm.power() == emupilot_core::vm::Power::Off);
    f.settle(Duration::from_millis(500));
    capture(main, "guest-off");
}

/// What the guest's kernel says its keyboard and mice did: type, code, value.
struct GuestInput {
    file: PathBuf,
    seen: std::cell::Cell<usize>,
}

impl GuestInput {
    fn take(&self) -> Vec<(u16, u16, i32)> {
        let text = std::fs::read(&self.file).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let complete = text.rfind('\n').map_or(0, |i| i + 1);
        let new = &text[self.seen.replace(complete).min(complete)..complete];
        let hex = |t: &str| {
            (0..t.len() / 2).map(|i| u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).ok()).collect::<Option<Vec<u8>>>()
        };
        new.lines()
            .map(str::trim)
            .filter(|l| l.len() == 48 && l.is_ascii())
            .filter_map(hex)
            .map(|b| {
                let (kind, code) = (u16::from_le_bytes([b[16], b[17]]), u16::from_le_bytes([b[18], b[19]]));
                (kind, code, i32::from_le_bytes([b[20], b[21], b[22], b[23]]))
            })
            // Neither the marks between events nor raw scan codes matter.
            .filter(|e| e.0 != 0 && e.0 != 4)
            .collect()
    }
}

/// Keyboard and mouse the way the windows get them, checked against what the guest's kernel reports.
#[test]
#[ignore = "opens windows and boots a guest"]
fn ui_input() {
    use crate::keyboard::play;
    use emupilot_core::model::{SerialPort, SerialTarget};
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    const KEY: u16 = 1;
    const REL: u16 = 2;
    const ABS: u16 = 3;
    let Some(iso) = std::env::var_os("EMUPILOT_UI_ISO") else { return };
    let f = Fixture::start("input");
    let app = f.app.clone();
    let idle = f.add_vm("alpine-arm64", "Idle");
    let vm = f.add_vm("alpine-arm64", "Alpine");
    let file = f.folder.join("serial.txt");
    vm.edit(true, |c| {
        c.drives[0].media = Media::Image(iso.to_string_lossy().into_owned());
        c.serial_ports
            .push(SerialPort { id: "serial0".into(), target: SerialTarget::File(file.to_string_lossy().into_owned()) });
        c.options.copy_paste = false;
        c.options.autofit_guest = false;
    })
    .unwrap();
    let script = "
        modprobe input_leds
        dump() { cat $1 | hexdump -v -e '24/1 \"%02x\" \"\\n\"' > /dev/ttyAMA0 & }
        for e in /dev/input/event*; do dump $e; done
        n=$(ls /dev/input/event* | wc -l)
        echo ready > /dev/ttyAMA0
        while :; do
            m=$(ls /dev/input/event* | wc -l)
            [ $m -gt $n ] && dump $(ls -t /dev/input/event* | head -1) && echo more > /dev/ttyAMA0
            n=$m
            sleep 0.2
        done
    ";
    let drive = emupilot_core::setup::fat_volume("EMUPILOT", &[("run".into(), script.into())]).unwrap();
    app.run(Cmd::PowerOn, Some(vm.clone()));
    f.wait("power on", 30, &|| vm.power() == emupilot_core::vm::Power::Running);
    f.settle(Duration::from_secs(20));
    f.type_text("root\n");
    f.settle(Duration::from_secs(3));
    vm.insert_drive(&drive).unwrap();
    f.settle(Duration::from_secs(3));
    f.type_text("mount -t vfat /dev/sda /mnt; sh /mnt/run\n");
    let says = |word: &str| std::fs::read(&file).is_ok_and(|b| String::from_utf8_lossy(&b).contains(word));
    f.wait("the guest's script", 15, &|| says("ready"));
    f.settle(Duration::from_millis(500));

    let guest = GuestInput { file: file.clone(), seen: Default::default() };
    guest.take();
    let console = app.console.hwnd.get();
    let main = app.hwnd.get();
    let heard = || {
        f.settle(Duration::from_millis(400));
        guest.take()
    };
    let keys = |events: Vec<(u16, u16, i32)>| {
        events.into_iter().filter(|e| e.0 == KEY).map(|e| (e.1, e.2)).collect::<Vec<_>>()
    };
    let area = crate::win::client_rect(console);
    let at = |x: i32, y: i32| (x & 0xFFFF | y << 16) as isize;
    let middle = at(area.right / 2, area.bottom / 2);
    let mouse = |message, w: usize| send(console, message, w, middle);
    POINTER_OVER.set(console);

    // The pointer and its buttons.
    assert!(app.console.has_input());
    mouse(WM_MOUSEMOVE, 0);
    mouse(WM_LBUTTONDOWN, 0);
    mouse(WM_LBUTTONUP, 0);
    let events = heard();
    let place = |code| events.iter().find(|e| (e.0, e.1) == (ABS, code)).map(|e| e.2).unwrap_or_default();
    assert!((place(0) - 0x4000).abs() < 200 && (place(1) - 0x4000).abs() < 200, "{events:?}");
    assert_eq!(keys(events), [(0x110, 1), (0x110, 0)]);
    let origin = window_rect(console);
    let wheel_at = at(origin.left + area.right / 2, origin.top + area.bottom / 2);
    for delta in [40usize; 3] {
        send(console, WM_MOUSEWHEEL, delta << 16, wheel_at);
    }
    let events = heard();
    assert_eq!(events.iter().filter(|e| (e.0, e.1) == (REL, 8)).map(|e| e.2).collect::<Vec<_>>(), [1], "{events:?}");
    // The buttons for back and forward.
    for (button, code) in [(1, 0x113), (2, 0x114)] {
        mouse(WM_XBUTTONDOWN, button << 16);
        assert_eq!(keys(heard()), [(code, 1)]);
        mouse(WM_XBUTTONUP, button << 16);
        assert_eq!(keys(heard()), [(code, 0)]);
    }

    // Keys the way the hook sees them. The keypad must not touch Num Lock.
    let tap = |key, code, extended| {
        assert!(!play(key, code, extended, true));
        assert!(!play(key, code, extended, false));
    };
    tap(VK_RSHIFT, 0x36, true);
    tap(VK_NUMPAD1, 0x4F, false);
    tap(VK_END, 0x4F, true);
    tap(VK_LWIN, 0x5B, true);
    tap(VK_PAUSE, 0x45, false);
    tap(VK_SNAPSHOT, 0x37, true);
    let pressed = [54, 79, 107, 125, 119, 99].map(|code| [(code, 1), (code, 0)]).concat();
    assert_eq!(keys(heard()), pressed);
    // Caps Lock changes both sides, the volume keys only the host.
    assert!(play(VK_CAPITAL, 0x3A, false, true) && play(VK_CAPITAL, 0x3A, false, false));
    assert!(play(VK_VOLUME_UP, 0x30, true, true));
    assert_eq!(keys(heard()), [(58, 1), (58, 0)]);
    let lights = vm.session().unwrap().display.leds();
    assert!(play(VK_CAPITAL, 0x3A, false, true) && play(VK_CAPITAL, 0x3A, false, false));
    heard();
    assert_ne!(vm.session().unwrap().display.leds() & 4, lights & 4, "the guest's lights are known");

    // The display server has uses of its own for these keys.
    let chord = [(VK_LCONTROL, 0x1D), (VK_LMENU, 0x38), (VK_2, 0x03)];
    chord.into_iter().for_each(|(k, c)| {
        assert!(!play(k, c, false, true));
        f.settle(Duration::from_millis(50));
    });
    chord.into_iter().rev().for_each(|(k, c)| assert!(!play(k, c, false, false)));
    assert_eq!(keys(heard()), [(29, 1), (56, 1), (3, 1), (3, 0), (56, 0), (29, 0)]);

    // Ctrl+Alt gives the keyboard back, although the pointer is still inside.
    [(VK_LCONTROL, 0x1D), (VK_LMENU, 0x38)].into_iter().for_each(|(k, c)| assert!(!play(k, c, false, true)));
    assert!(!play(VK_LMENU, 0x38, false, false));
    assert!(play(VK_A, 0x1E, false, true), "the next key belongs to the host");
    assert_eq!(keys(heard()), [(29, 1), (56, 1), (56, 0), (29, 0)]);
    assert!(!app.console.has_input());
    mouse(WM_MOUSEMOVE, 0);
    assert!(!app.console.has_input() && heard().is_empty(), "the pointer rests");
    capture(main, "input-released");
    // Moving out and in again gives the guest the keyboard, and moving out takes it back.
    POINTER_OVER.set(main);
    send(console, WM_MOUSELEAVE, 0, 0);
    POINTER_OVER.set(console);
    mouse(WM_MOUSEMOVE, 0);
    assert!(app.console.has_input());
    f.settle(Duration::from_millis(100));
    capture(main, "input-inside");
    POINTER_OVER.set(main);
    // Not in the middle of a drag, though.
    mouse(WM_LBUTTONDOWN, 0);
    send(console, WM_MOUSELEAVE, 0, 0);
    assert!(app.console.has_input());
    mouse(WM_LBUTTONUP, 0);
    assert!(!app.console.has_input());
    f.settle(Duration::from_millis(100));
    capture(main, "input-outside");
    heard();

    // A key typed over the app goes to the guest; the host hears about its release.
    let typed = MSG {
        hwnd: main,
        message: WM_KEYDOWN,
        wParam: WPARAM(VK_A.0 as usize),
        lParam: LPARAM(1 | 0x1E << 16),
        ..Default::default()
    };
    assert!(crate::shell::accelerator(&typed));
    assert!(play(VK_A, 0x1E, false, false));
    assert_eq!(keys(heard()), [(30, 1), (30, 0)]);
    // A paused guest gives the keyboard back.
    assert!(app.console.has_input());
    app.run(Cmd::TogglePause, None);
    f.wait("pause", 5, &|| vm.power() == emupilot_core::vm::Power::Paused);
    f.settle(Duration::from_millis(200));
    assert!(!app.console.has_input());
    app.run(Cmd::TogglePause, None);
    f.wait("continue", 5, &|| vm.power() == emupilot_core::vm::Power::Running);

    // Full screen, with keys held down a little longer.
    app.run(Cmd::GrabInput, None);
    [(VK_LCONTROL, 0x1D), (VK_LMENU, 0x38)].into_iter().for_each(|(k, c)| assert!(!play(k, c, false, true)));
    (0..3).for_each(|_| assert!(!play(VK_RETURN, 0x1C, false, true)));
    f.settle(Duration::from_millis(700));
    assert!(app.full_screen.get().is_some() && app.console.has_input());
    let monitor = monitor_info(main).rcMonitor;
    assert_eq!((window_rect(main), window_rect(console)), (monitor, monitor));
    let bar = app.console.bar().hwnd();
    let hint = app.console.bar().hint_hwnd();
    assert!(is_visible(bar));
    assert!(is_visible(hint));
    capture(bar, "input-bar");
    [(VK_RETURN, 0x1C), (VK_LMENU, 0x38), (VK_LCONTROL, 0x1D)]
        .into_iter()
        .for_each(|(k, c)| assert!(!play(k, c, false, false)));
    assert!(app.console.has_input(), "the shortcut is not a request to leave");
    heard();
    // No other tab has a console to show.
    app.tabs.borrow_mut().extend([None, Some(idle.id)]);
    [Cmd::NextTab, Cmd::PreviousTab].into_iter().for_each(|cmd| app.run(cmd, None));
    assert!(app.full_screen.get().is_some() && app.current_vm().is_some_and(|v| v.id == vm.id));

    // Games get motion.
    app.run(Cmd::ToggleGameMouse, None);
    f.wait("the second mouse", 10, &|| !vm.session().unwrap().display.is_absolute());
    f.wait("the guest's script", 5, &|| says("more"));
    heard();
    mouse(WM_LBUTTONDOWN, 0);
    mouse(WM_LBUTTONUP, 0);
    app.console.moved_by(POINT { x: 5, y: -3 });
    mouse(WM_RBUTTONDOWN, 0);
    mouse(WM_RBUTTONUP, 0);
    assert_eq!(heard(), [(REL, 0, 5), (REL, 1, -3), (KEY, 0x111, 1), (KEY, 0x111, 0)]);
    app.run(Cmd::ToggleGameMouse, None);
    f.wait("the first mouse", 10, &|| vm.session().unwrap().display.is_absolute());
    app.run(Cmd::FullScreen, None);
    f.settle(Duration::from_millis(300));
    assert!(app.full_screen.get().is_none() && !is_visible(bar) && !is_visible(hint));

    vm.power_off().unwrap();
    f.wait("power off", 10, &|| vm.power() == emupilot_core::vm::Power::Off);
    f.settle(Duration::from_millis(300));
}

/// Windows of the interface thread that stand for windows of a guest.
fn mirrors() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, l: LPARAM) -> BOOL {
        let mut class = [0u16; 32];
        let n = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
        if String::from_utf16_lossy(&class[..n]) == "EmuPilotSeamlessWindow" {
            unsafe { (*(l.0 as *mut Vec<HWND>)).push(hwnd) };
        }
        true.into()
    }
    let mut found = Vec::new();
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(collect), LPARAM(&mut found as *mut _ as isize)) };
    found
}

#[test]
#[ignore = "opens windows and boots a disposable firmware-only guest"]
fn ui_suspend_and_resume() {
    use emupilot_core::model::AccelChoice;
    use emupilot_core::vm::Power;
    let f = Fixture::start("suspend-resume");
    let vm = f.add_vm("other-arm64", "Save guest");
    vm.edit(true, |c| {
        c.drives[0].media = Media::None;
        c.accel = AccelChoice::Emulated;
        c.memory_mib = 512;
        c.cpu.cores = 1;
        c.sound = false;
    })
    .unwrap();
    f.app.run(Cmd::PowerOn, Some(vm.clone()));
    f.wait("boot guest", 45, &|| vm.power() == Power::Running && vm.status().activity.is_none());
    let menu = crate::menus::power(&f.app, Some(&vm));
    assert!(
        menu.iter().any(|entry| matches!(entry, crate::menus::Entry::Item { cmd: Cmd::Suspend, enabled: true, .. }))
    );
    f.app.run(Cmd::Suspend, Some(vm.clone()));
    f.wait("save guest", 90, &|| vm.power() == Power::Suspended && vm.status().activity.is_none());
    let saved = vm.status().config.saved_state.unwrap();
    assert_eq!(saved.accelerator.as_deref(), Some("tcg"));
    let image = vm.folder().join(saved.file);
    assert!(image.is_file());
    f.app.run(Cmd::PowerOn, Some(vm.clone()));
    f.wait("resume guest", 90, &|| vm.power() == Power::Running && vm.status().activity.is_none());
    assert!(vm.status().config.saved_state.is_none());
    assert!(!image.exists());
    vm.power_off().unwrap();
}

#[test]
#[ignore = "opens a dialog and boots a disposable VM"]
fn ui_blocked_suspend_offers_pause_and_cancel() {
    use emupilot_core::vm::Power;
    let native = Arch::HOST == Arch::Aarch64 && emupilot_core::host::Host::probe().whpx;
    let f = Fixture::start("blocked-suspend");
    let vm = f.add_vm("alpine-arm64", "Suspend test");
    vm.edit(true, |c| {
        c.drives[0].media = Media::None;
        c.cpu.cores = 1;
        c.memory_mib = 512;
        c.sound = false;
        if !native {
            c.accel = emupilot_core::model::AccelChoice::Emulated;
        }
    })
    .unwrap();
    vm.power_on(false).unwrap();
    let toolbar_menu = crate::menus::power(&f.app, Some(&vm));
    if native {
        assert!(vm.status().state_blocker.as_deref().is_some_and(|reason| reason.contains("WHPX")));
        assert!(toolbar_menu.iter().any(|entry| matches!(entry, crate::menus::Entry::Item {
            cmd: Cmd::Suspend, enabled: true, text, ..
        } if text.contains("Suspend Guest..."))));
    } else {
        eprintln!("Testing dialog choices with a simulated WHPX reason and a real emulated guest.");
    }
    assert!(toolbar_menu.iter().any(|entry| matches!(entry, crate::menus::Entry::Item {
        cmd: Cmd::RestartGuest, enabled: false, text, ..
    } if text.contains("install") || text.contains("Install"))));
    for (button, expect) in [(101, Power::Running), (100, Power::Paused)] {
        let shown = vm.clone();
        f.with(
            move |driver| {
                let window = driver.dialog(crate::APP_NAME);
                assert_eq!(driver.text(window, 9), "Suspend Guest is unavailable");
                let text = driver.text(window, 10);
                for phrase in
                    ["QEMU cannot save the memory", "RAM", "Shut Down Guest", "Software emulation", "power it on again"]
                {
                    assert!(text.contains(phrase), "{text}");
                }
                assert_eq!(driver.text(window, 100), "Pause Guest");
                assert_eq!(driver.text(window, 101), "Cancel");
                driver.click(window, button);
            },
            move |app| {
                if native {
                    app.run(Cmd::Suspend, Some(shown));
                } else {
                    app.blocked_suspend(&shown, "WHPX");
                }
            },
        );
        f.wait("blocked suspend choice", 10, &|| vm.power() == expect);
    }
    vm.power_off().unwrap();
}

/// A Linux guest plays the part of EmuPilot Tools with messages prepared here, through the real port.
#[test]
#[ignore = "opens windows and boots a guest"]
fn ui_tools_and_unity() {
    use emupilot_tools_proto::{GuestApp, GuestMessage, GuestWindow, Rect, write_frame};
    let Some(iso) = std::env::var_os("EMUPILOT_UI_ISO") else { return };
    let f = Fixture::start("unity");
    let app = f.app.clone();
    let vm = f.add_vm("alpine-arm64", "Alpine");
    vm.edit(true, |c| {
        c.drives[0].media = Media::Image(iso.to_string_lossy().into_owned());
        // This computer's clipboard belongs to whoever is using it.
        c.options.copy_paste = false;
    })
    .unwrap();

    let frames = |messages: &[(GuestMessage, Vec<u8>)]| {
        let mut wire = Vec::new();
        messages.iter().for_each(|(m, payload)| write_frame(&mut wire, m, payload).unwrap());
        wire
    };
    let hello = GuestMessage::Hello {
        protocol: 1,
        version: "9.9".into(),
        os: "Windows 11 Pro 26H2".into(),
        hostname: "guest-pc".into(),
        unity: true,
        gpu_driver: false,
        hibernation: None,
    };
    let window = |id: u64, title: &str, rect: (i32, i32, i32, i32), popup: bool, owner: u64| GuestWindow {
        id,
        title: title.into(),
        rect: Rect { x: rect.0, y: rect.1, w: rect.2, h: rect.3 },
        popup,
        minimized: false,
        maximized: false,
        resizable: true,
        owner,
        icon: 7,
        app: "notes.exe".into(),
    };
    let editor = window(10, "Notes\u{7}", (0, 0, 700, 420), false, 0);
    let report = |active: u64, windows: Vec<GuestWindow>| {
        (GuestMessage::Windows { screen: Rect::default(), work_area: Rect::default(), active, windows }, Vec::new())
    };
    let all = vec![
        window(12, "", (300, 120, 160, 200), true, 10),
        window(11, "Save changes?", (120, 60, 300, 140), false, 10),
        editor.clone(),
        window(13, "Beyond the edge", (-50, 300, 400, 5000), false, 0),
    ];
    let picture = encode_png(&Image { width: 32, height: 32, pixels: vec![0xFF20_80E0; 1024] }).unwrap();
    let programs = vec![
        GuestApp { name: "Notes & more".into(), folder: String::new(), path: "notes".into() },
        GuestApp { name: "Paint".into(), folder: "Accessories".into(), path: "paint".into() },
    ];
    let script = "
        cat /sys/class/virtio-ports/*/name
        for p in /sys/class/virtio-ports/*; do grep -q tools $p/name && port=/dev/${p##*/}; done
        exec 3<>$port
        # The port reads as ended until the host has connected.
        while true; do cat; sleep 0.1; done <&3 >/tmp/got &
        cat /mnt/hello >&3
        await() { while ! grep -q $1 /tmp/got; do sleep 0.1; done; }
        await set_scale
        await enabled.:true
        cat /mnt/windows >&3
        await close
        cat /mnt/fewer >&3
        await enabled.:false
        sleep 600
    ";
    let addresses = GuestMessage::Addresses { ips: vec!["fe80::1".into(), "192.168.80.50".into()] };
    let drive = emupilot_core::setup::fat_volume(
        "EMUPILOT",
        &[
            ("run".into(), script.into()),
            ("hello".into(), frames(&[(hello, Vec::new()), (addresses, Vec::new())])),
            (
                "windows".into(),
                frames(&[
                    report(10, all),
                    (GuestMessage::Icon { id: 10 }, picture),
                    (GuestMessage::Apps { apps: programs }, Vec::new()),
                ]),
            ),
            ("fewer".into(), frames(&[report(10, vec![editor])])),
        ],
    )
    .unwrap();

    let main = app.hwnd.get();
    app.run(Cmd::PowerOn, Some(vm.clone()));
    f.wait("power on", 30, &|| vm.power() == emupilot_core::vm::Power::Running);
    f.settle(Duration::from_secs(20));
    f.type_text("root\n");
    f.settle(Duration::from_secs(3));
    vm.insert_drive(&drive).unwrap();
    f.settle(Duration::from_secs(3));
    f.type_text("mount -t vfat /dev/sda /mnt; sh /mnt/run\n");
    let start = Instant::now();
    while vm.status().guest.tools.is_none() {
        if start.elapsed() > Duration::from_secs(15) {
            capture(main, "unity-problem");
            panic!("the guest did not connect");
        }
        f.settle(Duration::from_millis(100));
    }
    f.settle(Duration::from_millis(500));
    assert_eq!(vm.status().guest.addresses, ["192.168.80.50"]);
    app.run(Cmd::ConsoleView, None);
    f.settle(Duration::from_millis(500));
    capture(main, "unity-summary");
    app.run(Cmd::ConsoleView, None);

    app.run(Cmd::ToggleSeamless, None);
    f.wait("the guest's windows", 15, &|| mirrors().len() == 4);
    f.settle(Duration::from_secs(1));
    let titled =
        |title: &str| mirrors().into_iter().find(|h| text_of(*h) == title).unwrap_or_else(|| panic!("no '{title}'"));
    let size = |hwnd: HWND| {
        let r = window_rect(hwnd);
        (r.right - r.left, r.bottom - r.top)
    };
    // The bell character in the title is gone, and windows end where the guest's screen does.
    assert_eq!(size(titled("Notes")), (700, 420));
    assert_eq!(size(titled("Beyond the edge")), (350, vm.session().unwrap().display.size().1 as i32 - 300));
    assert_eq!(unsafe { GetWindow(titled("Save changes?"), GW_OWNER) }.unwrap(), titled("Notes"));
    let icon = send(titled("Notes"), WM_GETICON, ICON_BIG as usize, 0);
    assert_ne!(icon, 0, "the icon arrived");
    capture(titled("Notes"), "unity-window");
    capture(titled("Save changes?"), "unity-dialog");
    capture(app.unity.borrow()[&vm.id].launcher_hwnd(), "unity-launcher");
    capture(main, "unity-main");

    let _ = unsafe { PostMessageW(Some(titled("Save changes?")), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    f.wait("the dialog to go away", 10, &|| mirrors().len() == 1);

    app.run(Cmd::ToggleSeamless, None);
    f.wait("the end of Seamless", 10, &|| mirrors().is_empty());
    assert!(!unsafe { IsIconic(main) }.as_bool());
    vm.power_off().unwrap();
    f.wait("power off", 10, &|| vm.power() == emupilot_core::vm::Power::Off);
    f.settle(Duration::from_millis(300));
    assert!(vm.status().guest.tools.is_none());
}
