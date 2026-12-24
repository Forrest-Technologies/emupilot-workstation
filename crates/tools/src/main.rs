//! EmuPilot Tools runs inside Windows guests and connects them to EmuPilot Workstation.
//!
//! One program in three roles: `install` and `uninstall` for setup, `service` as started by Windows, and
//! `session` as started by the service for the user at the screen.

#![windows_subsystem = "windows"]

mod apps;
mod controls;
mod dav;
mod display;
mod drive;
mod files;
mod machine;
mod paste;
mod port;
mod remote;
mod service;
mod session;
mod setup;
mod tracker;

use std::io::Write;

use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const MAX_LOG: u64 = 256 << 10;

/// Adds a line to `%ProgramData%\EmuPilot Tools\log.txt`, where only administrators can write.
pub fn log(text: &str) {
    let folder = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    let path = std::path::Path::new(&folder).join("EmuPilot Tools").join("log.txt");
    let _ = path.parent().map(std::fs::create_dir_all);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = std::fs::rename(&path, path.with_extension("old.txt"));
    }
    let time = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let (y, m, d, h, min, s) = (time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond);
    if let Ok(mut file) = std::fs::File::options().create(true).append(true).open(path) {
        let _ = writeln!(file, "{y}-{m:02}-{d:02} {h:02}:{min:02}:{s:02} {text}\r");
    }
}

fn say(text: &str, icon: MESSAGEBOX_STYLE) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("EmuPilot Tools"), MB_OK | icon) };
}

/// Setup runs unattended or from a console, where a message box would wait forever.
fn set_up(work: fn() -> anyhow::Result<()>, done: &str) -> i32 {
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    match work() {
        Ok(()) => {
            println!("{done}");
            0
        }
        Err(e) => {
            log(&format!("Setup failed: {e:#}"));
            eprintln!("{e:#}");
            1
        }
    }
}

/// Started by hand, for example with a double click.
fn install_with_messages() -> i32 {
    if !setup::is_admin() {
        // Windows asks for permission and starts this again with the same (missing) arguments.
        if let Ok(program) = std::env::current_exe() {
            unsafe { ShellExecuteW(None, w!("runas"), &HSTRING::from(program.as_path()), None, None, SW_SHOWNORMAL) };
        }
        return 0;
    }
    match setup::install() {
        Ok(()) => say("EmuPilot Tools is installed.", MB_ICONINFORMATION),
        Err(e) => {
            log(&format!("Setup failed: {e:#}"));
            say(&format!("EmuPilot Tools could not be installed.\n\n{e:#}"), MB_ICONERROR);
            return 1;
        }
    }
    0
}

fn main() {
    let report = |result: Result<()>| match result {
        Ok(()) => 0,
        Err(e) => {
            log(&format!("Ended: {e}"));
            1
        }
    };
    let code = match std::env::args().nth(1).as_deref() {
        Some("service") => report(service::run()),
        Some("session") => report(session::run()),
        Some("install") => set_up(setup::install, "EmuPilot Tools is installed."),
        Some("uninstall") => set_up(setup::uninstall, "EmuPilot Tools is removed. Restart to finish."),
        _ => install_with_messages(),
    };
    std::process::exit(code);
}
