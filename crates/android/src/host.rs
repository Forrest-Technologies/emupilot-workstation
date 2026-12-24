use android_activity::AndroidApp;
use anyhow::{Context, Result, ensure};
use emupilot_machine::{
    display::{Display, Route},
    host::{Accel, Qemu},
    model::{Disk, DiskBus, Media, MediaDrive, VmConfig},
    plan::{PlanInput, Sockets, command_line},
    prefs::Networks,
    qmp::Qmp,
};
use jni::{
    JavaVM,
    objects::{JObject, JString},
};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    os::unix::{fs::symlink, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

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

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub struct Session {
    pub display: Display,
    pub qmp: Arc<Qmp>,
    _process: OwnedChild,
    _parent: std::sync::mpsc::Sender<()>,
}

pub fn boot(app: &AndroidApp, keep: std::sync::mpsc::Sender<()>) -> Result<Session> {
    let lib = libraries(app)?;
    let root = app.internal_data_path().context("No private storage")?;
    fs::create_dir_all(&root)?;
    let dir = root.join("preview-1");
    fs::create_dir_all(dir.join("keymaps"))?;
    for name in ["edk2-aarch64-code.fd", "keymaps/en-us", "efi-virtio.rom", "vgabios-virtio.bin", "alpine.iso"] {
        unpack(app, &dir, name).with_context(|| format!("Copying {name}"))?;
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
    let command = |binary: PathBuf| {
        let mut c = Command::new(binary);
        c.current_dir(&dir)
            .env("HOME", &root)
            .env("XDG_CACHE_HOME", &root)
            .env("XDG_CONFIG_HOME", &root)
            .env("TMPDIR", &root)
            .env("LD_LIBRARY_PATH", std::env::join_paths([&lib, &links]).expect("private Android paths"))
            .stdin(Stdio::null());
        // The local emulator belongs to this app, including when Android reclaims it.
        let parent = std::process::id();
        unsafe {
            c.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        c
    };
    let qemu = Qemu { dir: lib.clone(), version: (11, 1, 4) };
    let disk = "alpine.qcow2";
    if !dir.join(disk).exists() {
        let result = command(qemu.img())
            .args(["create", "-f", "qcow2", "new.qcow2", "2G"])
            .output()
            .context("Starting qemu-img")?;
        ensure!(
            result.status.success(),
            "Disk creation failed. {} {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        fs::rename(dir.join("new.qcow2"), dir.join(disk))?;
    }
    let mut config: VmConfig = serde_json::from_value(serde_json::json!({
       "format":emupilot_machine::model::FORMAT,"id":"e3e990af-1007-4a09-984a-4d367a205812","name":"Alpine Linux",
       "arch":"aarch64","guest":"alpine-arm64","firmware":"uefi","accel":"emulated","cpu":{"sockets":1,"cores":2},"memory_mib":1024
    }))?;
    config.drives.push(MediaDrive::disc("cd0", Media::Image("alpine.iso".into())));
    config.disks.push(Disk { id: "disk0".into(), file: disk.into(), bus: DiskBus::Virtio, independent: false });
    config.options.board.firmware = Some("edk2-aarch64-code.fd".into());
    config.display.width = 1024;
    config.display.height = 768;
    let sockets = Sockets::new(&root, config.id);
    sockets.remove_all();
    let args = command_line(&PlanInput {
        config: &config,
        qemu: &qemu,
        accel: Accel::Tcg,
        sockets: &sockets,
        run_dir: &root,
        networks: &Networks::default(),
        nvram: None,
        seed: None,
        restore: false,
        enter_firmware: false,
    });
    let log = dir.join("qemu.log");
    let child = OwnedChild(
        command(qemu.system_binary(config.arch))
            .args(["-L", "."])
            .args(args)
            .stderr(File::create(&log)?)
            .stdout(Stdio::null())
            .spawn()
            .context("Launching local QEMU")?,
    );
    let pid = child.0.id();
    let child = std::cell::RefCell::new(child);
    let qmp = Qmp::connect_retry(
        &sockets.monitor(),
        Duration::from_secs(30),
        || matches!(child.borrow_mut().0.try_wait(), Ok(None)),
        |_| {},
    )
    .with_context(|| fs::read_to_string(&log).unwrap_or_default())?;
    let display =
        Display::connect(&Route { qmp: &qmp, process: pid, vnc: &sockets.display(), shared_memory: false }, |_| {})?;
    Ok(Session { display, qmp, _process: child.into_inner(), _parent: keep })
}
