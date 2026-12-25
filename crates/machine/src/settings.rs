//! The file UEFI keeps its settings in.
use crate::host::Qemu;
use crate::model::{Arch, Firmware, VmConfig};
use std::path::PathBuf;

/// What a new settings file is made from.
#[derive(Debug, PartialEq)]
pub enum Template {
    /// A file that comes with QEMU.
    File(PathBuf),
    /// QEMU for Windows has none for PCs since 11.2.
    Blank(Vec<u8>),
}

/// `None` if the firmware of the machine has no such file.
pub fn template(config: &VmConfig, qemu: &Qemu) -> Option<Template> {
    let names: &[&str] = match (config.arch, config.firmware) {
        (_, Firmware::Bios) => return None,
        // The same file, which has the second name since QEMU 11.2.
        (Arch::Aarch64, _) => &["edk2-arm-vars.fd", "edk2-aarch64-vars.fd"],
        (Arch::X86_64, _) => &["edk2-i386-vars.fd"],
    };
    let files: Vec<_> = names.iter().map(|name| qemu.share(name)).collect();
    let found = files.iter().find(|file| file.is_file()).or(files.first()).cloned()?;
    Some(if config.arch == Arch::X86_64 && !found.is_file() { Template::Blank(blank()) } else { Template::File(found) })
}

/// Settings of a PC that was never turned on, in the layout that the 4 MB build of its firmware expects.
fn blank() -> Vec<u8> {
    const SIZE: usize = 0x84000;
    const BLOCK: u32 = 0x1000;
    /// Where the settings end, and the area begins that keeps them safe while they are changed.
    const SPARE: usize = 0x41000;
    let mut file = vec![0xFF; SIZE];
    let mut put = |at: usize, bytes: &[u8]| file[at..at + bytes.len()].copy_from_slice(bytes);

    // A firmware volume, whose 16 bit words add up to zero.
    const HEADER: usize = 0x48;
    let mut volume = [0; HEADER];
    volume[0x10..0x20].copy_from_slice(&uuid::uuid!("fff12b8d-7696-4c8b-a985-2747075b4f50").to_bytes_le());
    volume[0x20..0x28].copy_from_slice(&(SIZE as u64).to_le_bytes());
    volume[0x28..0x2C].copy_from_slice(b"_FVH");
    volume[0x2C..0x30].copy_from_slice(&0x0004_FEFF_u32.to_le_bytes());
    volume[0x30..0x32].copy_from_slice(&(HEADER as u16).to_le_bytes());
    volume[0x37] = 2;
    volume[0x38..0x3C].copy_from_slice(&(SIZE as u32 / BLOCK).to_le_bytes());
    volume[0x3C..0x40].copy_from_slice(&BLOCK.to_le_bytes());
    let sum = volume.as_chunks::<2>().0.iter().fold(0u16, |sum, word| sum.wrapping_add(u16::from_le_bytes(*word)));
    volume[0x32..0x34].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
    put(0, &volume);

    // The settings themselves: formatted, healthy and empty.
    put(HEADER, &uuid::uuid!("aaf32c78-947b-439a-a180-2e144ec37792").to_bytes_le());
    put(0x58, &(0x40000 - HEADER as u32).to_le_bytes());
    put(0x5C, &[0x5A, 0xFE, 0, 0, 0, 0, 0, 0]);

    put(SPARE, &uuid::uuid!("9e58292b-7c68-497d-a0ce-6500fd9f1b95").to_bytes_le());
    put(SPARE + 0x10, &0x642C_AF2C_u32.to_le_bytes());
    put(SPARE + 0x14, &[0xFE, 0xFF, 0xFF, 0xFF]);
    put(SPARE + 0x18, &0xFE0_u64.to_le_bytes());
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixtures::sample;
    use sha2::{Digest, Sha256};

    struct Folder(PathBuf);

    impl Folder {
        fn with(files: &[&str]) -> (Self, Qemu) {
            let dir = std::env::temp_dir().join(format!("emupilot-settings-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("share")).unwrap();
            for file in files {
                std::fs::write(dir.join("share").join(file), file).unwrap();
            }
            (Self(dir.clone()), Qemu { dir, version: (11, 2, 0) })
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn blank_settings_are_the_ones_older_releases_of_qemu_came_with() {
        let blank = blank();
        assert_eq!(blank.len(), 540_672);
        let hash: String = Sha256::digest(&blank).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hash, "5d2ac383371b408398accee7ec27c8c09ea5b74a0de0ceea6513388b15be5d1e");
    }

    #[test]
    fn finds_the_settings_of_every_release_of_qemu() {
        let arm = sample();
        let mut pc = sample();
        pc.arch = Arch::X86_64;
        let (_old, old) = Folder::with(&["edk2-arm-vars.fd", "edk2-i386-vars.fd"]);
        assert_eq!(template(&arm, &old), Some(Template::File(old.share("edk2-arm-vars.fd"))));
        assert_eq!(template(&pc, &old), Some(Template::File(old.share("edk2-i386-vars.fd"))));
        let (_new, new) = Folder::with(&["edk2-aarch64-vars.fd"]);
        assert_eq!(template(&arm, &new), Some(Template::File(new.share("edk2-aarch64-vars.fd"))));
        assert!(matches!(template(&pc, &new), Some(Template::Blank(_))));
        pc.firmware = Firmware::Bios;
        assert_eq!(template(&pc, &new), None);
    }
}
