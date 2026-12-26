//! Importing machines from VMware (`.vmx`), OVF/OVA packages and loose disk images, and writing OVF.
//!
//! The source is only read. Disks are converted to qcow2 next to the new configuration.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use crate::catalog::{self, Family, GUESTS, Guest};
use crate::compress::packed_name;
use crate::host::Qemu;
use crate::image::Images;
use crate::library::{NewDisk, NewVm, free_name};
use crate::model::{
    Arch, Cpu, Disk, DiskBus, Firmware, Media, Network, Nic, NicModel, VmConfig, file_stem_for, random_mac,
};

pub const DISK_EXTENSIONS: [&str; 8] = ["vmdk", "vhdx", "vhd", "vdi", "qcow2", "raw", "img", "brimg"];

/// What could be learned about a machine before copying anything.
#[derive(Debug, Clone)]
pub struct Import {
    pub name: String,
    pub guest: &'static Guest,
    pub firmware: Firmware,
    pub cpu: Cpu,
    pub memory_mib: u64,
    pub disks: Vec<ImportDisk>,
    pub networks: Vec<Network>,
    /// Things the user should know, such as devices that were left out.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ImportDisk {
    source: DiskSource,
    /// It came with a package, which holds everything that belongs to it.
    packaged: bool,
    pub bus: DiskBus,
}

#[derive(Debug, Clone)]
enum DiskSource {
    File(PathBuf),
    /// Byte range inside an OVA archive.
    Inside {
        archive: PathBuf,
        offset: u64,
        size: u64,
        name: String,
    },
}

impl Import {
    pub fn read(path: &Path) -> Result<Self> {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
        match extension.as_str() {
            "vmx" => read_vmx(path),
            "ovf" => {
                let folder = path.parent().unwrap_or(Path::new("."));
                let text = std::fs::read_to_string(path)?;
                read_ovf(&text, &|name| Some(DiskSource::File(folder.join(name))), &stem(path))
            }
            "ova" => {
                let entries = tar_entries(path)?;
                let (_, offset, size) = entries
                    .iter()
                    .find(|(name, ..)| name.to_ascii_lowercase().ends_with(".ovf"))
                    .context("The archive does not contain an OVF description.")?;
                let mut file = File::open(path)?;
                file.seek(SeekFrom::Start(*offset))?;
                let mut text = String::new();
                file.take((*size).min(16 << 20)).read_to_string(&mut text)?;
                let locate = |name: &str| {
                    let (name, offset, size) = entries.iter().find(|(n, ..)| n == name)?.clone();
                    Some(DiskSource::Inside { archive: path.to_owned(), offset, size, name })
                };
                read_ovf(&text, &locate, &stem(path))
            }
            e if DISK_EXTENSIONS.contains(&e) => {
                let guest = catalog::guest("other", Arch::HOST);
                Ok(Self {
                    name: stem(path),
                    guest,
                    firmware: guest.firmware,
                    cpu: Cpu { sockets: 1, cores: 2 },
                    memory_mib: 2048,
                    disks: vec![ImportDisk {
                        source: DiskSource::File(path.to_owned()),
                        packaged: false,
                        bus: guest.disk_bus,
                    }],
                    networks: vec![Network::Nat],
                    notes: vec!["Check the guest operating system and firmware type before powering on.".into()],
                })
            }
            _ => bail!("'{}' is not a supported virtual machine or disk format.", path.display()),
        }
    }

    /// Copies the disks and creates the VM below `parent`. `compress` keeps them compressed from the start.
    pub fn create(&self, qemu: &Qemu, parent: &Path, compress: bool, progress: &dyn Fn(f32)) -> Result<PathBuf> {
        let name = free_name(parent, &safe_name(&self.name));
        // `qemu-img` runs in this folder, where other relative paths mean something else.
        let folder = std::path::absolute(parent.join(&name))?;
        let spec = NewVm {
            firmware: self.firmware,
            cpu: self.cpu.clone(),
            memory_mib: self.memory_mib,
            disk: NewDisk::None,
            network: None,
            media: Media::None,
            ..NewVm::recommended(self.guest, &name, folder.clone(), self.cpu.total())
        };
        let path = spec.create(qemu)?;
        let result = (|| -> Result<()> {
            let mut config = VmConfig::load(&path)?;
            let images = Images { qemu, folder: &folder };
            let stem = file_stem_for(&name);
            for (index, disk) in self.disks.iter().enumerate() {
                let file = if index == 0 { format!("{stem}.qcow2") } else { format!("{stem}-disk{index}.qcow2") };
                let (from, temporary) = disk.source.materialize(&folder)?;
                let step = |p: f32| progress((index as f32 * 100.0 + p) / self.disks.len() as f32);
                let source = from.to_string_lossy();
                let compressed = compress.then(|| packed_name(&folder, &file));
                let foreign = || match images.inspect(&source)?.backing_filename.filter(|_| disk.packaged) {
                    Some(other) => bail!("It only holds the differences to another image, '{other}'."),
                    None => Ok(()),
                };
                let converted = foreign().and_then(|()| match &compressed {
                    Some(packed) => images.compress(&source, None, &file, packed, &step),
                    None => images.import(&source, &file, &step),
                });
                if temporary {
                    let _ = std::fs::remove_file(&from);
                }
                converted.with_context(|| format!("converting '{}'", from.display()))?;
                config.disks.push(Disk {
                    id: format!("disk{index}"),
                    file,
                    bus: disk.bus,
                    independent: false,
                    compressed,
                });
            }
            for (index, network) in self.networks.iter().enumerate() {
                config.nics.push(Nic {
                    id: format!("net{index}"),
                    network: network.clone(),
                    model: self.guest.nic,
                    mac: random_mac(),
                    connect_at_power_on: true,
                    forwards: Vec::new(),
                });
            }
            config.save(&path)
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(e);
        }
        Ok(path)
    }
}

impl DiskSource {
    fn materialize(&self, folder: &Path) -> Result<(PathBuf, bool)> {
        match self {
            DiskSource::File(path) if path.is_file() => Ok((path.clone(), false)),
            DiskSource::File(path) => bail!("The disk '{}' could not be found.", path.display()),
            DiskSource::Inside { archive, offset, size, name } => {
                let extension = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("vmdk");
                let target = folder.join(format!("import-{}.{extension}", Uuid::new_v4().simple()));
                let mut source = File::open(archive)?;
                source.seek(SeekFrom::Start(*offset))?;
                std::io::copy(&mut source.take(*size), &mut File::create(&target)?)?;
                Ok((target, true))
            }
        }
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn safe_name(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let cleaned: String = cleaned.chars().take(80).collect();
    let cleaned = cleaned.trim().trim_end_matches('.').to_owned();
    if crate::model::validate_name(&cleaned).is_ok() { cleaned } else { "Imported virtual machine".into() }
}

/// Picks the closest catalog entry for VMware's `guestOS` and OVF's operating system names.
fn match_guest(text: &str) -> &'static Guest {
    let t = text.to_ascii_lowercase().replace(['-', '_', ' '], "");
    let arm = t.contains("arm") || t.contains("aarch64");
    let known = [
        ("windows11", "windows11"),
        ("windows9", "windows10"),
        ("windows10", "windows10"),
        ("windows8", "windows8"),
        ("windows7", "windows7"),
        ("winxp", "windows-xp"),
        ("windowsxp", "windows-xp"),
        ("win2000", "windows-2000"),
        ("windows2000", "windows-2000"),
        ("win98", "windows-98"),
        ("win95", "windows-98"),
        ("winme", "windows-98"),
        ("windows98", "windows-98"),
        ("windows95", "windows-98"),
        ("dos", "dos"),
        ("solaris", "solaris"),
        ("windows2022", "windows-server-2022"),
        ("windows2019srvnext", "windows-server-2022"),
        ("windows2025", "windows-server-2025"),
        ("windows", "windows10"),
        ("ubuntu", "ubuntu"),
        ("debian", "debian"),
        ("fedora", "fedora"),
        ("rhel", "rhel"),
        ("redhat", "rhel"),
        ("centos", "rhel"),
        ("rocky", "rhel"),
        ("alma", "rhel"),
        ("opensuse", "opensuse"),
        ("freebsd", "freebsd"),
        ("openbsd", "openbsd"),
        ("netbsd", "netbsd"),
        ("haiku", "haiku"),
        ("reactos", "reactos"),
        ("templeos", "templeos"),
        ("linux", "linux"),
    ];
    let suffix = if arm { "arm64" } else { "x64" };
    let arch = if arm { Arch::Aarch64 } else { Arch::X86_64 };
    let id = known.iter().find(|(needle, _)| t.contains(needle)).map(|(_, id)| match *id {
        "windows7" if !t.contains("64") => "windows7-x86".to_owned(),
        // The older ones exist only for one kind of processor.
        id if GUESTS.iter().any(|g| g.id == id) => id.to_owned(),
        id => format!("{id}-{suffix}"),
    });
    let guest = catalog::guest(id.as_deref().unwrap_or("other"), arch);
    match guest.id.starts_with("other") && t.contains("windows") {
        true => catalog::guest(if arm { "windows11-arm64" } else { "windows10-x64" }, arch),
        false => guest,
    }
}

/// Windows cannot boot from a controller it has no driver for, and it has none for our SCSI and VirtIO.
fn boot_bus(guest: &Guest, firmware: Firmware, original: DiskBus) -> DiskBus {
    match original {
        DiskBus::Scsi | DiskBus::Virtio if guest.old_pc => DiskBus::Ide,
        DiskBus::Scsi | DiskBus::Virtio if guest.family == Family::Windows => DiskBus::Sata,
        DiskBus::Ide if guest.arch == Arch::Aarch64 || firmware == Firmware::UefiSecure => DiskBus::Sata,
        other => other,
    }
}

fn moved(from: DiskBus, to: DiskBus) -> Option<String> {
    (from != to)
        .then(|| format!("{} disks were moved to {}, which the guest can start from.", from.label(), to.label()))
}

fn parse_vmx(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().trim_matches('"').to_owned()))
        .collect()
}

fn read_vmx(path: &Path) -> Result<Import> {
    let text = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
    let vmx = parse_vmx(&text);
    let get = |key: &str| vmx.get(&key.to_ascii_lowercase()).map(String::as_str);
    let is_true = |key: &str| get(key).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if get("config.version").is_none() && get("displayname").is_none() {
        bail!("'{}' is not a VMware configuration file.", path.display());
    }
    let guest = match_guest(get("guestos").unwrap_or_default());
    let firmware = match get("firmware") {
        _ if guest.arch == Arch::Aarch64 => Firmware::Uefi,
        Some("efi") if is_true("uefi.secureboot.enabled") => Firmware::UefiSecure,
        Some("efi") => Firmware::Uefi,
        _ => Firmware::Bios,
    };
    let mut notes = Vec::new();
    let folder = path.parent().unwrap_or(Path::new("."));

    let mut disks = Vec::new();
    for (prefix, bus) in
        [("nvme", DiskBus::Nvme), ("sata", DiskBus::Sata), ("scsi", DiskBus::Scsi), ("ide", DiskBus::Ide)]
    {
        for key in vmx.keys().filter(|k| k.starts_with(prefix) && k.ends_with(".filename")) {
            let slot = key.trim_end_matches(".filename");
            let file = &vmx[key];
            let kind = get(&format!("{slot}.devicetype")).unwrap_or("disk").to_ascii_lowercase();
            if !is_true(&format!("{slot}.present"))
                || kind.contains("cdrom")
                || !file.to_ascii_lowercase().ends_with(".vmdk")
            {
                continue;
            }
            let chosen = boot_bus(guest, firmware, bus);
            notes.extend(moved(bus, chosen));
            disks.push(ImportDisk { source: DiskSource::File(folder.join(file)), packaged: false, bus: chosen });
        }
    }
    let mut networks = Vec::new();
    for index in 0..10 {
        if is_true(&format!("ethernet{index}.present")) {
            networks.push(match get(&format!("ethernet{index}.connectiontype")).unwrap_or("bridged") {
                "hostonly" => Network::HostOnly,
                "nat" => Network::Nat,
                _ => {
                    notes.push(format!("Network adapter {} now uses NAT.", index + 1));
                    Network::Nat
                }
            });
        }
    }
    if folder.join(format!("{}.vmsd", stem(path))).metadata().is_ok_and(|m| m.len() > 0) {
        notes.push("Only the current state was imported. Snapshots stay with the original.".into());
    }
    if is_true("vtpm.present") || vmx.keys().any(|k| k.starts_with("encryption.")) {
        notes.push(
            "The original has a virtual TPM or encryption. Suspend BitLocker in the guest before importing.".into(),
        );
    }
    let cpus = get("numvcpus").and_then(|v| v.parse().ok()).unwrap_or(1u32).max(1);
    let per_socket = get("cpuid.corespersocket").and_then(|v| v.parse().ok()).unwrap_or(1u32).clamp(1, cpus);
    notes.dedup();
    Ok(Import {
        name: get("displayname").map_or_else(|| stem(path), str::to_owned),
        guest,
        firmware,
        cpu: Cpu { sockets: cpus / per_socket, cores: per_socket },
        memory_mib: get("memsize").and_then(|v| v.parse().ok()).unwrap_or(1024),
        disks,
        networks,
        notes,
    })
}

fn read_ovf(text: &str, locate: &dyn Fn(&str) -> Option<DiskSource>, fallback_name: &str) -> Result<Import> {
    let doc = roxmltree::Document::parse(text).context("The OVF description is damaged")?;
    let named = |name: &'static str| doc.descendants().filter(move |n| n.tag_name().name() == name);
    // Attributes are namespaced (ovf:href); only their local names matter here.
    let attribute =
        |n: roxmltree::Node, name: &str| n.attributes().find(|a| a.name() == name).map(|a| a.value().to_owned());
    let child = |n: roxmltree::Node, name: &str| {
        n.children().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).map(|t| t.trim().to_owned())
    };

    let files: BTreeMap<_, _> =
        named("File").filter_map(|n| Some((attribute(n, "id")?, attribute(n, "href")?))).collect();
    let disk_files: BTreeMap<_, _> =
        named("Disk").filter_map(|n| Some((attribute(n, "diskId")?, attribute(n, "fileRef")?))).collect();
    let system = named("VirtualSystem").next().context("The package does not describe a virtual machine.")?;
    let os = named("OperatingSystemSection").next();
    let mut os_text = os.map(|n| {
        format!("{} {}", attribute(n, "osType").unwrap_or_default(), child(n, "Description").unwrap_or_default())
    });
    if os_text.as_deref().is_none_or(|t| t.trim().is_empty()) {
        os_text = child(system, "Name");
    }
    let guest = match_guest(&os_text.unwrap_or_default());
    let efi = text.contains("\"efi\"") || text.contains("firmware=\"EFI\"") || guest.arch == Arch::Aarch64;
    let firmware = if efi { Firmware::Uefi } else { Firmware::Bios };

    let mut notes = Vec::new();
    let mut controllers = BTreeMap::new();
    let (mut cpus, mut memory_mib) = (1, 1024);
    let mut drives = Vec::new();
    let mut networks = Vec::new();
    for item in named("Item").chain(named("StorageItem")).chain(named("EthernetPortItem")) {
        let number = || child(item, "VirtualQuantity").and_then(|v| v.parse::<u64>().ok());
        match child(item, "ResourceType").and_then(|t| t.parse::<u32>().ok()) {
            Some(3) => cpus = number().unwrap_or(1).clamp(1, 256) as u32,
            Some(4) => {
                let units = child(item, "AllocationUnits").unwrap_or_default().to_ascii_lowercase();
                let quantity = number().unwrap_or(1024);
                memory_mib = match units {
                    u if u.contains("2^30") || u.contains("gigabyte") => quantity << 10,
                    u if u.contains("2^10") || u.contains("kilobyte") => quantity >> 10,
                    _ => quantity,
                };
            }
            Some(5) => drop(controllers.insert(child(item, "InstanceID"), DiskBus::Ide)),
            Some(6) => drop(controllers.insert(child(item, "InstanceID"), DiskBus::Scsi)),
            Some(20) => {
                let nvme = child(item, "ResourceSubType").is_some_and(|s| s.to_ascii_lowercase().contains("nvme"));
                controllers.insert(child(item, "InstanceID"), if nvme { DiskBus::Nvme } else { DiskBus::Sata });
            }
            Some(10) => networks.push(Network::Nat),
            Some(17) => drives.push((child(item, "Parent"), child(item, "HostResource").unwrap_or_default())),
            _ => {}
        }
    }
    let mut disks = Vec::new();
    for (parent, resource) in drives {
        let id = resource.rsplit('/').next().unwrap_or_default();
        let href = disk_files.get(id).and_then(|f| files.get(f)).or_else(|| files.get(id));
        let Some(source) = href.filter(|h| is_plain_name(h)).and_then(|h| locate(h)) else {
            bail!("The package refers to a disk that is missing ({resource}).");
        };
        let original = controllers.get(&parent).copied().unwrap_or(guest.disk_bus);
        let bus = boot_bus(guest, firmware, original);
        notes.extend(moved(original, bus));
        disks.push(ImportDisk { source, packaged: true, bus });
    }
    notes.dedup();
    Ok(Import {
        name: child(system, "Name").unwrap_or_else(|| fallback_name.to_owned()),
        guest,
        firmware,
        cpu: Cpu { sockets: 1, cores: cpus },
        memory_mib,
        disks,
        networks,
        notes,
    })
}

/// A package must not be able to point outside its own folder.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', ':']) && name != ".." && name != "."
}

/// Name, data offset and size of every regular file in a tar archive.
fn tar_entries(path: &Path) -> Result<Vec<(String, u64, u64)>> {
    let mut file = File::open(path)?;
    let mut entries = Vec::new();
    let mut at = 0;
    let mut header = [0u8; 512];
    while file.seek(SeekFrom::Start(at)).is_ok() && file.read_exact(&mut header).is_ok() && header[0] != 0 {
        let text = |range: std::ops::Range<usize>| {
            String::from_utf8_lossy(header[range].split(|b| *b == 0).next().unwrap_or_default()).trim().to_owned()
        };
        // Sizes above 8 GB are stored in binary, marked by the top bit.
        let size = if header[124] & 0x80 != 0 {
            header[128..136].iter().fold(0u64, |n, b| n << 8 | *b as u64)
        } else {
            u64::from_str_radix(&text(124..136), 8).context("The archive is damaged.")?
        };
        if matches!(header[156], b'0' | 0) {
            entries.push((text(0..100), at + 512, size));
        }
        at = at
            .checked_add(512)
            .and_then(|a| a.checked_add(size.div_ceil(512) * 512))
            .context("The archive is damaged.")?;
    }
    if entries.is_empty() {
        bail!("'{}' is not an OVA archive.", path.display());
    }
    Ok(entries)
}

/// `disks` holds file name, file size and virtual size.
pub fn write(config: &VmConfig, disks: &[(String, u64, u64)]) -> String {
    let xml = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let name = xml(&config.name);
    let guest = catalog::guest(&config.guest, config.arch);
    // VMware's identifiers, which importers read from vmw:osType.
    let os = match (guest.family, config.arch, guest.id) {
        (_, Arch::Aarch64, id) if id.starts_with("windows") => "arm-windows11-64Guest",
        (Family::Linux, Arch::Aarch64, _) => "arm-other6xLinux64Guest",
        (_, Arch::Aarch64, _) => "arm-other-64Guest",
        (_, _, "windows11-x64") => "windows11_64Guest",
        (_, _, "windows8-x64") => "windows8_64Guest",
        (_, _, "windows7-x64") => "windows7_64Guest",
        (_, _, "windows7-x86") => "windows7Guest",
        (_, _, "windows-xp") => "winXPProGuest",
        (_, _, "windows-2000") => "win2000ProGuest",
        (_, _, "windows-98") => "win98Guest",
        (_, _, "dos") => "dosGuest",
        (Family::Windows, ..) => "windows9_64Guest",
        (Family::Linux, ..) => "other6xLinux64Guest",
        _ if guest.old_pc => "otherGuest",
        _ => "otherGuest64",
    };
    let ide = config.is_old_pc();
    let mut o = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    o.push_str(
        "<Envelope xmlns=\"http://schemas.dmtf.org/ovf/envelope/1\" xmlns:ovf=\"http://schemas.dmtf.org/ovf/envelope/1\" \
         xmlns:rasd=\"http://schemas.dmtf.org/wbem/wscim/1/cim-schema/2/CIM_ResourceAllocationSettingData\" \
         xmlns:vssd=\"http://schemas.dmtf.org/wbem/wscim/1/cim-schema/2/CIM_VirtualSystemSettingData\" \
         xmlns:vmw=\"http://www.vmware.com/schema/ovf\">\n  <References>\n",
    );
    for (i, (file, size, _)) in disks.iter().enumerate() {
        let _ = writeln!(o, "    <File ovf:id=\"file{i}\" ovf:href=\"{}\" ovf:size=\"{size}\"/>", xml(file));
    }
    o.push_str("  </References>\n  <DiskSection>\n    <Info>Virtual disks</Info>\n");
    for (i, (_, _, capacity)) in disks.iter().enumerate() {
        let _ = writeln!(
            o,
            "    <Disk ovf:diskId=\"disk{i}\" ovf:fileRef=\"file{i}\" ovf:capacity=\"{capacity}\" \
             ovf:format=\"http://www.vmware.com/interfaces/specifications/vmdk.html#streamOptimized\"/>"
        );
    }
    o.push_str(
        "  </DiskSection>\n  <NetworkSection>\n    <Info>Networks</Info>\n    <Network ovf:name=\"nat\">\n      \
         <Description>NAT network</Description>\n    </Network>\n  </NetworkSection>\n",
    );
    let _ = write!(
        o,
        "  <VirtualSystem ovf:id=\"vm\">\n    <Info>A virtual machine</Info>\n    <Name>{name}</Name>\n    \
         <OperatingSystemSection ovf:id=\"1\" vmw:osType=\"{os}\">\n      <Info>Guest operating system</Info>\n      \
         <Description>{}</Description>\n    </OperatingSystemSection>\n    <VirtualHardwareSection>\n      \
         <Info>Virtual hardware</Info>\n      <System>\n        <vssd:ElementName>Virtual Hardware Family</vssd:ElementName>\n        \
         <vssd:InstanceID>0</vssd:InstanceID>\n        <vssd:VirtualSystemIdentifier>{name}</vssd:VirtualSystemIdentifier>\n        \
         <vssd:VirtualSystemType>vmx-20</vssd:VirtualSystemType>\n      </System>\n",
        xml(guest.name)
    );
    let mut item = |fields: &[(&str, String)]| {
        o.push_str("      <Item>\n");
        for (k, v) in fields {
            let _ = writeln!(o, "        <rasd:{k}>{v}</rasd:{k}>");
        }
        o.push_str("      </Item>\n");
    };
    let s = |v: &str| v.to_owned();
    // The schema requires child elements in alphabetical order.
    item(&[
        ("AllocationUnits", s("hertz * 10^6")),
        ("ElementName", format!("{} virtual CPU(s)", config.cpu.total())),
        ("InstanceID", s("1")),
        ("ResourceType", s("3")),
        ("VirtualQuantity", config.cpu.total().to_string()),
    ]);
    item(&[
        ("AllocationUnits", s("byte * 2^20")),
        ("ElementName", format!("{} MB of memory", config.memory_mib)),
        ("InstanceID", s("2")),
        ("ResourceType", s("4")),
        ("VirtualQuantity", config.memory_mib.to_string()),
    ]);
    if ide {
        for channel in 0..2 {
            item(&[
                ("Address", channel.to_string()),
                ("ElementName", format!("IDE {channel}")),
                ("InstanceID", (3 + channel).to_string()),
                ("ResourceType", s("5")),
            ]);
        }
    } else {
        item(&[
            ("Address", s("0")),
            ("ElementName", s("SATA Controller")),
            ("InstanceID", s("3")),
            ("ResourceSubType", s("vmware.sata.ahci")),
            ("ResourceType", s("20")),
        ]);
    }
    for i in 0..disks.len() {
        let (controller, place) = if ide { (3 + i / 2, i % 2) } else { (3, i) };
        item(&[
            ("AddressOnParent", place.to_string()),
            ("ElementName", format!("Hard Disk {}", i + 1)),
            ("HostResource", format!("ovf:/disk/disk{i}")),
            ("InstanceID", (10 + i).to_string()),
            ("Parent", controller.to_string()),
            ("ResourceType", s("17")),
        ]);
    }
    let adapter = match config.nics.first().map(|nic| nic.model) {
        Some(NicModel::E1000 | NicModel::I82545em) => "E1000",
        Some(NicModel::Vmxnet3) => "VmxNet3",
        // Other programs have only this one for systems that old.
        Some(
            NicModel::Pcnet
            | NicModel::Rtl8139
            | NicModel::I82559er
            | NicModel::Tulip
            | NicModel::Ne2kPci
            | NicModel::Ne2kIsa,
        ) => "PCNet32",
        Some(NicModel::Virtio | NicModel::E1000e | NicModel::UsbNet | NicModel::Igb) | None => "E1000e",
    };
    for i in 0..config.nics.len() {
        item(&[
            ("AddressOnParent", i.to_string()),
            ("AutomaticAllocation", s("true")),
            ("Connection", s("nat")),
            ("ElementName", format!("Network Adapter {}", i + 1)),
            ("InstanceID", (40 + i).to_string()),
            ("ResourceSubType", s(adapter)),
            ("ResourceType", s("10")),
        ]);
    }
    if config.firmware != Firmware::Bios {
        o.push_str("      <vmw:Config ovf:required=\"false\" vmw:key=\"firmware\" vmw:value=\"efi\"/>\n");
    }
    o.push_str("    </VirtualHardwareSection>\n  </VirtualSystem>\n</Envelope>\n");
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixtures::sample;

    #[test]
    fn reads_a_vmware_configuration() {
        let dir = std::env::temp_dir().join(format!("emupilot-vmx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Old.vmx");
        std::fs::write(
            &path,
            "config.version = \"8\"\ndisplayName = \"Old: box\"\nguestOS = \"windows9-64\"\nmemsize = \"8192\"\n\
             numvcpus = \"4\"\ncpuid.coresPerSocket = \"2\"\nfirmware = \"efi\"\nscsi0:0.present = \"TRUE\"\n\
             scsi0:0.fileName = \"Old.vmdk\"\nsata0:1.present = \"TRUE\"\nsata0:1.deviceType = \"cdrom-image\"\n\
             sata0:1.fileName = \"x.iso\"\nethernet0.present = \"TRUE\"\nethernet0.connectionType = \"hostonly\"\n",
        )
        .unwrap();
        let import = Import::read(&path).unwrap();
        assert_eq!((import.guest.id, import.firmware), ("windows10-x64", Firmware::Uefi));
        assert_eq!((import.cpu.sockets, import.cpu.cores, import.memory_mib), (2, 2, 8192));
        assert_eq!(import.disks.len(), 1);
        assert_eq!(import.disks[0].bus, DiskBus::Sata);
        assert_eq!(import.networks, [Network::HostOnly]);
        assert_eq!(safe_name(&import.name), "Old_ box");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn our_own_ovf_reads_back() {
        let mut config = sample();
        config.name = "A & <B>".into();
        let text = write(&config, &[("a-disk1.vmdk".into(), 10, 1 << 30)]);
        let import = read_ovf(&text, &|n| Some(DiskSource::File(n.into())), "x").unwrap();
        assert_eq!(import.name, "A & <B>");
        assert_eq!((import.cpu.cores, import.memory_mib), (4, 4096));
        assert_eq!(import.guest.arch, Arch::Aarch64);
        assert_eq!(import.guest.family, Family::Linux);
        assert_eq!(import.disks.len(), 1);
        assert_eq!(import.networks.len(), config.nics.len());

        config.arch = Arch::X86_64;
        config.guest = "windows-xp".into();
        config.firmware = Firmware::Bios;
        config.disks[0].bus = DiskBus::Ide;
        let disks: Vec<_> = (0..3).map(|i| (format!("a-disk{i}.vmdk"), 10, 1 << 30)).collect();
        let text = write(&config, &disks);
        let import = read_ovf(&text, &|n| Some(DiskSource::File(n.into())), "x").unwrap();
        assert_eq!((import.guest.id, import.firmware), ("windows-xp", Firmware::Bios));
        assert!(import.disks.len() == 3 && import.disks.iter().all(|d| d.bus == DiskBus::Ide));
        assert!(import.notes.is_empty(), "{:?}", import.notes);
    }

    #[test]
    fn packages_cannot_reach_outside_their_folder() {
        let text = write(&sample(), &[("../../secret.vmdk".into(), 1, 1)]);
        assert!(read_ovf(&text, &|n| Some(DiskSource::File(n.into())), "x").is_err());
    }

    #[test]
    fn guest_names_are_matched() {
        for (text, id) in [
            ("arm-windows11-64", "windows11-arm64"),
            ("arm-ubuntu-64", "ubuntu-arm64"),
            ("windows2022srvNext-64", "windows-server-2022-x64"),
            ("Ubuntu_64", "ubuntu-x64"),
            ("solaris11-64", "solaris-x64"),
            ("winXPPro", "windows-xp"),
            ("win98", "windows-98"),
            ("windows7", "windows7-x86"),
            ("windows7-64", "windows7-x64"),
            ("vmkernel7", "other-x64"),
        ] {
            assert_eq!(match_guest(text).id, id, "{text}");
        }
    }
}
