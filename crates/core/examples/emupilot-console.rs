//! Line-oriented serial console for trusted local machines.
#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    use std::path::Path;
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, folder, rest @ ..] if cmd == "mcp" && (rest.is_empty() || rest == ["--allow"]) => {
            agents::serve(None, Path::new(folder), !rest.is_empty())
        }
        _ => {
            eprintln!("Use emupilot-workstation on Windows. Only emupilot-console mcp FOLDER [--allow] works here.");
            Ok(())
        }
    }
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
        vm::{Env, Power, Vm, WAY_TO_START},
    };
    use std::{
        fs,
        io::{self, BufRead, Read, Write},
        os::unix::fs::DirBuilderExt,
        path::{Path, PathBuf},
        sync::atomic::{AtomicBool, Ordering},
        sync::{Arc, Mutex, mpsc},
        time::Duration,
    };

    let percent = |p: f32| eprint!("\r{p:3.0}%");
    let args: Vec<_> = std::env::args().skip(1).collect();
    let usage = "emupilot-console create-pc FOLDER SERIAL_LINUX.iso\nemupilot-console run MACHINE.ftvm [--direct-linux]\n\
         emupilot-console compress MACHINE.ftvm\nemupilot-console decompress MACHINE.ftvm\n\
         emupilot-console import FILE FOLDER [--compress]\n\
         emupilot-console mcp FOLDER [--allow]\n\n\
         mcp serves AI agents over standard input and output. FOLDER holds the machines, and --allow lets agents do\n\
         all they ask, because nobody can be asked here.";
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
    let qemu_bin = std::env::var_os("EMUPILOT_QEMU_BIN").map(PathBuf::from);
    if let [cmd, folder, rest @ ..] = args.as_slice()
        && cmd == "mcp"
        && (rest.is_empty() || rest == ["--allow"])
    {
        // Agents can look at the machines without QEMU. Whatever needs QEMU says so when it is asked.
        return agents::serve(qemu_bin, Path::new(folder), !rest.is_empty());
    }
    let qemu = Qemu::locate(qemu_bin.as_deref())?;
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
    let (path, starts_kernel) = match args.as_slice() {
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
        prefs: Mutex::new(Prefs { qemu_dir: Some(qemu.dir), ..Default::default() }),
        sink: Box::new(|_| {}),
    });
    let vm = Vm::open(env, &fs::canonicalize(path)?)?;
    if starts_kernel {
        vm.edit(false, |c| drop(c.unknown.insert(WAY_TO_START.into(), 0.into())))?;
    }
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

/// Agents, which talk to the console in the Model Context Protocol.
mod agents {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use anyhow::{Result, bail};
    use emupilot_core::agents::{Permission, Right};
    use emupilot_core::host::Host as Computer;
    use emupilot_core::prefs::Prefs;
    use emupilot_core::setup::Software;
    use emupilot_core::vm::{Env, Vm};
    use emupilot_mcp::{Caller, Host, Server, transport};

    struct Console {
        env: Arc<Env>,
        vms: Mutex<Vec<Arc<Vm>>>,
        images: PathBuf,
        /// Nobody is there to ask, so whatever would be asked is allowed.
        allow: bool,
    }

    /// Serves one agent on standard input and output until it closes them.
    pub fn serve(qemu_dir: Option<PathBuf>, folder: &Path, allow: bool) -> Result<()> {
        std::fs::create_dir_all(folder)?;
        let folder = std::fs::canonicalize(folder)?;
        // Agents may use the files next to it, so it gets a folder around it. Paths of sockets have to be short.
        let own = std::env::temp_dir().join(format!("ep-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]));
        let run_dir = own.join("r");
        let mut private = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
        #[cfg(windows)]
        let _ = &mut private;
        private.create(&own)?;
        private.create(&run_dir)?;
        let prefs = Prefs { qemu_dir, vm_folder: Some(folder.clone()), ..Default::default() };
        let env = Arc::new(Env {
            #[cfg(unix)]
            host: Computer,
            #[cfg(windows)]
            host: Computer::probe(),
            run_dir: run_dir.clone(),
            #[cfg(windows)]
            switch_exe: std::env::current_exe()?,
            prefs: Mutex::new(prefs),
            sink: Box::new(|_| {}),
        });
        let vms = machines(&folder).into_iter().filter_map(|file| match Vm::open(env.clone(), &file) {
            Ok(vm) => Some(vm),
            Err(error) => {
                eprintln!("{} is left out: {error:#}", file.display());
                None
            }
        });
        let vms = Mutex::new(vms.collect());
        let console = Arc::new(Console { env, vms, images: folder.join(".images"), allow });
        let server = Server::new(console.clone());
        transport::serve(&server, io::stdin().lock(), io::stdout());
        // The machines go on running only as long as the console does.
        for vm in console.vms.lock().unwrap().iter() {
            let _ = vm.power_off();
        }
        let _ = std::fs::remove_dir_all(own);
        Ok(())
    }

    /// The machine files in a folder and in the folders right inside it.
    fn machines(folder: &Path) -> Vec<PathBuf> {
        let files = |folder: &Path| -> Vec<PathBuf> {
            let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
            entries.map(|e| e.path()).collect()
        };
        let is_machine = |path: &PathBuf| path.extension().is_some_and(|e| e == "ftvm");
        let mut found: Vec<PathBuf> = files(folder).into_iter().filter(is_machine).collect();
        for inside in files(folder).into_iter().filter(|p| p.is_dir()) {
            found.extend(files(&inside).into_iter().filter(is_machine));
        }
        found.sort();
        found
    }

    impl Host for Console {
        fn env(&self) -> Arc<Env> {
            self.env.clone()
        }

        fn vms(&self) -> Vec<Arc<Vm>> {
            self.vms.lock().unwrap().clone()
        }

        fn add(&self, _: &Caller, file: &Path) -> Result<Arc<Vm>> {
            let vm = Vm::open(self.env.clone(), file)?;
            self.vms.lock().unwrap().push(vm.clone());
            Ok(vm)
        }

        fn delete(&self, vm: &Arc<Vm>) -> Result<()> {
            vm.delete_from_disk()?;
            self.vms.lock().unwrap().retain(|v| v.id != vm.id);
            Ok(())
        }

        fn images(&self) -> PathBuf {
            self.images.clone()
        }

        fn software(&self) -> Result<Software> {
            bail!(
                "The console has neither EmuPilot Tools nor the drivers for Windows guests. Install Windows by hand, \
                 or use EmuPilot Workstation on Windows."
            )
        }

        fn region(&self) -> (String, String) {
            // Such as en_CA.UTF-8.
            let language = std::env::var("LANG").ok().and_then(|l| Some(l.split(['.', '@']).next()?.replace('_', "-")));
            let language = language.filter(|l| l.len() >= 2 && l != "C" && l != "POSIX");
            (language.unwrap_or_else(|| "en-US".into()), "UTC".into())
        }

        fn allow(&self, _: &Caller, right: &Right) -> Result<()> {
            let decided = self.env.prefs.lock().unwrap().agents.decide(right);
            match decided {
                Permission::Allow => Ok(()),
                Permission::Ask if self.allow => Ok(()),
                Permission::Deny => bail!("Agents may not do that."),
                Permission::Ask => bail!(
                    "Nobody can be asked here. Whoever started the console can start it again with --allow to let \
                     agents do this."
                ),
            }
        }

        fn notice(&self, caller: &Caller, vm: &Arc<Vm>, what: &str, _acts: bool) -> Result<()> {
            eprintln!("{}: {what} with {}", caller.name, vm.status().config.name);
            Ok(())
        }
    }
}
