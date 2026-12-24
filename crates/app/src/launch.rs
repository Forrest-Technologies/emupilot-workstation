//! Starts the app on behalf of an agent.
//!
//! Programs that start agents often end them with everything that descends from them, by a job or by walking the
//! tree of processes. Virtual machines must survive that, so the app becomes a child of the desktop instead, as if
//! the user had started it.

use std::io;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::*;

/// Starts the app without a window.
pub fn in_background() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let command = format!("\"{}\" --background", exe.display());
    if as_child_of_the_desktop(&command).is_ok() {
        return Ok(());
    }
    // Without a desktop shell. A job may not let go of its processes, which makes this fail as well.
    let start = |flags: PROCESS_CREATION_FLAGS| {
        let mut command = Command::new(&exe);
        command.arg("--background").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command.creation_flags((flags | CREATE_DEFAULT_ERROR_MODE).0).spawn().map(drop)
    };
    start(CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS).or_else(|_| start(DETACHED_PROCESS))
}

fn as_child_of_the_desktop(command: &str) -> Result<()> {
    unsafe {
        let mut shell = 0;
        GetWindowThreadProcessId(GetShellWindow(), Some(&mut shell));
        let parent = OpenProcess(PROCESS_CREATE_PROCESS, false, shell)?;
        let result = with_parent(command, parent);
        let _ = CloseHandle(parent);
        result
    }
}

fn with_parent(command: &str, parent: HANDLE) -> Result<()> {
    let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
    unsafe {
        let mut size = 0;
        // Only says how much room the list needs.
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut room = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let result = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            Some((&raw const parent).cast()),
            size_of::<HANDLE>(),
            None,
            None,
        )
        .and_then(|()| {
            let info = STARTUPINFOEXW {
                StartupInfo: STARTUPINFOW { cb: size_of::<STARTUPINFOEXW>() as u32, ..Default::default() },
                lpAttributeList: list,
            };
            let mut started = PROCESS_INFORMATION::default();
            CreateProcessW(
                None,
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_DEFAULT_ERROR_MODE,
                None,
                None,
                &info.StartupInfo,
                &mut started,
            )?;
            let _ = CloseHandle(started.hProcess);
            let _ = CloseHandle(started.hThread);
            Ok(())
        });
        DeleteProcThreadAttributeList(list);
        result
    }
}
