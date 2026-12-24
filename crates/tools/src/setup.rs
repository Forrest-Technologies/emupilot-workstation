//! Puts EmuPilot Tools on a guest and takes it off again.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Services::*;
use windows::Win32::UI::Shell::IsUserAnAdmin;
use windows::core::*;

use crate::log;
use crate::service::NAME;

const UNINSTALL: PCWSTR = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\EmuPilot Tools");
const FILE: &str = "emupilot-tools.exe";

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

fn folder() -> PathBuf {
    let programs = std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
    Path::new(&programs).join("EmuPilot Tools")
}

struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager() -> Result<Service> {
    let handle =
        unsafe { OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) }.context("reaching the service manager")?;
    Ok(Service(handle))
}

fn find(manager: &Service) -> Option<Service> {
    unsafe { OpenServiceW(manager.0, NAME, SERVICE_ALL_ACCESS) }.ok().map(Service)
}

fn stop(service: &Service) -> Result<()> {
    let mut status = SERVICE_STATUS::default();
    let _ = unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) };
    let start = Instant::now();
    loop {
        unsafe { QueryServiceStatus(service.0, &mut status)? };
        if status.dwCurrentState == SERVICE_STOPPED {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(20) {
            bail!("The running version of EmuPilot Tools did not stop.");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Also updates an existing installation.
pub fn install() -> Result<()> {
    if !is_admin() {
        bail!("Installing EmuPilot Tools needs administrator rights.");
    }
    let manager = manager()?;
    let existing = find(&manager);
    if let Some(service) = &existing {
        stop(service)?;
    }
    let folder = folder();
    let program = folder.join(FILE);
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let source = std::env::current_exe()?;
    if source != program {
        copy_program(&source, &program)?;
    }

    let command = HSTRING::from(format!("\"{}\" service", program.display()));
    let service = match existing {
        Some(service) => {
            let unchanged = ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE);
            let no_errors = SERVICE_ERROR(SERVICE_NO_CHANGE);
            unsafe {
                ChangeServiceConfigW(
                    service.0,
                    unchanged,
                    SERVICE_AUTO_START,
                    no_errors,
                    &command,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                )?;
            }
            service
        }
        None => Service(
            unsafe {
                CreateServiceW(
                    manager.0,
                    NAME,
                    w!("EmuPilot Tools"),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    &command,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .context("creating the service")?,
        ),
    };
    describe(&service);
    register(&folder, &program)?;
    // Windows Setup installs Tools before services can run. They start with the first real boot.
    if let Err(e) = unsafe { StartServiceW(service.0, None) } {
        log(&format!("Installed. The service starts with the next boot: {e}"));
    } else {
        log("Installed");
    }
    Ok(())
}

/// The old program can stay in use for a moment after its service has stopped.
fn copy_program(source: &Path, target: &Path) -> Result<()> {
    let start = Instant::now();
    loop {
        match std::fs::copy(source, target) {
            Ok(_) => return Ok(()),
            Err(e) if start.elapsed() > Duration::from_secs(10) => {
                return Err(e).with_context(|| format!("writing {}", target.display()));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn describe(service: &Service) {
    let mut text: Vec<u16> =
        "Connects this virtual machine to EmuPilot Workstation: clipboard, files, display and Seamless."
            .encode_utf16()
            .chain([0])
            .collect();
    let description = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(text.as_mut_ptr()) };
    let mut restart = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 }; 3];
    let failure = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 3600,
        cActions: restart.len() as u32,
        lpsaActions: restart.as_mut_ptr(),
        ..Default::default()
    };
    unsafe {
        let _ = ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some(&description as *const _ as *const c_void),
        );
        let _ = ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some(&failure as *const _ as *const c_void),
        );
    }
}

/// The entry under Installed apps.
fn register(folder: &Path, program: &Path) -> Result<()> {
    let texts = [
        (w!("DisplayName"), "EmuPilot Tools".to_owned()),
        (w!("DisplayVersion"), env!("CARGO_PKG_VERSION").to_owned()),
        (w!("Publisher"), "Forrest Technologies".to_owned()),
        (w!("DisplayIcon"), program.display().to_string()),
        (w!("InstallLocation"), folder.display().to_string()),
        (w!("UninstallString"), format!("\"{}\" uninstall", program.display())),
    ];
    for (name, text) in texts {
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let size = size_of_val(text.as_slice()) as u32;
        unsafe {
            RegSetKeyValueW(HKEY_LOCAL_MACHINE, UNINSTALL, name, REG_SZ.0, Some(text.as_ptr() as *const c_void), size)
        }
        .ok()?;
    }
    for name in [w!("NoModify"), w!("NoRepair")] {
        let one = 1u32;
        unsafe {
            RegSetKeyValueW(
                HKEY_LOCAL_MACHINE,
                UNINSTALL,
                name,
                REG_DWORD.0,
                Some(&one as *const u32 as *const c_void),
                4,
            )
        }
        .ok()?;
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    if !is_admin() {
        bail!("Removing EmuPilot Tools needs administrator rights.");
    }
    if let Some(service) = find(&manager()?) {
        stop(&service)?;
        unsafe { DeleteService(service.0) }.context("removing the service")?;
    }
    let _ = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, UNINSTALL) };
    // This very program is one of the files, so Windows removes them when it starts next.
    let folder = folder();
    for path in [folder.join(FILE), folder] {
        let _ = unsafe { MoveFileExW(&HSTRING::from(path.as_path()), None, MOVEFILE_DELAY_UNTIL_REBOOT) };
    }
    log("Removed");
    Ok(())
}
