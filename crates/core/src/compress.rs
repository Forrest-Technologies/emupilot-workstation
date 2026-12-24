//! Virtual machines with compressed disks, see [`crate::packed`].
//!
//! A machine always writes to an ordinary overlay, which is as fast as any other disk. When it is powered off,
//! what it wrote moves into the compressed disk. That gives way to anything else the user wants to do.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};

use crate::image::{
    Images, backing_name, compressed_base, delete_file, is_only_dependent, is_used_by_machines, is_used_by_others,
    stands_alone,
};
use crate::model::{Disk, VmConfig, file_stem_for, is_own_file};
use crate::packed::{self, server};
use crate::plan;
use crate::vm::{Event, Power, Vm};

/// Overlays below this size wait until there is more. A new one has about 200 KiB.
const WORTHWHILE: u64 = 4 << 20;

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
    fn compressible(&self, id: &str, what: &str) -> Result<(VmConfig, Disk)> {
        let config = self.status().config;
        if !self.power().is_editable() || !config.snapshots.is_empty() {
            bail!("The virtual machine must be powered off and have no snapshots to {what} a disk.");
        }
        if self.running_process().is_some() {
            bail!("The virtual machine is still running. Restart EmuPilot Workstation to reconnect.");
        }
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

    /// Compresses what is not compressed yet, and drops what earlier contents left behind.
    pub(crate) fn compact_compressed(&self, id: &str) -> Result<bool> {
        let (_, disk) = self.compressible(id, "compact")?;
        let Some(packed) = disk.own_compressed() else { return Ok(false) };
        ensure!(is_own_file(&disk.file), "'{}' is not in the folder of the virtual machine.", disk.file);
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        images.fold(&disk.file, packed, &Arc::default(), &|p| self.report_progress(p))?;
        images.tidy(packed, true, &AtomicBool::new(false), &|p| self.report_progress(p))?;
        Ok(true)
    }

    fn replace_disk(&self, mut config: VmConfig, new: Disk) -> Result<()> {
        config.disks.iter_mut().filter(|d| d.id == new.id).for_each(|d| *d = new.clone());
        self.save_config(&config)
    }

    /// Compresses a disk of any format, which then stays compressed while the machine is used. The original is
    /// only deleted once the result is complete, and stays if it is outside of the machine's folder.
    pub fn compress_disk(&self, id: &str) -> Result<()> {
        let _operation = self.begin("Compressing disk")?;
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
            if self.power() != Power::Off || !config.snapshots.is_empty() || self.running_process().is_some() {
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
        let _operation = self.begin_as("Compressing changes", true)?;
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
