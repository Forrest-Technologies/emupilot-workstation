use android_activity::AndroidApp;
use anyhow::{Context, Result, ensure};
use emupilot_core::{
    host::{Host, Qemu},
    model::{Disk, DiskBus, Media, MediaDrive, VmConfig},
    prefs::Prefs,
    vm::{Env, Session as DesktopSession, Vm},
};
use jni::{
    JavaVM,
    objects::{JObject, JString},
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};
use uuid::Uuid;

fn libraries(app: &AndroidApp) -> Result<PathBuf> {
    // The Activity owns the global reference for the lifetime of android_main.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast())? };
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let info = env.call_method(&activity, "getApplicationInfo", "()Landroid/content/pm/ApplicationInfo;", &[])?.l()?;
    let dir = JString::from(env.get_field(info, "nativeLibraryDir", "Ljava/lang/String;")?.l()?);
    let value: String = env.get_string(&dir)?.into();
    Ok(value.into())
}

fn unpack(app: &AndroidApp, dir: &Path, name: &str) -> Result<()> {
    let mut asset = app.asset_manager().open(&CString::new(name)?).with_context(|| format!("Missing {name}"))?;
    let path = dir.join(name);
    if fs::metadata(&path).is_ok_and(|m| m.len() == asset.length() as u64) {
        return Ok(());
    }
    let tmp = path.with_extension("partial");
    let mut file = File::create(&tmp)?;
    ensure!(io::copy(&mut asset, &mut file)? == asset.length() as u64, "Incomplete asset {name}");
    file.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}

pub struct Terminal {
    pub parser: Mutex<vt100::Parser>,
    pub revision: AtomicU32,
    input: std::sync::mpsc::SyncSender<Vec<u8>>,
}
impl Terminal {
    fn connect(child: &DesktopSession) -> Result<Arc<Self>> {
        let (mut stdin, mut stdout) = child.serial()?;
        let (input, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(256);
        let terminal =
            Arc::new(Self { parser: Mutex::new(vt100::Parser::new(24, 80, 500)), revision: AtomicU32::new(0), input });
        let weak = Arc::downgrade(&terminal);
        std::thread::Builder::new().name("serial display".into()).spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(n) = stdout.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                let Some(t) = weak.upgrade() else { break };
                t.parser.lock().unwrap().process(&bytes[..n]);
                t.revision.fetch_add(1, Ordering::Release);
            }
        })?;
        std::thread::Builder::new().name("serial keyboard".into()).spawn(move || {
            for bytes in rx {
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        })?;
        Ok(terminal)
    }
    pub fn send(&self, bytes: Vec<u8>) {
        let _ = self.input.try_send(bytes);
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Machine {
    pub id: Uuid,
    pub name: String,
    pub cpus: u32,
    pub ram: u64,
    pub gib: u64,
    pub network: bool,
    pub mac: String,
    pub media: Option<Uuid>,
    pub boot: u8,
    #[serde(default)]
    pub x64: bool,
    #[serde(default)]
    pub bios: bool,
}
impl Machine {
    pub fn new(index: usize) -> Self {
        let original = index == 0;
        Self {
            id: if original { Uuid::from_u128(0xe3e990af10074a09984a4d367a205812) } else { Uuid::new_v4() },
            name: if original { "Alpine Linux".into() } else { format!("Machine {index:02}") },
            cpus: 2,
            ram: 1024,
            gib: if original { 2 } else { 16 },
            network: false,
            mac: emupilot_machine::model::random_mac(),
            media: None,
            boot: 0,
            x64: false,
            bios: false,
        }
    }
    pub fn disk(&self) -> String {
        if self.id == Uuid::from_u128(0xe3e990af10074a09984a4d367a205812) {
            "alpine.qcow2".into()
        } else {
            format!("{}.qcow2", self.id)
        }
    }
    pub fn path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.ftvm", self.id))
    }
    pub fn frozen(&self, dir: &Path) -> bool {
        VmConfig::load(&self.path(dir)).is_ok_and(|c| c.saved_state.is_some())
    }
}
pub struct Session {
    pub terminal: Arc<Terminal>,
    pub vm: Arc<Vm>,
    inner: Arc<DesktopSession>,
    _parent: std::sync::mpsc::Sender<()>,
    _lock: File,
}
impl std::ops::Deref for Session {
    type Target = DesktopSession;
    fn deref(&self) -> &DesktopSession {
        &self.inner
    }
}
pub fn boot(
    app: &AndroidApp,
    machine: Machine,
    restore: Option<Uuid>,
    keep: std::sync::mpsc::Sender<()>,
) -> Result<Session> {
    let lib = libraries(app)?;
    let root = app.internal_data_path().context("No private storage")?;
    fs::create_dir_all(&root)?;
    let dir = root.join("preview-1");
    fs::create_dir_all(dir.join("keymaps"))?;
    let lock = File::create(dir.join("session.lock"))?;
    lock.try_lock().context("Another local session is active")?;
    ensure!(!machine.x64 || (machine.media.is_some() && machine.boot != 0), "PC guests require their own x86_64 ISO");
    let direct_linux = machine.boot == 0;
    let bios = machine.x64 && machine.bios;
    if machine.x64 {
        for name in [
            "edk2-x86_64-code.fd",
            "edk2-i386-vars.fd",
            "bios-256k.bin",
            "vgabios-stdvga.bin",
            "kvmvapic.bin",
            "linuxboot_dma.bin",
            "efi-e1000e.rom",
        ] {
            unpack(app, &dir, name).with_context(|| format!("Copying {name}"))?;
        }
    }
    for name in [
        "edk2-aarch64-code.fd",
        "keymaps/en-us",
        "efi-virtio.rom",
        "vgabios-virtio.bin",
        "vmlinuz-lts",
        "initramfs-lts",
    ] {
        unpack(app, &dir, name).with_context(|| format!("Copying {name}"))?;
    }
    if machine.media.is_none()
        && machine.boot != 2
        && !fs::metadata(dir.join("alpine.iso")).is_ok_and(|m| m.len() == 432574464)
    {
        unpack(app, &dir, "alpine.iso")
            .context("Install the full Preview 3 APK. The previous live image is missing.")?;
    }
    let mut aliases = String::new();
    app.asset_manager().open(c"aliases").context("No library map")?.read_to_string(&mut aliases)?;
    let links = root.join("links");
    fs::create_dir_all(&links)?;
    for name in aliases.lines() {
        ensure!(name.starts_with("lib") && !name.contains('/'), "Invalid library name");
        let dest = links.join(name);
        if dest.is_symlink() {
            fs::remove_file(&dest)?;
        }
        symlink(lib.join(format!("{name}.so")), dest)?;
    }
    let _ = emupilot_machine::host::ANDROID_FILES.set(root.clone());
    let qemu = Qemu::locate(Some(&lib))?;
    let path = machine.path(&dir);
    let disk = machine.disk();
    let disk = disk.as_str();

    if !path.exists() && !dir.join(disk).exists() {
        let images = emupilot_machine::image::Images { qemu: &qemu, folder: &dir };
        let tmp = format!("{}.partial", machine.id);
        images.create(&tmp, machine.gib << 30, false)?;
        fs::rename(dir.join(tmp), dir.join(disk))?;
    }
    let mut config: VmConfig = serde_json::from_value(serde_json::json!({
       "format":emupilot_machine::model::FORMAT,"id":machine.id,"name":machine.name,
       "arch":if machine.x64{"x86_64"}else{"aarch64"},"guest":if machine.x64{"linux-x64"}else if machine.media.is_some(){"linux-arm64"}else{"alpine-arm64"},"firmware":if bios{"bios"}else{"uefi"},"accel":"emulated","cpu":{"sockets":1,"cores":machine.cpus},"memory_mib":machine.ram
    }))?;
    if machine.boot != 2 {
        config.drives.push(MediaDrive::disc(
            "cd0",
            Media::Image(
                dir.join(machine.media.map_or_else(|| "alpine.iso".to_owned(), |id| format!("{id}.iso")))
                    .to_string_lossy()
                    .into_owned(),
            ),
        ));
    }
    if machine.network {
        use emupilot_machine::model::{Network, Nic, NicModel};
        config.nics.push(Nic {
            id: "net0".into(),
            network: Network::Nat,
            model: NicModel::Virtio,
            mac: machine.mac,
            connect_at_power_on: true,
            forwards: vec![],
        });
    }
    config.disks.push(Disk {
        id: "disk0".into(),
        file: disk.into(),
        bus: if machine.x64 { DiskBus::Sata } else { DiskBus::Virtio },
        independent: false,
        compressed: None,
    });
    config.unknown.insert("emupilotMobileBoot".into(), serde_json::json!(machine.boot));
    config.display.width = 1024;
    config.display.height = 768;
    if !direct_linux && !machine.x64 {
        unpack(app, &dir, "edk2-arm-vars.fd")?;
    }
    if path.exists() {
        let mut existing = VmConfig::load(&path)?;
        ensure!(existing.arch == config.arch, "Guest architecture cannot change after creation");
        if existing.saved_state.is_none() {
            existing.firmware = config.firmware;
            existing.unknown.insert("emupilotMobileBoot".into(), serde_json::json!(machine.boot));
            existing.cpu = config.cpu;
            existing.memory_mib = config.memory_mib;
            existing.drives = config.drives;
            existing.nics = config.nics;
        }
        config = existing;
    }
    config.save(&path)?;
    let prefs = Prefs { qemu_dir: Some(lib), ..Prefs::default() };
    let env =
        Arc::new(Env { host: Host, run_dir: root, direct_linux, prefs: Mutex::new(prefs), sink: Box::new(|_| {}) });
    let vm = Vm::open(env, &path)?;
    if let Some(id) = restore {
        vm.go_to_snapshot(id)?;
    }
    if vm.session().is_none() {
        vm.power_on(false)?;
    }
    let inner = vm.session().context("The guest exited during startup")?;
    let terminal = Terminal::connect(&inner)?;
    Ok(Session { vm, terminal, inner, _parent: keep, _lock: lock })
}
