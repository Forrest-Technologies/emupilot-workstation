//! Guest operating systems and the hardware each one works with out of the box.

use crate::model::{Adapter, Arch, DiskBus, Firmware, NicModel};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Windows,
    Linux,
    Other,
}

impl Family {
    pub const ALL: [Family; 3] = [Family::Windows, Family::Linux, Family::Other];

    pub fn label(self) -> &'static str {
        match self {
            Family::Windows => "Microsoft Windows",
            Family::Linux => "Linux",
            Family::Other => "Other",
        }
    }
}

/// Unattended setup formats we can generate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EasyInstall {
    None,
    Windows,
    /// cloud-init `autoinstall` on a CIDATA volume.
    Ubuntu,
    /// Kickstart on an OEMDRV volume.
    Kickstart,
}

/// The USB controllers a system has drivers for from the beginning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Usb {
    None,
    /// UHCI and EHCI, up to USB 2.
    Two,
    /// xHCI.
    Three,
}

#[derive(Debug, Clone, Copy)]
pub struct Guest {
    pub id: &'static str,
    pub name: &'static str,
    pub family: Family,
    pub arch: Arch,
    pub memory_mib: u64,
    pub min_memory_mib: u64,
    pub disk_gib: u64,
    pub cores: u32,
    pub firmware: Firmware,
    pub disk_bus: DiskBus,
    pub nic: NicModel,
    pub adapter: Adapter,
    pub usb: Usb,
    /// Wants the PC of the nineties, with IDE disks and ISA slots.
    pub old_pc: bool,
    /// Emulated processor for systems that cannot handle the one with everything that QEMU knows.
    pub processor: Option<&'static str>,
    pub easy_install: EasyInstall,
}

const fn linux(id: &'static str, name: &'static str, arch: Arch) -> Guest {
    Guest {
        id,
        name,
        family: Family::Linux,
        arch,
        memory_mib: 4096,
        min_memory_mib: 1024,
        disk_gib: 40,
        cores: 4,
        firmware: Firmware::Uefi,
        disk_bus: DiskBus::Virtio,
        nic: NicModel::Virtio,
        adapter: Adapter::Virtio,
        usb: Usb::Three,
        old_pc: false,
        processor: None,
        easy_install: EasyInstall::None,
    }
}

const fn other(id: &'static str, name: &'static str, arch: Arch) -> Guest {
    Guest { family: Family::Other, memory_mib: 2048, disk_gib: 20, ..linux(id, name, arch) }
}

/// A system from before 2006 or so, or one that a few people write in their free time.
const fn old_pc(id: &'static str, name: &'static str) -> Guest {
    Guest {
        memory_mib: 512,
        min_memory_mib: 4,
        disk_gib: 8,
        cores: 1,
        firmware: Firmware::Bios,
        disk_bus: DiskBus::Ide,
        nic: NicModel::Rtl8139,
        adapter: Adapter::Vga,
        usb: Usb::None,
        old_pc: true,
        ..other(id, name, Arch::X86_64)
    }
}

const fn old_windows(id: &'static str, name: &'static str, processor: &'static str) -> Guest {
    Guest {
        family: Family::Windows,
        min_memory_mib: 64,
        // The last one that these have a driver for.
        adapter: Adapter::Cirrus,
        usb: Usb::Two,
        processor: Some(processor),
        ..old_pc(id, name)
    }
}

const fn windows7(id: &'static str, name: &'static str) -> Guest {
    Guest {
        memory_mib: 2048,
        min_memory_mib: 1024,
        disk_gib: 40,
        cores: 2,
        firmware: Firmware::Bios,
        disk_bus: DiskBus::Sata,
        nic: NicModel::E1000,
        usb: Usb::Two,
        easy_install: EasyInstall::None,
        ..windows(id, name, Arch::X86_64)
    }
}

const fn windows(id: &'static str, name: &'static str, arch: Arch) -> Guest {
    Guest {
        id,
        name,
        family: Family::Windows,
        arch,
        memory_mib: 4096,
        min_memory_mib: 2048,
        disk_gib: 64,
        cores: 4,
        firmware: Firmware::Uefi,
        disk_bus: DiskBus::Nvme,
        nic: match arch {
            // Windows on ARM ships no Intel gigabit driver; VirtIO is the signed option.
            Arch::Aarch64 => NicModel::Virtio,
            Arch::X86_64 => NicModel::E1000e,
        },
        adapter: match arch {
            // Windows needs a linear framebuffer from the firmware until a GPU driver is installed.
            Arch::Aarch64 => Adapter::Ramfb,
            Arch::X86_64 => Adapter::Vga,
        },
        usb: Usb::Three,
        old_pc: false,
        processor: None,
        easy_install: EasyInstall::Windows,
    }
}

use Arch::{Aarch64 as A64, X86_64 as X64};

pub const GUESTS: &[Guest] = &[
    windows("windows11-arm64", "Windows 11 ARM64", A64),
    windows("windows11-x64", "Windows 11 x64", X64),
    Guest { disk_gib: 60, ..windows("windows10-x64", "Windows 10 x64", X64) },
    windows("windows-server-2025-x64", "Windows Server 2025", X64),
    windows("windows-server-2022-x64", "Windows Server 2022", X64),
    Guest { disk_gib: 60, easy_install: EasyInstall::None, ..windows("windows8-x64", "Windows 8.1 x64", X64) },
    windows7("windows7-x64", "Windows 7 x64"),
    windows7("windows7-x86", "Windows 7 32-bit"),
    Guest { disk_gib: 20, ..old_windows("windows-xp", "Windows XP", "qemu32") },
    Guest { memory_mib: 256, ..old_windows("windows-2000", "Windows 2000", "pentium3") },
    Guest {
        memory_mib: 128,
        min_memory_mib: 16,
        disk_gib: 4,
        nic: NicModel::Pcnet,
        usb: Usb::None,
        ..old_windows("windows-98", "Windows 95, 98 and Me", "pentium2")
    },
    Guest { easy_install: EasyInstall::Ubuntu, ..linux("ubuntu-arm64", "Ubuntu 64-bit ARM", A64) },
    linux("debian-arm64", "Debian 64-bit ARM", A64),
    Guest { easy_install: EasyInstall::Kickstart, ..linux("fedora-arm64", "Fedora 64-bit ARM", A64) },
    Guest { easy_install: EasyInstall::Kickstart, ..linux("rhel-arm64", "Red Hat Enterprise Linux 64-bit ARM", A64) },
    linux("opensuse-arm64", "openSUSE 64-bit ARM", A64),
    Guest {
        memory_mib: 1024,
        min_memory_mib: 256,
        disk_gib: 8,
        cores: 2,
        ..linux("alpine-arm64", "Alpine Linux ARM64", A64)
    },
    linux("linux-arm64", "Other Linux 64-bit ARM", A64),
    Guest { easy_install: EasyInstall::Ubuntu, ..linux("ubuntu-x64", "Ubuntu 64-bit", X64) },
    linux("debian-x64", "Debian 64-bit", X64),
    linux("arch-x64", "Arch Linux 64-bit", X64),
    linux("opensuse-x64", "openSUSE 64-bit", X64),
    Guest { easy_install: EasyInstall::Kickstart, ..linux("fedora-x64", "Fedora 64-bit", X64) },
    Guest { easy_install: EasyInstall::Kickstart, ..linux("rhel-x64", "Red Hat Enterprise Linux 64-bit", X64) },
    Guest { memory_mib: 1024, min_memory_mib: 256, disk_gib: 8, cores: 2, ..linux("alpine-x64", "Alpine Linux", X64) },
    linux("linux-x64", "Other Linux 64-bit", X64),
    other("freebsd-arm64", "FreeBSD 64-bit ARM", A64),
    // Its kernel panics on newer ones with an "FP exception in kernel".
    Guest { processor: Some("neoverse-n1"), ..other("openbsd-arm64", "OpenBSD 64-bit ARM", A64) },
    other("netbsd-arm64", "NetBSD 64-bit ARM", A64),
    other("freebsd-x64", "FreeBSD 64-bit", X64),
    other("openbsd-x64", "OpenBSD 64-bit", X64),
    other("netbsd-x64", "NetBSD 64-bit", X64),
    // It panics unless the processor is one that a Mac had.
    Guest {
        processor: Some("Skylake-Client-v4,vendor=GenuineIntel"),
        ..other("darwin-x64", "Darwin and PureDarwin 64-bit", X64)
    },
    Guest {
        disk_bus: DiskBus::Sata,
        nic: NicModel::E1000,
        adapter: Adapter::Vga,
        ..other("solaris-x64", "Solaris and illumos", X64)
    },
    Guest {
        disk_bus: DiskBus::Sata,
        nic: NicModel::E1000,
        adapter: Adapter::Vga,
        ..other("haiku-x64", "Haiku 64-bit", X64)
    },
    Guest { nic: NicModel::E1000, usb: Usb::Two, ..old_pc("reactos", "ReactOS") },
    // It has no network of its own. The ones that were written for it and its descendants drive this adapter.
    Guest { min_memory_mib: 512, memory_mib: 2048, nic: NicModel::Pcnet, ..old_pc("templeos", "TempleOS") },
    Guest {
        memory_mib: 64,
        disk_gib: 2,
        nic: NicModel::Pcnet,
        processor: Some("pentium"),
        ..old_pc("dos", "MS-DOS and FreeDOS")
    },
    old_pc("other-old-pc", "Other, on an older PC"),
    Guest {
        memory_mib: 1024,
        min_memory_mib: 64,
        disk_gib: 8,
        cores: 1,
        ..other("other-arm64", "Other 64-bit ARM", A64)
    },
    Guest {
        memory_mib: 1024,
        min_memory_mib: 64,
        disk_gib: 8,
        cores: 1,
        firmware: Firmware::Bios,
        disk_bus: DiskBus::Sata,
        nic: NicModel::E1000e,
        adapter: Adapter::Vga,
        ..other("other-x64", "Other 64-bit", X64)
    },
];

/// Unknown ids (from a newer version, or hand-edited) fall back to the generic entry for the architecture.
pub fn guest(id: &str, arch: Arch) -> &'static Guest {
    let fallback = if arch == A64 { "other-arm64" } else { "other-x64" };
    GUESTS.iter().find(|g| g.id == id).or_else(|| GUESTS.iter().find(|g| g.id == fallback)).unwrap()
}

/// Identifies installation media from its ISO 9660 volume label.
pub fn detect(volume_label: &str) -> Option<&'static Guest> {
    let label = volume_label.to_ascii_uppercase();
    let has = |needle: &str| label.contains(needle);
    let arm = has("ARM64") || has("AARCH64") || has("A64");
    let pick = |arm_id: &str, x64_id: &str| GUESTS.iter().find(|g| g.id == if arm { arm_id } else { x64_id });

    // Microsoft media: CCCOMA_A64FRE_EN-US_DV9, SSS_X64FREE_EN-US_DV9, CPBA_X64FRE_EN-US_DV9 ...
    if has("A64FRE") {
        return pick("windows11-arm64", "");
    }
    // Older discs say the version in a code of their own: GRMCPRXFRER_EN_DVD, WXPVOL_EN, W2PFPP_EN.
    let starts = |codes: &[&str]| codes.iter().any(|c| label.starts_with(c));
    let older = [
        (label.starts_with("IR") && has("X64FRE"), "windows8-x64"),
        (starts(&["GRMC"]) && has("XFRE"), "windows7-x64"),
        (starts(&["GRMC"]), "windows7-x86"),
        (starts(&["WXP", "GRTMP"]), "windows-xp"),
        (starts(&["W2P", "W2S", "W2A"]), "windows-2000"),
        (starts(&["WIN95", "WIN98", "WINME", "WIN_98", "WIN_95"]), "windows-98"),
        (has("TEMPLEOS"), "templeos"),
        (has("FREEDOS") || starts(&["FD12", "FD13", "FD14"]), "dos"),
        (has("REACTOS"), "reactos"),
        (has("HAIKU"), "haiku-x64"),
        (has("SOLARIS") || has("OPENINDIANA") || has("OMNIOS"), "solaris-x64"),
    ];
    if let Some((_, id)) = older.iter().find(|(is_it, _)| *is_it) {
        return pick("", id);
    }
    if has("X64FRE") {
        let id = if label.starts_with("SSS") || label.starts_with("SERVER") {
            "windows-server-2025-x64"
        } else {
            "windows11-x64"
        };
        return GUESTS.iter().find(|g| g.id == id);
    }
    if has("UBUNTU") {
        return pick("ubuntu-arm64", "ubuntu-x64");
    }
    if has("DEBIAN") {
        return pick("debian-arm64", "debian-x64");
    }
    if has("FEDORA") {
        return pick("fedora-arm64", "fedora-x64");
    }
    if has("RHEL") || has("ALMALINUX") || has("ROCKY") || has("CENTOS") {
        return pick("rhel-arm64", "rhel-x64");
    }
    if has("OPENSUSE") || has("SUSE") {
        return pick("opensuse-arm64", "opensuse-x64");
    }
    if label.starts_with("ARCH_2") {
        return pick("", "arch-x64");
    }
    if has("ALPINE") {
        return pick("alpine-arm64", "alpine-x64");
    }
    if has("FREEBSD") {
        return pick("freebsd-arm64", "freebsd-x64");
    }
    if has("OPENBSD") {
        return pick("openbsd-arm64", "openbsd-x64");
    }
    if has("NETBSD") {
        return pick("netbsd-arm64", "netbsd-x64");
    }
    None
}

/// A suggestion for manual setup when the ISO label is missing or ambiguous.
/// Never use filenames to enable unattended installation.
pub fn suggest(filename: &str) -> Option<&'static Guest> {
    let name = filename.to_ascii_lowercase();
    let words: Vec<_> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty()).collect();
    let has = |tokens: &[&str]| words.iter().any(|word| tokens.contains(word));
    let arm = has(&["aarch64", "arm64"]);
    let x64 = has(&["amd64", "x64"]) || name.contains("x86_64");
    let x86 = !x64 && has(&["x86", "i386", "i686", "32bit"]);
    let title = format!(" {} ", words.join(" "));
    let guest = detect(&name).or_else(|| {
        GUESTS.iter().find(|g| {
            let base = g.name.to_ascii_lowercase();
            let base = base.trim_end_matches(" x64").trim_end_matches(" 32-bit");
            if g.id.ends_with("-x86") && !x86 || g.id.ends_with("-x64") && x86 {
                return false;
            }
            title.contains(&format!(" {base} ")) || words.contains(&g.id)
        })
    })?;
    if arm && guest.arch != A64 || (x64 || x86) && guest.arch != X64 || x64 && guest.processor == Some("qemu32") {
        return None;
    }
    Some(guest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_suggestions_respect_architecture() {
        let id = |name| suggest(name).map(|g| g.id);
        assert_eq!(id("windows_7_x86.iso"), Some("windows7-x86"));
        assert_eq!(id("windows_7_x64.iso"), Some("windows7-x64"));
        assert_eq!(id("Windows XP Professional x64.iso"), None);
        assert_eq!(id("en_windows_xp_professional_sp3.iso"), Some("windows-xp"));
        assert_eq!(id("debian-13-arm64.iso"), Some("debian-arm64"));
        assert_eq!(id("custom.iso"), None);
    }

    #[test]
    fn ids_are_unique_and_firmware_is_bootable() {
        for (i, g) in GUESTS.iter().enumerate() {
            assert!(GUESTS[i + 1..].iter().all(|o| o.id != g.id), "duplicate {}", g.id);
            assert!(g.arch == X64 || g.firmware == Firmware::Uefi, "{} cannot boot", g.id);
            assert!(g.min_memory_mib <= g.memory_mib);
            assert!(DiskBus::choices(g.arch).contains(&g.disk_bus), "{}", g.id);
            assert!(NicModel::choices(g.arch).contains(&g.nic), "{}", g.id);
            assert!(Adapter::choices(g.arch).contains(&g.adapter), "{}", g.id);
            assert!(!g.old_pc || g.arch == X64, "{}", g.id);
        }
    }

    #[test]
    fn recognises_common_install_media() {
        let id = |label| detect(label).map(|g| g.id);
        assert_eq!(id("CCCOMA_A64FRE_EN-US_DV9"), Some("windows11-arm64"));
        assert_eq!(id("CCCOMA_X64FRE_EN-US_DV9"), Some("windows11-x64"));
        assert_eq!(id("SSS_X64FREE_EN-US_DV9"), Some("windows-server-2025-x64"));
        assert_eq!(id("Ubuntu 24.04.1 LTS arm64"), Some("ubuntu-arm64"));
        assert_eq!(id("Ubuntu 24.04.1 LTS amd64"), Some("ubuntu-x64"));
        assert_eq!(id("Debian 13.0.0 arm64 n"), Some("debian-arm64"));
        assert_eq!(id("Fedora-S-dvd-aarch64-43"), Some("fedora-arm64"));
        assert_eq!(id("alpine-virt 3.22.0 aarch64"), Some("alpine-arm64"));
        assert_eq!(id("IR5_CPBA_X64FREV_EN-US_DV9"), Some("windows8-x64"));
        assert_eq!(id("GRMCPRXFRER_EN_DVD"), Some("windows7-x64"));
        assert_eq!(id("GRMCULFRER_EN_DVD"), Some("windows7-x86"));
        assert_eq!(id("GRTMPVOL_EN"), Some("windows-xp"));
        assert_eq!(id("WIN98 SE"), Some("windows-98"));
        assert_eq!(id("OpenBSD/arm64   7.8 Install CD"), Some("openbsd-arm64"));
        assert_eq!(id("ARCH_202612"), Some("arch-x64"));
        assert_eq!(id("MY_BACKUP"), None);
    }

    #[test]
    fn unknown_guest_falls_back_by_architecture() {
        assert_eq!(guest("nope", A64).id, "other-arm64");
        assert_eq!(guest("nope", X64).id, "other-x64");
    }
}
