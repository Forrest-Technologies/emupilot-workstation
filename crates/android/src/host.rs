//! The machines of the library as the engine knows them: prepared, started, and worked on while they are off.

use crate::{
    app::{Live, Offline, Report},
    console::Guest,
    model::{Adapter, Iso, Machine, boot},
};
use android_activity::AndroidApp;
use anyhow::{Context, Result, ensure};
use emupilot_core::{
    host::{Host, Qemu},
    model::{Disk, DiskBus, Media, MediaDrive, VmConfig},
    prefs::Prefs,
    vm::{Env, Power, Session as Running, Vm},
};
use emupilot_machine::{
    display::Area,
    image::Images,
    keys::Key,
    model::{Network, Nic, NicModel, PortForward},
};
use jni::{
    JavaVM,
    objects::{JObject, JString},
};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
};
use uuid::Uuid;

/// What the serial line of the guest wrote, as a terminal shows it.
pub struct Terminal {
    parser: Mutex<vt100::Parser>,
    revision: AtomicU32,
    input: mpsc::SyncSender<Vec<u8>>,
}

impl Terminal {
    fn connect(child: &Running) -> Result<Arc<Self>> {
        let (mut stdin, mut stdout) = child.serial()?;
        let (input, typed) = mpsc::sync_channel::<Vec<u8>>(256);
        let parser = Mutex::new(vt100::Parser::new(24, 80, 2000));
        let terminal = Arc::new(Self { parser, revision: AtomicU32::new(0), input });
        let weak = Arc::downgrade(&terminal);
        std::thread::Builder::new().name("serial display".into()).spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(n) = stdout.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                let Some(terminal) = weak.upgrade() else { break };
                terminal.parser.lock().unwrap().process(&bytes[..n]);
                terminal.revision.fetch_add(1, Ordering::Release);
            }
        })?;
        std::thread::Builder::new().name("serial keyboard".into()).spawn(move || {
            for bytes in typed {
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        })?;
        Ok(terminal)
    }
}

/// A machine that runs, with what keeps it alive.
pub struct Session {
    pub vm: Arc<Vm>,
    pub guest: Arc<Attached>,
    /// Linux ends the guest with the thread that started it, which waits for this to be dropped.
    _parent: mpsc::Sender<()>,
    /// Only one guest runs at a time.
    _lock: File,
}

impl Session {
    pub fn has_ended(&self) -> bool {
        self.guest.running.qmp.is_closed() || self.guest.running.display.is_closed()
    }

    /// Does something to the running machine. This may take as long as the guest does.
    pub fn work(&self, work: Live) -> Report {
        let vm = &self.vm;
        let (result, said) = match work {
            Live::Pause => (vm.pause(), ""),
            Live::Resume => (vm.resume(), ""),
            Live::Restart => (vm.reset(), "Restarted."),
            Live::ShutDown => (vm.shut_down_guest(false), "The guest was asked to shut down."),
            Live::Suspend => (vm.suspend(), ""),
            Live::PowerOff => (vm.power_off(), ""),
            Live::Snapshot(name) => (vm.take_snapshot(&name, "", false), "The snapshot is taken."),
        };
        match result {
            Ok(()) => Report::Done(said.into()),
            Err(e) => Report::Failed(format!("{e:#}")),
        }
    }
}

/// The running machine as the console sees it.
pub struct Attached {
    terminal: Arc<Terminal>,
    running: Arc<Running>,
    vm: Arc<Vm>,
}

impl Guest for Attached {
    fn frame(&self) -> (Vec<u32>, usize, usize) {
        self.running.display.with_frame(|f| (f.read(&Area { x: 0, y: 0, w: f.width, h: f.height }), f.width, f.height))
    }
    fn size(&self) -> (usize, usize) {
        self.running.display.size()
    }
    fn updates(&self) -> u32 {
        self.running.display.updates()
    }
    fn is_absolute(&self) -> bool {
        self.running.display.is_absolute()
    }
    fn key(&self, key: Key, down: bool) {
        self.running.display.key(key.scancode, key.extended, down);
    }
    fn pointer(&self, x: usize, y: usize, buttons: u8) {
        self.running.display.pointer(x, y, buttons);
    }
    fn motion(&self, dx: i32, dy: i32, buttons: u8) {
        self.running.display.pointer_relative(dx, dy, buttons);
    }
    fn resize(&self, width: usize, height: usize) {
        let (width, height) = self.running.display.fit(width, height);
        self.running.display.request_size(width, height, 96);
    }
    fn terminal(&self, read: &mut dyn FnMut(&vt100::Screen)) {
        read(self.terminal.parser.lock().unwrap().screen());
    }
    fn terminal_updates(&self) -> u32 {
        self.terminal.revision.load(Ordering::Acquire)
    }
    fn send(&self, bytes: Vec<u8>) {
        let _ = self.terminal.input.try_send(bytes);
    }
    fn scroll_back(&self, rows: usize) -> usize {
        let mut parser = self.terminal.parser.lock().unwrap();
        parser.screen_mut().set_scrollback(rows);
        self.terminal.revision.fetch_add(1, Ordering::Release);
        parser.screen().scrollback()
    }
    fn is_paused(&self) -> bool {
        self.vm.power() == Power::Paused
    }
}

/// Where the app keeps its files, and the QEMU that came with it.
#[derive(Clone)]
pub struct Home {
    app: AndroidApp,
    root: PathBuf,
    /// The machines, their disks and the installation media.
    pub dir: PathBuf,
    lib: PathBuf,
}

impl Home {
    /// The folder of the machines, which exists whatever else is wrong.
    pub fn folder(app: &AndroidApp) -> Result<PathBuf> {
        Ok(app.internal_data_path().context("Android gave the app no storage of its own")?.join("preview-1"))
    }

    pub fn new(app: &AndroidApp) -> Result<Self> {
        let root = app.internal_data_path().context("Android gave the app no storage of its own")?;
        let dir = Self::folder(app)?;
        fs::create_dir_all(dir.join("keymaps"))?;
        // The Activity owns the global reference for as long as the app runs.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast())? };
        let mut env = vm.attach_current_thread()?;
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
        let info =
            env.call_method(&activity, "getApplicationInfo", "()Landroid/content/pm/ApplicationInfo;", &[])?.l()?;
        let lib = JString::from(env.get_field(info, "nativeLibraryDir", "Ljava/lang/String;")?.l()?);
        let lib: String = env.get_string(&lib)?.into();
        let home = Self { app: app.clone(), root, dir, lib: lib.into() };
        home.link()?;
        Ok(home)
    }

    /// QEMU asks for its libraries by names that a package cannot contain, so each gets a link with that name.
    fn link(&self) -> Result<()> {
        let mut aliases = String::new();
        let mut list = self.app.asset_manager().open(c"aliases").context("The package has no list of its libraries")?;
        list.read_to_string(&mut aliases)?;
        let links = self.root.join("links");
        fs::create_dir_all(&links)?;
        for name in aliases.lines() {
            ensure!(name.starts_with("lib") && !name.contains('/'), "'{name}' is no name for a library");
            let link = links.join(name);
            if link.is_symlink() {
                fs::remove_file(&link)?;
            }
            symlink(self.lib.join(format!("{name}.so")), link)?;
        }
        let _ = emupilot_machine::host::ANDROID_FILES.set(self.root.clone());
        Ok(())
    }

    /// Copies a file of the package to where QEMU looks for it, unless it is there.
    fn unpack(&self, name: &str) -> Result<()> {
        let missing = || format!("The package lacks {name}. Install the complete app again.");
        let mut asset = self.app.asset_manager().open(&CString::new(name)?).with_context(missing)?;
        let path = self.dir.join(name);
        if fs::metadata(&path).is_ok_and(|m| m.len() == asset.length() as u64) {
            return Ok(());
        }
        let partial = path.with_extension("partial");
        let mut file = File::create(&partial)?;
        ensure!(io::copy(&mut asset, &mut file)? == asset.length() as u64, "{name} was not copied completely");
        file.sync_all()?;
        fs::rename(partial, path)?;
        Ok(())
    }

    fn qemu(&self) -> Result<Qemu> {
        Qemu::locate(Some(&self.lib))
    }

    /// Makes sure the machine has everything it starts with: the files of the package, a disk, and a configuration
    /// that says what its settings say. Then opens it.
    fn open(&self, machine: &Machine) -> Result<Arc<Vm>> {
        ensure!(!machine.x64 || machine.boot != boot::KERNEL, "The built-in Linux kernel is for ARM64.");
        ensure!(
            !machine.x64 || machine.boot != boot::MEDIA || machine.media.is_some(),
            "A PC needs an x86_64 ISO of its own to start from."
        );
        let dir = &self.dir;
        let direct_linux = machine.boot == boot::KERNEL;
        let bios = machine.x64 && machine.bios;
        let mut files = vec!["keymaps/en-us", "efi-virtio.rom", "vgabios-virtio.bin"];
        if machine.x64 {
            files.extend(["edk2-x86_64-code.fd", "edk2-i386-vars.fd", "bios-256k.bin", "vgabios-stdvga.bin"]);
            files.extend(["kvmvapic.bin", "linuxboot_dma.bin", "efi-e1000e.rom"]);
        } else {
            files.extend(["edk2-aarch64-code.fd", "vmlinuz-lts", "initramfs-lts", "efi-e1000e.rom"]);
            if !direct_linux {
                files.push("edk2-arm-vars.fd");
            }
        }
        for name in files {
            self.unpack(name).with_context(|| format!("Copying {name}"))?;
        }
        let built_in = machine.media.is_none() && machine.boot != boot::DISK;
        if built_in && !fs::metadata(dir.join("alpine.iso")).is_ok_and(|m| m.len() == 432574464) {
            self.unpack("alpine.iso")?;
        }
        let qemu = self.qemu()?;
        let path = machine.path(dir);
        let disk = machine.disk();
        if !path.exists() && !dir.join(&disk).exists() {
            let images = Images { qemu: &qemu, folder: dir };
            let partial = format!("{}.partial", machine.id);
            images.create(&partial, machine.gib << 30, false)?;
            fs::rename(dir.join(partial), dir.join(&disk))?;
        }
        let guest = match (machine.x64, machine.media.is_some()) {
            (true, _) => "linux-x64",
            (false, true) => "linux-arm64",
            (false, false) => "alpine-arm64",
        };
        let mut config: VmConfig = serde_json::from_value(serde_json::json!({
            "format": emupilot_machine::model::FORMAT,
            "id": machine.id,
            "name": machine.name,
            "arch": if machine.x64 { "x86_64" } else { "aarch64" },
            "guest": guest,
            "firmware": if bios { "bios" } else { "uefi" },
            "accel": "emulated",
            "cpu": { "sockets": 1, "cores": machine.cpus },
            "memory_mib": machine.ram,
        }))?;
        if machine.boot != boot::DISK {
            let image = machine.media.map_or_else(|| "alpine.iso".to_owned(), |id| format!("{id}.iso"));
            ensure!(dir.join(&image).exists(), "The installation media of this machine was deleted.");
            config.drives.push(MediaDrive::disc("cd0", Media::Image(dir.join(image).to_string_lossy().into_owned())));
        }
        if machine.network {
            let forward = |f: &crate::model::Forward| PortForward {
                udp: false,
                host_ip: String::new(),
                host_port: f.host,
                guest_port: f.guest,
                description: String::new(),
            };
            config.nics.push(Nic {
                id: "net0".into(),
                network: Network::Nat,
                model: match machine.adapter {
                    Adapter::Virtio => NicModel::Virtio,
                    Adapter::E1000e => NicModel::E1000e,
                },
                mac: machine.mac.clone(),
                connect_at_power_on: true,
                forwards: machine.forwards.iter().map(forward).collect(),
            });
        }
        config.disks.push(Disk {
            id: "disk0".into(),
            file: disk,
            bus: if machine.x64 { DiskBus::Sata } else { DiskBus::Virtio },
            independent: false,
            compressed: None,
        });
        let way = serde_json::json!(machine.boot);
        config.unknown.insert("emupilotMobileBoot".into(), way.clone());
        if machine.width != 0 {
            (config.display.width, config.display.height) = (machine.width, machine.height);
        }
        if path.exists() {
            let mut existing = VmConfig::load(&path)?;
            ensure!(existing.arch == config.arch, "The kind of processor cannot change once a machine exists.");
            existing.name = config.name;
            // A suspended machine continues with the hardware it was suspended with.
            if existing.saved_state.is_none() {
                existing.firmware = config.firmware;
                existing.unknown.insert("emupilotMobileBoot".into(), way);
                existing.cpu = config.cpu;
                existing.memory_mib = config.memory_mib;
                existing.drives = config.drives;
                existing.nics = config.nics;
                existing.display.width = config.display.width;
                existing.display.height = config.display.height;
            }
            config = existing;
        }
        config.save(&path)?;
        let prefs = Prefs { qemu_dir: Some(self.lib.clone()), ..Prefs::default() };
        let env = Env {
            host: Host,
            run_dir: self.root.clone(),
            direct_linux,
            prefs: Mutex::new(prefs),
            sink: Box::new(|_| {}),
        };
        Vm::open(Arc::new(env), &path)
    }

    /// Starts a machine, or returns it to a snapshot and starts it from there.
    pub fn boot(&self, machine: &Machine, restore: Option<Uuid>, keep: mpsc::Sender<()>) -> Result<Session> {
        let lock = File::create(self.dir.join("session.lock"))?;
        lock.try_lock().ok().context("Another machine is still running. Only one runs at a time.")?;
        let vm = self.open(machine)?;
        if let Some(id) = restore {
            vm.go_to_snapshot(id)?;
        }
        if vm.session().is_none() {
            vm.power_on(false)?;
        }
        let running = vm.session().context("The guest stopped while it started")?;
        let terminal = Terminal::connect(&running)?;
        let guest = Arc::new(Attached { terminal, running, vm: vm.clone() });
        Ok(Session { vm, guest, _parent: keep, _lock: lock })
    }

    /// Works on a machine that is not running.
    pub fn work(&self, machine: &Machine, work: Offline) -> Report {
        let done = |text: &str| Ok(Report::Done(text.into()));
        let result = (|| -> Result<Report> {
            let vm = self.open(machine)?;
            match work {
                Offline::Snapshot(name) => {
                    vm.take_snapshot(&name, "", false)?;
                    done("The snapshot is taken.")
                }
                Offline::RenameSnapshot(id, name) => {
                    let all = vm.status().config.snapshots.items;
                    let description = all.into_iter().find(|s| s.id == id).map(|s| s.description).unwrap_or_default();
                    vm.rename_snapshot(id, &name, &description)?;
                    done("")
                }
                Offline::DeleteSnapshot(id) => {
                    vm.delete_snapshot(id)?;
                    done("The snapshot is deleted.")
                }
                Offline::Grow(gib) => {
                    vm.expand_disk("disk0", gib << 30)?;
                    Ok(Report::Grown(machine.id, gib))
                }
                Offline::Discard => {
                    let saved = vm.status().config.saved_state;
                    vm.edit(false, |c| c.saved_state = None)?;
                    if let Some(saved) = saved.filter(|s| !s.shared) {
                        let _ = fs::remove_file(self.dir.join(saved.file));
                    }
                    done("It starts fresh the next time.")
                }
                Offline::Delete => {
                    vm.delete_from_disk()?;
                    Ok(Report::Deleted(machine.id))
                }
                Offline::Duplicate(name) => {
                    ensure!(
                        vm.power() == Power::Off,
                        "A suspended machine cannot be copied. Start it and shut it down, or discard its saved state."
                    );
                    let config = vm.status().config;
                    let copy = Machine {
                        id: Uuid::new_v4(),
                        name,
                        mac: emupilot_machine::model::random_mac(),
                        ..machine.clone()
                    };
                    let source = config.disks.iter().find(|d| d.id == "disk0").context("It has no disk")?;
                    let qemu = self.qemu()?;
                    let images = Images { qemu: &qemu, folder: &self.dir };
                    // One file with everything the disk and its snapshots amount to now.
                    let partial = format!("{}.partial", copy.id);
                    let copied = images.convert(&source.file, &partial, "qcow2", "", &|_| {});
                    if let Err(e) =
                        copied.and_then(|()| Ok(fs::rename(self.dir.join(&partial), self.dir.join(copy.disk()))?))
                    {
                        let _ = fs::remove_file(self.dir.join(&partial));
                        return Err(e);
                    }
                    // What the firmware remembers, such as which system to start, belongs to the disk.
                    let settings = self.dir.join(vm.nvram_file());
                    if settings.exists() {
                        fs::copy(settings, self.dir.join(format!("{}.nvram", copy.id)))?;
                    }
                    Ok(Report::Duplicated(copy))
                }
            }
        })();
        result.unwrap_or_else(|e| Report::Failed(format!("{e:#}")))
    }
}

/// Copies an image that was shared with the app into the library, if it is one.
pub fn import(mut file: File, dir: &Path, name: String, x64: bool) -> Result<Iso> {
    let image = Iso { id: Uuid::new_v4(), name, x64 };
    let partial = dir.join(format!("{}.partial", image.id));
    let mut header = vec![0; 65536];
    file.read_exact(&mut header).context("This file is too short to be an installation image")?;
    let mut descriptors = header[32768..].as_chunks::<2048>().0.iter().map(|s| &s[1..6]);
    ensure!(
        descriptors.any(|id| matches!(id, b"CD001" | b"NSR02" | b"NSR03")),
        "This is no ISO image. Installation media are files that end in .iso."
    );
    let mut copy = || -> Result<()> {
        let mut out = File::create_new(&partial)?;
        out.write_all(&header)?;
        io::copy(&mut file, &mut out).context("The device may be out of space")?;
        out.sync_all()?;
        fs::rename(&partial, dir.join(image.file()))?;
        Ok(())
    };
    if let Err(e) = copy() {
        let _ = fs::remove_file(partial);
        return Err(e);
    }
    Ok(image)
}
