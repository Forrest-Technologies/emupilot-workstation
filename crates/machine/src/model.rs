//! The persisted description of a virtual machine (`<name>.ftvm`, JSON).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::snapshot::SnapshotTree;

pub const CONFIG_EXTENSION: &str = "ftvm";
pub const FORMAT: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Arch {
    #[serde(rename = "aarch64")]
    Aarch64,
    #[serde(rename = "x86_64")]
    X86_64,
}

impl Arch {
    pub const HOST: Arch = if cfg!(target_arch = "aarch64") { Arch::Aarch64 } else { Arch::X86_64 };

    pub fn label(self) -> &'static str {
        match self {
            Arch::Aarch64 => "ARM64",
            Arch::X86_64 => "x64",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Firmware {
    Bios,
    Uefi,
    UefiSecure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccelChoice {
    /// Hardware virtualization when guest and host architectures match, otherwise emulation.
    #[default]
    Auto,
    Hardware,
    Emulated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cpu {
    pub sockets: u32,
    pub cores: u32,
}

impl Cpu {
    pub fn total(&self) -> u32 {
        self.sockets.saturating_mul(self.cores)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiskBus {
    Nvme,
    Sata,
    Scsi,
    Virtio,
    Usb,
    /// Only on the older PC, see [`VmConfig::is_old_pc`].
    Ide,
}

impl DiskBus {
    pub fn choices(arch: Arch) -> &'static [DiskBus] {
        const ALL: &[DiskBus] =
            &[DiskBus::Nvme, DiskBus::Sata, DiskBus::Scsi, DiskBus::Virtio, DiskBus::Usb, DiskBus::Ide];
        match arch {
            Arch::Aarch64 => &ALL[..5],
            Arch::X86_64 => ALL,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DiskBus::Nvme => "NVMe",
            DiskBus::Sata => "SATA",
            DiskBus::Scsi => "SCSI",
            DiskBus::Virtio => "VirtIO",
            DiskBus::Usb => "USB",
            DiskBus::Ide => "IDE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    /// Stable within the VM; also the QEMU drive id.
    pub id: String,
    /// Relative to the VM folder when the image lives there, absolute otherwise.
    pub file: String,
    pub bus: DiskBus,
    /// Independent disks are left out of snapshots.
    #[serde(default)]
    pub independent: bool,
    /// The compressed disk below `file`, which then only holds what changed since the machine was last powered
    /// off. Relative like `file`, or absolute in a linked clone, which shares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressed: Option<String>,
}

impl Disk {
    /// The compressed disk, if this machine is the one that may change it.
    pub fn own_compressed(&self) -> Option<&str> {
        self.compressed.as_deref().filter(|f| is_own_file(f))
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "path")]
pub enum Media {
    #[default]
    None,
    Image(String),
    HostDrive(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaDrive {
    pub id: String,
    #[serde(default, skip_serializing_if = "DriveKind::is_disc")]
    pub kind: DriveKind,
    #[serde(default)]
    pub media: Media,
    #[serde(default = "yes")]
    pub connect_at_power_on: bool,
}

impl MediaDrive {
    pub fn disc(id: &str, media: Media) -> Self {
        Self { id: id.into(), kind: DriveKind::Disc, media, connect_at_power_on: true }
    }

    pub fn floppy(id: &str, media: Media) -> Self {
        Self { kind: DriveKind::Floppy, ..Self::disc(id, media) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DriveKind {
    #[default]
    Disc,
    Floppy,
}

impl DriveKind {
    fn is_disc(&self) -> bool {
        *self == DriveKind::Disc
    }

    pub fn label(self) -> &'static str {
        match self {
            DriveKind::Disc => "CD/DVD",
            DriveKind::Floppy => "Floppy",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "name")]
pub enum Network {
    Nat,
    HostOnly,
    /// Name of the TAP adapter to attach to.
    Bridged(String),
    LanSegment(String),
}

impl Network {
    pub fn label(&self) -> String {
        match self {
            Network::Nat => "NAT".into(),
            Network::HostOnly => "Host-only".into(),
            Network::Bridged(_) => "Bridged".into(),
            Network::LanSegment(name) => format!("LAN Segment ({name})"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NicModel {
    Virtio,
    E1000e,
    UsbNet,
    Vmxnet3,
    E1000,
    Rtl8139,
    Pcnet,
    Igb,
    /// The Intel adapter that Macs had.
    #[serde(rename = "e1000-82545em")]
    I82545em,
    I82559er,
    Tulip,
    Ne2kPci,
    Ne2kIsa,
}

impl NicModel {
    /// Where an NE2000 on the ISA bus is, which its driver has to be told.
    pub const ISA_PORT: u16 = 0x300;
    pub const ISA_IRQ: u8 = 10;

    pub fn choices(arch: Arch) -> &'static [NicModel] {
        match arch {
            Arch::Aarch64 => &[
                NicModel::Virtio,
                NicModel::E1000e,
                NicModel::UsbNet,
                NicModel::Vmxnet3,
                NicModel::Igb,
                NicModel::E1000,
                NicModel::Rtl8139,
            ],
            Arch::X86_64 => &[
                NicModel::Virtio,
                NicModel::E1000e,
                NicModel::UsbNet,
                NicModel::Vmxnet3,
                NicModel::Igb,
                NicModel::E1000,
                NicModel::I82545em,
                NicModel::I82559er,
                NicModel::Rtl8139,
                NicModel::Pcnet,
                NicModel::Tulip,
                NicModel::Ne2kPci,
                NicModel::Ne2kIsa,
            ],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            NicModel::Virtio => "VirtIO (fastest, needs driver on Windows)",
            NicModel::E1000e => "Intel e1000e",
            NicModel::UsbNet => "USB Ethernet",
            NicModel::Vmxnet3 => "vmxnet3",
            NicModel::E1000 => "Intel e1000 (Windows Vista and 7)",
            NicModel::Rtl8139 => "Realtek RTL8139 (Windows 2000 and XP)",
            NicModel::Pcnet => "AMD PCnet (DOS, Windows 98 and TempleOS)",
            NicModel::Igb => "Intel 82576 (igb, as in servers)",
            NicModel::I82545em => "Intel e1000 82545EM (macOS and Darwin)",
            NicModel::I82559er => "Intel PRO/100 (i82559)",
            NicModel::Tulip => "DEC 21143 Tulip (systems of the nineties)",
            NicModel::Ne2kPci => "NE2000 on PCI (small and self-made systems)",
            NicModel::Ne2kIsa => "NE2000 on ISA, port 0x300 and IRQ 10 (DOS)",
        }
    }

    /// What it is called in the file of a machine, and by whoever chooses one by name.
    pub fn id(self) -> &'static str {
        match self {
            NicModel::Virtio => "virtio",
            NicModel::E1000e => "e1000e",
            NicModel::UsbNet => "usb-net",
            NicModel::Vmxnet3 => "vmxnet3",
            NicModel::E1000 => "e1000",
            NicModel::Rtl8139 => "rtl8139",
            NicModel::Pcnet => "pcnet",
            NicModel::Igb => "igb",
            NicModel::I82545em => "e1000-82545em",
            NicModel::I82559er => "i82559er",
            NicModel::Tulip => "tulip",
            NicModel::Ne2kPci => "ne2k-pci",
            NicModel::Ne2kIsa => "ne2k-isa",
        }
    }

    /// The device of QEMU. The one for USB also needs a port.
    pub fn device(self) -> &'static str {
        match self {
            NicModel::Virtio => "virtio-net-pci",
            NicModel::Ne2kPci => "ne2k_pci",
            NicModel::Ne2kIsa => "ne2k_isa",
            other => other.id(),
        }
    }

    /// Whether it sits on the bus of the first PCs, where every device has a fixed place.
    pub fn is_isa(self) -> bool {
        self == NicModel::Ne2kIsa
    }

    /// The one that `text` means, by its name here or in QEMU, however that is written.
    pub fn named(text: &str, arch: Arch) -> Option<Self> {
        let plain = |t: &str| t.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        let wanted = plain(text);
        let wanted = match wanted.as_str() {
            "virtio-net" | "virtio-net-pci" => "virtio",
            "e1000-82540em" => "e1000",
            "ne2000" | "ne2k" => "ne2k-pci",
            "usb" => "usb-net",
            "i82559" | "pro100" | "eepro100" => "i82559er",
            other => other,
        };
        Self::choices(arch).iter().copied().find(|m| m.id() == wanted || plain(m.device()) == wanted)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortForward {
    pub udp: bool,
    /// Empty means loopback only; use `0.0.0.0` to accept from the network.
    #[serde(default)]
    pub host_ip: String,
    pub host_port: u16,
    pub guest_port: u16,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Nic {
    pub id: String,
    pub network: Network,
    pub model: NicModel,
    pub mac: String,
    #[serde(default = "yes")]
    pub connect_at_power_on: bool,
    #[serde(default)]
    pub forwards: Vec<PortForward>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Adapter {
    #[default]
    Auto,
    Virtio,
    Ramfb,
    Vga,
    VmwareSvga,
    Cirrus,
}

impl Adapter {
    pub fn choices(arch: Arch) -> &'static [Adapter] {
        match arch {
            Arch::Aarch64 => &[Adapter::Auto, Adapter::Virtio, Adapter::Ramfb],
            Arch::X86_64 => &[Adapter::Auto, Adapter::Virtio, Adapter::Vga, Adapter::VmwareSvga, Adapter::Cirrus],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Adapter::Auto => "Automatic (recommended for the guest)",
            Adapter::Virtio => "VirtIO GPU",
            Adapter::Ramfb => "Basic framebuffer",
            Adapter::Vga => "Standard VGA",
            Adapter::VmwareSvga => "SVGA II",
            Adapter::Cirrus => "Cirrus Logic (Windows 95 to XP)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Display {
    #[serde(default)]
    pub adapter: Adapter,
    pub width: u32,
    pub height: u32,
}

impl Default for Display {
    fn default() -> Self {
        Self { adapter: Adapter::Auto, width: 1280, height: 800 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "path")]
pub enum SerialTarget {
    File(String),
    /// Port on 127.0.0.1 that accepts a raw or Telnet terminal. (QEMU's named pipes on Windows hold up the
    /// VM until something connects, so they are not offered.)
    Tcp(u16),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SerialPort {
    pub id: String,
    pub target: SerialTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnPowerOff {
    #[default]
    Nothing,
    RevertToSnapshot,
    TakeSnapshot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoProtect {
    pub enabled: bool,
    pub interval_minutes: u32,
    pub keep: u32,
}

impl Default for AutoProtect {
    fn default() -> Self {
        Self { enabled: false, interval_minutes: 24 * 60, keep: 3 }
    }
}

/// A folder of this computer that the guest can use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedFolder {
    /// How the guest sees it.
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharedFolders {
    pub enabled: bool,
    /// Windows guests get a drive letter for them.
    pub map_drive: bool,
    pub folders: Vec<SharedFolder>,
}

impl Default for SharedFolders {
    fn default() -> Self {
        Self { enabled: false, map_drive: true, folders: Vec::new() }
    }
}

impl SharedFolders {
    /// The folders the guest can see right now.
    pub fn active(&self) -> impl Iterator<Item = &SharedFolder> {
        self.folders.iter().filter(|f| self.enabled && f.enabled)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub full_screen_on_power_on: bool,
    pub close_tab_on_power_off: bool,
    pub on_power_off: OnPowerOff,
    pub auto_protect: AutoProtect,
    /// Resize the guest desktop to follow the console window.
    pub autofit_guest: bool,
    /// Give the guest the display scaling of the host.
    pub match_scaling: bool,
    pub copy_paste: bool,
    pub shared_folders: SharedFolders,
    #[serde(skip_serializing_if = "Board::is_usual")]
    pub board: Board,
    pub extra_args: Vec<String>,
}

/// What lies below the operating system, for people who study or develop it. Files are in the VM's folder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Board {
    /// Image to start instead of the firmware that comes with QEMU.
    pub firmware: Option<String>,
    /// What the machine says it is, by the names in [`IDENTITY`].
    pub identity: BTreeMap<String, String>,
    /// Tables to add to those that describe a PC.
    pub acpi_tables: Vec<String>,
    /// Files that firmware and drivers can ask QEMU for, by their names there.
    pub config_files: BTreeMap<String, String>,
    /// Emulated ARM processors get the levels for hypervisors and secure firmware, EL2 and EL3.
    pub all_levels: bool,
    /// A PC with Intel's 440FX chipset from 1996, which has IDE disks and ISA slots.
    pub old_pc: bool,
}

/// Fields of a machine's identity, which guests read from SMBIOS.
pub const IDENTITY: [&str; 6] = ["manufacturer", "product", "version", "serial", "sku", "family"];

impl Board {
    fn is_usual(&self) -> bool {
        *self == Self::default()
    }

    pub fn files(&self) -> impl Iterator<Item = &String> {
        self.firmware.iter().chain(&self.acpi_tables).chain(self.config_files.values())
    }

    fn problems(&self, arch: Arch) -> Vec<String> {
        let mut problems = Vec::new();
        for file in self.files().filter(|f| validate_name(f).is_err()) {
            problems.push(format!("'{file}' has to be the name of a file in the virtual machine's folder."));
        }
        for field in self.identity.keys().filter(|f| !IDENTITY.contains(&f.as_str())) {
            problems.push(format!("A machine's identity has no '{field}', only {}.", IDENTITY.join(", ")));
        }
        for name in self.config_files.keys().filter(|n| !n.starts_with("opt/") || n.len() > 55 || !n.is_ascii()) {
            problems.push(format!("'{name}' has to start with 'opt/' and have at most 55 characters."));
        }
        if arch == Arch::Aarch64 && self.old_pc {
            problems.push("Older PC hardware needs an x64 virtual machine.".into());
        }
        if arch == Arch::Aarch64 && !self.acpi_tables.is_empty() {
            problems.push("ACPI tables can only be added to x64 virtual machines.".into());
        }
        problems
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            full_screen_on_power_on: false,
            close_tab_on_power_off: false,
            on_power_off: OnPowerOff::Nothing,
            auto_protect: AutoProtect::default(),
            autofit_guest: true,
            match_scaling: true,
            copy_paste: true,
            shared_folders: SharedFolders::default(),
            board: Board::default(),
            extra_args: Vec::new(),
        }
    }
}

/// Memory image written by Suspend, or borrowed from a snapshot that captured memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedState {
    /// Memory images must be restored with the accelerator that wrote them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accelerator: Option<String>,
    pub file: String,
    /// True when the file belongs to a snapshot and must survive a resume.
    #[serde(default)]
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VmConfig {
    pub format: u32,
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Identifier from [`crate::catalog`].
    pub guest: String,
    pub arch: Arch,
    pub firmware: Firmware,
    #[serde(default)]
    pub accel: AccelChoice,
    pub cpu: Cpu,
    pub memory_mib: u64,
    #[serde(default)]
    pub disks: Vec<Disk>,
    #[serde(default)]
    pub drives: Vec<MediaDrive>,
    #[serde(default)]
    pub nics: Vec<Nic>,
    #[serde(default)]
    pub display: Display,
    #[serde(default)]
    pub sound: bool,
    /// USB controller with tablet and keyboard. Old x86 guests without xHCI drivers turn this off.
    #[serde(default = "yes")]
    pub usb: bool,
    #[serde(default)]
    pub serial_ports: Vec<SerialPort>,
    #[serde(default)]
    pub options: Options,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_state: Option<SavedState>,
    /// Unattended-setup volume, attached until the guest finishes installing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_volume: Option<String>,
    /// Kept in this file so the disks and the tree that describes them can never disagree.
    #[serde(default, skip_serializing_if = "SnapshotTree::is_empty")]
    pub snapshots: SnapshotTree,
    /// Fields written by newer versions survive a round trip through this one.
    #[serde(flatten)]
    pub unknown: Map<String, Value>,
}

fn yes() -> bool {
    true
}

impl VmConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let config: Self =
            serde_json::from_str(&text).with_context(|| format!("{} is not a valid configuration", path.display()))?;
        if config.format > FORMAT {
            bail!("'{}' was created by a newer version of EmuPilot Workstation.", config.name);
        }
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }

    /// What the VM can do to this computer beyond its own files. Worth a question if somebody else made it.
    pub fn reaches_outside(&self) -> Vec<String> {
        let shared = self.options.shared_folders.active();
        let mut found: Vec<String> = shared.map(|f| format!("Shared folder: {}", f.path)).collect();
        found.extend(self.serial_ports.iter().filter_map(|p| match &p.target {
            SerialTarget::File(path) => Some(format!("Serial port output: {path}")),
            SerialTarget::Tcp(_) => None,
        }));
        if !self.options.extra_args.is_empty() {
            found.push(format!("QEMU arguments: {}", self.options.extra_args.join(" ")));
        }
        for text in &mut found {
            *text = text.chars().filter(|c| !c.is_control()).take(200).collect();
        }
        found.truncate(10);
        found
    }

    /// Turns all of that off.
    pub fn confine(&mut self) {
        self.options.shared_folders.enabled = false;
        self.options.extra_args.clear();
        self.serial_ports.retain(|p| matches!(p.target, SerialTarget::Tcp(_)));
    }

    /// Problems that would stop the VM from starting, phrased for the user.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Err(e) = validate_name(&self.name) {
            problems.push(e.to_string());
        }
        if self.cpu.sockets == 0 || self.cpu.cores == 0 {
            problems.push("The virtual machine needs at least one processor.".into());
        } else if self.cpu.sockets.checked_mul(self.cpu.cores).is_none() {
            problems.push("The processor topology is too large.".into());
        }
        let least = if self.arch == Arch::Aarch64 { 64 } else { 4 };
        if self.memory_mib < least {
            problems.push(format!("The virtual machine needs at least {least} MB of memory."));
        }
        if self.arch == Arch::Aarch64 && self.firmware == Firmware::Bios {
            problems.push("ARM64 virtual machines always use UEFI firmware.".into());
        }
        if self.arch == Arch::Aarch64 && self.firmware == Firmware::UefiSecure {
            problems.push("The bundled ARM64 firmware does not include Secure Boot.".into());
        }
        let ide_disks = self.disks.iter().filter(|d| d.bus == DiskBus::Ide).count();
        if ide_disks > 0 && self.arch == Arch::Aarch64 {
            problems.push("ARM64 virtual machines have no IDE disks. Use another type.".into());
        }
        if self.is_old_pc() {
            if self.firmware == Firmware::UefiSecure {
                problems.push("Secure Boot is not available with IDE disks and other older PC hardware.".into());
            }
            if ide_disks + self.drives.iter().filter(|d| d.kind == DriveKind::Disc).count() > 4 {
                problems.push("There is room for four IDE disks and CD/DVD drives together.".into());
            }
        }
        let floppies = self.drives.iter().filter(|d| d.kind == DriveKind::Floppy).count();
        if floppies > 0 && self.arch == Arch::Aarch64 {
            problems.push("ARM64 virtual machines have no floppy drives.".into());
        }
        if floppies > 2 {
            problems.push("There is room for two floppy drives.".into());
        }
        let mut ids: Vec<&str> = self
            .disks
            .iter()
            .map(|d| d.id.as_str())
            .chain(self.drives.iter().map(|d| d.id.as_str()))
            .chain(self.nics.iter().map(|d| d.id.as_str()))
            .chain(self.serial_ports.iter().map(|d| d.id.as_str()))
            .collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() != count {
            problems.push("Two devices share the same identifier.".into());
        }
        for id in ids {
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                problems.push(format!("'{id}' is not a valid device identifier."));
            }
        }
        if self.nics.iter().any(|n| !NicModel::choices(self.arch).contains(&n.model)) {
            problems.push("This kind of machine has no place for one of its network adapters.".into());
        }
        if self.nics.iter().filter(|n| n.model.is_isa()).count() > 1 {
            problems.push("Only one network adapter can be on the ISA bus, where each has a fixed place.".into());
        }
        for nic in &self.nics {
            if let Network::Bridged(name) = &nic.network
                && name.trim().is_empty()
            {
                problems.push("Choose a network interface for bridged networking.".into());
            }
            if !is_valid_mac(&nic.mac) {
                problems.push(format!("'{}' is not a valid unicast MAC address.", nic.mac));
            }
            for forward in &nic.forwards {
                if !forward.host_ip.is_empty() && forward.host_ip.parse::<std::net::Ipv4Addr>().is_err() {
                    problems.push(format!("'{}' is not a valid IPv4 address to forward from.", forward.host_ip));
                }
            }
        }
        problems.extend(self.options.board.problems(self.arch));
        problems
    }

    /// Whether this is a PC of the nineties, which older systems and most hobby systems are written for. Only that
    /// one has IDE disks.
    pub fn is_old_pc(&self) -> bool {
        self.arch == Arch::X86_64
            && (self.options.board.old_pc || self.disks.iter().any(|disk| disk.bus == DiskBus::Ide))
    }

    /// First unused id of the form `prefix0`, `prefix1`, ...
    pub fn free_id(&self, prefix: &str) -> String {
        let used = |id: &str| {
            self.disks.iter().any(|d| d.id == id)
                || self.drives.iter().any(|d| d.id == id)
                || self.nics.iter().any(|d| d.id == id)
                || self.serial_ports.iter().any(|d| d.id == id)
        };
        (0..).map(|n| format!("{prefix}{n}")).find(|id| !used(id)).unwrap()
    }
}

/// Whether this names a file in the folder of the virtual machine itself, and not one below or outside of it.
pub fn is_own_file(name: &str) -> bool {
    let mut parts = std::path::Path::new(name).components();
    let single = matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(_)), None));
    single && !name.contains(['/', '\\']) && !(cfg!(windows) && name.contains(':'))
}

/// What the files of a machine that QEMU opens begin with. On Windows it takes names as UTF-8 and opens them in another
/// code page, so only ASCII works for both.
pub fn file_stem_for(name: &str) -> String {
    if cfg!(windows) { ascii_only(name) } else { name.to_owned() }
}

/// The same name in ASCII. It stays short enough for a file, whatever is added to it.
pub fn ascii_only(name: &str) -> String {
    const LONGEST: usize = 80;
    if name.is_ascii() {
        return name.to_owned();
    }
    let mut short: String =
        name.chars().map(|c| if c.is_ascii() { c.to_string() } else { format!("_{:x}", c as u32) }).collect();
    if short.len() > LONGEST {
        // FNV-1a tells apart what begins the same.
        let hash = name.bytes().fold(0x811c_9dc5u32, |hash, b| (hash ^ b as u32).wrapping_mul(0x0100_0193));
        short.truncate(LONGEST - 9);
        short += &format!("_{hash:08x}");
    }
    short
}

/// Accepts names that are safe as a folder and file name on Windows.
pub fn validate_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("Enter a name for the virtual machine.");
    }
    if trimmed.len() != name.len() || name.ends_with('.') {
        bail!("The name cannot start or end with a space, or end with a period.");
    }
    if name.chars().count() > 80 {
        bail!("The name is too long. Use 80 characters or fewer.");
    }
    if let Some(c) = name.chars().find(|c| c.is_control() || r#"<>:"/\|?*"#.contains(*c)) {
        bail!("The name cannot contain the character '{}'.", c.escape_default());
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    if ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) || numbered("COM") || numbered("LPT") {
        bail!("'{name}' is reserved by Windows. Choose another name.");
    }
    Ok(())
}

pub fn is_valid_mac(mac: &str) -> bool {
    let parts: Vec<_> = mac.split(':').collect();
    parts.len() == 6
        && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
        && u8::from_str_radix(parts[0], 16).is_ok_and(|first| first & 1 == 0)
}

pub fn random_mac() -> String {
    let b = *Uuid::new_v4().as_bytes();
    format!("52:54:00:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2])
}

/// Replaces `path` in one step so a crash never leaves a half-written file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    };
    write().with_context(|| format!("writing {}", path.display()))
}

#[cfg(any(test, feature = "test-fixtures"))]
pub mod fixtures {
    use super::*;
    pub fn sample() -> VmConfig {
        VmConfig {
            format: FORMAT,
            id: Uuid::nil(),
            name: "Test VM".into(),
            description: String::new(),
            guest: "ubuntu-arm64".into(),
            arch: Arch::Aarch64,
            firmware: Firmware::Uefi,
            accel: AccelChoice::Auto,
            cpu: Cpu { sockets: 1, cores: 4 },
            memory_mib: 4096,
            disks: vec![Disk {
                id: "disk0".into(),
                file: "Test VM.qcow2".into(),
                bus: DiskBus::Nvme,
                independent: false,
                compressed: None,
            }],
            drives: vec![MediaDrive::disc("cd0", Media::None)],
            nics: vec![Nic {
                id: "net0".into(),
                network: Network::Nat,
                model: NicModel::Virtio,
                mac: "52:54:00:01:02:03".into(),
                connect_at_power_on: true,
                forwards: vec![],
            }],
            display: Display::default(),
            sound: true,
            usb: true,
            serial_ports: vec![],
            options: Options::default(),
            saved_state: None,
            setup_volume: None,
            snapshots: SnapshotTree::default(),
            unknown: Map::new(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::fixtures::sample;
    use super::*;
    #[test]
    fn file_names_for_qemu_are_ascii() {
        assert_eq!(ascii_only("Büro 2, größer"), "B_fcro 2, gr_f6_dfer");
        assert_eq!(ascii_only("Plain-000001"), "Plain-000001");
        let long = ["日", "本"].map(|last| ascii_only(&("日".repeat(79) + last)));
        assert!(long[0] != long[1] && long.iter().all(|name| name.len() == 80 && ascii_only(name) == *name));
    }

    #[test]
    fn foreign_settings_can_be_turned_off() {
        let mut config = sample();
        assert!(config.reaches_outside().is_empty());
        let folder = SharedFolder { name: "C".into(), path: "C:\\".into(), read_only: false, enabled: true };
        config.options.shared_folders = SharedFolders { enabled: true, map_drive: true, folders: vec![folder] };
        config.options.extra_args = vec!["-plugin".into(), "evil.dll".into()];
        let target = SerialTarget::File(r"C:\notes.txt".into());
        config.serial_ports.push(SerialPort { id: "serial0".into(), target });
        assert_eq!(config.reaches_outside().len(), 3);
        config.confine();
        assert!(config.reaches_outside().is_empty());
    }

    #[test]
    fn round_trips_and_keeps_unknown_fields() {
        let mut json = serde_json::to_value(sample()).unwrap();
        json["future_feature"] = serde_json::json!({ "x": 1 });
        let parsed: VmConfig = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), json);
    }

    #[test]
    fn rejects_names_windows_cannot_store() {
        for bad in ["", " a", "a ", "a.", "a/b", "a:b", "con", "NUL.txt", "com1", "a\tb", &"x".repeat(81)] {
            assert!(validate_name(bad).is_err(), "{bad:?} should be rejected");
        }
        for good in ["Windows 11 ARM64", "Ubuntu (dev)", "console", "comet", "$(x) `y`"] {
            assert!(validate_name(good).is_ok(), "{good:?} should be accepted");
        }
    }

    #[test]
    fn detects_multicast_and_malformed_macs() {
        assert!(is_valid_mac(&random_mac()));
        assert!(!is_valid_mac("01:00:00:00:00:00"));
        assert!(!is_valid_mac("52:54:00:01:02"));
        assert!(!is_valid_mac("52-54-00-01-02-03"));
    }

    #[test]
    fn reports_duplicate_and_unsafe_ids() {
        let mut c = sample();
        c.drives[0].id = "disk0".into();
        assert!(c.problems().iter().any(|p| p.contains("same identifier")));
        let mut c = sample();
        c.disks[0].id = "x,file=evil".into();
        assert!(c.problems().iter().any(|p| p.contains("not a valid device identifier")));
    }

    #[test]
    fn old_hardware_fits_together() {
        let mut c = sample();
        c.disks[0].bus = DiskBus::Ide;
        c.options.board.old_pc = true;
        c.drives.push(MediaDrive::floppy("floppy0", Media::None));
        assert_eq!(c.problems().len(), 3, "{:?}", c.problems());
        assert!(!c.is_old_pc());
        c.arch = Arch::X86_64;
        assert!(c.is_old_pc() && c.problems().is_empty(), "{:?}", c.problems());
        c.options.board.old_pc = false;
        assert!(c.is_old_pc(), "the disk alone needs it");
        c.firmware = Firmware::UefiSecure;
        c.disks.extend((1..4).map(|n| Disk { id: format!("disk{n}"), ..c.disks[0].clone() }).collect::<Vec<_>>());
        assert_eq!(c.problems().len(), 2, "{:?}", c.problems());
    }

    #[test]
    fn network_adapters_go_by_name() {
        for arch in [Arch::Aarch64, Arch::X86_64] {
            for model in NicModel::choices(arch) {
                assert_eq!(serde_json::to_value(model).unwrap(), model.id(), "the file says the same");
                assert_eq!(NicModel::named(model.id(), arch), Some(*model));
                assert_eq!(NicModel::named(model.device(), arch), Some(*model), "as QEMU calls it");
            }
        }
        assert_eq!(NicModel::named(" NE2K_PCI ", Arch::X86_64), Some(NicModel::Ne2kPci));
        assert_eq!(NicModel::named("virtio-net", Arch::Aarch64), Some(NicModel::Virtio));
        assert_eq!(NicModel::named("pro100", Arch::X86_64), Some(NicModel::I82559er));
        assert_eq!(NicModel::named("pcnet", Arch::Aarch64), None, "nothing for ARM drives it");
        assert_eq!(NicModel::named("token-ring", Arch::X86_64), None);
    }

    #[test]
    fn adapters_have_to_fit_the_machine() {
        let mut c = sample();
        c.nics[0].model = NicModel::Ne2kIsa;
        assert!(c.problems().iter().any(|p| p.contains("no place")), "{:?}", c.problems());
        c.arch = Arch::X86_64;
        assert!(c.problems().is_empty(), "{:?}", c.problems());
        c.nics.push(Nic { id: "net1".into(), ..c.nics[0].clone() });
        assert!(c.problems().iter().any(|p| p.contains("ISA bus")), "{:?}", c.problems());
        c.nics[1].model = NicModel::Ne2kPci;
        assert!(c.problems().is_empty(), "{:?}", c.problems());
    }

    #[test]
    fn free_id_skips_used_ones() {
        assert_eq!(sample().free_id("disk"), "disk1");
        assert_eq!(sample().free_id("serial"), "serial0");
    }
}
