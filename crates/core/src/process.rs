//! A QEMU process we started, or found again after the app restarted.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;
use std::time::Duration;

use windows::Win32::Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::Debug::{FlushInstructionCache, ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE, TerminateProcess, WaitForSingleObject,
};

pub struct Process {
    handle: OwnedHandle,
    pub pid: u32,
}

impl Process {
    pub fn from_child(child: Child) -> Self {
        let pid = child.id();
        Self { handle: child.into(), pid }
    }

    /// `created` tells the original process apart from an unrelated one that got the same id.
    pub fn reopen(pid: u32, created: u64) -> Option<Self> {
        let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
        let handle = unsafe { OpenProcess(access, false, pid) }.ok()?;
        let process = Self { handle: unsafe { OwnedHandle::from_raw_handle(handle.0) }, pid };
        (process.created() == created && process.is_alive()).then_some(process)
    }

    /// Accounting must not require permission to terminate the guest. If Windows
    /// denies even a query, keep the reservation until identity can be verified.
    pub(crate) fn still_running(pid: u32, created: u64) -> io::Result<bool> {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        let (handle, can_wait) = match unsafe { OpenProcess(access, false, pid) } {
            Ok(handle) => (handle, true),
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(false),
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                // A query alone can still prove that Windows reused the PID.
                (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }?, false)
            }
            Err(e) => return Err(e.into()),
        };
        let process = Self { handle: unsafe { OwnedHandle::from_raw_handle(handle.0) }, pid };
        process.matches_running_guest(created, can_wait)
    }

    fn matches_running_guest(&self, created: u64, can_wait: bool) -> io::Result<bool> {
        use windows::Win32::Foundation::{STILL_ACTIVE, WAIT_TIMEOUT};
        // Exit code 259 is also STILL_ACTIVE. Only interpret the exit timestamp
        // after the process handle is signaled, as it is undefined while live.
        let status = can_wait.then(|| unsafe { WaitForSingleObject(self.raw(), 0) });
        let [mut started, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(self.raw(), &mut started, &mut exited, &mut kernel, &mut user) }?;
        let stamp = (u64::from(started.dwHighDateTime) << 32) | u64::from(started.dwLowDateTime);
        if stamp != created {
            return Ok(false);
        }
        if status.is_none() {
            let mut code = 0;
            unsafe { GetExitCodeProcess(self.raw(), &mut code) }?;
            if code != STILL_ACTIVE.0 as u32 {
                return Ok(false);
            }
        }
        match status {
            Some(WAIT_TIMEOUT) => Ok(true),
            Some(WAIT_OBJECT_0) if exited.dwHighDateTime != 0 || exited.dwLowDateTime != 0 => Ok(false),
            _ => Err(io::Error::other("Cannot verify the VM process exit.")),
        }
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    pub fn created(&self) -> u64 {
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        match unsafe { GetProcessTimes(self.raw(), &mut created, &mut exited, &mut kernel, &mut user) } {
            Ok(()) => (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64,
            Err(_) => 0,
        }
    }

    pub fn is_alive(&self) -> bool {
        !self.wait(Duration::ZERO)
    }

    /// True once the process has exited.
    pub fn wait(&self, timeout: Duration) -> bool {
        let millis = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        unsafe { WaitForSingleObject(self.raw(), millis) == WAIT_OBJECT_0 }
    }

    pub fn exit_code(&self) -> u32 {
        let mut code = 0;
        let _ = unsafe { GetExitCodeProcess(self.raw(), &mut code) };
        code
    }

    pub fn kill(&self) {
        let _ = unsafe { TerminateProcess(self.raw(), 1) };
        self.wait(Duration::from_secs(5));
    }
}

/// The memory of another process.
pub struct Memory(OwnedHandle);

impl Memory {
    pub fn of(pid: u32) -> io::Result<Self> {
        let access = PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_VM_OPERATION | PROCESS_QUERY_LIMITED_INFORMATION;
        let handle = unsafe { OpenProcess(access, false, pid) }?;
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    pub fn read(&self, address: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        let to = buffer.as_mut_ptr().cast();
        // SAFETY: the buffer is as long as stated.
        unsafe { ReadProcessMemory(self.raw(), address as *const _, to, buffer.len(), Some(&mut done)) }?;
        if done == buffer.len() { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
    }

    pub fn write(&self, address: u64, bytes: &[u8]) -> io::Result<()> {
        // SAFETY: the source is as long as stated.
        unsafe { WriteProcessMemory(self.raw(), address as *const _, bytes.as_ptr().cast(), bytes.len(), None) }?;
        self.code_changed(address, bytes.len())
    }

    /// Makes processors forget what they had already fetched from there.
    pub fn code_changed(&self, address: u64, length: usize) -> io::Result<()> {
        Ok(unsafe { FlushInstructionCache(self.raw(), Some(address as *const _), length) }?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounting_checks_identity_without_requesting_termination() {
        let pid = std::process::id();
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.unwrap();
        let this = Process { handle: unsafe { OwnedHandle::from_raw_handle(handle.0) }, pid };
        let created = this.created();
        assert_ne!(created, 0);
        assert!(this.matches_running_guest(created, false).is_err());
        assert!(!this.matches_running_guest(created + 1, false).unwrap());
        assert!(Process::still_running(pid, created).unwrap());
        assert!(!Process::still_running(pid, created + 1).unwrap());
    }

    #[test]
    fn exit_code_259_does_not_keep_a_reservation_alive() {
        let child = std::process::Command::new("cmd.exe").args(["/d", "/c", "exit 259"]).spawn().unwrap();
        let process = Process::from_child(child);
        assert!(process.wait(Duration::from_secs(10)));
        assert_eq!(process.exit_code(), 259);
        let created = process.created();
        assert_ne!(created, 0);
        assert!(process.matches_running_guest(created, false).is_err());
        assert!(!Process::still_running(process.pid, created).unwrap());
    }

    #[test]
    fn query_only_handle_can_confirm_an_unambiguous_exit() {
        let child = std::process::Command::new("cmd.exe").args(["/d", "/c", "exit 7"]).spawn().unwrap();
        let process = Process::from_child(child);
        assert!(process.wait(Duration::from_secs(10)));
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process.pid) }.unwrap();
        let query = Process { handle: unsafe { OwnedHandle::from_raw_handle(handle.0) }, pid: process.pid };
        assert!(!query.matches_running_guest(process.created(), false).unwrap());
    }

    #[test]
    fn reaches_the_memory_of_a_process() {
        let memory = Memory::of(std::process::id()).unwrap();
        let mut place = vec![1u8, 2, 3, 4];
        let address = place.as_mut_ptr() as u64;
        memory.write(address + 1, &[9, 8]).unwrap();
        let mut seen = [0; 4];
        memory.read(address, &mut seen).unwrap();
        assert_eq!(seen, [1, 9, 8, 4]);
        assert!(memory.read(16, &mut seen).is_err());
    }
}
