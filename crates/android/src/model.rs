//! The machines and installation media a device keeps, and what the app remembers about each.

use anyhow::{Context, Result, ensure};
use emupilot_core::{model::VmConfig, snapshot::Snapshot};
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Adapter {
    /// Fastest, for systems that have its driver: every current Linux.
    #[default]
    Virtio,
    /// An Intel card that Windows and most other systems know without help.
    E1000e,
}

impl Adapter {
    pub fn label(self) -> &'static str {
        match self {
            Adapter::Virtio => "VirtIO",
            Adapter::E1000e => "Intel e1000e",
        }
    }
}

/// A port of this device that leads to one of the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    pub host: u16,
    pub guest: u16,
}

impl Forward {
    /// Understands `2222:22`, and `8080` for the same port on both sides.
    pub fn parse(text: &str) -> Result<Self> {
        let (host, guest) = text.split_once(':').unwrap_or((text, text));
        let port = |text: &str| -> Result<u16> {
            let port: u16 = text.trim().parse().ok().context("Enter two ports such as 2222:22.")?;
            ensure!(port != 0, "Port 0 cannot be used.");
            Ok(port)
        };
        let forward = Self { host: port(host)?, guest: port(guest)? };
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
    pub adapter: Adapter,
    /// Resolution of the screen. Zero follows the screen of the device.
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub forwards: Vec<Forward>,
}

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
            adapter: if x64 { Adapter::E1000e } else { Adapter::Virtio },
            width: 0,
            height: 0,
            forwards: Vec::new(),
        }
    }

    /// The name its disk gets when it is created.
    pub fn disk(&self) -> String {
        if self.id == ALPINE { "alpine.qcow2".into() } else { format!("{}.qcow2", self.id) }
    }

    pub fn path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.ftvm", self.id))
    }

    /// Whether it was ever started, so that it has a disk whose size is settled.
    pub fn exists(&self, dir: &Path) -> bool {
        self.path(dir).exists() || dir.join(self.disk()).exists()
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
        format!("{}  ·  {cores}  ·  {memory}  ·  {} GB disk", self.arch(), self.gib)
    }

    /// What stops it from starting, in words for the person who can change it.
    pub fn problem(&self, media: &[Iso]) -> Option<String> {
        let image = self.media.and_then(|id| media.iter().find(|m| m.id == id));
        if self.x64 && self.boot == boot::KERNEL {
            return Some("The built-in Linux kernel is for ARM64. Choose another way to boot.".into());
        }
        if self.x64 && self.boot == boot::MEDIA && self.media.is_none() {
            return Some(
                "A PC needs installation media of its own. Share an x86_64 ISO from Files to EmuPilot, or boot \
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

/// An installation image that was copied into the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Iso {
    pub id: Uuid,
    pub name: String,
    pub x64: bool,
}

impl Iso {
    pub fn file(&self) -> String {
        format!("{}.iso", self.id)
    }
}

#[derive(Default)]
pub struct Library {
    pub dir: PathBuf,
    pub machines: Vec<Machine>,
    pub media: Vec<Iso>,
    /// What went wrong when something was saved.
    pub failure: String,
}

impl Library {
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
        let mut library = Self { dir: dir.to_owned(), machines, media, failure: String::new() };
        library.adopt();
        Ok(library)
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

    pub fn save(&mut self) {
        let write = |name: &str, bytes: serde_json::Result<Vec<u8>>| -> Result<()> {
            emupilot_machine::model::write_atomic(&self.dir.join(name), &bytes?)
        };
        let result = write("library.json", serde_json::to_vec_pretty(&self.machines))
            .and_then(|()| write("media.json", serde_json::to_vec_pretty(&self.media)));
        if let Err(e) = result {
            self.failure = format!("{e:#}");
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

    /// Adds a machine and says where it is in the list.
    pub fn add(&mut self, machine: Machine) -> usize {
        self.machines.push(machine);
        self.save();
        self.machines.len() - 1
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
        assert_eq!((library.machines[1].adapter, library.machines[1].width), (Adapter::Virtio, 0));
        assert_eq!(library.machines[0].disk(), "alpine.qcow2");
        // The image that had no entry is found, and named after the machine that uses it.
        assert_eq!(library.media.len(), 1);
        assert!(library.media[0].x64 && library.media[0].name == "Image of x86_64 ISO 01", "{:?}", library.media);
        assert_eq!(Library::open(&dir).unwrap().media, library.media, "and it is remembered");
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
    fn ports_are_understood() {
        assert_eq!(Forward::parse("2222:22").unwrap(), Forward { host: 2222, guest: 22 });
        assert_eq!(Forward::parse(" 8080 ").unwrap(), Forward { host: 8080, guest: 8080 });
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
