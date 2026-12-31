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
        let total = (pages.max(0) as u64).saturating_mul(size.max(0) as u64) >> 20;
        #[cfg(target_os = "linux")]
        let total = total.min(cgroup_memory().0);
        total
    }

    pub(crate) fn available_memory(&self) -> Option<crate::resources::MemorySample> {
        Some(crate::resources::MemorySample { physical: self.available_mib()?, commit: None })
    }

    fn available_mib(&self) -> Option<u64> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let info = std::fs::read_to_string("/proc/meminfo").ok()?;
            let free = info.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
            let free = free.split_whitespace().next()?.parse::<u64>().ok()? >> 10;
            #[cfg(target_os = "linux")]
            let free = free.min(cgroup_memory().1);
            Some(free)
        }
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("/usr/bin/vm_stat").output().ok()?;
            let stats = std::str::from_utf8(&output.stdout).ok()?;
            let pages = |name| -> Option<u64> {
                stats.lines().find_map(|line| line.strip_prefix(name))?.trim().trim_end_matches('.').parse().ok()
            };
            let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            Some((pages("Pages free:")? + pages("Pages inactive:")?).checked_mul(size.try_into().ok()?)? >> 20)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
        None
    }

    /// Largest guest that still leaves the system room to work.
    pub fn max_guest_memory_mib(&self) -> u64 {
        let memory_mib = self.memory_mib();
        // Android ends whoever takes too much, and that is the app with everything in it.
        if cfg!(target_os = "android") { memory_mib / 2 } else { crate::resources::desktop_budget(memory_mib) }
    }

    /// Memory for a new machine with this guest, in MiB.
    pub fn suits(&self, guest: &Guest) -> u64 {
        let most = self.max_guest_memory_mib();
        // On a phone, other apps want to stay as well.
        let usual = if cfg!(target_os = "android") { most / 2 } else { most };
        let cores = guest.cores.min(self.cpus().max(1));
        guest.memory_mib.min(usual.max(guest.min_memory_mib)).min(crate::resources::recommended_limit(most, cores))
    }

    pub fn resolve_config_accel(&self, config: &crate::model::VmConfig, qemu: &Qemu) -> Result<Accel> {
        let (choice, required) = saved_choice(config);
        let accel = self.resolve_accel(choice, config.arch, qemu)?;
        if let Some(engine) = required {
            ensure!(engine_name(accel) == engine, "Saved memory requires {engine}. Resume on the original host.");
        }
        Ok(accel)
    }

    pub fn resolve_accel(&self, choice: AccelChoice, arch: Arch, qemu: &Qemu) -> Result<Accel> {
        select_engine(choice, arch, || hardware(arch, qemu))
    }
}

fn saved_choice(config: &crate::model::VmConfig) -> (AccelChoice, Option<&str>) {
    if let Some(state) = &config.saved_state {
        if let Some(engine) = state.accelerator.as_deref() {
            let choice = if engine == "tcg" { AccelChoice::Emulated } else { AccelChoice::Hardware };
            return (choice, Some(engine));
        }
        if config.accel == AccelChoice::Auto {
            return (AccelChoice::Emulated, None);
        }
    }
    if config.accel == AccelChoice::Auto
        && config.snapshots.items.iter().any(|s| s.memory.is_some() && s.accelerator.is_none())
    {
        return (AccelChoice::Emulated, None);
    }
    (config.accel, None)
}

fn select_engine(choice: AccelChoice, arch: Arch, probe: impl FnOnce() -> Result<Accel>) -> Result<Accel> {
    match choice {
        AccelChoice::Emulated => Ok(Accel::Tcg),
        AccelChoice::Auto if arch != Arch::HOST => Ok(Accel::Tcg),
        AccelChoice::Auto => Ok(probe().unwrap_or(Accel::Tcg)),
        AccelChoice::Hardware => {
            ensure!(arch == Arch::HOST, "Hardware virtualization requires a matching guest architecture.");
            probe()
        }
    }
}

fn engine_name(accel: Accel) -> &'static str {
    match accel {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Accel::Kvm => "kvm",
        #[cfg(target_os = "macos")]
        Accel::Hvf => "hvf",
        Accel::Whpx => "whpx",
        Accel::Tcg => "tcg",
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hardware(arch: Arch, qemu: &Qemu) -> Result<Accel> {
    #[cfg(target_os = "linux")]
    let accel = {
        use anyhow::Context;
        std::fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").context(
            "KVM is not accessible. Check virtualization and /dev/kvm permissions or select software emulation.",
        )?;
        Accel::Kvm
    };
    #[cfg(target_os = "macos")]
    let accel = {
        let support = Command::new("/usr/sbin/sysctl").args(["-n", "kern.hv_support"]).output()?;
        ensure!(
            support.status.success() && support.stdout.trim_ascii() == b"1",
            "Hypervisor.framework is unavailable."
        );
        Accel::Hvf
    };
    let list = Command::new(qemu.system_binary(arch)).args(["-accel", "help"]).output()?;
    let name = engine_name(accel);
    ensure!(
        list.status.success() && String::from_utf8_lossy(&list.stdout).lines().any(|line| line.trim() == name),
        "This QEMU build does not support {name}."
    );
    Ok(accel)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn hardware(_: Arch, _: &Qemu) -> Result<Accel> {
    anyhow::bail!("Hardware virtualization is unavailable on this host.")
}

#[cfg(target_os = "linux")]
fn cgroup_memory() -> (u64, u64) {
    let groups = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    cgroup_limits(std::path::Path::new("/sys/fs/cgroup"), &groups)
}

// A systemd scope can be unlimited while its slice is capped. Each ancestor
// has its own usage (including siblings), so compare remaining space as well.
#[cfg(any(test, target_os = "linux"))]
fn cgroup_limits(root: &std::path::Path, groups: &str) -> (u64, u64) {
    let relative = groups.lines().find_map(|line| line.strip_prefix("0::/")).unwrap_or("");
    let mut dir = root.to_owned();
    if relative.split('/').all(|part| part != "..") {
        for part in relative.split('/') {
            dir.push(part);
        }
    }
    let (mut total, mut available) = (u64::MAX, u64::MAX);
    loop {
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok()?.trim().parse::<u64>().ok();
        if let Some(limit) = read("memory.max") {
            total = total.min(limit >> 20);
            if let Some(current) = read("memory.current") {
                available = available.min(limit.saturating_sub(current) >> 20);
            }
        }
        if dir == root || !dir.pop() {
            return (total, available);
        }
    }
}

#[test]
fn cgroup_limits_include_the_current_scope_and_its_ancestors() {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().simple().to_string());
    let slice = root.join("user.slice");
    let scope = slice.join("app.scope");
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(root.join("memory.max"), "max").unwrap();
    std::fs::write(slice.join("memory.max"), "8589934592").unwrap();
    std::fs::write(slice.join("memory.current"), "7516192768").unwrap();
    std::fs::write(scope.join("memory.max"), "4294967296").unwrap();
    std::fs::write(scope.join("memory.current"), "1073741824").unwrap();
    assert_eq!(cgroup_limits(&root, "0::/user.slice/app.scope\n"), (4096, 1024));
    std::fs::remove_dir_all(root).unwrap();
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
                if let Err(mpsc::SendError(Ok(mut child))) = answer.send(command.spawn()) {
                    let _ = child.kill();
                    let _ = child.wait();
                }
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
    // SAFETY: only adjust the forked child, before QEMU creates vCPU threads.
    unsafe {
        cmd.pre_exec(|| {
            if libc::nice(10) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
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
        assert_eq!(select_engine(AccelChoice::Auto, other, || panic!()).unwrap(), Accel::Tcg);
        assert_eq!(select_engine(AccelChoice::Auto, Arch::HOST, || anyhow::bail!("unavailable")).unwrap(), Accel::Tcg);
        #[cfg(target_os = "macos")]
        assert_eq!(select_engine(AccelChoice::Auto, Arch::HOST, || Ok(Accel::Hvf)).unwrap(), Accel::Hvf);
        #[cfg(target_os = "linux")]
        assert_eq!(select_engine(AccelChoice::Auto, Arch::HOST, || Ok(Accel::Kvm)).unwrap(), Accel::Kvm);
        let mut config = crate::model::fixtures::sample();
        assert_eq!(saved_choice(&config), (AccelChoice::Auto, None));
        config.saved_state = Some(serde_json::from_str(r#"{"file":"old.vmss"}"#).unwrap());
        assert_eq!(saved_choice(&config), (AccelChoice::Emulated, None));
        config.saved_state.as_mut().unwrap().accelerator = Some("tcg".into());
        assert_eq!(Host.resolve_config_accel(&config, &qemu).unwrap(), Accel::Tcg);
        config.saved_state.as_mut().unwrap().accelerator = Some("hvf".into());
        assert_eq!(saved_choice(&config), (AccelChoice::Hardware, Some("hvf")));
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
        // SAFETY: read the priorities of this process and its still-live child.
        let (parent_priority, child_priority) = unsafe {
            (libc::getpriority(libc::PRIO_PROCESS, 0), libc::getpriority(libc::PRIO_PROCESS, child.id() as _))
        };
        assert_eq!(child_priority, (parent_priority + 10).min(19));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(spawn(Command::new("/no/such/program")).is_err());
    }
}
