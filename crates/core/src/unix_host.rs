use crate::model::{AccelChoice, Arch};
use anyhow::{Result, ensure};
pub use emupilot_machine::host::{Accel, Qemu, audio};
use std::os::unix::process::CommandExt;
pub struct Host;
impl Host {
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
