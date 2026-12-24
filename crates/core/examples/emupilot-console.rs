//! Line-oriented serial console for trusted local machines.
#[cfg(not(unix))]
fn main() {
    eprintln!("Use emupilot-workstation on Windows.");
}

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    use anyhow::{bail, ensure};
    use emupilot_core::{
        catalog::guest,
        host::{Host, Qemu},
        library::NewVm,
        model::{Arch, DiskBus, Firmware, Media, VmConfig},
        ovf::Import,
        packed::server,
        prefs::Prefs,
        vm::{Env, Power, Vm},
    };
    use std::{
        fs,
        io::{self, BufRead, Read, Write},
        os::unix::fs::DirBuilderExt,
        path::Path,
        sync::atomic::{AtomicBool, Ordering},
        sync::{Arc, Mutex, mpsc},
        time::Duration,
    };

    let percent = |p: f32| eprint!("\r{p:3.0}%");
    let args: Vec<_> = std::env::args().skip(1).collect();
    let usage = "emupilot-console create-pc FOLDER SERIAL_LINUX.iso\nemupilot-console run MACHINE.ftvm [--direct-linux]\n\
         emupilot-console compress MACHINE.ftvm\nemupilot-console decompress MACHINE.ftvm\n\
         emupilot-console import FILE FOLDER [--compress]";
    if args.is_empty() || args == ["--help"] {
        println!("{usage}");
        return Ok(());
    }
    if let [flag, folder] = args.as_slice()
        && flag == server::ARGUMENT
    {
        return server::run(Path::new(folder));
    }
    // A process of its own, so that a guest keeps its disks should this one end early.
    let _ = server::PROGRAM.set(std::env::current_exe()?);
    let qemu = Qemu::locate(std::env::var_os("EMUPILOT_QEMU_BIN").as_deref().map(Path::new))?;
    if let [cmd, folder, iso] = args.as_slice()
        && cmd == "create-pc"
    {
        let iso = fs::canonicalize(iso)?;
        ensure!(iso.is_file(), "Expected a bootable ISO file");
        let mut spec = NewVm::recommended(guest("alpine-x64", Arch::X86_64), "Linux", folder.into(), 2);
        spec.media = Media::Image(iso.to_str().ok_or_else(|| anyhow::anyhow!("Expected a UTF-8 path"))?.into());
        spec.network = None;
        spec.firmware = Firmware::Bios;
        spec.disk_bus = DiskBus::Sata;
        fs::DirBuilder::new().mode(0o700).create(folder)?;
        let path = spec.create(&qemu)?;
        let mut config = VmConfig::load(&path)?;
        config.sound = false;
        config.save(&path)?;
        println!("{}", path.display());
        return Ok(());
    }
    if let [cmd, file, folder, rest @ ..] = args.as_slice()
        && cmd == "import"
        && (rest.is_empty() || rest == ["--compress"])
    {
        let import = Import::read(&fs::canonicalize(file)?)?;
        let path = import.create(&qemu, Path::new(folder), !rest.is_empty(), &percent)?;
        eprintln!();
        println!("{}", path.display());
        return Ok(());
    }
    let (path, direct_linux) = match args.as_slice() {
        [cmd, path] if cmd == "compress" || cmd == "decompress" => (path, false),
        [cmd, path] if cmd == "run" => (path, false),
        [cmd, path, flag] if cmd == "run" && flag == "--direct-linux" => (path, true),
        _ => bail!("{usage}"),
    };
    let run_dir = std::env::temp_dir().join(format!("ep-{}", uuid::Uuid::new_v4().simple()));
    fs::DirBuilder::new().mode(0o700).create(&run_dir)?;
    let env = Arc::new(Env {
        host: Host,
        run_dir: run_dir.clone(),
        direct_linux,
        prefs: Mutex::new(Prefs { qemu_dir: Some(qemu.dir), ..Default::default() }),
        sink: Box::new(|_| {}),
    });
    let vm = Vm::open(env, &fs::canonicalize(path)?)?;
    if args[0] != "run" {
        let done = AtomicBool::new(false);
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    percent(vm.status().activity.and_then(|a| a.percent).unwrap_or(0.0));
                    std::thread::sleep(Duration::from_millis(200));
                }
                eprintln!();
            });
            let result = vm.status().config.disks.iter().try_for_each(|disk| match args[0].as_str() {
                "compress" if disk.compressed.is_none() => vm.compress_disk(&disk.id),
                "decompress" if disk.compressed.is_some() => vm.decompress_disk(&disk.id),
                _ => Ok(()),
            });
            let result = result.and_then(|()| vm.store_changes());
            done.store(true, Ordering::SeqCst);
            result
        });
        let _ = fs::remove_dir(run_dir);
        return result;
    }
    vm.power_on(false)?;
    let session = vm.session().ok_or_else(|| anyhow::anyhow!("Guest exited before serial connection"))?;
    let (mut input, mut output) = session.serial()?;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    eprintln!("Host commands: ~pause  ~resume  ~snapshot NAME  ~suspend  ~shutdown  ~off (force)");
    let reader = std::thread::spawn(move || -> io::Result<()> {
        let mut buf = [0; 4096];
        let mut stdout = io::stdout().lock();
        loop {
            let n = output.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            stdout.write_all(&buf[..n])?;
            stdout.flush()?;
        }
    });
    while !matches!(vm.power(), Power::Off | Power::Suspended) {
        let line = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => line?,
            Err(mpsc::RecvTimeoutError::Timeout) if !reader.is_finished() => continue,
            Err(_) => {
                if matches!(vm.power(), Power::Running | Power::Paused) {
                    vm.suspend()?;
                }
                break;
            }
        };
        let result = match line.as_str() {
            "~pause" => vm.pause(),
            "~resume" => vm.resume(),
            "~shutdown" => vm.shut_down_guest(false),
            "~off" => vm.power_off(),
            "~suspend" => vm.suspend(),
            _ if line.starts_with("~snapshot ") => vm.take_snapshot(line[10..].trim(), "", false),
            _ => writeln!(input, "{line}").map_err(Into::into),
        };
        if let Err(error) = result {
            eprintln!("{error:#}");
        }
    }
    drop(session);
    // Compressed disks take in what the guest wrote, which this process has to wait for.
    vm.store_changes()?;
    while vm.status().activity.is_some() {
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(vm);
    let _ = fs::remove_dir(run_dir);
    Ok(())
}
