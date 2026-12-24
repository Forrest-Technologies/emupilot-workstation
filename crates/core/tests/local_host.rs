#![cfg(unix)]
use emupilot_core::{
    host::{Host, Qemu},
    image::Images,
    model::{DiskBus, Media, fixtures::sample},
    prefs::Prefs,
    vm::{Env, Power, Vm},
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
        direct_linux: true,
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
