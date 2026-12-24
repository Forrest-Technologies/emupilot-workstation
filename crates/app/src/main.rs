//! EmuPilot Workstation: a virtual machine workstation on top of QEMU.
//!
//! `emupilot-workstation [-x] [file.ftvm]` opens a virtual machine, and with `-x` also powers it on. `emupilot-workstation mcp` is
//! for AI agents, which start it to use virtual machines through the Model Context Protocol.

#![cfg_attr(not(test), windows_subsystem = "windows")]

mod agents;
mod app;
mod bar;
mod console;
mod dialogs;
mod form;
mod gfx;
mod icons;
mod inspector;
mod keyboard;
mod launch;
mod menus;
mod note;
mod pace;
mod seamless;
mod shell;
mod surface;
mod theme;
mod tray;
#[cfg(test)]
mod ui_tests;
mod unity;
mod updates;
mod win;

use std::cell::Cell;
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use emupilot_core::vm::Power;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
use windows::Win32::System::Threading::{
    CreateMutexW, GetStartupInfoW, OpenMutexW, STARTF_USESHOWWINDOW, STARTUPINFOW, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, Cmd};
use crate::win::*;

pub const APP_NAME: &str = "EmuPilot Workstation";
/// Marks a `WM_COPYDATA` message that carries a path from a second instance.
const OPEN_PATH: usize = 0x4654_564D;

pub fn init_controls() {
    theme::init();
    use windows::Win32::UI::Controls::*;
    let classes = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_WIN95_CLASSES | ICC_STANDARD_CLASSES | ICC_LINK_CLASS,
    };
    let _ = unsafe { InitCommonControlsEx(&classes) };
}

/// Preferences, run records and downloads. The variable lets tests use a place of their own.
fn data_dir() -> PathBuf {
    std::env::var_os("EMUPILOT_DATA").map(PathBuf::from).unwrap_or_else(|| {
        let local = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
        local.join("EmuPilotWorkstation")
    })
}

fn main() {
    // Starting a program that cannot run must fail, and not wait until someone closes a message from Windows. The
    // programs that are started from here take this over.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let [switch, socket] = arguments.as_slice()
        && switch == "--lan-switch"
    {
        // This process connects the VMs of one LAN segment and has no window.
        let _ = emupilot_core::lan::serve(Path::new(socket));
        return;
    }
    if let [server, folder] = arguments.as_slice()
        && server == emupilot_core::packed::server::ARGUMENT
    {
        // This one reads the compressed disks of the machine in a folder for QEMU.
        let result = emupilot_core::packed::server::run(Path::new(folder));
        std::process::exit(result.is_err() as i32);
    }
    if let Ok(program) = std::env::current_exe() {
        let _ = emupilot_core::packed::server::PROGRAM.set(program);
    }
    if arguments.first().is_some_and(|a| a == "mcp") {
        // Passes messages on between an agent and the app, and has no window either.
        let result = agents::serve_standard_streams(&data_dir());
        std::process::exit(result.is_err() as i32);
    }
    let in_background = arguments.iter().any(|a| a == "--background");
    let power_on = arguments.iter().any(|a| a == "-x");
    let file = arguments.iter().find(|a| !a.to_string_lossy().starts_with('-')).map(PathBuf::from);
    let file = file.and_then(|f| std::path::absolute(f).ok());

    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    init_controls();
    let data_dir = data_dir();
    // Two instances would fight over the same VMs.
    let mut hasher = DefaultHasher::new();
    data_dir.to_string_lossy().to_lowercase().hash(&mut hasher);
    let mark = HSTRING::from(format!("EmuPilotWorkstation-{:016x}", hasher.finish()));
    let mutex = Cell::new(None);
    let is_first = || {
        let handle = unsafe { CreateMutexW(None, false, &mark) }.ok();
        let is_first = unsafe { GetLastError() } != ERROR_ALREADY_EXISTS;
        if is_first {
            mutex.set(handle);
            return true;
        }
        // While this one waits, a new version that takes over must not believe that the app runs already.
        let _ = handle.map(|handle| unsafe { CloseHandle(handle) });
        if !in_background {
            hand_over(&mark, file.as_deref());
        }
        false
    };
    if !is_first() {
        return;
    }

    // Another process of the app may only start once this one no longer counts as running.
    let let_go = || drop(mutex.take().map(|mutex| unsafe { CloseHandle(mutex) }));
    let is_running = || {
        let mutex = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &mark) };
        mutex.map(|mutex| unsafe { CloseHandle(mutex) }).is_ok()
    };
    let installed = updates::install(&data_dir, |app| {
        let_go();
        updates::start(app, &arguments, in_background, is_running)
    });
    if matches!(installed, Ok(true)) {
        return;
    }
    if mutex.get().is_none() && !is_first() {
        return;
    }

    let app = App::start(data_dir.clone());
    app.shell.create(&app);
    let _ = unsafe { SetPropW(app.hwnd.get(), &mark, Some(HANDLE(std::ptr::without_provenance_mut(1)))) };
    app.load_library();
    app.agents.listen(agents::socket(&data_dir));
    if in_background {
        app.hide();
    } else {
        app.refresh();
        app.shell.restore_window(&app, show_command());
    }
    if let Some(file) = file {
        app.open_path(&file);
        let vm = app.current_vm().filter(|v| v.file == file && matches!(v.power(), Power::Off | Power::Suspended));
        if power_on && vm.is_some() {
            app.run(Cmd::PowerOn, vm);
        }
    }
    if let Err(e) = installed
        && !in_background
    {
        show_error(app.hwnd.get(), "The update could not be installed", &format!("{e:#}"));
    }
    drop(app);

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if !shell::accelerator(&message) {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    updates::confirm();
    if updates::RESTART.load(Ordering::SeqCst) {
        let_go();
        let _ = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).spawn());
    }
    // Threads that watch detached VMs must not keep the process alive.
    std::process::exit(0);
}

/// How the shortcut or program that started us wants the window.
fn show_command() -> SHOW_WINDOW_CMD {
    let mut info = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    unsafe { GetStartupInfoW(&mut info) };
    match info.dwFlags & STARTF_USESHOWWINDOW == STARTF_USESHOWWINDOW {
        true if info.wShowWindow != 0 => SHOW_WINDOW_CMD(info.wShowWindow as i32),
        _ => SW_SHOWNORMAL,
    }
}

/// Brings the running instance to the front and passes the file on. It may still be about to open its window, for example
/// while it installs an update.
fn hand_over(mark: &HSTRING, file: Option<&Path>) {
    for _ in 0..150 {
        if reveal(mark, file) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn reveal(mark: &HSTRING, file: Option<&Path>) -> bool {
    let mut window = HWND::default();
    unsafe {
        while let Ok(next) = FindWindowExW(None, Some(window), shell::CLASS, None) {
            window = next;
            if GetPropW(window, mark).is_invalid() {
                continue;
            }
            // The other instance may only come to the front because this one, which the user has started, says so.
            let mut process = 0;
            GetWindowThreadProcessId(window, Some(&mut process));
            let _ = AllowSetForegroundWindow(process);
            send(window, shell::WM_REVEAL, 0, 0);
            if let Some(file) = file {
                let path: Vec<u16> = file.as_os_str().encode_wide().collect();
                let data = COPYDATASTRUCT {
                    dwData: OPEN_PATH,
                    cbData: (path.len() * 2) as u32,
                    lpData: path.as_ptr() as *mut _,
                };
                send(window, WM_COPYDATA, 0, &data as *const _ as isize);
            }
            return true;
        }
    }
    false
}

pub fn forwarded_path(data: &COPYDATASTRUCT) -> Option<PathBuf> {
    if data.dwData != OPEN_PATH || data.lpData.is_null() || data.cbData > 0xFFFF {
        return None;
    }
    // SAFETY: Windows copied `cbData` bytes into this process for the duration of the message.
    let bytes = unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
    let units: Vec<u16> = bytes.as_chunks().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
    Some(OsString::from_wide(&units).into())
}
