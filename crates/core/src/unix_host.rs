use crate::model::{AccelChoice, Arch};
use anyhow::{Result, ensure};
pub use emupilot_machine::host::{Accel, Qemu, audio};
use std::os::unix::process::CommandExt;
pub struct Host;
impl Host {
    /// Logical processors of this computer.
    pub fn cpus(&self) -> u32 {
        std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
    }

    /// Largest guest that still leaves the system room to work.
    pub fn max_guest_memory_mib(&self) -> u64 {
        // SAFETY: these only answer questions.
        let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
        let memory_mib = (pages.max(0) as u64).saturating_mul(size.max(0) as u64) >> 20;
        memory_mib.saturating_sub(4096).max(memory_mib / 2)
    }

    pub fn resolve_accel(&self, choice: AccelChoice, _arch: Arch, _qemu: &Qemu) -> Result<Accel> {
        ensure!(choice != AccelChoice::Hardware, "This host preview requires software emulation");
        Ok(Accel::Tcg)
    }
}
pub fn configure(cmd: &mut std::process::Command) -> Result<()> {
    #[cfg(target_os = "android")]
    emupilot_machine::host::packaged(cmd);
    cmd.process_group(0);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let parent = std::process::id();
    // The session owner keeps the spawning thread alive while the guest runs.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
    Ok(())
}
