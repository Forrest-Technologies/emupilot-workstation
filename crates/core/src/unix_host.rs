use crate::catalog::Guest;
use crate::model::{AccelChoice, Arch};
use anyhow::{Result, ensure};
pub use emupilot_machine::host::{Accel, Qemu, audio};
use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, Command},
    sync::{LazyLock, Mutex, mpsc},
    thread,
};
pub struct Host;
impl Host {
    /// Logical processors of this computer.
    pub fn cpus(&self) -> u32 {
        std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
    }

    pub fn memory_mib(&self) -> u64 {
        // SAFETY: these only answer questions.
        let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
        (pages.max(0) as u64).saturating_mul(size.max(0) as u64) >> 20
    }

    /// Largest guest that still leaves the system room to work.
    pub fn max_guest_memory_mib(&self) -> u64 {
        let memory_mib = self.memory_mib();
        // Android ends whoever takes too much, and that is the app with everything in it.
        let rest = if cfg!(target_os = "android") { 0 } else { memory_mib.saturating_sub(4096) };
        rest.max(memory_mib / 2)
    }

    /// Memory for a new machine with this guest, in MiB.
    pub fn suits(&self, guest: &Guest) -> u64 {
        let most = self.max_guest_memory_mib();
        // On a phone, other apps want to stay as well.
        let usual = if cfg!(target_os = "android") { most / 2 } else { most };
        guest.memory_mib.min(usual.max(guest.min_memory_mib)).min(most)
    }

    pub fn resolve_accel(&self, choice: AccelChoice, arch: Arch, _qemu: &Qemu) -> Result<Accel> {
        // Existing Auto machines can have saved CPU state made with TCG. Only change
        // the CPU model when the owner explicitly switches a powered-off machine.
        if choice != AccelChoice::Hardware {
            return Ok(Accel::Tcg);
        }
        ensure!(arch == Arch::HOST, "Hardware virtualization requires a matching guest architecture.");
        #[cfg(target_os = "linux")]
        {
            use anyhow::Context;
            std::fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").context(
                "KVM is not accessible. Check virtualization and /dev/kvm permissions or select software emulation.",
            )?;
            Ok(Accel::Kvm)
        }
        #[cfg(target_os = "macos")]
        {
            Ok(Accel::Hvf)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        anyhow::bail!("Hardware virtualization is unavailable on this host.")
    }
}

type Wanted = (Command, mpsc::Sender<io::Result<Child>>);

/// Starts QEMU so that it ends together with this program, whatever happens to that.
///
/// Linux does so as soon as the thread ends that started it, which may be one that only serves a single request. So all
/// of them are started by one that never ends.
pub fn spawn(mut command: Command) -> io::Result<Child> {
    static STARTER: LazyLock<Mutex<mpsc::Sender<Wanted>>> = LazyLock::new(|| {
        let (sender, wanted) = mpsc::channel::<Wanted>();
        thread::spawn(move || {
            for (mut command, answer) in wanted {
                let _ = answer.send(command.spawn());
            }
        });
        Mutex::new(sender)
    });
    prepare(&mut command);
    let (answer, started) = mpsc::channel();
    let gone = |_| io::Error::other("Nobody is there to start it");
    STARTER.lock().unwrap_or_else(|e| e.into_inner()).send((command, answer)).map_err(|_| gone(mpsc::RecvError))?;
    started.recv().map_err(gone)?
}

fn prepare(cmd: &mut Command) {
    #[cfg(target_os = "android")]
    emupilot_machine::host::packaged(cmd);
    cmd.process_group(0);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let parent = std::process::id();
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn saved_machines_keep_their_cpu_and_foreign_guests_require_emulation() {
        let qemu = Qemu { dir: Default::default(), version: (11, 0, 0) };
        let other = if Arch::HOST == Arch::Aarch64 { Arch::X86_64 } else { Arch::Aarch64 };
        assert_eq!(Host.resolve_accel(AccelChoice::Auto, Arch::HOST, &qemu).unwrap(), Accel::Tcg);
        assert_eq!(Host.resolve_accel(AccelChoice::Emulated, other, &qemu).unwrap(), Accel::Tcg);
        assert!(Host.resolve_accel(AccelChoice::Hardware, other, &qemu).is_err());
    }

    #[test]
    fn a_program_outlives_the_thread_that_asked_for_it() {
        let mut command = Command::new("sleep");
        command.arg("60");
        let mut child = thread::spawn(move || spawn(command).unwrap()).join().unwrap();
        thread::sleep(Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_none(), "it ended with the thread");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(spawn(Command::new("/no/such/program")).is_err());
    }
}
