//! Virtual machines with compressed disks, see [`crate::packed`].
//!
//! A machine always writes to an ordinary overlay, which is as fast as any other disk. When it is powered off,
//! what it wrote moves into the compressed disk. That gives way to anything else the user wants to do.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::image::{
    Images, backing_name, compressed_base, delete_file, is_only_dependent, is_used_by_machines, is_used_by_others,
    stands_alone,
};
use crate::model::{Disk, VmConfig, file_stem_for, is_own_file};
use crate::packed::{self, server};
use crate::plan;
use crate::resources::{lock_file, reserve_offline, resource_dir};
use crate::vm::{Event, Power, Vm};

/// Overlays below this size wait until there is more. A new one has about 200 KiB.
const WORTHWHILE: u64 = 4 << 20;

fn wait_for_disk_store(slot: File, cancelled: impl Fn() -> bool) -> Result<Option<File>> {
    while !cancelled() {
        match slot.try_lock() {
            Ok(()) => return Ok(Some(slot)),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(25)),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    Ok(None)
}

/// Report the logical length of private write layers, never the compressed base.
pub fn overlay_bytes(folder: &Path, config: &VmConfig) -> u64 {
    config
        .disks
        .iter()
        .filter(|disk| disk.own_compressed().is_some() && is_own_file(&disk.file))
        .filter_map(|disk| std::fs::symlink_metadata(folder.join(&disk.file)).ok())
        .filter(|meta| meta.is_file())
        .fold(0u64, |total, meta| total.saturating_add(meta.len()))
}

/// Warn at the first threshold and then only when the overlay doubles.
pub fn growth_notice(bytes: u64, threshold: &mut u64, snapshots: bool) -> Option<String> {
    if bytes < *threshold {
        return None;
    }
    *threshold = bytes.saturating_mul(2);
    let action = if snapshots {
        "Snapshots keep these layers in use. Review snapshots before shutting down."
    } else {
        "Choose Shut down to let EmuPilot compress eligible changes after the guest stops."
    };
    Some(format!("Uncompressed disk changes now occupy {} MiB of overlay files. {action}", bytes >> 20))
}

/// A name for the compressed disk below `file` that is free in `folder`.
pub(crate) fn packed_name(folder: &Path, file: &str) -> String {
    let stem = Path::new(file).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    free(folder, &stem, packed::EXTENSION)
}

fn free(folder: &Path, stem: &str, extension: &str) -> String {
    let stem = file_stem_for(stem);
    let numbered = (2..).map(|n| format!("{stem}-{n}.{extension}"));
    let mut names = std::iter::once(format!("{stem}.{extension}")).chain(numbered);
    names.find(|n| !folder.join(n).exists()).unwrap()
}

impl Vm {
    fn disk_work_slot(&self) -> Result<File> {
        lock_file(&resource_dir(&self.env.run_dir)?, "disk-store")
    }

    /// Manual operations already hold the VM lock. They must never wait for the host slot.
    fn try_disk_work(&self) -> Result<File> {
        let slot = self.disk_work_slot()?;
        match slot.try_lock() {
            Ok(()) => Ok(slot),
            Err(TryLockError::WouldBlock) => bail!("Another disk operation is in progress. Try again shortly."),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn compressible(&self, id: &str, what: &str) -> Result<(VmConfig, Disk)> {
        let config = self.status().config;
        if !self.power().is_editable() || !config.snapshots.is_empty() {
            bail!("The virtual machine must be powered off and have no snapshots to {what} a disk.");
        }
        if self.running_process().is_some() {
            bail!("The virtual machine is still running. Restart EmuPilot Workstation to reconnect.");
        }
        ensure!(VmConfig::load(&self.file)? == config, "The machine changed. Reopen the machine.");
        let config = self.corrected(&config).unwrap_or(config);
        let disk = config.disks.iter().find(|d| d.id == id).cloned().context("The disk no longer exists.")?;
        if plan::image_format(&disk) == "qcow2" && is_used_by_machines(self.folder(), &disk.file, &self.file) {
            bail!("Another virtual machine in the folder uses '{}' as well.", disk.file);
        }
        Ok((config, disk))
    }

    /// The configuration as the disks say it should be, if that is different. Compressing and decompressing
    /// replace a file before the configuration, and may be interrupted in between.
    fn corrected(&self, config: &VmConfig) -> Option<VmConfig> {
        if self.power() != Power::Off || !config.snapshots.is_empty() {
            return None;
        }
        let mut corrected = config.clone();
        let ordinary = |d: &&mut Disk| is_own_file(&d.file) && plan::image_format(d) == "qcow2";
        for disk in corrected.disks.iter_mut().filter(ordinary) {
            let file = self.folder().join(&disk.file);
            let backing = backing_name(&file).filter(|b| server::is_address(b));
            let packed = backing.as_ref().and_then(|b| server::resolve(self.folder(), b));
            let adopts = |path: &PathBuf| {
                path.parent() == Some(self.folder()) && is_only_dependent(self.folder(), &disk.file, path)
            };
            if disk.compressed.is_none() {
                let path = packed.filter(adopts);
                disk.compressed = path.and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()));
            } else if stands_alone(&file) && disk.own_compressed().is_some() {
                disk.compressed = None;
            }
        }
        (corrected != *config).then_some(corrected)
    }

    /// Saves the configuration as [`Vm::corrected`], for whoever holds the operation lock.
    pub(crate) fn correct(&self) -> Result<()> {
        self.corrected(&self.status().config).map_or(Ok(()), |config| self.save_config(&config))
    }

    /// Rewrites a disk without the space its deleted data occupied.
    pub fn compact_disk(&self, disk: &str) -> Result<()> {
        self.compact_disk_with_savings(disk).map(drop)
    }

    /// Returns the bytes used on the host before and after compaction.
    pub fn compact_disk_with_savings(&self, id: &str) -> Result<(u64, u64)> {
        self.compact_disk_cancellable(id, &Arc::default())
    }

    /// Returns host space used before and after compaction, with cancellation before publishing the replacement.
    pub fn compact_disk_cancellable(&self, id: &str, cancelled: &Arc<AtomicBool>) -> Result<(u64, u64)> {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled.");
        let _operation = self.begin("Compacting disk")?;
        ensure!(self.power().is_editable(), "The virtual machine must be powered off to compact a disk.");
        let _budget = self.try_disk_work()?;
        let _reservation = reserve_offline(&self.env.run_dir, self.id)?;
        let (config, disk) = self.compressible(id, "compact")?;
        ensure!(config.saved_state.is_none(), "The virtual machine must be powered off to compact a disk.");
        let offline = || -> Result<()> {
            ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled.");
            let current = VmConfig::load(&self.file)?;
            ensure!(
                current.id == config.id && current.saved_state.is_none() && current.snapshots.is_empty(),
                "The virtual machine must be powered off and have no snapshots to compact a disk."
            );
            ensure!(self.running_process().is_none(), "The virtual machine must be powered off to compact a disk.");
            ensure!(
                current.disks.iter().any(|d| d.id == id && d.file == disk.file),
                "The disk changed during compaction."
            );
            Ok(())
        };
        offline()?;
        let in_use = |file: &str| {
            config.disks.iter().any(|d| d.id != disk.id && d.file.eq_ignore_ascii_case(file))
                || is_used_by_others(self.folder(), file, &self.file)
        };
        Images::compact_file(self.folder(), &disk.file)?;
        ensure!(!in_use(&disk.file), "Another disk depends on '{}'.", disk.file);

        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let format = plan::image_format(&disk);
        let before = images.compact_info(&disk.file, format)?;
        let progress = |p| self.report_progress(p);
        if let Some(packed) = disk.own_compressed() {
            let base = Images::compact_file(self.folder(), packed)?;
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                use windows::Win32::Foundation::HANDLE;
                use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
                let file = std::fs::File::open(self.folder().join(packed))?;
                let mut info = BY_HANDLE_FILE_INFORMATION::default();
                // The handle stays valid until `file` is dropped.
                unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)? };
                ensure!(info.nNumberOfLinks == 1, "'{packed}' has other links.");
            }
            ensure!(
                !config
                    .disks
                    .iter()
                    .any(|d| d.id != disk.id && d.own_compressed().is_some_and(|n| n.eq_ignore_ascii_case(packed)))
                    && !is_used_by_machines(self.folder(), packed, &self.file),
                "Another disk uses '{packed}'."
            );
            images.fold(&disk.file, packed, cancelled, &progress)?;
            images.tidy(packed, true, cancelled, &progress)?;
            let used = images.info_as(&disk.file, Some(format))?.actual_size;
            let packed_size = std::fs::metadata(self.folder().join(packed))?.len();
            return Ok((before.actual_size.saturating_add(base.len()), used.saturating_add(packed_size)));
        }
        ensure!(
            disk.compressed.is_none() && before.backing_filename.is_none(),
            "The disk of a linked clone cannot be compacted."
        );
        let after = images.compact_standalone(&disk.file, format, &before, &progress, offline, cancelled)?;
        Ok((before.actual_size, after))
    }

    fn replace_disk(&self, mut config: VmConfig, new: Disk) -> Result<()> {
        config.disks.iter_mut().filter(|d| d.id == new.id).for_each(|d| *d = new.clone());
        self.save_config(&config)
    }

    /// Compresses a disk of any format, which then stays compressed while the machine is used. The original is
    /// only deleted once the result is complete, and stays if it is outside of the machine's folder.
    pub fn compress_disk(&self, id: &str) -> Result<()> {
        let _operation = self.begin("Compressing disk")?;
        ensure!(self.power().is_editable(), "The virtual machine must be powered off to compress a disk.");
        let _budget = self.try_disk_work()?;
        let _reservation = reserve_offline(&self.env.run_dir, self.id)?;
        let (config, disk) = self.compressible(id, "compress")?;
        ensure!(disk.own_compressed().is_none(), "The disk is already compressed.");
        // Otherwise the new compressed disk would look like a copy of one that an interruption left behind.
        self.correct()?;
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let format = plan::image_format(&disk);
        if images.info_as(&disk.file, Some(format))?.backing_filename.is_some() {
            bail!("The disk of a linked clone cannot be compressed.");
        }
        let packed = packed_name(self.folder(), &disk.file);
        let inside = is_own_file(&disk.file);
        if !inside && !Path::new(&disk.file).is_absolute() {
            bail!("'{}' is not in the folder of the virtual machine.", disk.file);
        }
        let file = if inside && format == "qcow2" {
            disk.file.clone()
        } else {
            let stem = Path::new(&disk.file).file_stem().unwrap_or_default().to_string_lossy();
            free(self.folder(), &stem, "qcow2")
        };
        images.compress(&disk.file, Some(format), &file, &packed, &|p| self.report_progress(p))?;
        self.replace_disk(config, Disk { file: file.clone(), compressed: Some(packed), ..disk.clone() })?;
        if inside && file != disk.file && !is_used_by_others(self.folder(), &disk.file, &self.file) {
            let _ = std::fs::remove_file(self.folder().join(&disk.file));
        }
        Ok(())
    }

    /// Turns a compressed disk into an ordinary one again.
    pub fn decompress_disk(&self, id: &str) -> Result<()> {
        let _operation = self.begin("Decompressing disk")?;
        ensure!(self.power().is_editable(), "The virtual machine must be powered off to decompress a disk.");
        let _budget = self.try_disk_work()?;
        let _reservation = reserve_offline(&self.env.run_dir, self.id)?;
        let (config, disk) = self.compressible(id, "decompress")?;
        let packed = disk.own_compressed().context("The disk is not compressed.")?.to_owned();
        ensure!(is_own_file(&disk.file), "'{}' is not in the folder of the virtual machine.", disk.file);
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let temporary = format!("{}.new", disk.file);
        let target = self.folder().join(&temporary);
        // QEMU would follow a link.
        let _ = std::fs::remove_file(&target);
        let result = images
            .convert(&disk.file, &temporary, "qcow2", "", &|p| self.report_progress(p))
            // The compressed disk is deleted afterwards, and QEMU leaves it to the system when to write.
            .and_then(|()| Ok(std::fs::File::options().write(true).open(&target)?.sync_all()?))
            .and_then(|()| Ok(std::fs::rename(&target, self.folder().join(&disk.file))?));
        if let Err(e) = result {
            let _ = std::fs::remove_file(target);
            return Err(e);
        }
        self.replace_disk(config, Disk { compressed: None, ..disk })?;
        let _ = delete_file(&self.folder().join(packed));
        Ok(())
    }

    /// Moves what the guest wrote into its compressed disks. Does nothing while the machine is in use or has
    /// snapshots, and ends early when somebody wants to use it.
    pub fn store_changes(&self) -> Result<()> {
        let pending = |config: &VmConfig| -> Vec<(String, String)> {
            if self.power() != Power::Off
                || config.saved_state.is_some()
                || !config.snapshots.is_empty()
                || self.running_process().is_some()
            {
                return Vec::new();
            }
            let size = |file: &str| std::fs::metadata(self.folder().join(file)).map_or(0, |m| m.len());
            let own = config.disks.iter().filter_map(|d| Some((d.file.clone(), d.own_compressed()?.to_owned())));
            // Another machine could be running from the same file.
            let shared = |file: &str| is_used_by_machines(self.folder(), file, &self.file);
            own.filter(|(file, _)| is_own_file(file) && size(file) >= WORTHWHILE && !shared(file)).collect()
        };
        let config = self.status().config;
        if pending(&config).is_empty() && self.corrected(&config).is_none() {
            return Ok(());
        }
        // Wait without owning the VM's operation lock. Other Workstation processes share this slot.
        let Some(_budget) = wait_for_disk_store(self.disk_work_slot()?, || self.power() != Power::Off)? else {
            return Ok(());
        };
        let status = self.status();
        if status.power != Power::Off
            || status.activity.is_some_and(|activity| !activity.gives_way)
            || self.running_process().is_some()
        {
            return Ok(());
        }
        let _operation = self.begin_as("Compressing changes", true)?;
        if self.interrupted.load(Ordering::SeqCst) || self.power() != Power::Off || self.running_process().is_some() {
            return Ok(());
        }
        let _reservation = reserve_offline(&self.env.run_dir, self.id)?;
        if VmConfig::load(&self.file)? != self.status().config {
            return Ok(());
        }
        self.correct()?;
        // Something may have changed while this waited for its turn.
        let disks = pending(&self.status().config);
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let count = disks.len();
        let result = disks.iter().enumerate().try_for_each(|(n, (file, packed))| {
            let progress = |p: f32| self.report_progress((n as f32 * 100.0 + p) / count as f32);
            images.fold(file, packed, &self.interrupted, &progress)?;
            images.tidy(packed, false, &self.interrupted, &progress)
        });
        if self.interrupted.load(Ordering::SeqCst) { Ok(()) } else { result }
    }

    /// The same in the background, for when nobody waits for it.
    pub(crate) fn store_changes_quietly(&self) {
        if let Err(e) = self.store_changes() {
            (self.env.sink)(Event::Problem {
                vm: self.id,
                title: format!("The changes to '{}' could not be compressed", self.name()),
                detail: format!("{e:#}\n\nNothing is lost. They stay in an ordinary file until the next attempt."),
            });
        }
    }

    /// Every compressed disk in the machine's folder that belongs to it, or that one of its `files` depends on.
    pub(crate) fn compressed_files(&self, config: &VmConfig, files: &[String]) -> Vec<String> {
        let snapshots = config.snapshots.items.iter().flat_map(|s| &s.config.disks);
        let named = config.disks.iter().chain(snapshots).filter_map(|d| d.own_compressed().map(str::to_owned));
        let below = files.iter().filter_map(|f| compressed_base(self.folder(), f).flatten());
        let below = below.filter(|p| p.parent() == Some(self.folder()));
        named.chain(below.filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))).collect()
    }

    /// Bytes that the compressed disk below an overlay takes, unless it belongs to another machine.
    pub(crate) fn compressed_size(&self, backing: Option<&str>) -> u64 {
        let own = |path: &PathBuf| path.parent() == Some(self.folder());
        let path = backing.and_then(|b| server::resolve(self.folder(), b)).filter(own);
        path.and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len())
    }
}

#[test]
fn disk_warning_waits_for_growth_and_respects_snapshots() {
    let mut threshold = 1 << 30;
    assert!(growth_notice(threshold - 1, &mut threshold, false).is_none());
    assert!(growth_notice(1 << 30, &mut threshold, false).unwrap().contains("Shut down"));
    assert!(growth_notice(1 << 30, &mut threshold, false).is_none());
    assert!(growth_notice(2 << 30, &mut threshold, true).unwrap().contains("Snapshots"));
}

#[test]
fn the_disk_store_budget_is_shared_and_recovers_when_released() {
    use std::fs;
    use std::sync::mpsc;

    let dir = std::env::temp_dir().join(format!("ep-disk-store-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let slot = || lock_file(&dir, "disk-store").unwrap();
    let first = wait_for_disk_store(slot(), || false).unwrap().unwrap();
    let (ready, waiting) = mpsc::channel();
    std::thread::scope(|scope| {
        let next = scope.spawn(|| {
            let probe = slot();
            let blocked = probe.try_lock().is_err_and(|e| matches!(e, TryLockError::WouldBlock));
            drop(probe);
            ready.send(blocked).unwrap();
            assert!(wait_for_disk_store(slot(), || true).unwrap().is_none());
            wait_for_disk_store(slot(), || false).unwrap().unwrap()
        });
        let shared = waiting.recv_timeout(Duration::from_secs(2)).unwrap_or(false);
        drop(first);
        drop(next.join().unwrap());
        assert!(shared);
    });
    drop(wait_for_disk_store(slot(), || false).unwrap().unwrap());
    fs::remove_dir_all(dir).unwrap();
}
