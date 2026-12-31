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
        let devices = c.disks.len() + c.drives.len() + c.nics.len() + c.serial_ports.len();
        let pixels = u64::from(c.display.width) * u64::from(c.display.height);
        let overhead = overhead_mib(cpus, devices as u64, packed as u64, pixels, cache);
        Self { cpus, mib: c.memory_mib.saturating_add(overhead) }
    }

    fn add(&mut self, other: Self) {
        self.cpus = self.cpus.saturating_add(other.cpus);
        self.mib = self.mib.saturating_add(other.mib);
    }
}

// QEMU and helpers, 64 MiB video RAM, four 32-bit display buffers, and
// each packed disk's 64 MiB block cache plus a 32 MiB NBD transfer.
fn overhead_mib(cpus: u64, devices: u64, packed: u64, pixels: u64, cache: u64) -> u64 {
    let buffers = pixels.div_ceil(65536).max(16);
    (128 + 64 + buffers + cache)
        .saturating_add(cpus.saturating_mul(8))
        .saturating_add(devices.saturating_mul(4))
        .saturating_add(packed.saturating_mul(96))
}

/// Find the largest 64 MiB step that fits with the default devices, packed
/// base and the translation cache for that guest, not for the entire budget.
pub(crate) fn recommended_limit(budget: u64, cores: u32) -> u64 {
    let fixed = overhead_mib(u64::from(cores), 3, 1, 1280 * 800, 0);
    let remaining = budget.saturating_sub(fixed);
    let mut ram = remaining / 64 * 64;
    while ram > 0 && ram > remaining.saturating_sub(plan::translation_cache_mib(ram)) {
        ram -= 64;
    }
    ram
}

// Reserve at least one logical CPU for foreground work before allowing
// three vCPUs per two remaining processors. Keep small hosts usable.
fn processor_budget(logical: u32) -> u64 {
    let shared = u64::from(logical.saturating_sub(logical.div_ceil(8)).max(1));
    (shared * 3).div_ceil(2)
}

pub(crate) fn desktop_budget(total: u64) -> u64 {
    total.saturating_sub(4096.max(total / 8)).max(total / 2)
}

pub(crate) struct MemorySample {
    pub physical: u64,
    pub commit: Option<u64>,
}

impl MemorySample {
    fn headroom(&self, total: u64) -> u64 {
        self.physical.min(self.commit.unwrap_or(u64::MAX)).saturating_sub(total / 8)
    }
}

struct Capacity {
    limit: Usage,
    headroom: u64,
}

impl Capacity {
    fn probe(host: &Host) -> Result<Self> {
        let limit = Usage { cpus: processor_budget(host.cpus()), mib: host.max_guest_memory_mib() };
        let sample = host.available_memory().context("Cannot verify available host memory. Try again shortly.")?;
        Ok(Self { limit, headroom: sample.headroom(host.memory_mib()) })
    }

    fn check(&self, used: Usage, request: Usage) -> Result<()> {
        let cpus = self.limit.cpus.saturating_sub(used.cpus);
        ensure!(
            request.cpus > 0 && request.cpus <= cpus,
            "This VM needs {} virtual processors. Only {cpus} remain across running and starting machines. Stop another VM or reduce the processor count.",
            request.cpus
        );
        // No per-guest residency or commit evidence is shared by launchers.
        // Keep charging every outstanding promise against both live limits.
        let mib = self.limit.mib.min(self.headroom).saturating_sub(used.mib);
        ensure!(
            request.mib <= mib,
            "This VM needs {} MiB including emulation and device overhead. Only {mib} MiB remain after reserving host memory. Close applications or stop another VM.",
            request.mib
        );
        Ok(())
    }
}

// Match Blood's private_lan_root on Unix. Android has its own app sandbox.
pub(crate) fn resource_dir(_run_dir: &Path) -> Result<PathBuf> {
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
        let dir = crate::local_app_data().context("Missing local app data folder")?.join("EmuPilot/resources");
        #[cfg(target_os = "android")]
        let dir = _run_dir.join("resources");
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }
}

pub(crate) fn lock_file(dir: &Path, name: &str) -> Result<File> {
    let mut options = File::options();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    Ok(options.open(dir.join(format!(".{name}.lock")))?)
}

pub(crate) struct Slot {
    _lock: File,
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for Slot {
    fn drop(&mut self) {
        // A concurrent fork can hold another reference until exec. Release
        // the reservation now instead of relying on the last close.
        let _ = self._lock.unlock();
    }
}

impl Slot {
    fn release_exited(self) {
        // A scan must never observe a missing record with a still-held lock.
        // If cleanup fails, the next scan can verify the persisted identity.
        if (cfg!(windows) || cfg!(test))
            && let Some(dir) = self.path.parent()
            && let Ok(gate) = lock_file(dir, "admission")
            && gate.lock().is_ok()
        {
            let _ = fs::remove_file(&self.path);
            drop(self);
        }
    }
}

fn still_running(pid: u32, created: u64) -> std::io::Result<bool> {
    #[cfg(windows)]
    return Process::still_running(pid, created);
    #[cfg(unix)]
    Ok(Process::reopen(pid, created).is_some())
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
    claim_with_probe(dir, id, usage, capacity, reconnect, still_running)
}

fn claim_with_probe(
    dir: &Path,
    id: Uuid,
    usage: Usage,
    capacity: Option<&Capacity>,
    reconnect: Option<(u32, u64)>,
    probe: fn(u32, u64) -> std::io::Result<bool>,
) -> Result<Slot> {
    let gate = lock_file(dir, "admission")?;
    gate.lock()?;
    let mut free = None;
    let mut used = Usage::default();
    let key = id.simple().to_string();
    for i in 0..64 {
        let name = format!("guest-{i}");
        let path = dir.join(&name);
        let exists = path.try_exists()?;
        if !exists && free.is_some() {
            continue;
        }
        let slot = lock_file(dir, &name)?;
        // Even temporary probes must release their locks on early returns.
        let acquired = match slot.try_lock() {
            Ok(()) => Some(Slot { _lock: slot, path: path.clone() }),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Error(error)) => return Err(error.into()),
        };
        if acquired.is_some() && (!exists || !(cfg!(windows) || cfg!(test))) {
            if free.is_none() {
                free = acquired;
            }
            continue;
        }
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file() && meta.len() <= 128, "Invalid guest reservation.");
        let mut raw = String::new();
        File::open(&path)?.take(129).read_to_string(&mut raw)?;
        let fields: Vec<_> = raw.split(' ').collect();
        ensure!(matches!(fields.len(), 3 | 5), "Invalid guest reservation.");
        let cpus = fields[0].parse()?;
        let mib = fields[1].parse()?;
        let other = fields[2];
        if let Some(slot) = acquired {
            // Windows guests can outlive Workstation. Query failures keep only
            // this VM's charge and never authorize reattaching to the process.
            let state = if fields.len() == 5 {
                let identity = (fields[3].parse()?, fields[4].parse()?);
                match probe(identity.0, identity.1) {
                    Ok(true) if other == key && reconnect == Some(identity) => return Ok(slot),
                    result => result,
                }
            } else {
                Ok(false)
            };
            if matches!(state, Ok(false)) {
                if fields.len() == 5 {
                    let _ = fs::remove_file(&path);
                }
                if free.is_none() {
                    free = Some(slot);
                }
                continue;
            }
        }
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

/// Holds a VM's launch reservation while its offline disks are being rewritten.
pub(crate) fn reserve_offline(run_dir: &Path, id: Uuid) -> Result<Slot> {
    HOST.reserve_offline(&resource_dir(run_dir)?, id)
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
    // A failed attach can leave a committed entry without an exit watcher.
    fn active_entries(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Entry>> {
        let mut entries = self.0.lock().unwrap();
        for (_, entry) in entries.extract_if(|_, entry| {
            entry.process.is_some_and(|(pid, created)| matches!(still_running(pid, created), Ok(false)))
        }) {
            entry.slot.release_exited();
        }
        entries
    }

    fn reserve_offline(&self, dir: &Path, id: Uuid) -> Result<Slot> {
        let entries = self.active_entries();
        ensure!(!entries.contains_key(&id), "The virtual machine is already running or starting.");
        claim(dir, id, Usage::default(), None, None)
    }

    fn reserve(&self, dir: &Path, id: Uuid, usage: Usage, capacity: Capacity) -> Result<Reservation<'_>> {
        let mut entries = self.active_entries();
        ensure!(!entries.contains_key(&id), "The virtual machine is already running or starting.");
        let slot = claim(dir, id, usage, Some(&capacity), None)?;
        entries.insert(id, Entry { slot, detached: None, usage, process: None });
        Ok(Reservation { pool: self, id, committed: false })
    }
}

fn validate_resources(args: &[String]) -> Result<()> {
    for arg in args {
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
                        | "overcommit"
                        | "mem-lock"
                        | "realtime"
                        | "object"
                        | "enable-kvm"
                        | "enable-hax"
                        | "mem-path"
                        | "mem-prealloc"
                        | "readconfig"
                        | "daemonize"
                ),
            "Custom QEMU option -{flag} conflicts with managed VM resources. Remove it before starting."
        );
        ensure!(
            !["memory-backend-", "mem-lock=", "mlock=", "tb-size=", "vgamem_mb=", "vram_size=", "ram_size="]
                .iter()
                .any(|key| arg.contains(key)),
            "Custom QEMU memory settings conflict with managed VM resources."
        );
    }
    Ok(())
}

impl Reservation<'static> {
    pub(crate) fn start(host: &Host, run_dir: &Path, c: &VmConfig, accel: Accel, packed: usize) -> Result<Self> {
        validate_resources(&c.options.extra_args)?;
        HOST.reserve(&resource_dir(run_dir)?, c.id, Usage::guest(c, accel, packed), Capacity::probe(host)?)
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
        HOST.exited(id, process);
    }
}

impl Pool {
    fn exited(&self, id: Uuid, process: &Process) {
        if process.is_alive() {
            return;
        }
        let mut entries = self.0.lock().unwrap();
        if entries.get(&id).is_some_and(|e| e.process == Some((process.pid, process.created())))
            && let Some(entry) = entries.remove(&id)
        {
            entry.slot.release_exited();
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
        Capacity { limit: Usage { cpus: 6, mib: 4096 }, headroom: u64::MAX }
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
        assert_eq!(emulated.mib, Usage::guest(&c, Accel::Whpx, 0).mib + 128 + 96);
        assert_eq!(original, c);
        c.display.width = 4096;
        c.display.height = 2160;
        assert_eq!(Usage::guest(&c, Accel::Tcg, 1).mib, emulated.mib + 119);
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
        assert_eq!(config.memory_mib, if cfg!(target_os = "android") { 3584 } else { 3328 });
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
        let host = Capacity { headroom: 1488, ..capacity() };
        assert!(host.check(Usage { cpus: 0, mib: 104 }, guest).is_ok());
        assert!(host.check(Usage { cpus: 0, mib: 105 }, guest).is_err());
    }

    #[test]
    fn aggregate_cpu_sharing_is_bounded_and_recovers_after_release() {
        assert_eq!([1, 2, 4, 8, 16].map(processor_budget), [2, 2, 5, 11, 21]);
        let host = Capacity { limit: Usage { cpus: processor_budget(8), mib: 8192 }, ..capacity() };
        let guest = Usage { cpus: 4, mib: 1024 };
        assert!(host.check(Usage { cpus: 7, mib: 1024 }, guest).is_ok());
        assert!(host.check(Usage { cpus: 8, mib: 1024 }, guest).is_err());
        assert!(host.check(Usage::default(), guest).is_ok());
    }

    #[test]
    fn physical_and_commit_pressure_each_block_admission_until_recovery() {
        let guest = Usage { cpus: 2, mib: 4096 };
        let check = |physical, commit| {
            let headroom = MemorySample { physical, commit }.headroom(32768);
            let host = Capacity { limit: Usage { cpus: 8, mib: desktop_budget(32768) }, headroom };
            host.check(guest, guest)
        };
        assert!(check(12287, Some(32768)).is_err());
        assert!(check(32768, Some(12287)).is_err());
        assert!(check(12288, Some(12288)).is_ok());
        assert!(check(12288, None).is_ok());
        assert!(check(4095, None).is_err());
        assert_eq!(desktop_budget(49152), 43008);
        assert_eq!(desktop_budget(2048), 1024);
        let small = MemorySample { physical: 768, commit: None };
        assert_eq!(small.headroom(2048), 512);
        let mut tiny = sample();
        tiny.cpu.cores = 1;
        tiny.memory_mib = 128;
        assert!(Usage::guest(&tiny, Accel::Tcg, 0).mib <= small.headroom(2048));
    }

    #[test]
    fn custom_options_cannot_override_admission_or_lock_memory() {
        for arg in [
            "-m",
            "--smp=16",
            "-overcommit",
            "--overcommit=mem-lock=on",
            "-realtime",
            "mlock=on",
            "-mem-lock",
            "-mem-prealloc",
            "-readconfig",
            "--machine",
            "-object",
            "memory-backend-ram,id=ram",
            "VGA.vgamem_mb=512",
            "-enable-kvm",
            "-accel",
            "-daemonize",
        ] {
            assert!(validate_resources(&[arg.into()]).is_err(), "{arg}");
        }
        assert!(validate_resources(&["-S".into(), "-device".into(), "usb-tablet".into()]).is_ok());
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
        let host = Capacity { limit: Usage { cpus: 16, mib: 28 * 1024 }, headroom: 6 * 1024 };
        let guest = Usage { cpus: 2, mib: 4096 };
        let slot = claim(&dir, Uuid::new_v4(), guest, Some(&host), None).unwrap();
        assert!(claim(&dir, Uuid::new_v4(), guest, Some(&host), None).is_err());
        drop(slot);
        assert!(claim(&dir, Uuid::new_v4(), guest, Some(&host), None).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inaccessible_owner_retains_only_its_charge_and_cannot_be_reclaimed() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let identity = Some((42, 100));
        let guest = Usage { cpus: 2, mib: 2048 };
        let path = dir.join("guest-0");
        write_slot(&path, id, guest, identity).unwrap();
        let denied = |_, _| Err(std::io::ErrorKind::PermissionDenied.into());
        let check = |id, usage| claim_with_probe(&dir, id, usage, Some(&capacity()), None, denied);
        assert!(check(id, guest).is_err());
        assert!(claim_with_probe(&dir, id, Usage::default(), None, None, denied).is_err());
        assert!(claim_with_probe(&dir, id, guest, None, identity, denied).is_err());
        assert!(check(Uuid::new_v4(), Usage { cpus: 5, mib: 64 }).is_err());
        assert!(check(Uuid::new_v4(), Usage { cpus: 1, mib: 2049 }).is_err());
        let other = check(Uuid::new_v4(), Usage { cpus: 4, mib: 2048 }).unwrap();
        assert_eq!(other.path, dir.join("guest-1"));
        drop(other);
        assert!(check(id, guest).is_err());
        // Once a later scan disproves the identity, even a failed request
        // clears the old record rather than leaving it for another PID reuse.
        let oversized = Usage { cpus: 7, mib: 4096 };
        assert!(claim_with_probe(&dir, id, oversized, Some(&capacity()), None, |_, _| Ok(false)).is_err());
        assert!(!path.exists());
        assert!(check(id, capacity().limit).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn offline_reservation_reclaims_an_unwatched_exit_after_failed_attach() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let pool = Pool::default();
        let launch = pool.reserve(&dir, id, capacity().limit, capacity()).unwrap();
        assert!(pool.reserve_offline(&dir, id).is_err());
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let process = Process::from_child(child);
        launch.commit(&process).unwrap();
        assert!(process.wait(std::time::Duration::from_secs(10)));
        // No exit callback or intervening launch.
        let offline = pool.reserve_offline(&dir, id).unwrap();
        assert!(!pool.0.lock().unwrap().contains_key(&id));
        assert_eq!(offline.path, dir.join("guest-0"));
        assert!(pool.reserve(&dir, id, capacity().limit, capacity()).is_err());
        drop(offline);
        assert!(pool.reserve(&dir, id, capacity().limit, capacity()).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn confirmed_exit_clears_the_record_before_the_slot_is_reused() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let pool = Pool::default();
        let launch = pool.reserve(&dir, id, capacity().limit, capacity()).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let process = Process::from_child(child);
        launch.commit(&process).unwrap();
        assert!(process.wait(std::time::Duration::from_secs(10)));
        let record = dir.join("guest-0");
        assert!(record.exists());
        pool.exited(id, &process);
        assert!(!record.exists());
        let next = pool.reserve(&dir, id, capacity().limit, capacity()).unwrap();
        pool.exited(id, &process);
        assert!(record.exists());
        drop(next);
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

    #[cfg(unix)]
    #[test]
    fn a_duplicate_descriptor_cannot_extend_an_abandoned_reservation() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let pool = Pool::default();
        let lease = pool.reserve(&dir, id, capacity().limit, capacity()).unwrap();
        // Model the descriptor held between fork and exec by an unrelated launcher.
        let duplicate = pool.0.lock().unwrap()[&id].slot._lock.try_clone().unwrap();
        drop(lease);
        let next = pool.reserve(&dir, id, capacity().limit, capacity()).unwrap();
        drop(duplicate);
        drop(next);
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
        let oversized = Usage { cpus: guest.cpus + 1, ..guest };
        assert!(pool.reserve(&dir, id, oversized, capacity()).is_err());
        assert!(!dir.join("guest-0").exists());
        assert!(pool.reserve(&dir, id, guest, capacity()).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }
}
