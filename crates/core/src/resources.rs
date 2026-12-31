//! Admission is shared by every Env (including MCP and desktop launches). Guest
//! RAM is a commitment even when QEMU has not touched those pages yet.
use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use anyhow::{Context, Result, ensure};
use uuid::Uuid;

use crate::host::{Accel, Host};
use crate::model::VmConfig;
use crate::plan;
use crate::process::Process;

#[derive(Clone, Copy, Default, Debug)]
struct Usage {
    cpus: u64,
    mib: u64,
}

impl Usage {
    fn guest(c: &VmConfig, accel: Accel, packed: usize) -> Self {
        let cpus = u64::from(c.cpu.total());
        let cache = if accel == Accel::Tcg { plan::translation_cache_mib(c.memory_mib) } else { 0 };
        // Allow for QEMU, the display, CPU threads, devices and decompressed disk caches.
        let devices = c.disks.len() + c.drives.len() + c.nics.len() + c.serial_ports.len();
        let overhead = 128 + cache + cpus * 8 + devices as u64 * 4 + packed as u64 * 64;
        Self { cpus, mib: c.memory_mib.saturating_add(overhead) }
    }

    fn add(&mut self, other: Self) {
        self.cpus = self.cpus.saturating_add(other.cpus);
        self.mib = self.mib.saturating_add(other.mib);
    }
}

/// Initial recommendations include the default disk, optical drive, network,
/// optional packed base and a software translation cache. Explicit edits are
/// validated at launch and are never silently reduced to this recommendation.
pub(crate) fn recommended_limit(budget: u64, cores: u32) -> u64 {
    let overhead = 128 + u64::from(cores) * 8 + 3 * 4 + 64 + plan::translation_cache_mib(budget);
    budget.saturating_sub(overhead) / 64 * 64
}

struct Capacity {
    limit: Usage,
    available: Option<u64>,
}

impl Capacity {
    fn probe(host: &Host) -> Self {
        // Leave a logical processor for the host and share each remaining one
        // between at most two virtual processors. Never overcommit physical RAM.
        let cpus = u64::from(host.cpus().saturating_sub(1).max(1)) * 2;
        let mib = host.max_guest_memory_mib();
        Self { limit: Usage { cpus, mib }, available: host.available_mib() }
    }

    fn check(&self, used: Usage, request: Usage) -> Result<()> {
        let cpus = self.limit.cpus.saturating_sub(used.cpus);
        ensure!(
            request.cpus > 0 && request.cpus <= cpus,
            "This VM needs {} virtual processors. Only {cpus} remain across running and starting machines. Stop another VM or reduce the processor count.",
            request.cpus
        );
        let mut mib = self.limit.mib.saturating_sub(used.mib);
        if let Some(free) = self.available {
            // QEMU can defer touching any of its RAM until well after startup.
            // Without per-guest residency data, charge all outstanding promises
            // against the free-memory sample, even across independent launchers.
            let reserve = (self.limit.mib / 8).min(512);
            mib = mib.min(free.saturating_sub(reserve).saturating_sub(used.mib));
        }
        ensure!(
            request.mib <= mib,
            "This VM needs {} MiB including emulation and device overhead. Only {mib} MiB remain after reserving host memory. Close applications or stop another VM.",
            request.mib
        );
        Ok(())
    }
}

// Match Blood's private_lan_root on Unix. Android has its own app sandbox.
fn resource_dir(_run_dir: &Path) -> Result<PathBuf> {
    #[cfg(all(unix, not(target_os = "android")))]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        // SAFETY: geteuid takes no arguments and does not change process state.
        let uid = unsafe { libc::geteuid() };
        let dir = PathBuf::from(format!("/tmp/ep-blood-{uid}"));
        if let Err(error) = fs::DirBuilder::new().mode(0o700).create(&dir)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.uid() == uid && meta.mode() & 0o777 == 0o700,
            "The host resource directory is not private."
        );
        Ok(dir)
    }
    #[cfg(any(windows, target_os = "android"))]
    {
        #[cfg(windows)]
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Missing local app data folder")?)
            .join("EmuPilot/resources");
        #[cfg(target_os = "android")]
        let dir = _run_dir.join("resources");
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }
}

fn lock_file(dir: &Path, name: &str) -> Result<File> {
    let mut options = File::options();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    Ok(options.open(dir.join(format!(".{name}.lock")))?)
}

struct Slot {
    _lock: File,
    path: PathBuf,
}

// Windows QEMU can outlive Workstation. An unlocked slot is still charged if
// its PID and creation time both identify the original, still-running guest.
fn surviving_guest(path: &Path) -> Result<Option<(u32, u64)>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut raw = String::new();
    File::open(path)?.take(128).read_to_string(&mut raw)?;
    let fields: Vec<_> = raw.split(' ').collect();
    if fields.len() != 5 {
        return Ok(None);
    }
    let (pid, created) = (fields[3].parse()?, fields[4].parse()?);
    Ok(Process::reopen(pid, created).map(|_| (pid, created)))
}

fn write_slot(path: &Path, id: Uuid, usage: Usage, identity: Option<(u32, u64)>) -> Result<()> {
    let mut record = format!("{} {} {}", usage.cpus, usage.mib, id.simple());
    if let Some((pid, created)) = identity {
        record.push_str(&format!(" {pid} {created}"));
    }
    crate::model::write_atomic(path, record.as_bytes())
}

// Both engines lock a stable sidecar while replacing "vcpus MiB uuid" atomically.
fn claim(
    dir: &Path,
    id: Uuid,
    usage: Usage,
    capacity: Option<&Capacity>,
    reconnect: Option<(u32, u64)>,
) -> Result<Slot> {
    let gate = lock_file(dir, "admission")?;
    gate.lock()?;
    let mut free = None;
    let mut used = Usage::default();
    let key = id.simple().to_string();
    for i in 0..64 {
        let name = format!("guest-{i}");
        let path = dir.join(&name);
        if !path.try_exists()? && free.is_some() {
            continue;
        }
        let slot = lock_file(dir, &name)?;
        match slot.try_lock() {
            Ok(()) => {
                let survivor = if cfg!(windows) || cfg!(test) { surviving_guest(&path)? } else { None };
                if survivor.is_none() {
                    if free.is_none() {
                        free = Some(Slot { _lock: slot, path });
                    }
                    continue;
                }
                if survivor == reconnect {
                    return Ok(Slot { _lock: slot, path });
                }
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file() && meta.len() <= 128, "Invalid guest reservation.");
        let mut raw = String::new();
        File::open(&path)?.take(129).read_to_string(&mut raw)?;
        let mut fields = raw.split(' ');
        let cpus = fields.next().context("Missing processor reservation")?.parse()?;
        let mib = fields.next().context("Missing memory reservation")?.parse()?;
        let other = fields.next().context("Missing machine identity")?;
        ensure!(other != key, "The virtual machine is already running or starting.");
        used.add(Usage { cpus, mib });
    }
    let slot = free.context("The host is already running 64 virtual machines.")?;
    if let Some(capacity) = capacity {
        capacity.check(used, usage)?;
    }
    let persisted = if cfg!(windows) || cfg!(test) { reconnect } else { None };
    write_slot(&slot.path, id, usage, persisted)?;
    Ok(slot)
}

struct Entry {
    slot: Slot,
    detached: Option<Arc<()>>,
    usage: Usage,
    process: Option<(u32, u64)>,
}

#[derive(Default)]
struct Pool(Mutex<HashMap<Uuid, Entry>>);

static HOST: LazyLock<Pool> = LazyLock::new(Pool::default);

/// A start counts before any helper or QEMU process is created. Dropping a
/// failed start rolls it back. A committed entry follows QEMU across detach.
pub(crate) struct Reservation<'a> {
    pool: &'a Pool,
    id: Uuid,
    committed: bool,
}

impl Pool {
    fn reserve(&self, dir: &Path, id: Uuid, usage: Usage, capacity: Capacity) -> Result<Reservation<'_>> {
        let mut entries = self.0.lock().unwrap();
        entries.retain(|_, entry| entry.process.is_none_or(|(pid, created)| Process::reopen(pid, created).is_some()));
        ensure!(!entries.contains_key(&id), "The virtual machine is already running or starting.");
        let slot = claim(dir, id, usage, Some(&capacity), None)?;
        entries.insert(id, Entry { slot, detached: None, usage, process: None });
        Ok(Reservation { pool: self, id, committed: false })
    }
}

impl Reservation<'static> {
    pub(crate) fn start(host: &Host, run_dir: &Path, c: &VmConfig, accel: Accel, packed: usize) -> Result<Self> {
        for arg in &c.options.extra_args {
            let flag = arg.split('=').next().unwrap_or_default().trim_start_matches('-');
            ensure!(
                !arg.starts_with('-')
                    || !matches!(
                        flag,
                        "m" | "smp"
                            | "accel"
                            | "M"
                            | "machine"
                            | "numa"
                            | "mem-path"
                            | "mem-prealloc"
                            | "readconfig"
                            | "daemonize"
                    ),
                "Custom QEMU option -{flag} conflicts with managed VM resources. Remove it before starting."
            );
            ensure!(
                !arg.contains("memory-backend-"),
                "Custom QEMU memory backends conflict with managed VM resources."
            );
        }
        HOST.reserve(&resource_dir(run_dir)?, c.id, Usage::guest(c, accel, packed), Capacity::probe(host))
    }

    /// Reconnected guests are already consuming resources. Account for them
    /// even when they would no longer pass admission on a newly busy host.
    pub(crate) fn reconnect(run_dir: &Path, c: &VmConfig, accel: Accel, process: &Process) -> Result<()> {
        let mut entries = HOST.0.lock().unwrap();
        let identity = Some((process.pid, process.created()));
        if entries.get(&c.id).is_some_and(|e| e.process == identity) {
            return Ok(());
        }
        let packed = c.disks.iter().filter(|d| d.compressed.is_some()).count();
        let usage = Usage::guest(c, accel, packed);
        let slot = claim(&resource_dir(run_dir)?, c.id, usage, None, identity)?;
        entries.insert(c.id, Entry { slot, detached: None, usage, process: identity });
        Ok(())
    }

    // The old watcher owns only the child while detached. A new watcher takes
    // over after a successful reattach, even if the old Vm has been dropped.
    pub(crate) fn detached(id: Uuid, process: &Process) -> Weak<()> {
        let mut entries = HOST.0.lock().unwrap();
        if let Some(entry) = entries.get_mut(&id)
            && entry.process == Some((process.pid, process.created()))
        {
            return Arc::downgrade(entry.detached.insert(Arc::new(())));
        }
        Weak::new()
    }

    pub(crate) fn attached(id: Uuid, process: &Process) {
        let mut entries = HOST.0.lock().unwrap();
        if let Some(entry) = entries.get_mut(&id)
            && entry.process == Some((process.pid, process.created()))
        {
            entry.detached = None;
        }
    }

    pub(crate) fn exited(id: Uuid, process: &Process) {
        if process.is_alive() {
            return;
        }
        let mut entries = HOST.0.lock().unwrap();
        if entries.get(&id).is_some_and(|e| e.process == Some((process.pid, process.created()))) {
            entries.remove(&id);
        }
    }
}

impl Reservation<'_> {
    pub(crate) fn commit(mut self, process: &Process) -> Result<()> {
        let mut entries = self.pool.0.lock().unwrap();
        let entry = entries.get_mut(&self.id).unwrap();
        let identity = Some((process.pid, process.created()));
        if cfg!(windows) {
            ensure!(process.created() != 0, "Could not identify the new QEMU process.");
            write_slot(&entry.slot.path, self.id, entry.usage, identity)?;
        }
        entry.process = identity;
        self.committed = true;
        Ok(())
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.pool.0.lock().unwrap().remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixtures::sample;
    use std::sync::Barrier;

    fn capacity() -> Capacity {
        Capacity { limit: Usage { cpus: 6, mib: 4096 }, available: None }
    }

    #[test]
    fn overhead_and_topology_are_checked_without_changing_guest_hardware() {
        let mut c = sample();
        c.memory_mib = 1024;
        c.cpu.sockets = 2;
        c.cpu.cores = 2;
        let original = c.clone();
        let emulated = Usage::guest(&c, Accel::Tcg, 1);
        assert_eq!(emulated.cpus, 4);
        assert_eq!(emulated.mib, Usage::guest(&c, Accel::Whpx, 0).mib + 128 + 64);
        assert_eq!(original, c);
        assert_eq!(plan::translation_cache_mib(4), 64);
        assert_eq!(plan::translation_cache_mib(u64::MAX), if cfg!(target_os = "android") { 128 } else { 512 });
        c.memory_mib = u64::MAX;
        c.cpu.cores = u32::MAX;
        assert_eq!(c.cpu.total(), u32::MAX);
        assert!(c.problems().iter().any(|s| s.contains("topology")));
        assert_eq!(Usage::guest(&c, Accel::Tcg, 0).mib, u64::MAX);
    }

    #[test]
    fn desktop_default_fits_a_four_gib_guest_budget_with_overhead() {
        let mut config = sample();
        config.cpu.cores = 4;
        config.cpu.sockets = 1;
        config.memory_mib = recommended_limit(4096, 4);
        assert_eq!(config.memory_mib, 3328);
        capacity().check(Usage::default(), Usage::guest(&config, Accel::Tcg, 1)).unwrap();
    }

    #[test]
    fn shares_processors_but_rejects_memory_pressure_and_overflow() {
        let guest = Usage { cpus: 4, mib: 1384 };
        let check = |cpus, mib| capacity().check(Usage { cpus, mib }, guest);
        assert!(check(2, 2712).is_ok());
        assert!(check(3, 0).is_err());
        assert!(check(0, 2713).is_err());
        assert!(check(0, u64::MAX).is_err());
        let host = Capacity { available: Some(2000), ..capacity() };
        assert!(host.check(Usage { cpus: 0, mib: 104 }, guest).is_ok());
        assert!(host.check(Usage { cpus: 0, mib: 105 }, guest).is_err());
    }

    #[test]
    fn concurrent_starts_cannot_spend_the_same_budget_and_failure_releases_it() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let pool = Pool::default();
        let barrier = Barrier::new(8);
        let guest = Usage { cpus: 2, mib: 2048 };
        std::thread::scope(|scope| {
            let attempts: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let reservation = pool.reserve(&dir, Uuid::new_v4(), guest, capacity());
                        barrier.wait();
                        reservation.is_ok()
                    })
                })
                .collect();
            let accepted = attempts.into_iter().map(|t| t.join().unwrap()).filter(|ok| *ok).count();
            assert_eq!(accepted, 2);
        });
        let id = Uuid::new_v4();
        let reservation = pool.reserve(&dir, id, guest, capacity()).unwrap();
        assert!(pool.reserve(&dir, id, guest, capacity()).is_err());
        let other = Pool::default();
        assert!(other.reserve(&dir, id, guest, capacity()).is_err());
        assert!(other.reserve(&dir, Uuid::new_v4(), capacity().limit, capacity()).is_err());
        drop(reservation);
        assert!(pool.reserve(&dir, id, guest, capacity()).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn separate_launchers_share_available_memory_even_after_spawn() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let host = Capacity { limit: Usage { cpus: 16, mib: 28 * 1024 }, available: Some(6 * 1024) };
        let guest = Usage { cpus: 2, mib: 4096 };
        let slot = claim(&dir, Uuid::new_v4(), guest, Some(&host), None).unwrap();
        assert!(claim(&dir, Uuid::new_v4(), guest, Some(&host), None).is_err());
        drop(slot);
        assert!(claim(&dir, Uuid::new_v4(), guest, Some(&host), None).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn surviving_process_stays_charged_until_reattach_or_exit() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let process = Process::from_child(std::process::Command::new("sleep").arg("30").spawn().unwrap());
        let identity = Some((process.pid, process.created()));
        let guest = capacity().limit;
        let slot = claim(&dir, id, guest, None, identity).unwrap();
        drop(slot);
        assert!(claim(&dir, Uuid::new_v4(), guest, Some(&capacity()), None).is_err());
        let slot = claim(&dir, id, guest, None, identity).unwrap();
        assert_eq!(slot.path, dir.join("guest-0"));
        drop(slot);
        process.kill();
        assert!(claim(&dir, id, guest, Some(&capacity()), None).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn another_launcher_cannot_spend_a_held_slot_after_atomic_replacement() {
        const DIRECTORY: &str = "EMUPILOT_TEST_RESOURCE_DIR";
        let pool = Pool::default();
        if let Some(dir) = std::env::var_os(DIRECTORY) {
            let result = pool.reserve(Path::new(&dir), Uuid::new_v4(), capacity().limit, capacity());
            assert!(matches!(result, Err(e) if e.to_string().contains("processors")));
            return;
        }
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let lease = pool.reserve(&dir, id, capacity().limit, capacity()).unwrap();
        let path = dir.join("guest-0");
        crate::model::write_atomic(&path, &fs::read(&path).unwrap()).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env(DIRECTORY, &dir)
            .args(["--exact", "resources::tests::another_launcher_cannot_spend_a_held_slot_after_atomic_replacement"])
            .status()
            .unwrap();
        assert!(status.success());
        drop(lease);
        assert!(pool.reserve(&dir, id, capacity().limit, capacity()).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn exited_child_releases_capacity_even_if_the_frontend_detached() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let pool = Pool::default();
        let id = Uuid::new_v4();
        let guest = capacity().limit;
        let process = Process::from_child(std::process::Command::new("sleep").arg("30").spawn().unwrap());
        pool.reserve(&dir, id, guest, capacity()).unwrap().commit(&process).unwrap();
        let refused = pool.reserve(&dir, Uuid::new_v4(), guest, capacity()).is_err();
        process.kill();
        assert!(refused);
        assert!(pool.reserve(&dir, id, guest, capacity()).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }
}
