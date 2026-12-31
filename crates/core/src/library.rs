//! Creating, cloning and deleting virtual machines.

use std::path::{Path, PathBuf};

/// Scan without following directory symlinks. Skip unreadable entries.
pub fn find_configurations(folder: &Path, depth: u32, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            if depth > 0 {
                find_configurations(&path, depth - 1, found);
            }
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(CONFIG_EXTENSION)) {
            found.push(path);
        }
    }
}

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use crate::agents::{LOG, OLD_LOG};
use crate::catalog::{Guest, Usb};
use crate::compress::packed_name;
#[cfg(windows)]
use crate::hardware::CAPTURES;
#[cfg(unix)]
const CAPTURES: &str = "captures";
use crate::host::{Host, Qemu};
use crate::image::{Images, compressed_base, delete_file, is_bound_elsewhere};
use crate::model::{
    AccelChoice, CONFIG_EXTENSION, Cpu, Disk, DiskBus, Display, FORMAT, Firmware, Media, MediaDrive, Network, Nic,
    NicModel, Options, VmConfig, file_stem_for, random_mac, validate_name,
};
use crate::packed::{self, server::dismiss};
use crate::plan;
use crate::vm::{Power, Vm};

#[derive(Debug, Clone, PartialEq)]
pub enum NewDisk {
    None,
    Create {
        gib: u64,
        preallocate: bool,
    },
    /// Attached where it is, not copied.
    Existing(PathBuf),
    /// A copy of an image in any format, such as those that Linux distributions offer for clouds.
    Copy {
        from: PathBuf,
        /// Images made to be copied leave little space for anything else.
        min_gib: u64,
    },
}

/// Answers collected by the Create machine wizard.
#[derive(Debug, Clone)]
pub struct NewVm {
    pub name: String,
    pub folder: PathBuf,
    pub guest: &'static Guest,
    pub firmware: Firmware,
    pub cpu: Cpu,
    pub memory_mib: u64,
    pub disk: NewDisk,
    pub disk_bus: DiskBus,
    pub media: Media,
    pub network: Option<Network>,
    pub nic_model: NicModel,
    /// Raw disk image with unattended-setup files.
    pub setup_volume: Option<Vec<u8>>,
    /// Keep a new or copied disk compressed, see [`crate::compress`].
    pub compressed: bool,
}

impl NewVm {
    pub fn recommended(guest: &'static Guest, name: &str, folder: PathBuf, host_cpus: u32) -> Self {
        Self {
            name: name.to_owned(),
            folder,
            guest,
            firmware: guest.firmware,
            cpu: Cpu { sockets: 1, cores: guest.cores.min(host_cpus.max(1)) },
            memory_mib: guest.memory_mib,
            disk: NewDisk::Create { gib: guest.disk_gib, preallocate: false },
            disk_bus: guest.disk_bus,
            media: Media::None,
            network: Some(Network::Nat),
            nic_model: guest.nic,
            setup_volume: None,
            compressed: false,
        }
    }

    /// Use the current host's budget for a new draft. Imported and user-edited
    /// machines keep the processor and memory values supplied by their owner.
    pub fn for_host(guest: &'static Guest, name: &str, folder: PathBuf, host: &Host) -> Self {
        let mut vm = Self::recommended(guest, name, folder, host.cpus());
        vm.memory_mib = host.suits(guest);
        vm
    }

    pub fn config_path(&self) -> PathBuf {
        self.folder.join(format!("{}.{CONFIG_EXTENSION}", self.name))
    }

    pub fn create(&self, qemu: &Qemu) -> Result<PathBuf> {
        validate_name(&self.name)?;
        let path = self.config_path();
        if path.exists() {
            bail!("A virtual machine named '{}' already exists in this folder.", self.name);
        }
        let mut config = VmConfig {
            format: FORMAT,
            id: Uuid::new_v4(),
            name: self.name.clone(),
            description: String::new(),
            guest: self.guest.id.into(),
            arch: self.guest.arch,
            firmware: self.firmware,
            accel: AccelChoice::Auto,
            cpu: self.cpu.clone(),
            memory_mib: self.memory_mib,
            disks: Vec::new(),
            drives: vec![MediaDrive::disc("cd0", self.media.clone())],
            nics: Vec::new(),
            display: Display::default(),
            sound: true,
            usb: self.guest.usb != Usb::None,
            serial_ports: Vec::new(),
            options: Options::default(),
            saved_state: None,
            setup_volume: None,
            snapshots: Default::default(),
            unknown: Default::default(),
        };
        config.options.board.old_pc = self.guest.old_pc;
        if self.guest.old_pc {
            config.drives.push(MediaDrive::floppy("floppy0", Media::None));
        }
        if let Some(network) = &self.network {
            config.nics.push(Nic {
                id: "net0".into(),
                network: network.clone(),
                model: self.nic_model,
                mac: random_mac(),
                connect_at_power_on: true,
                forwards: Vec::new(),
            });
        }
        let stem = file_stem_for(&self.name);
        let disk_file = format!("{stem}.qcow2");
        let file = match &self.disk {
            NewDisk::None => None,
            NewDisk::Create { .. } | NewDisk::Copy { .. } => Some(disk_file.clone()),
            NewDisk::Existing(path) if path.is_file() => Some(relative_to(&self.folder, path)),
            NewDisk::Existing(path) => bail!("The virtual disk '{}' could not be found.", path.display()),
        };
        let new = matches!(self.disk, NewDisk::Create { .. } | NewDisk::Copy { .. });
        let compressed = (self.compressed && new).then(|| packed_name(&self.folder, &disk_file));
        config.disks.extend(file.map(|file| Disk {
            id: "disk0".into(),
            file,
            bus: self.disk_bus,
            independent: false,
            compressed: compressed.clone(),
        }));
        if self.setup_volume.is_some() {
            config.setup_volume = Some(format!("{stem}-setup.img"));
        }
        let problems = config.problems();
        if !problems.is_empty() {
            bail!("{}", problems.join("\n"));
        }

        let created_folder = !self.folder.exists();
        create_folder(&self.folder).with_context(|| format!("creating the folder {}", self.folder.display()))?;
        let mut written = Vec::new();
        let result = (|| {
            let images = Images { qemu, folder: &self.folder };
            if new {
                if self.folder.join(&disk_file).exists() {
                    bail!("'{disk_file}' already exists in this folder.");
                }
                written.push(disk_file.clone());
                written.extend(compressed.clone());
            }
            match &self.disk {
                NewDisk::Create { gib, .. } if let Some(packed) = &compressed => {
                    images.create_compressed(&disk_file, packed, gib << 30)?
                }
                NewDisk::Create { gib, preallocate } => images.create(&disk_file, gib << 30, *preallocate)?,
                NewDisk::Copy { from, min_gib } => {
                    let source = from.to_string_lossy();
                    let info = images.inspect(&source)?;
                    // Whoever made the image decides what this refers to.
                    if let Some(other) = info.backing_filename {
                        bail!("'{source}' only holds the differences to another image, '{other}'.");
                    }
                    match &compressed {
                        Some(packed) => images.compress(&source, None, &disk_file, packed, &|_| {})?,
                        None => images.import(&source, &disk_file, &|_| {})?,
                    }
                    if info.virtual_size < min_gib << 30 {
                        images.resize(&disk_file, min_gib << 30)?;
                    }
                }
                NewDisk::None | NewDisk::Existing(_) => {}
            }
            if let (Some(bytes), Some(name)) = (&self.setup_volume, &config.setup_volume) {
                written.push(name.clone());
                std::fs::write(self.folder.join(name), bytes)?;
            }
            config.save(&path)
        })();
        if let Err(e) = result {
            written.iter().for_each(|f| drop(std::fs::remove_file(self.folder.join(f))));
            if created_folder {
                let _ = std::fs::remove_dir(&self.folder);
            }
            return Err(e);
        }
        Ok(path)
    }
}

/// Creates the folder of a virtual machine, which other users of the computer have no access to.
fn create_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(folder)
}

/// `name`, or `name (2)` and so on, whichever does not exist in `parent` yet.
pub fn free_name(parent: &Path, name: &str) -> String {
    if !parent.join(name).exists() {
        return name.to_owned();
    }
    (2..).map(|n| format!("{name} ({n})")).find(|n| !parent.join(n).exists()).unwrap()
}

/// Files inside the VM folder are stored by name so the folder can be moved.
pub fn relative_to(folder: &Path, file: &Path) -> String {
    match file.parent() {
        Some(parent) if same_path(parent, folder) => {
            file.file_name().unwrap_or_default().to_string_lossy().into_owned()
        }
        _ => file.to_string_lossy().into_owned(),
    }
}

#[cfg(unix)]
pub fn same_path(a: &Path, b: &Path) -> bool {
    let absolute = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
    a == b || absolute(a) == absolute(b)
}

#[cfg(windows)]
pub fn same_path(a: &Path, b: &Path) -> bool {
    let canonical = |p: &Path| std::path::absolute(p).unwrap_or(p.to_owned()).to_string_lossy().to_lowercase();
    a == b || canonical(a).trim_end_matches('\\') == canonical(b).trim_end_matches('\\')
}

impl Vm {
    /// Copies this VM, or one of its snapshots, into a new folder below `parent`.
    ///
    /// A linked clone only stores differences, so it needs a snapshot that will not change. A full clone is
    /// independent and starts without snapshots.
    pub fn clone_to(&self, snapshot: Option<Uuid>, linked: bool, name: &str, parent: &Path) -> Result<PathBuf> {
        validate_name(name)?;
        let _operation = self.begin("Cloning")?;
        let source = self.status().config;
        if snapshot.is_none() && (linked || !matches!(self.power(), Power::Off)) {
            bail!("Choose a snapshot to clone, or power off the virtual machine first.");
        }
        let folder = std::path::absolute(parent.join(name))?;
        if folder.exists() {
            bail!("The folder '{}' already exists. Choose another name.", folder.display());
        }
        let snapshot = snapshot.map(|id| source.snapshots.get(id).cloned()).transpose()?;
        let mut config = snapshot.as_ref().map_or_else(|| source.clone(), |s| (*s.config).clone());
        config.id = Uuid::new_v4();
        config.name = name.to_owned();
        config.snapshots = Default::default();
        config.saved_state = None;
        config.setup_volume = None;
        config.nics.iter_mut().for_each(|n| n.mac = random_mac());

        let nvram = match &snapshot {
            Some(s) => s.nvram.clone(),
            None => Some(self.nvram_file()),
        };
        let path = folder.join(format!("{name}.{CONFIG_EXTENSION}"));
        let stem = file_stem_for(name);
        create_folder(&folder).with_context(|| format!("creating the folder {}", folder.display()))?;
        let result = (|| -> Result<()> {
            let qemu = self.env.qemu()?;
            let images = Images { qemu: &qemu, folder: &folder };
            let count = config.disks.len();
            for (index, disk) in config.disks.iter_mut().enumerate() {
                let frozen = snapshot.as_ref().and_then(|s| s.disks.get(&disk.id)).unwrap_or(&disk.file);
                let absolute = |file: &str| -> Result<String> {
                    Ok(std::path::absolute(self.folder().join(file))?.to_string_lossy().into_owned())
                };
                let file = if index == 0 { format!("{stem}.qcow2") } else { format!("{stem}-{}.qcow2", disk.id) };
                if linked && !disk.independent {
                    images.create_overlay(&file, &absolute(frozen)?)?;
                    // The clone reads from the same compressed disk.
                    let base = compressed_base(self.folder(), frozen).flatten();
                    disk.compressed = base.map(|p| absolute(&p.to_string_lossy())).transpose()?;
                } else {
                    let progress = |p: f32| self.report_progress((index as f32 * 100.0 + p) / count as f32);
                    // What the source depends on is found from its own folder.
                    let source = Images { qemu: &qemu, folder: self.folder() };
                    if disk.compressed.is_some() {
                        let packed = packed_name(&folder, &file);
                        source.compress_to(frozen, "qcow2", &images, &file, &packed, &progress)?;
                        disk.compressed = Some(packed);
                    } else {
                        source.convert(frozen, &folder.join(&file).to_string_lossy(), "qcow2", "", &progress)?;
                    }
                }
                disk.file = file;
            }
            if let Some(nvram) = nvram.filter(|f| self.folder().join(f).exists()) {
                std::fs::copy(self.folder().join(nvram), folder.join(format!("{stem}.nvram")))?;
            }
            for file in config.options.board.files().filter(|f| self.folder().join(f).is_file()) {
                std::fs::copy(self.folder().join(file), folder.join(file))?;
            }
            config.save(&path)?;
            if let (true, Some(snapshot)) = (linked, &snapshot) {
                // Registered last, so a failed clone never protects a snapshot forever.
                let mut parent = source.clone();
                let entry = parent.snapshots.items.iter_mut().find(|s| s.id == snapshot.id).unwrap();
                entry.clones.push(std::path::absolute(&path)?);
                self.save_config(&parent)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(e);
        }
        Ok(path)
    }

    /// Paths of linked clones that still exist.
    pub fn linked_clones(&self) -> Vec<PathBuf> {
        let config = self.status().config;
        config.snapshots.items.iter().flat_map(|s| &s.clones).filter(|c| c.exists()).cloned().collect()
    }

    /// Removes the VM's own files. Anything the user put in the folder stays.
    pub fn delete_from_disk(&self) -> Result<()> {
        let _operation = self.begin("Deleting")?;
        if !matches!(self.power(), Power::Off | Power::Suspended) {
            bail!("Power off the virtual machine before deleting it.");
        }
        if let Some(clone) = self.linked_clones().first() {
            bail!("The linked clone '{}' depends on this virtual machine. Delete it first.", clone.display());
        }
        self.correct()?;
        let config = self.status().config;
        let mut files: Vec<String> = config.disks.iter().map(|d| d.file.clone()).collect();
        for s in &config.snapshots.items {
            files.extend(s.disks.values().cloned());
            files.extend(s.nvram.iter().chain(&s.memory).cloned());
            files.extend(s.config.disks.iter().map(|d| d.file.clone()));
        }
        files.extend(self.compressed_files(&config, &files));
        files.extend(config.saved_state.iter().map(|s| s.file.clone()));
        files.extend(config.setup_volume.clone());
        files.extend(config.options.board.files().cloned());
        files.extend(self.nvram_names());
        files.extend(self.log_names());
        files.extend([LOG, OLD_LOG].map(str::to_owned));
        files.sort();
        files.dedup();
        // A compressed disk goes after the overlays that depend on it.
        files.sort_by_key(|f| packed::is_packed(&self.folder().join(f)));
        // The configuration goes first: a partly deleted VM must not look usable.
        std::fs::remove_file(&self.file).with_context(|| format!("deleting {}", self.file.display()))?;
        let mut failed = Vec::new();
        // Disks outside the folder were attached by the user and may be shared, so they are left alone.
        for file in files.iter().filter(|f| Path::new(f).components().count() == 1) {
            let path = self.folder().join(file);
            if path.exists() && delete_file(&path).is_err() {
                failed.push(path.display().to_string());
            }
        }
        let _ = std::fs::remove_dir_all(self.folder().join(CAPTURES));
        let served = dismiss(self.folder());
        // A server on Windows may occupy the folder until it notices that it is no longer needed.
        for _ in 0..if served { 20 } else { 1 } {
            if std::fs::remove_dir(self.folder()).is_ok()
                || self.folder().read_dir().is_ok_and(|mut d| d.next().is_some())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if !failed.is_empty() {
            bail!("Some files could not be deleted:\n{}", failed.join("\n"));
        }
        Ok(())
    }

    /// Writes `<name>.ovf` and stream-optimized VMDK disks that VMware and VirtualBox can import.
    pub fn export_ovf(&self, target: &Path) -> Result<PathBuf> {
        let _operation = self.begin("Exporting")?;
        if self.power() != Power::Off {
            bail!("Power off the virtual machine before exporting it.");
        }
        let config = self.status().config;
        std::fs::create_dir_all(target)?;
        let ovf = target.join(format!("{}.ovf", config.name));
        if ovf.exists() {
            bail!("'{}' already exists.", ovf.display());
        }
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let mut disks = Vec::new();
        let count = config.disks.len();
        for (index, disk) in config.disks.iter().enumerate() {
            let name = format!("{}-disk{}.vmdk", config.name, index + 1);
            let to = target.join(&name);
            let progress = |p: f32| self.report_progress((index as f32 * 100.0 + p) / count as f32);
            images.convert(&disk.file, &to.to_string_lossy(), "vmdk", "subformat=streamOptimized", &progress)?;
            let size = std::fs::metadata(&to)?.len();
            disks.push((name, size, images.info(&disk.file)?.virtual_size));
        }
        std::fs::write(&ovf, crate::ovf::write(&config, &disks))?;
        Ok(ovf)
    }

    /// Writes a copy of a disk that needs no other file, whatever snapshots and linked clones it is made of.
    pub fn export_disk(&self, disk: &str, target: &Path) -> Result<()> {
        let _operation = self.begin("Copying the disk")?;
        if self.power() != Power::Off {
            bail!("Power off the virtual machine before exporting its disk.");
        }
        let config = self.status().config;
        let disk = config.disks.iter().find(|d| d.id == disk).context("This disk is not there any more.")?;
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let done = images.convert(&disk.file, &target.to_string_lossy(), "qcow2", "", &|p| self.report_progress(p));
        if done.is_err() {
            let _ = std::fs::remove_file(target);
        }
        done
    }

    /// Creates an empty virtual disk in the VM's folder and returns its file name. It only becomes part of the
    /// VM once a [`Disk`] refers to it.
    pub fn create_disk(&self, gib: u64, preallocate: bool) -> Result<String> {
        let _operation = self.begin("Creating disk")?;
        let stem = file_stem_for(&self.status().config.name);
        let file = (1..).map(|n| format!("{stem}-disk{n}.qcow2")).find(|f| !self.folder().join(f).exists()).unwrap();
        let qemu = self.env.qemu()?;
        Images { qemu: &qemu, folder: self.folder() }.create(&file, gib << 30, preallocate)?;
        Ok(file)
    }
}

/// Checks that a file is a disk image that a machine in the folder `machine` can use, and returns its size in bytes.
pub fn inspect_disk(qemu: &Qemu, path: &Path, machine: &Path) -> Result<u64> {
    let folder = path.parent().unwrap_or(Path::new("."));
    let info = Images { qemu, folder }.inspect(&path.to_string_lossy())?;
    if is_bound_elsewhere(path, machine) {
        bail!(
            "'{}' only holds the changes to a compressed disk that another file or folder uses. Clone or export the \
             virtual machine it belongs to.",
            path.display()
        );
    }
    let probe = Disk {
        id: String::new(),
        file: path.to_string_lossy().into_owned(),
        bus: DiskBus::Nvme,
        independent: false,
        compressed: None,
    };
    if info.format != plan::image_format(&probe) {
        bail!("'{}' contains a {} image. Import it instead.", path.display(), info.format);
    }
    Ok(info.virtual_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn unix_disk_paths_preserve_case() {
        let folder = Path::new("/VMs/A");
        assert_eq!(relative_to(folder, Path::new("/VMs/A/Disk.qcow2")), "Disk.qcow2");
        assert_eq!(relative_to(folder, Path::new("/VMs/a/Disk.qcow2")), "/VMs/a/Disk.qcow2");
    }

    #[test]
    #[cfg(windows)]
    fn disks_in_the_folder_are_stored_by_name() {
        let folder = Path::new(r"C:\VMs\A");
        assert_eq!(relative_to(folder, Path::new(r"c:\vms\a\Disk.qcow2")), "Disk.qcow2");
        assert_eq!(relative_to(folder, Path::new(r"C:\VMs\B\Disk.qcow2")), r"C:\VMs\B\Disk.qcow2");
        assert!(same_path(Path::new(r"C:\VMs\A\"), folder));
    }

    #[test]
    fn free_names_count_up() {
        let dir = std::env::temp_dir().join(format!("emupilot-names-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("VM")).unwrap();
        assert_eq!(free_name(&dir, "VM"), "VM (2)");
        std::fs::create_dir_all(dir.join("VM (2)")).unwrap();
        assert_eq!(free_name(&dir, "VM"), "VM (3)");
        assert_eq!(free_name(&dir, "Other"), "Other");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
