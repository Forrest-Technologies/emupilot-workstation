//! The spaces, machines and installation media a device keeps, and what the app remembers about each.

use crate::watch::Care;
use anyhow::{Context, Result, ensure};
use emupilot_core::{
    cloud::READY,
    model::{
        AccelChoice, Adapter, Arch, Cpu, Disk, DiskBus, DriveKind, FORMAT, Firmware, Media, MediaDrive, Network, Nic,
        NicModel, PortForward, VmConfig,
    },
    snapshot::Snapshot,
    vm::WAY_TO_START,
};
use emupilot_machine::{catalog, iso};
use emupilot_space::space::{Shelf, Space};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// The machine every installation begins with. Its disk has a name of its own.
pub const ALPINE: Uuid = Uuid::from_u128(0xe3e990af10074a09984a4d367a205812);

/// How the machine starts.
pub mod boot {
    /// The Linux of the package, without firmware. Only the built-in image can do that.
    pub const KERNEL: u8 = 0;
    /// Firmware, with the installation media in the drive.
    pub const MEDIA: u8 = 1;
    /// Firmware, with nothing in the drive.
    pub const DISK: u8 = 2;
}

/// A port of this device that leads to one of the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    pub host: u16,
    pub guest: u16,
    #[serde(default)]
    pub udp: bool,
}

impl Forward {
    /// Understands `2222:22`, `8080` for the same port on both sides, and `5353:53/udp`.
    pub fn parse(text: &str) -> Result<Self> {
        let (text, udp) = text.trim().strip_suffix("/udp").map_or((text, false), |text| (text, true));
        let (host, guest) = text.split_once(':').unwrap_or((text, text));
        let port = |text: &str| -> Result<u16> {
            let port: u16 = text.trim().parse().ok().context("Enter two ports such as 2222:22.")?;
            ensure!(port != 0, "Port 0 cannot be used.");
            Ok(port)
        };
        let forward = Self { host: port(host)?, guest: port(guest)?, udp };
        let free = forward.host as u32 + 8000;
        ensure!(forward.host >= 1024, "Android only lets apps listen on ports from 1024 on. Try {free}.");
        Ok(forward)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    pub id: Uuid,
    pub name: String,
    pub cpus: u32,
    /// Memory in MiB.
    pub ram: u64,
    /// Size of the disk in GiB.
    pub gib: u64,
    pub network: bool,
    pub mac: String,
    /// The image in the drive. Without one, the Alpine of the package is there.
    pub media: Option<Uuid>,
    /// One of [`boot`].
    pub boot: u8,
    #[serde(default)]
    pub x64: bool,
    #[serde(default)]
    pub bios: bool,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub controller: Option<DiskBus>,
    #[serde(default)]
    pub graphics: Adapter,
    #[serde(default = "virtio")]
    pub adapter: NicModel,
    /// Resolution of the screen. Zero follows the screen of the device.
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub forwards: Vec<Forward>,
    /// Its configuration, if that is in a folder of its own, as with those that agents make.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    /// The image in the drive, if that is a file which is not one of the library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc: Option<PathBuf>,
}

fn virtio() -> NicModel {
    NicModel::Virtio
}

/// The image of the package, next to the machines.
pub const BUILT_IN: &str = "alpine.iso";

impl Machine {
    /// The Alpine Linux that comes with the app and starts in seconds.
    pub fn alpine() -> Self {
        Self { id: ALPINE, name: "Alpine Linux".into(), gib: 2, ..Self::blank("", false) }
    }

    pub fn blank(name: &str, x64: bool) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            cpus: 2,
            ram: if x64 { 2048 } else { 1024 },
            gib: 16,
            network: true,
            mac: emupilot_machine::model::random_mac(),
            media: None,
            boot: if x64 { boot::DISK } else { boot::KERNEL },
            x64,
            bios: false,
            profile: None,
            controller: None,
            graphics: Adapter::Auto,
            adapter: if x64 { NicModel::E1000e } else { NicModel::Virtio },
            width: 0,
            height: 0,
            forwards: Vec::new(),
            file: None,
            disc: None,
        }
    }

    pub fn profiles(&self) -> impl Iterator<Item = &'static catalog::Guest> {
        let x64 = self.x64;
        catalog::GUESTS.iter().filter(move |guest| (guest.arch == Arch::X86_64) == x64)
    }

    pub fn guest(&self) -> Option<&'static catalog::Guest> {
        self.profiles().find(|guest| self.profile.as_deref() == Some(guest.id))
    }

    pub fn select_guest(&mut self, id: &str, cores: u32, new_disk: bool) {
        let Some(guest) = self.profiles().find(|guest| guest.id == id) else { return };
        if self.profile.as_deref() == Some(id) {
            return;
        }
        self.profile = Some(id.into());
        self.controller = None;
        self.graphics = Adapter::Auto;
        self.bios = guest.firmware == Firmware::Bios;
        self.adapter = guest.nic;
        self.cpus = guest.cores.min(cores.max(1));
        self.ram = guest.memory_mib;
        if new_disk {
            self.gib = guest.disk_gib;
        }
        if self.boot == boot::KERNEL && guest.id != "alpine-arm64" {
            self.boot = boot::DISK;
        }
    }

    pub fn detect_guest(&mut self, image: &Iso, dir: &Path, cores: u32) {
        if self.profile.is_none()
            && self.controller.is_none()
            && self.graphics == Adapter::Auto
            && !self.exists(dir)
            && self.x64 == image.x64
            && let Some(guest) = image.detect(dir)
        {
            self.select_guest(guest.id, cores, true);
        }
    }

    pub fn disk_bus(&self) -> DiskBus {
        self.controller.or_else(|| self.guest().map(|guest| guest.disk_bus)).unwrap_or(if self.x64 {
            DiskBus::Sata
        } else {
            DiskBus::Virtio
        })
    }

    fn apply_profile(&self, config: &mut VmConfig) {
        if let Some(guest) = self.guest() {
            config.guest = guest.id.into();
            config.firmware = self.firmware();
            config.options.board.old_pc = guest.old_pc;
            config.usb = guest.usb != catalog::Usb::None;
            config.unknown.insert("emupilotMobileProfile".into(), true.into());
        }
    }

    /// The name its disk gets when it is created.
    pub fn disk(&self) -> String {
        if self.id == ALPINE { "alpine.qcow2".into() } else { format!("{}.qcow2", self.id) }
    }

    pub fn path(&self, dir: &Path) -> PathBuf {
        self.file.clone().unwrap_or_else(|| dir.join(format!("{}.ftvm", self.id)))
    }

    /// Whether it has a disk, whose size is settled then. It gets one when it is started for the first time.
    pub fn exists(&self, dir: &Path) -> bool {
        // Snapshots move its disk to other files, and the first one may go with them.
        let has_disk = |c: VmConfig| c.disks.iter().any(|disk| dir.join(&disk.file).exists());
        self.file.is_some() || dir.join(self.disk()).exists() || VmConfig::load(&self.path(dir)).is_ok_and(has_disk)
    }

    /// The image that is in its drive when it starts.
    pub fn image(&self, dir: &Path) -> Option<PathBuf> {
        match (self.media, &self.disc) {
            _ if self.boot == boot::DISK => None,
            (Some(id), _) => Some(dir.join(format!("{id}.iso"))),
            (None, Some(disc)) => Some(disc.clone()),
            (None, None) => (!self.x64).then(|| dir.join(BUILT_IN)),
        }
    }

    /// The configuration for the engine of a machine that has none yet.
    pub fn config(&self, dir: &Path) -> VmConfig {
        let guest = match (self.x64, self.media.is_some()) {
            (true, _) => "other-x64",
            (false, true) => "other-arm64",
            (false, false) => "alpine-arm64",
        };
        let mut config = VmConfig {
            format: FORMAT,
            id: self.id,
            name: self.name.clone(),
            description: String::new(),
            guest: guest.into(),
            arch: if self.x64 { Arch::X86_64 } else { Arch::Aarch64 },
            firmware: self.firmware(),
            accel: AccelChoice::Emulated,
            cpu: self.processors(),
            memory_mib: self.ram,
            disks: vec![Disk {
                id: "disk0".into(),
                file: self.disk(),
                bus: self.disk_bus(),
                independent: false,
                compressed: None,
            }],
            drives: Vec::new(),
            nics: Vec::new(),
            display: Default::default(),
            sound: false,
            usb: true,
            serial_ports: Vec::new(),
            options: Default::default(),
            saved_state: None,
            setup_volume: None,
            snapshots: Default::default(),
            unknown: Default::default(),
        };
        self.apply_profile(&mut config);
        config.display.adapter = self.graphics;
        self.put_disc(dir, &mut config);
        self.put_network(&mut config);
        config
    }

    fn firmware(&self) -> Firmware {
        if self.x64 && self.bios { Firmware::Bios } else { Firmware::Uefi }
    }

    fn processors(&self) -> Cpu {
        Cpu { sockets: 1, cores: self.cpus }
    }

    fn put_disc(&self, dir: &Path, config: &mut VmConfig) {
        config.unknown.insert(WAY_TO_START.into(), self.boot.into());
        let media = self.image(dir).map(|image| Media::Image(image.to_string_lossy().into_owned()));
        match config.drives.iter_mut().find(|d| d.kind == DriveKind::Disc) {
            Some(drive) => (drive.connect_at_power_on, drive.media) = (media.is_some(), media.unwrap_or(Media::None)),
            None => config.drives.extend(media.map(|media| MediaDrive::disc("cd0", media))),
        }
    }

    fn put_network(&self, config: &mut VmConfig) {
        if !self.network {
            config.nics.clear();
            return;
        }
        if config.nics.is_empty() {
            config.nics.push(Nic {
                id: "net0".into(),
                network: Network::Nat,
                model: self.adapter,
                mac: self.mac.clone(),
                connect_at_power_on: true,
                forwards: Vec::new(),
            });
        }
        let nic = &mut config.nics[0];
        nic.model = self.adapter;
        let before = std::mem::take(&mut nic.forwards);
        nic.forwards = self.forwards.iter().map(|f| f.for_guest(&before)).collect();
    }

    /// What a configuration says, which an agent may have made or changed. `known` is what the app knows about that
    /// machine, for what is in no configuration.
    pub fn of(config: &VmConfig, dir: &Path, file: Option<&Path>, known: Option<&Machine>) -> Self {
        let x64 = config.arch == Arch::X86_64;
        let mut machine = known.cloned().unwrap_or_else(|| Self::blank("", x64));
        (machine.id, machine.name, machine.x64) = (config.id, config.name.clone(), x64);
        machine.file = file.map(Path::to_owned);
        (machine.cpus, machine.ram) = (config.cpu.total(), config.memory_mib);
        // Earlier Android machines use Linux defaults even for non-Linux media.
        machine.profile = (file.is_some()
            || config.unknown.contains_key("emupilotMobileProfile")
            || !matches!(
                config.guest.as_str(),
                "linux-x64" | "linux-arm64" | "alpine-arm64" | "other-x64" | "other-arm64"
            ))
        .then(|| config.guest.clone());
        machine.graphics = config.display.adapter;
        machine.controller = None;
        machine.controller = config.disks.first().map(|disk| disk.bus).filter(|bus| *bus != machine.disk_bus());
        machine.bios = x64 && config.firmware == Firmware::Bios;
        let image = config.drives.iter().find(|d| d.kind == DriveKind::Disc).and_then(|d| match &d.media {
            Media::Image(path) => Some(PathBuf::from(path)),
            _ => None,
        });
        if let Some(image) = image {
            let is_ours = image.parent() == Some(dir);
            let id = image.file_stem().and_then(|stem| Uuid::parse_str(&stem.to_string_lossy()).ok());
            let is_built_in = is_ours && image.file_name().is_some_and(|name| name == BUILT_IN);
            machine.media = id.filter(|_| is_ours);
            machine.disc = (machine.media.is_none() && !is_built_in).then_some(image);
            let starts_kernel = config.unknown.get(WAY_TO_START).is_some_and(|way| *way == boot::KERNEL);
            machine.boot = if starts_kernel && is_built_in { boot::KERNEL } else { boot::MEDIA };
        } else if known.is_none_or(|m| m.image(dir).is_some()) {
            // What would be in the drive is remembered, for whoever wants to start from it again.
            machine.boot = boot::DISK;
        }
        machine.network = !config.nics.is_empty();
        if let Some(nic) = config.nics.first() {
            (machine.adapter, machine.mac) = (nic.model, nic.mac.clone());
            let forward = |f: &PortForward| Forward { host: f.host_port, guest: f.guest_port, udp: f.udp };
            machine.forwards = nic.forwards.iter().map(forward).collect();
        }
        if let Some(size) = config.disks.first().and_then(|disk| {
            let folder = file.and_then(Path::parent).unwrap_or(dir);
            size_of_disk(&folder.join(&disk.file))
        }) {
            machine.gib = size >> 30;
        }
        machine
    }

    /// Writes into the configuration what is different from `was`, which is what that says now.
    pub fn apply(&self, was: &Machine, dir: &Path, config: &mut VmConfig) {
        config.name.clone_from(&self.name);
        if self.cpus != was.cpus {
            config.cpu = self.processors();
        }
        config.memory_mib = self.ram;
        if self.profile != was.profile {
            self.apply_profile(config);
        }
        if self.disk_bus() != was.disk_bus()
            && let Some(disk) = config.disks.first_mut()
        {
            disk.bus = self.disk_bus();
        }
        if self.graphics != was.graphics {
            config.display.adapter = self.graphics;
        }
        if self.bios != was.bios {
            config.firmware = self.firmware();
        }
        if (self.boot, self.media, &self.disc) != (was.boot, was.media, &was.disc) {
            self.put_disc(dir, config);
        }
        let network = |m: &Machine| (m.network, m.adapter, m.forwards.clone());
        if network(self) != network(was) {
            self.put_network(config);
        }
    }

    /// This after somebody changed it in the app while agents changed the configuration, which made it `theirs`. Before
    /// that, both were like `before`. What was changed on both sides is as it is here.
    pub fn joined(&self, theirs: &Machine, before: &Machine) -> Machine {
        let fields = |m: &Machine| serde_json::to_value(m).unwrap_or_default();
        let (mut all, mine, before) = (fields(theirs), fields(self), fields(before));
        let (Some(all_fields), Some(mine)) = (all.as_object_mut(), mine.as_object()) else { return theirs.clone() };
        for name in before.as_object().into_iter().flatten().map(|(name, _)| name).chain(mine.keys()) {
            if mine.get(name) != before.get(name) {
                match mine.get(name) {
                    Some(value) => drop(all_fields.insert(name.clone(), value.clone())),
                    None => drop(all_fields.remove(name)),
                }
            }
        }
        serde_json::from_value(all).unwrap_or_else(|_| theirs.clone())
    }

    /// Suspended: it continues where it was, and its hardware cannot change until then.
    pub fn frozen(&self, dir: &Path) -> bool {
        VmConfig::load(&self.path(dir)).is_ok_and(|c| c.saved_state.is_some())
    }

    pub fn arch(&self) -> &'static str {
        if self.x64 { "x86_64" } else { "ARM64" }
    }

    pub fn boot_label(&self) -> &'static str {
        match (self.boot, self.x64, self.bios) {
            (boot::KERNEL, ..) => "Built-in Linux kernel",
            (boot::MEDIA, true, true) => "BIOS, installation media first",
            (boot::MEDIA, ..) => "UEFI, installation media first",
            (_, true, true) => "BIOS, disk only",
            _ => "UEFI, disk only",
        }
    }

    /// One line that says what it is made of.
    pub fn summary(&self) -> String {
        let memory =
            if self.ram.is_multiple_of(1024) { format!("{} GB", self.ram / 1024) } else { format!("{} MB", self.ram) };
        let cores = if self.cpus == 1 { "1 core".to_owned() } else { format!("{} cores", self.cpus) };
        format!("{} · {cores} · {memory} · {} GB disk", self.arch(), self.gib)
    }

    /// What stops it from starting, in words for the person who can change it.
    pub fn problem(&self, media: &[Iso]) -> Option<String> {
        let image = self.media.and_then(|id| media.iter().find(|m| m.id == id));
        if self.x64 && self.boot == boot::KERNEL {
            return Some("The built-in Linux kernel is for ARM64. Choose another way to boot.".into());
        }
        if let Some(disc) = self.disc.as_ref().filter(|_| self.boot == boot::MEDIA && self.media.is_none()) {
            return (!disc.exists()).then(|| {
                format!("The image in its drive is gone: {}. Choose another, or boot from disk.", disc.display())
            });
        }
        if self.x64 && self.boot == boot::MEDIA && self.media.is_none() {
            return Some(
                "A PC needs installation media of its own. Choose an x86_64 ISO under Installation media, or boot \
                 from disk."
                    .into(),
            );
        }
        if self.media.is_some() && image.is_none() && self.boot == boot::MEDIA {
            return Some("Its installation media was deleted. Choose another, or boot from disk.".into());
        }
        if let Some(image) = image
            && image.x64 != self.x64
            && self.boot == boot::MEDIA
        {
            return Some(format!("'{}' is for {}.", image.name, if image.x64 { "x86_64" } else { "ARM64" }));
        }
        None
    }
}

impl Forward {
    /// The same for the engine, with what `before` says about it.
    fn for_guest(&self, before: &[PortForward]) -> PortForward {
        let same = before.iter().find(|f| (f.host_port, f.guest_port, f.udp) == (self.host, self.guest, self.udp));
        same.cloned().unwrap_or_else(|| PortForward {
            udp: self.udp,
            host_ip: String::new(),
            host_port: self.host,
            guest_port: self.guest,
            description: String::new(),
        })
    }
}

/// How large the guest sees a disk, as the beginning of its file says.
fn size_of_disk(file: &Path) -> Option<u64> {
    let mut start = [0; 32];
    std::io::Read::read_exact(&mut fs::File::open(file).ok()?, &mut start).ok()?;
    let size = u64::from_be_bytes(start[24..].try_into().unwrap());
    (start[..4] == *b"QFI\xfb").then_some(size)
}

/// A Linux that a space can be made from, among many others.
pub struct Flavour {
    pub label: &'static str,
    pub detail: &'static str,
    /// The container image.
    pub source: &'static str,
    /// What a space of it is called.
    pub name: &'static str,
}

const fn flavour(label: &'static str, name: &'static str, source: &'static str, detail: &'static str) -> Flavour {
    Flavour { label, detail, source, name }
}

pub const FLAVOURS: [Flavour; 10] = [
    flavour("Debian", "debian", "debian:stable-slim", "The one most software is made for. Packages with apt."),
    flavour("Ubuntu", "ubuntu", "ubuntu:latest", "Newer than Debian, with long support. Packages with apt."),
    flavour("Alpine", "alpine", "alpine:latest", "The smallest, ready in seconds. Packages with apk."),
    flavour("Arch Linux ARM", "arch", "menci/archlinuxarm:latest", "Always the latest of everything. pacman."),
    flavour("Fedora", "fedora", "fedora:latest", "New technology early. Packages with dnf."),
    flavour("Kali", "kali", "kalilinux/kali-rolling:latest", "For security tests. Packages with apt."),
    flavour("openSUSE Tumbleweed", "tumbleweed", "opensuse/tumbleweed:latest", "Rolling and tested. zypper."),
    flavour("Void", "void", "ghcr.io/void-linux/void-musl:latest", "Independent and light. Packages with xbps."),
    flavour("Termux", "termux", "termux/termux-docker:aarch64", "Its packages, built for Android itself. pkg."),
    flavour("Python", "python", "python:slim", "Debian with the current Python."),
];

/// Where agents find the app at first, and how many ports above are tried when somebody else is there.
const PORT: u16 = 7337;
const PORTS: u16 = 10;

/// What the app remembers about itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Size of the letters in terminals compared to the usual one.
    pub letters: f32,
    /// How much more room displays get than suits the screen.
    pub room_for: f32,
    /// Agents may connect and use what is on this device.
    pub agents: bool,
    /// Also those on other devices in the network.
    pub network: bool,
    /// What an agent has to know.
    pub token: String,
    /// Where it connects.
    pub port: u16,
    /// What agents may do without a question.
    pub care: Care,
}

impl Default for Settings {
    fn default() -> Self {
        let (agents, network, care) = (false, false, Care::Ask);
        Self { letters: 1.0, room_for: 1.0, agents, network, token: new_token(), port: PORT, care }
    }
}

impl Settings {
    /// Makes a new token. `moves` when somebody else has the port, who hears the old token from every agent that comes.
    pub fn renew(&mut self, moves: bool) {
        self.token = new_token();
        if moves {
            self.port = PORT + (self.port.wrapping_sub(PORT) % PORTS + 1) % PORTS;
        }
    }
}

/// A secret that nobody can guess.
/// Keeps a file from everybody but the app, whatever Android does for its folder.
fn only_mine(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    let _ = path;
    Ok(())
}

fn new_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// What a file is that somebody shares with the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Image {
    /// A packaged OVF machine, with its disks in the same archive.
    Appliance,
    /// Something to install from.
    Disc,
    /// The disk of a computer, with what is installed on it.
    Disk,
}

impl Image {
    /// How much of a file says what it is.
    pub const START: usize = 65536;

    /// Looks at the beginning of a file. One that was made smaller is taken for a disk, because discs never are.
    pub fn of(start: &[u8]) -> Option<Self> {
        if start.get(257..262) == Some(b"ustar")
            && start[..100]
                .split(|&b| b == 0)
                .next()
                .is_some_and(|name| name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(b".ovf"))
        {
            return Some(Self::Appliance);
        }
        let blocks = start.get(32768..).unwrap_or_default().as_chunks::<2048>().0;
        if blocks.iter().any(|b| matches!(&b[1..6], b"CD001" | b"NSR02" | b"NSR03")) {
            return Some(Self::Disc);
        }
        const DISKS: [&[u8]; 8] = [
            b"QFI\xfb",
            b"KDMV",
            b"# Disk DescriptorFile",
            b"vhdxfile",
            b"conectix",
            &[0xfd, b'7', b'z', b'X', b'Z', 0],
            &[0x1f, 0x8b, 8],
            &[0x28, 0xb5, 0x2f, 0xfd],
        ];
        let is_virtual_box = start.get(64..68) == Some(&[0x7f, 0x10, 0xda, 0xbe]);
        // As it would be on a disk of glass and metal, with the mark that all have had since the first PC.
        let is_plain = start.get(510..512) == Some(&[0x55, 0xaa]);
        (DISKS.iter().any(|mark| start.starts_with(mark)) || is_virtual_box || is_plain).then_some(Self::Disk)
    }
}

/// An installation image that was copied into the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Iso {
    pub id: Uuid,
    pub name: String,
    pub x64: bool,
}

impl Iso {
    pub fn detect(&self, dir: &Path) -> Option<&'static catalog::Guest> {
        let label = iso::volume_label(&dir.join(self.file()));
        label
            .as_deref()
            .and_then(catalog::detect)
            .or_else(|| catalog::suggest(&self.name))
            .filter(|guest| (guest.arch == Arch::X86_64) == self.x64)
    }

    pub fn file(&self) -> String {
        format!("{}.iso", self.id)
    }
}

pub struct Library {
    pub dir: PathBuf,
    pub machines: Vec<Machine>,
    pub media: Vec<Iso>,
    /// Where the spaces are, and those that were there when somebody last looked.
    pub shelf: Shelf,
    pub spaces: Vec<Space>,
    pub settings: Settings,
    /// What went wrong when something was saved.
    pub failure: String,
    /// Something was saved, and whoever has the machines has to hear of it.
    pub touched: bool,
}

impl Default for Library {
    fn default() -> Self {
        Self::of(PathBuf::new())
    }
}

impl Library {
    /// One without anything in it.
    fn of(dir: PathBuf) -> Self {
        let (shelf, failure) = (Shelf::new(dir.join("spaces")), String::new());
        let (machines, media, spaces) = (Vec::new(), Vec::new(), Vec::new());
        Self { dir, machines, media, shelf, spaces, settings: Settings::default(), failure, touched: false }
    }

    /// Reads what is in `dir`. A new installation has the built-in machine.
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let list = dir.join("library.json");
        let machines: Vec<Machine> = if list.exists() {
            serde_json::from_slice(&fs::read(&list)?).context("The list of machines cannot be read")?
        } else {
            vec![Machine::alpine()]
        };
        let media = dir.join("media.json");
        let media: Vec<Iso> = if media.exists() { serde_json::from_slice(&fs::read(media)?)? } else { Vec::new() };
        let settings = dir.join("settings.json");
        let mut library = Self { machines, media, ..Self::of(dir.to_owned()) };
        match fs::read(&settings).ok().and_then(|text| serde_json::from_slice(&text).ok()) {
            Some(settings) => library.settings = settings,
            // The token is kept from the beginning, so that what was told to an agent stays true.
            None => library.save(),
        }
        library.adopt();
        library.look();
        Ok(library)
    }

    /// Finds out which spaces there are.
    pub fn look(&mut self) {
        self.spaces = self.shelf.list();
    }

    pub fn space(&self, name: &str) -> Option<&Space> {
        self.spaces.iter().find(|s| s.name == name)
    }

    /// Images from versions that kept no list of them get a name, and those that are gone leave the list.
    fn adopt(&mut self) {
        let before = self.media.clone();
        self.media.retain(|m| self.dir.join(m.file()).exists());
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let id = path.file_stem().and_then(|s| Uuid::parse_str(&s.to_string_lossy()).ok());
            if let (Some(id), Some("iso")) = (id, path.extension().and_then(|e| e.to_str()))
                && !self.media.iter().any(|m| m.id == id)
            {
                let user = self.machines.iter().find(|m| m.media == Some(id));
                let name = user.map_or_else(|| "Imported image".to_owned(), |m| format!("Image of {}", m.name));
                self.media.push(Iso { id, name, x64: user.is_some_and(|m| m.x64) });
            }
        }
        if self.media != before {
            self.save();
        }
    }

    pub fn machine(&self, id: Uuid) -> Option<&Machine> {
        self.machines.iter().find(|m| m.id == id)
    }

    pub fn save(&mut self) {
        self.touched = true;
        let write = |name: &str, bytes: serde_json::Result<Vec<u8>>| -> Result<()> {
            emupilot_machine::model::write_atomic(&self.dir.join(name), &bytes?)
        };
        let result = write("library.json", serde_json::to_vec_pretty(&self.machines))
            .and_then(|()| write("media.json", serde_json::to_vec_pretty(&self.media)))
            .and_then(|()| write("settings.json", serde_json::to_vec_pretty(&self.settings)))
            .and_then(|()| only_mine(&self.dir.join("settings.json")));
        if let Err(e) = result {
            self.failure = format!("Saving did not work: {e:#}");
        }
    }

    /// A name no other machine has: `Machine 3`, `Copy of Debian 2`.
    pub fn free_name(&self, wanted: &str) -> String {
        let taken = |name: &str| self.machines.iter().any(|m| m.name.eq_ignore_ascii_case(name));
        if !wanted.is_empty() && !taken(wanted) {
            return wanted.to_owned();
        }
        let stem = if wanted.is_empty() { "Machine" } else { wanted };
        (if wanted.is_empty() { 1 } else { 2 }..)
            .map(|n| format!("{stem} {n}"))
            .find(|n| !taken(n))
            .unwrap_or_else(|| stem.to_owned())
    }

    pub fn add(&mut self, machine: Machine) -> Uuid {
        let id = machine.id;
        self.machines.push(machine);
        self.save();
        id
    }

    pub fn snapshots(&self, machine: &Machine) -> Vec<Snapshot> {
        let mut all = VmConfig::load(&machine.path(&self.dir)).map(|c| c.snapshots.items).unwrap_or_default();
        all.sort_by_key(|s| std::cmp::Reverse(s.created));
        all
    }

    /// The machines that have this image in their drive.
    pub fn users_of(&self, media: Uuid) -> Vec<&str> {
        self.machines.iter().filter(|m| m.media == Some(media)).map(|m| m.name.as_str()).collect()
    }

    pub fn size_of(&self, media: &Iso) -> u64 {
        fs::metadata(self.dir.join(media.file())).map_or(0, |m| m.len())
    }

    /// Deletes an image that no machine needs.
    pub fn delete_media(&mut self, id: Uuid) -> Result<()> {
        let users = self.users_of(id);
        ensure!(users.is_empty(), "{} still uses this image. Take it out of its drive first.", users.join(", "));
        let Some(at) = self.media.iter().position(|m| m.id == id) else { return Ok(()) };
        let file = self.dir.join(self.media[at].file());
        if file.exists() {
            fs::remove_file(&file).with_context(|| format!("deleting {}", file.display()))?;
        }
        self.media.remove(at);
        self.save();
        Ok(())
    }
}

/// An image that was downloaded for a machine, and is kept for the next one.
#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub file: PathBuf,
    pub name: String,
    pub size: u64,
}

impl Library {
    /// Images that were downloaded, for the wizard here or by agents, by name.
    pub fn downloads(&self) -> Vec<Download> {
        let images = self.dir.join("images");
        let named = |file: &str, is_link: bool| -> Option<String> {
            // Those of distributions begin with the system, and those from links with a number for the link.
            let (stem, is_whole) = match file.split_once(".new").or(file.split_once(".partial")) {
                Some((stem, _)) => (stem, false),
                None => (file, true),
            };
            let name = if is_link {
                stem.split_once('-')?.1
            } else {
                READY
                    .iter()
                    .find(|ready| stem.strip_prefix(ready.guest).is_some_and(|rest| rest.starts_with('-')))?
                    .name
            };
            Some(if is_whole { name.to_owned() } else { format!("{name}, not complete") })
        };
        let files = |folder: PathBuf| fs::read_dir(folder).into_iter().flatten().flatten();
        let all = files(images.clone()).map(|f| (f, false)).chain(files(images.join("links")).map(|f| (f, true)));
        let mut all: Vec<Download> = all
            .filter_map(|(entry, is_link)| {
                let about = entry.metadata().ok().filter(|about| about.is_file())?;
                let name = named(&entry.file_name().into_string().ok()?, is_link)?;
                Some(Download { file: entry.path(), name, size: about.len() })
            })
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    /// Deletes one of them, unless a machine has it in its drive.
    pub fn delete_download(&mut self, file: &Path) -> Result<()> {
        let is_it = |drive: &MediaDrive| matches!(&drive.media, Media::Image(path) if Path::new(path) == file);
        let has_it = |m: &&Machine| VmConfig::load(&m.path(&self.dir)).is_ok_and(|c| c.drives.iter().any(is_it));
        let users: Vec<_> = self.machines.iter().filter(has_it).map(|m| m.name.as_str()).collect();
        ensure!(users.is_empty(), "{} still uses this image. Take it out of its drive first.", users.join(", "));
        if file.exists() {
            fs::remove_file(file).with_context(|| format!("deleting {}", file.display()))?;
        }
        Ok(())
    }
}

/// The resolution that suits a space of `wide` by `high` pixels with `density` pixels for each unit of Android.
/// Phones have so many pixels that a desktop drawn with all of them cannot be read, so the guest gets fewer, in
/// the shape of the space, and never fewer than a desktop needs.
pub fn fitting(wide: i32, high: i32, density: f32) -> (u32, u32) {
    let (w, h) = (wide as f32 / density, high as f32 / density);
    let mut scale = (640.0 / w.min(h).max(1.0)).max(1.0);
    if w.max(h) * scale > 1920.0 {
        scale = 1920.0 / w.max(h);
    }
    let even = |v: f32| ((v * scale).round() as u32 / 8 * 8).max(320);
    (even(w), even(h))
}

/// The resolution a machine starts with on a screen of that size: the one that fits when it is held sideways,
/// which is how desktops are made.
pub fn matched(wide: i32, high: i32, density: f32) -> (u32, u32) {
    let (w, h) = fitting(wide.max(high), wide.min(high), density);
    (w.clamp(800, 1920), h.clamp(600, 1200))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emupilot-android-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_of_earlier_versions_are_still_read() {
        let dir = folder("old");
        let old = r#"[{"id":"e3e990af-1007-4a09-984a-4d367a205812","name":"Alpine Linux","cpus":2,"ram":1024,"gib":2,
            "network":false,"mac":"52:54:00:00:00:01","media":null,"boot":0},
            {"id":"7f6c1a3e-8f0b-4b53-9d0c-0f3f6a3f0001","name":"x86_64 ISO 01","cpus":4,"ram":2048,"gib":16,
            "network":true,"mac":"52:54:00:00:00:02","media":"7f6c1a3e-8f0b-4b53-9d0c-0f3f6a3f0002","boot":1,
            "x64":true,"bios":true}]"#;
        fs::write(dir.join("library.json"), old).unwrap();
        fs::write(dir.join("7f6c1a3e-8f0b-4b53-9d0c-0f3f6a3f0002.iso"), b"image").unwrap();
        let library = Library::open(&dir).unwrap();
        assert_eq!(library.machines.len(), 2);
        assert_eq!((library.machines[1].adapter, library.machines[1].width), (NicModel::Virtio, 0));
        assert_eq!(library.machines[0].disk(), "alpine.qcow2");
        // The image that had no entry is found, and named after the machine that uses it.
        assert_eq!(library.media.len(), 1);
        assert!(library.media[0].x64 && library.media[0].name == "Image of x86_64 ISO 01", "{:?}", library.media);
        assert_eq!(Library::open(&dir).unwrap().media, library.media, "and it is remembered");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn custom_hardware_survives_a_boot_change() {
        let dir = folder("custom");
        for x64 in [false, true] {
            let mut pc = Machine::blank("Custom", x64);
            pc.select_guest(if x64 { "other-x64" } else { "other-arm64" }, 2, true);
            let mut custom = pc.clone();
            custom.controller = Some(DiskBus::Scsi);
            custom.graphics = Adapter::Virtio;
            let mut config = pc.config(&dir);
            custom.apply(&pc, &dir, &mut config);
            let installed = Machine { boot: boot::DISK, ..custom.clone() };
            installed.apply(&custom, &dir, &mut config);
            assert_eq!(config.disks[0].bus, DiskBus::Scsi);
            assert_eq!(config.display.adapter, Adapter::Virtio);
            assert_eq!(Machine::of(&config, &dir, None, Some(&installed)), installed);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_catalog_profile_survives_creation_editing_and_reopening() {
        let dir = folder("profiles");
        for guest in catalog::GUESTS {
            let pc = Machine { boot: boot::DISK, ..Machine::blank(guest.name, guest.arch == Arch::X86_64) };
            let mut selected = pc.clone();
            selected.select_guest(guest.id, 8, true);
            let mut edited = pc.config(&dir);
            selected.apply(&pc, &dir, &mut edited);
            for config in [selected.config(&dir), edited] {
                assert_eq!(config.guest, guest.id);
                assert_eq!(config.firmware, guest.firmware);
                assert_eq!(config.disks[0].bus, guest.disk_bus);
                assert_eq!(config.nics[0].model, guest.nic);
                assert_eq!(config.is_old_pc(), guest.old_pc);
                assert_eq!(config.usb, guest.usb != catalog::Usb::None);
                assert_eq!(emupilot_machine::plan::effective_adapter(&config), guest.adapter);
                assert_eq!(Machine::of(&config, &dir, None, Some(&selected)), selected);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detection_respects_architecture_existing_disks_and_manual_choices() {
        let dir = folder("detect");
        let image = |name: &str, x64| Iso { id: Uuid::new_v4(), name: name.into(), x64 };
        for (name, x64, expected) in [
            ("FreeBSD-14-amd64.iso", true, Some("freebsd-x64")),
            ("ubuntu-24.04-arm64.iso", false, Some("ubuntu-arm64")),
            ("windows_10_x64.iso", true, Some("windows10-x64")),
            ("ReactOS.iso", true, Some("reactos")),
            ("ubuntu-arm64.iso", true, None),
            ("custom.iso", false, None),
        ] {
            assert_eq!(image(name, x64).detect(&dir).map(|g| g.id), expected);
        }
        let mut pc = Machine::blank("test", true);
        let rescue = image("debian-amd64.iso", true);
        pc.controller = Some(DiskBus::Scsi);
        pc.detect_guest(&rescue, &dir, 2);
        assert_eq!(pc.controller, Some(DiskBus::Scsi));
        pc.controller = None;
        pc.graphics = Adapter::Virtio;
        pc.detect_guest(&rescue, &dir, 2);
        assert_eq!(pc.graphics, Adapter::Virtio);
        pc.graphics = Adapter::Auto;
        fs::write(dir.join(pc.disk()), b"disk").unwrap();
        pc.detect_guest(&rescue, &dir, 2);
        assert!(pc.profile.is_none());
        pc.select_guest("freebsd-arm64", 2, false);
        assert!(pc.profile.is_none());
        pc.select_guest("windows7-x64", 2, false);
        fs::remove_file(dir.join(pc.disk())).unwrap();
        pc.detect_guest(&rescue, &dir, 2);
        assert_eq!(pc.profile.as_deref(), Some("windows7-x64"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn xp_on_an_existing_pc_keeps_the_disk_and_uses_the_same_hardware_after_setup() {
        use emupilot_machine::{
            host::{Accel, Qemu},
            plan::{PlanInput, Sockets, command_line},
        };
        let dir = folder("xp");
        let image = Iso { id: Uuid::new_v4(), name: "setup.iso".into(), x64: true };
        let mut data = vec![0u8; 17 * 2048];
        let descriptor = &mut data[16 * 2048..];
        descriptor[..6].copy_from_slice(b"\x01CD001");
        descriptor[40..49].copy_from_slice(b"GRTMPVOL_");
        fs::write(dir.join(image.file()), data).unwrap();
        assert_eq!(image.detect(&dir).unwrap().id, "windows-xp");
        assert!(Iso { x64: false, ..image.clone() }.detect(&dir).is_none());
        assert!(
            Iso { name: "Windows XP Professional x64.iso".into(), id: Uuid::new_v4(), x64: true }
                .detect(&dir)
                .is_none()
        );
        let pc = Machine { media: Some(image.id), boot: boot::MEDIA, bios: true, ..Machine::blank("XP", true) };
        let mut config = pc.config(&dir);
        let disk = config.disks[0].file.clone();
        let mut xp = pc.clone();
        xp.select_guest("windows-xp", 4, false);
        xp.apply(&pc, &dir, &mut config);
        assert_eq!(Machine::of(&config, &dir, None, Some(&xp)), xp);
        assert_eq!(config.disks[0].file, disk);
        assert_eq!(config.nics[0].model, NicModel::Rtl8139);
        assert!(config.problems().is_empty(), "{:?}", config.problems());
        let line = command_line(&PlanInput {
            config: &config,
            qemu: &Qemu { dir: dir.clone(), version: (11, 1, 0) },
            accel: Accel::Tcg,
            sockets: &Sockets::new(&dir, config.id),
            run_dir: &dir,
            networks: &Default::default(),
            audio: "none",
            nvram: None,
            seed: None,
            restore: false,
            enter_firmware: false,
        })
        .join(" ");
        for part in ["-M pc,", "-cpu qemu32", "ide-hd,bus=ide.0", "ide-cd,bus=ide.1", "cirrus-vga"] {
            assert!(line.contains(part), "{line}");
        }
        assert!(!line.contains("ich9-ahci"));
        let installed = Machine { boot: boot::DISK, ..xp.clone() };
        installed.apply(&xp, &dir, &mut config);
        assert!(config.is_old_pc() && config.guest == "windows-xp");
        assert_eq!(config.drives[0].media, Media::None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn media_in_use_stays() {
        let dir = folder("media");
        let mut library = Library::open(&dir).unwrap();
        let image = Iso { id: Uuid::new_v4(), name: "debian.iso".into(), x64: false };
        fs::write(dir.join(image.file()), b"image").unwrap();
        library.media.push(image.clone());
        library.machines[0].media = Some(image.id);
        let refused = library.delete_media(image.id).unwrap_err().to_string();
        assert!(refused.contains("Alpine Linux"), "{refused}");
        library.machines[0].media = None;
        library.delete_media(image.id).unwrap();
        assert!(library.media.is_empty() && !dir.join(image.file()).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn downloads_in_use_stay() {
        let dir = folder("downloads");
        let mut library = Library::open(&dir).unwrap();
        assert!(library.downloads().is_empty());
        let links = dir.join("images/links");
        fs::create_dir_all(&links).unwrap();
        for name in ["debian-arm64-0123456789abcdef.qcow2", "x.list", "links/0123456789ab-tiny-1.iso"] {
            fs::write(dir.join("images").join(name), b"image").unwrap();
        }
        fs::write(links.join("ba9876543210-big.img.new.partial"), b"im").unwrap();
        let all = library.downloads();
        let names: Vec<_> = all.iter().map(|d| (&d.name[..], d.size)).collect();
        let debian = READY.iter().find(|ready| ready.guest == "debian-arm64").unwrap().name;
        assert_eq!(names, [(debian, 5), ("big.img, not complete", 2), ("tiny-1.iso", 5)]);
        let tiny = all[2].file.clone();
        let mut machine = Machine { disc: Some(tiny.clone()), ..Machine::blank("Tiny", true) };
        machine.boot = boot::MEDIA;
        machine.config(&dir).save(&machine.path(&dir)).unwrap();
        library.add(machine);
        assert!(library.delete_download(&tiny).unwrap_err().to_string().contains("Tiny still uses"));
        library.delete_download(&all[0].file).unwrap();
        assert_eq!(library.downloads().len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn spaces_are_found_and_named() {
        let dir = folder("spaces");
        let mut library = Library::open(&dir).unwrap();
        assert!(library.spaces.is_empty() && library.settings.token.len() == 64);
        let settings = library.settings.clone();
        fs::create_dir_all(library.shelf.root("debian")).unwrap();
        library.shelf.save(&Space { name: "debian".into(), source: "debian".into(), ..Space::default() }).unwrap();
        assert_eq!(
            (library.shelf.free_name("debian"), library.shelf.free_name("arch")),
            ("debian-2".into(), "arch".into())
        );
        library.look();
        assert_eq!(library.space("debian").unwrap().source, "debian");
        let again = Library::open(&dir).unwrap();
        assert_eq!((again.spaces.len(), &again.settings), (1, &settings), "the token stays the same");
        let mut settings = again.settings;
        let (token, port) = (settings.token.clone(), settings.port);
        settings.renew(false);
        assert!(settings.token != token && settings.port == port);
        let ports: Vec<_> = std::iter::repeat_with(|| (settings.renew(true), settings.port).1).take(11).collect();
        assert_eq!((ports[0], ports[8], ports[9], ports[10]), (port + 1, port + 9, port, port + 1));
        for flavour in &FLAVOURS {
            emupilot_space::space::check_name(flavour.name).unwrap();
            emupilot_space::images::Source::parse(flavour.source).unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_are_not_given_twice() {
        let mut library = Library { machines: vec![Machine::alpine()], ..Default::default() };
        assert_eq!(library.free_name(""), "Machine 1");
        assert_eq!(library.free_name("Debian"), "Debian");
        assert_eq!(library.free_name("alpine linux"), "alpine linux 2");
        library.machines.push(Machine::blank("Machine 1", false));
        assert_eq!(library.free_name(""), "Machine 2");
    }

    #[test]
    fn what_cannot_start_says_why() {
        let mut pc = Machine::blank("PC", true);
        assert_eq!(pc.problem(&[]), None, "a PC may boot from its disk without media");
        pc.boot = boot::MEDIA;
        assert!(pc.problem(&[]).unwrap().contains("x86_64 ISO"));
        let image = Iso { id: Uuid::new_v4(), name: "arm.iso".into(), x64: false };
        pc.media = Some(image.id);
        assert!(pc.problem(std::slice::from_ref(&image)).unwrap().contains("ARM64"));
        assert!(pc.problem(&[]).unwrap().contains("deleted"));
        assert_eq!(Machine::alpine().problem(&[]), None);
    }

    #[test]
    fn a_configuration_says_the_same_as_the_app() {
        let dir = folder("config");
        let image = Uuid::new_v4();
        let mut pc = Machine::blank("PC", true);
        (pc.bios, pc.boot, pc.media, pc.cpus) = (true, boot::MEDIA, Some(image), 3);
        pc.forwards = vec![Forward { host: 2222, guest: 22, udp: false }];
        let quiet = Machine { network: false, ..Machine::blank("Quiet", false) };
        let empty = Machine { media: None, ..pc.clone() };
        for machine in [Machine::alpine(), pc.clone(), quiet, empty, Machine { boot: boot::DISK, ..pc.clone() }] {
            let config = machine.config(&dir);
            assert_eq!(config.problems(), [""; 0], "{machine:?}");
            assert_eq!(Machine::of(&config, &dir, None, Some(&machine)), machine);
        }
        // An agent put another image into the drive, and somebody gave it more memory in the app.
        let mut config = pc.config(&dir);
        config.drives[0].media = Media::Image("/shared/other.iso".into());
        let theirs = Machine::of(&config, &dir, None, Some(&pc));
        assert_eq!((theirs.media, theirs.disc.as_deref()), (None, Some(Path::new("/shared/other.iso"))));
        let both = Machine { ram: 512, ..pc.clone() }.joined(&theirs, &pc);
        assert_eq!((both.ram, both.media, &both.disc), (512, None, &theirs.disc));
        both.apply(&theirs, &dir, &mut config);
        assert_eq!(Machine::of(&config, &dir, None, Some(&both)), both);
        assert!(both.problem(&[]).unwrap().contains("other.iso"));
        // Taking the disc out means that it starts from its disk, and what an agent said about a port stays.
        config.nics[0].forwards[0].description = "for an agent".into();
        let more = vec![pc.forwards[0], Forward { host: 5353, guest: 53, udp: true }];
        let changed = Machine { boot: boot::DISK, forwards: more, ..both.clone() };
        changed.apply(&both, &dir, &mut config);
        assert!(config.drives[0].media == Media::None && config.nics[0].forwards[0].description == "for an agent");
        assert_eq!(Machine::of(&config, &dir, None, Some(&changed)), changed);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shared_files_are_told_apart() {
        let mut start = vec![0; Image::START];
        assert_eq!(Image::of(&start), None);
        let mut tar = [0; 512];
        tar[..6].copy_from_slice(b"pc.ovf");
        tar[257..262].copy_from_slice(b"ustar");
        assert_eq!(Image::of(&tar), Some(Image::Appliance));
        assert_eq!(Image::of(b"QFI\xfb and more"), Some(Image::Disk));
        assert_eq!(Image::of(&[0xfd, b'7', b'z', b'X', b'Z', 0]), Some(Image::Disk));
        (start[510], start[511]) = (0x55, 0xaa);
        assert_eq!(Image::of(&start), Some(Image::Disk));
        // An ISO that also starts from a stick has the mark of a disk as well.
        start[32769..32774].copy_from_slice(b"CD001");
        assert_eq!(Image::of(&start), Some(Image::Disc));
        assert_eq!(Image::of(b"%PDF-1.7"), None);
    }

    #[test]
    fn ports_are_understood() {
        let forward = |host, guest, udp| Forward { host, guest, udp };
        assert_eq!(Forward::parse("2222:22").unwrap(), forward(2222, 22, false));
        assert_eq!(Forward::parse(" 8080 ").unwrap(), forward(8080, 8080, false));
        assert_eq!(Forward::parse("5353:53/udp").unwrap(), forward(5353, 53, true));
        assert!(Forward::parse("22:22").unwrap_err().to_string().contains("8022"));
        assert!(Forward::parse("ssh").is_err() && Forward::parse("0:5").is_err());
    }

    #[test]
    fn a_guest_gets_a_resolution_one_can_read() {
        // A phone of 1080 by 2400 pixels: the shape of the screen, with the height of a small desktop.
        let (w, h) = matched(1080, 2400, 2.625);
        assert_eq!(h, 640);
        assert!((1400..=1432).contains(&w), "{w}");
        // A tablet has room for every unit, and neither orientation changes the answer.
        assert_eq!(matched(2560, 1600, 2.0), (1280, 800));
        assert_eq!(matched(1600, 2560, 2.0), (1280, 800));
        // Nothing gets larger than a guest can draw quickly.
        let (w, h) = matched(3840, 2160, 1.0);
        assert!(w <= 1920 && h <= 1200, "{w}x{h}");
    }
}
