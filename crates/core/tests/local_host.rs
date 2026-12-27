#![cfg(unix)]
use emupilot_core::{
    host::{Host, Qemu},
    image::Images,
    model::{DiskBus, Media, fixtures::sample},
    prefs::Prefs,
    vm::{Env, Power, Vm, WAY_TO_START},
};
use std::{
    fs,
    io::{BufReader, Read, Write},
    os::unix::fs::DirBuilderExt,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

#[test]
#[ignore = "Requires QEMU and Alpine Standard ARM64 live media extracted to EMUPILOT_LIVE"]
fn local_workstation() -> anyhow::Result<()> {
    let assets = std::path::PathBuf::from(std::env::var("EMUPILOT_LIVE")?);
    let dir = std::env::temp_dir().join(format!("ep-{}", uuid::Uuid::new_v4().simple()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let qemu = Qemu::locate(std::env::var_os("EMUPILOT_QEMU_BIN").as_deref().map(std::path::Path::new))?;
    let mut config = sample();
    config.cpu.cores = 2;
    config.memory_mib = 1024;
    config.guest = "alpine-arm64".into();
    config.sound = false;
    config.nics.clear();
    config.unknown.insert(WAY_TO_START.into(), 0.into());
    config.disks[0].bus = DiskBus::Virtio;
    config.drives[0].media = Media::Image(assets.join("alpine.iso").to_string_lossy().into_owned());
    for f in ["vmlinuz-lts", "initramfs-lts"] {
        fs::copy(assets.join("boot").join(f), dir.join(f))?;
    }
    let images = Images { qemu: &qemu, folder: &dir };
    images.create(&config.disks[0].file, 2 << 30, false)?;
    let path = dir.join("alpine.ftvm");
    config.save(&path)?;
    let env = Arc::new(Env {
        host: Host,
        run_dir: dir.clone(),
        prefs: Mutex::new(Prefs { qemu_dir: Some(qemu.dir.clone()), ..Default::default() }),
        sink: Box::new(|_| {}),
    });
    let vm = Vm::open(env, &path)?;
    vm.take_snapshot("Clean", "", false)?;
    let id = vm.status().config.snapshots.items[0].id;
    vm.power_on(false)?;
    let session = vm.session().unwrap();
    let (mut input, output) = session.serial()?;
    let (send, recv) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stream = BufReader::new(output);
        let mut log = String::new();
        let mut buf = [0; 2048];
        for token in ["localhost login:", ":~#", "EP_OK_aarch64"] {
            while !log.contains(token) {
                let Ok(n) = stream.read(&mut buf) else { return };
                if n == 0 {
                    return;
                }
                log.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            if send.send(token).is_err() {
                return;
            }
        }
    });
    let next = || recv.recv_timeout(Duration::from_secs(100));
    println!("{}", next()?);
    writeln!(input, "root")?;
    println!("{}", next()?);
    writeln!(input, "echo EP_OK_$(uname -m)")?;
    println!("{}", next()?);
    vm.pause()?;
    vm.resume()?;
    vm.suspend()?;
    assert_eq!(vm.power(), Power::Suspended);
    drop(session);
    vm.power_on(false)?;
    vm.power_off()?;
    vm.go_to_snapshot(id)?;
    vm.delete_snapshot(id)?;
    assert!(vm.status().config.snapshots.items.is_empty());
    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
#[ignore = "Requires x86_64 QEMU, PC firmware and EMUPILOT_X64_ISO"]
fn x64_iso() -> anyhow::Result<()> {
    use emupilot_core::model::{Arch, Firmware};
    let dir = std::env::temp_dir().join(format!("ep-pc-{}", uuid::Uuid::new_v4().simple()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let qemu = Qemu::locate(std::env::var_os("EMUPILOT_QEMU_BIN").as_deref().map(std::path::Path::new))?;
    let mut c = sample();
    c.arch = Arch::X86_64;
    c.guest = "linux-x64".into();
    if std::env::var_os("EMUPILOT_BIOS").is_some() {
        c.firmware = Firmware::Bios;
    }
    c.sound = false;
    c.nics.clear();
    c.cpu.cores = 2;
    c.memory_mib = 1024;
    c.disks[0].bus = DiskBus::Sata;
    c.drives[0].media = Media::Image(std::env::var("EMUPILOT_X64_ISO")?);
    Images { qemu: &qemu, folder: &dir }.create(&c.disks[0].file, 16 << 30, false)?;
    let path = dir.join("pc.ftvm");
    c.save(&path)?;
    let vm = Vm::open(
        Arc::new(Env {
            host: Host,
            run_dir: dir.clone(),
            prefs: Mutex::new(Prefs { qemu_dir: Some(qemu.dir), ..Default::default() }),
            sink: Box::new(|_| {}),
        }),
        &path,
    )?;
    vm.power_on(false)?;
    let session = vm.session().unwrap();
    let (mut input, output) = session.serial()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0; 4096];
        let mut s = BufReader::new(output);
        let mut log = String::new();
        for marker in ["localhost login:", ":~#", "EP_OK_x86_64"] {
            while !log.contains(marker) {
                let Ok(n) = s.read(&mut buf) else { return };
                if n == 0 {
                    return;
                }
                log.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            if tx.send(marker).is_err() {
                return;
            }
        }
    });
    let next = || rx.recv_timeout(Duration::from_secs(100));
    println!("{}", next()?);
    writeln!(input, "root")?;
    println!("{}", next()?);
    writeln!(input, "echo EP_OK_$(uname -m)")?;
    println!("{}", next()?);
    vm.power_off()?;
    fs::remove_dir_all(dir)?;
    Ok(())
}
