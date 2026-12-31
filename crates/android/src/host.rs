//! The machines of the library as the engine knows them: prepared, started, changed, and worked on while they are off.
//!
//! The app and the agents both make and change machines. What the app shows is in its library, and what the engine starts
//! is in a configuration for each of them. [`Home::settle`] carries over what changed on either side.

use crate::{
    app::{Live, Offline, Report},
    console::Guest,
    inspect::{Finding, Probe, inspect},
    model::{Image, Iso, Library, Machine},
    terminal::Terminal,
};
use anyhow::{Context, Result, ensure};
use emupilot_core::{
    agents::{Agents as Permissions, Permission},
    catalog::GUESTS,
    cloud,
    download::unpack,
    host::Host,
    library::{NewDisk, NewVm, free_name},
    model::{Arch, DiskBus, Media, VmConfig, file_stem_for},
    prefs::Prefs,
    setup::{self, Account, Answers},
    vm::{Env, Event, Power, Session as Running, Vm, WAY_TO_START},
};
use emupilot_machine::{
    display::{Area, CursorShape},
    image::Images,
    keys::Key,
};
use emupilot_space::{
    images::{Progress, download},
    space::Shelf,
};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use uuid::Uuid;

/// What QEMU starts its cards with. All of them are small.
const ROMS: [&str; 17] = [
    "keymaps/en-us",
    "vgabios-stdvga.bin",
    "vgabios-virtio.bin",
    "vgabios-vmware.bin",
    "vgabios-cirrus.bin",
    "vgabios-ramfb.bin",
    "kvmvapic.bin",
    "linuxboot_dma.bin",
    "efi-virtio.rom",
    "efi-e1000.rom",
    "efi-e1000e.rom",
    "efi-rtl8139.rom",
    "efi-pcnet.rom",
    "efi-ne2k_pci.rom",
    "efi-vmxnet3.rom",
    "pxe-eepro100.rom",
    "bios-256k.bin",
];

/// Android has no `/etc/resolv.conf`. The app keeps one for its spaces, which machines use as well.
const NAMES: &str = ".resolv.conf";
const PC_FIRMWARE: [&str; 3] = ["edk2-x86_64-code.fd", "edk2-x86_64-secure-code.fd", "edk2-i386-vars.fd"];
const ARM_FIRMWARE: [&str; 2] = ["edk2-aarch64-code.fd", "edk2-arm-vars.fd"];

fn lock<T: ?Sized>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// A machine that runs, as the console sees it.
pub struct Attached {
    terminal: Arc<Terminal>,
    running: Arc<Running>,
    vm: Arc<Vm>,
}

impl Attached {
    /// Its serial line comes with it. Nothing tells the guest how large the terminal is, so it stays at what everybody
    /// assumes.
    fn new(vm: Arc<Vm>, running: Arc<Running>) -> Result<Arc<Self>> {
        let (input, output) = running.serial()?;
        let terminal = Terminal::connect(output, input, (24, 80), || {})?;
        Ok(Arc::new(Self { terminal, running, vm }))
    }
}

impl Guest for Attached {
    fn terminal(&self) -> &Terminal {
        &self.terminal
    }
    fn has_display(&self) -> bool {
        true
    }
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
    fn cursor(&self) -> Option<Arc<CursorShape>> {
        self.running.display.cursor()
    }
    fn watched(&self, by_somebody: bool) {
        self.running.display.set_visible(by_somebody);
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
    fn is_paused(&self) -> bool {
        self.vm.power() == Power::Paused
    }
}

/// What the app may have to show.
pub enum Happened {
    /// Machines came, went, started, stopped or changed.
    Changed,
    /// A title, and what went wrong.
    Problem(String, String),
}

/// A machine that the engine has open.
struct Known {
    vm: Arc<Vm>,
    /// What the library and the configuration both said when they were last compared. Nothing for a machine that the
    /// library has not heard of yet.
    agreed: Option<Machine>,
    /// Its files are deleted. It stays here until the library has heard of that.
    is_gone: bool,
}

/// Copies a file of the package to a place on the device, unless it is there.
pub type Unpack = Box<dyn Fn(&str, &Path) -> Result<()> + Send + Sync>;

/// The machines, and the QEMU that came with the app.
pub struct Home {
    /// The machines that were made in the app, and what they start with.
    pub dir: PathBuf,
    pub env: Arc<Env>,
    unpack: Unpack,
    open: Mutex<HashMap<Uuid, Known>>,
    attached: Mutex<HashMap<Uuid, Arc<Attached>>>,
    /// Whether it was looked for machines that the library does not know.
    is_complete: AtomicBool,
}

impl Home {
    /// `lib` is the folder of QEMU, and `run_dir` a short path for its sockets. `happened` is called on a thread of its
    /// own.
    pub fn new(
        dir: &Path,
        lib: Option<PathBuf>,
        run_dir: PathBuf,
        unpack: Unpack,
        happened: impl Fn(Happened) + Send + 'static,
    ) -> Result<Arc<Self>> {
        fs::create_dir_all(dir)?;
        let (sender, events) = mpsc::channel();
        let sender = Mutex::new(sender);
        // Whoever holds the device is asked by the app itself, which knows better what is worth a question.
        let agents = Permissions {
            operate: Permission::Allow,
            hardware: Permission::Allow,
            create: Permission::Allow,
            delete: Permission::Allow,
            ..Permissions::default()
        };
        let folder = Some(dir.join("machines"));
        let prefs = Prefs { qemu_dir: lib, vm_folder: folder, agents, ..Prefs::default() };
        let env = Arc::new(Env {
            host: Host,
            run_dir,
            prefs: Mutex::new(prefs),
            sink: Box::new(move |event| {
                let news = match event {
                    Event::DiskGrowth(_, message) => Happened::Problem("Disk changes are growing".into(), message),
                    Event::Problem { title, detail, .. } => Happened::Problem(title, detail),
                    Event::Changed(_) | Event::PoweredOff(..) => Happened::Changed,
                    _ => return,
                };
                let _ = lock(&sender).send(news);
            }),
        });
        let (open, attached) = Default::default();
        let is_complete = AtomicBool::new(false);
        let home = Arc::new(Self { dir: dir.to_owned(), env, unpack, open, attached, is_complete });
        let own = Arc::downgrade(&home);
        thread::Builder::new().name("machines".into()).spawn(move || attend(&own, &events, happened))?;
        Ok(home)
    }

    /// All machines, also those that the library has not heard of yet.
    pub fn vms(&self) -> Vec<Arc<Vm>> {
        let open = lock(&self.open);
        let mut all: Vec<_> = open.values().filter(|known| !known.is_gone).map(|known| known.vm.clone()).collect();
        all.sort_by_key(|vm| (vm.name(), vm.id));
        all
    }

    fn vm(&self, id: Uuid) -> Result<Arc<Vm>> {
        let open = lock(&self.open);
        let known = open.get(&id).filter(|known| !known.is_gone);
        Ok(known.context("This machine is not there any more.")?.vm.clone())
    }

    /// The machines that run, with what can be seen of them.
    pub fn attached(&self) -> Vec<(Uuid, Arc<Attached>)> {
        lock(&self.attached).iter().map(|(id, guest)| (*id, guest.clone())).collect()
    }

    /// Takes in a machine that an agent has just made. The library hears of it the next time.
    pub fn add(&self, file: &Path) -> Result<Arc<Vm>> {
        let vm = Vm::open(self.env.clone(), file)?;
        lock(&self.open).insert(vm.id, Known { vm: vm.clone(), agreed: None, is_gone: false });
        (self.env.sink)(Event::Changed(vm.id));
        Ok(vm)
    }

    /// Carries over what the app and the agents have changed since the last time, and says whether the library is
    /// another one now.
    pub fn settle(&self, library: &mut Library) -> bool {
        let mut open = lock(&self.open);
        let before = library.machines.clone();
        let mut failure = None;
        library.machines.retain(|m| {
            let is_lost = !open.contains_key(&m.id) && m.file.as_ref().is_some_and(|file| !file.exists());
            if is_lost {
                failure = Some(anyhow::anyhow!("The files of '{}' are gone", m.name));
            }
            !is_lost && !open.get(&m.id).is_some_and(|known| known.is_gone)
        });
        open.retain(|_, known| !known.is_gone);
        for machine in &mut library.machines {
            match open.get_mut(&machine.id) {
                Some(known) => {
                    if let Err(e) = self.agree(known, machine) {
                        failure = Some(e);
                    }
                }
                None => match self.meet(machine) {
                    Ok(known) => drop(open.insert(machine.id, known)),
                    Err(e) => failure = Some(e.context(format!("'{}' cannot be used", machine.name))),
                },
            }
        }
        if !self.is_complete.swap(true, Ordering::Relaxed) {
            self.find_lost(&mut open);
        }
        let is_new = |known: &&mut Known| !library.machines.iter().any(|m| m.id == known.vm.id);
        let mut added: Vec<Machine> = Vec::new();
        for known in open.values_mut().filter(is_new) {
            let machine = Machine::of(&known.vm.status().config, &self.dir, self.own_file(&known.vm), None);
            known.agreed = Some(machine.clone());
            added.push(machine);
        }
        added.sort_by(|a, b| a.name.cmp(&b.name));
        library.machines.extend(added);
        let is_changed = library.machines != before;
        if is_changed {
            library.save();
        }
        if let Some(failure) = failure {
            library.failure = format!("{failure:#}");
        }
        library.touched = false;
        is_changed
    }

    /// Where the configuration of a machine is, unless it is where the app keeps those that it makes itself.
    fn own_file<'a>(&self, vm: &'a Vm) -> Option<&'a Path> {
        Some(&*vm.file).filter(|file| file.parent() != Some(&*self.dir))
    }

    /// Opens a machine of the library, for the first time since the app started.
    fn meet(&self, machine: &mut Machine) -> Result<Known> {
        let file = machine.path(&self.dir);
        if !file.exists() {
            machine.config(&self.dir).save(&file)?;
        }
        let vm = Vm::open(self.env.clone(), &file)?;
        let theirs = Machine::of(&vm.status().config, &self.dir, self.own_file(&vm), Some(machine));
        // Both are written one after the other whenever something changes, so only the later one can know more.
        let written = |file: &Path| fs::metadata(file).and_then(|m| m.modified()).ok();
        let is_older = written(&self.dir.join("library.json")) < written(&file);
        let mut known = Known { vm, agreed: Some(theirs.clone()), is_gone: false };
        if is_older {
            *machine = theirs;
        } else {
            self.agree(&mut known, machine)?;
        }
        Ok(known)
    }

    /// Finds machines that agents made just before Android ended the app, when the library had not heard of them yet.
    fn find_lost(&self, open: &mut HashMap<Uuid, Known>) {
        let folders = fs::read_dir(self.folder()).into_iter().flatten().flatten();
        let files = folders.flat_map(|folder| fs::read_dir(folder.path()).into_iter().flatten().flatten());
        for file in files.map(|file| file.path()).filter(|path| path.extension().is_some_and(|end| end == "ftvm")) {
            if open.values().any(|known| *known.vm.file == *file) {
                continue;
            }
            if let Ok(vm) = Vm::open(self.env.clone(), &file) {
                open.entry(vm.id).or_insert(Known { vm, agreed: None, is_gone: false });
            }
        }
    }

    fn agree(&self, known: &mut Known, machine: &mut Machine) -> Result<()> {
        let (vm, file) = (&known.vm, self.own_file(&known.vm));
        let theirs = Machine::of(&vm.status().config, &self.dir, file, Some(machine));
        let before = known.agreed.as_ref().unwrap_or(&theirs);
        if theirs == *before && *machine == *before {
            return Ok(());
        }
        if vm.status().is_busy() {
            // It would have to be waited for. When it is done, that is news, and this happens again.
            return Ok(());
        }
        let wanted = machine.joined(&theirs, before);
        let mut result = Ok(());
        if wanted != theirs {
            let mut config = vm.status().config;
            wanted.apply(&theirs, &self.dir, &mut config);
            // The hardware of one that runs or is suspended stays as it is, and the app does not offer to change it.
            result = if vm.power() == Power::Off {
                vm.edit(true, |c| *c = config)
            } else if wanted.name != theirs.name {
                vm.edit(false, |c| c.name.clone_from(&wanted.name))
            } else {
                Ok(())
            };
        }
        // What the configuration says now is what is true, whatever became of the change. The screen is not part of it.
        *machine = Machine::of(&vm.status().config, &self.dir, file, Some(&wanted));
        known.agreed = Some(machine.clone());
        result
    }

    /// Makes sure that QEMU finds all it needs for a machine that starts like this: files of the package, and a disk.
    fn complete(&self, vm: &Vm, config: &VmConfig) -> Result<()> {
        let copy = |name: &str| {
            let path = self.dir.join(name);
            (self.unpack)(name, &path).with_context(|| format!("Copying {name}"))
        };
        ROMS.iter().try_for_each(|name| copy(name))?;
        // QEMU looks in the folder of the machine for the servers that know the addresses of names, see stage.sh.
        #[cfg(unix)]
        if let Err(e) = std::os::unix::fs::symlink(self.dir.join("spaces").join(NAMES), vm.folder().join(NAMES))
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e).context("Telling the machine who knows the addresses of names");
        }
        let (starts_kernel, more): (_, &[_]) = match config.arch {
            Arch::X86_64 => (false, &PC_FIRMWARE),
            Arch::Aarch64 => {
                (config.unknown.get(WAY_TO_START).is_some_and(|way| *way == crate::model::boot::KERNEL), &ARM_FIRMWARE)
            }
        };
        more.iter().try_for_each(|name| copy(name))?;
        if starts_kernel {
            ["vmlinuz-lts", "initramfs-lts"].iter().try_for_each(|name| copy(name))?;
        }
        let built_in = self.dir.join(crate::model::BUILT_IN);
        let is_built_in = |media: &Media| matches!(media, Media::Image(path) if Path::new(path) == built_in);
        if config.drives.iter().any(|drive| is_built_in(&drive.media)) {
            copy(crate::model::BUILT_IN)?;
        }
        // Those that were made in the app get their disk now, with the size it has there.
        let known = lock(&self.open).get(&vm.id).and_then(|known| known.agreed.clone());
        let disk = config.disks.first().map(|disk| self.dir.join(&disk.file));
        if let (None, Some(machine), Some(disk)) = (self.own_file(vm), known, disk.filter(|disk| !disk.exists())) {
            let qemu = self.env.qemu()?;
            let images = Images { qemu: &qemu, folder: &self.dir };
            let partial = format!("{}.partial", machine.id);
            images.create(&partial, machine.gib << 30, false)?;
            fs::rename(self.dir.join(partial), disk)?;
        }
        Ok(())
    }

    /// Android ends apps that take too much memory, and with them everything that runs in them.
    fn check_memory(&self, vm: &Vm) -> Result<()> {
        let others = self.vms().into_iter().filter(|other| other.id != vm.id && other.power().is_live());
        let used: u64 = others.map(|other| other.status().config.memory_mib).sum();
        let (wanted, most) = (vm.status().config.memory_mib, self.env.host.max_guest_memory_mib());
        ensure!(
            used == 0 || used + wanted <= most + most / 4,
            "The machines that run have {used} MB of memory. Another {wanted} MB are more than this device can spare. Shut \
             one of them down first, or give this one less."
        );
        Ok(())
    }

    /// Starts a machine, or lets a suspended one continue.
    pub fn start(&self, vm: &Arc<Vm>, firmware: bool) -> Result<()> {
        self.check_memory(vm)?;
        self.complete(vm, &vm.status().config)?;
        vm.power_on(firmware)?;
        self.tend();
        Ok(())
    }

    /// Returns a machine to a snapshot. It runs afterwards if the snapshot has its memory.
    pub fn revert(&self, vm: &Arc<Vm>, snapshot: Uuid) -> Result<()> {
        let config = vm.status().config.snapshots.get(snapshot)?.config.clone();
        self.complete(vm, &config)?;
        vm.go_to_snapshot(snapshot)?;
        self.tend();
        Ok(())
    }

    /// Starts a machine for somebody who looks at it, from a snapshot if they want that. `size` is for its screen.
    pub fn boot(&self, id: Uuid, size: (u32, u32), restore: Option<Uuid>) -> Result<()> {
        let vm = self.vm(id)?;
        if vm.power().is_live() {
            return Ok(());
        }
        if let Some(snapshot) = restore {
            self.revert(&vm, snapshot)?;
        }
        if vm.session().is_none() {
            let display = vm.status().config.display;
            // A suspended machine continues with the hardware it was suspended with.
            if vm.power() == Power::Off && size.0 != 0 && (display.width, display.height) != size {
                vm.edit(true, |c| (c.display.width, c.display.height) = size)?;
            }
            self.start(&vm, false)?;
        }
        vm.session().context("The guest stopped while it started")?;
        Ok(())
    }

    /// Notices which machines run now. Each gets a console, which reads its serial line from the beginning.
    fn tend(&self) {
        let vms = self.vms();
        let mut attached = lock(&self.attached);
        attached.retain(|id, guest| {
            let vm = vms.iter().find(|vm| vm.id == *id);
            vm.and_then(|vm| vm.session()).is_some_and(|session| Arc::ptr_eq(&session, &guest.running))
        });
        for vm in vms {
            if let Some(session) = vm.session().filter(|_| !attached.contains_key(&vm.id))
                && let Ok(guest) = Attached::new(vm.clone(), session)
            {
                attached.insert(vm.id, guest);
            }
        }
    }

    /// Pulls the plug of everything.
    pub fn power_off_all(&self) {
        for vm in self.vms().iter().filter(|vm| vm.power().is_live()) {
            let _ = vm.power_off();
        }
        self.tend();
    }

    /// Does something to a machine that runs. This may take as long as the guest does.
    pub fn live(&self, id: Uuid, work: Live) -> Report {
        let result = self.vm(id).and_then(|vm| {
            let said = match work {
                Live::Pause => vm.pause().map(|()| ""),
                Live::Resume => vm.resume().map(|()| ""),
                Live::Restart => vm.reset().map(|()| "Restarted."),
                Live::ShutDown => vm.shut_down_guest(false).map(|()| "The guest was asked to shut down."),
                Live::Suspend => vm.suspend().map(|()| ""),
                Live::PowerOff => vm.power_off().map(|()| ""),
                Live::Snapshot(name) => vm.take_snapshot(&name, "", false).map(|()| "The snapshot is taken."),
            };
            self.tend();
            said
        });
        result.map_or_else(|e| Report::Failed(format!("{e:#}")), |said| Report::Done(said.into()))
    }

    /// Looks into a machine that runs, or changes something in it.
    pub fn inspect(&self, id: Uuid, probe: Probe) -> Finding {
        let finding = match self.vm(id) {
            Ok(vm) => inspect(&vm, probe),
            Err(e) => return Finding::Failed(format!("{e:#}")),
        };
        let Finding::Saved(file, notes) = finding else { return finding };
        // Nobody can get at the folder of a machine on Android.
        let file_name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let moved = self.place_for(&file_name).and_then(|to| Ok(fs::rename(&file, &to).map(|()| to)?));
        moved.map_or_else(|e| Finding::Failed(format!("{e:#}")), |to| Finding::Saved(to, notes))
    }

    /// A path for a new file in the folder that all spaces have in common. The file manager of Android shows it, too.
    fn place_for(&self, name: &str) -> Result<PathBuf> {
        let shared = Shelf { dir: self.dir.join("spaces") }.shared();
        fs::create_dir_all(&shared)?;
        let (stem, end) = name.rsplit_once('.').unwrap_or((name, ""));
        let names = std::iter::once(name.to_owned()).chain((2..).map(|n| format!("{stem} {n}.{end}")));
        Ok(names.map(|name| shared.join(name)).find(|path| !path.exists()).unwrap())
    }

    /// Works on a machine that is not running.
    pub fn work(&self, id: Uuid, work: Offline) -> Report {
        let result = self.vm(id).and_then(|vm| self.work_on(&vm, work));
        result.unwrap_or_else(|e| Report::Failed(format!("{e:#}")))
    }

    fn work_on(&self, vm: &Arc<Vm>, work: Offline) -> Result<Report> {
        let done = |text: &str| Ok(Report::Done(text.into()));
        match work {
            Offline::Snapshot(name) => {
                // One of a machine that never started would have no disk to return to.
                self.complete(vm, &vm.status().config)?;
                vm.take_snapshot(&name, "", false)?;
                done("The snapshot is taken.")
            }
            Offline::RenameSnapshot(id, name) => {
                let description = vm.status().config.snapshots.get(id)?.description.clone();
                vm.rename_snapshot(id, &name, &description)?;
                done("")
            }
            Offline::DeleteSnapshot(id) => {
                vm.delete_snapshot(id)?;
                done("The snapshot is deleted.")
            }
            Offline::Grow(gib) => {
                let disk = vm.status().config.disks.first().map(|disk| disk.id.clone());
                vm.expand_disk(&disk.context("It has no disk.")?, gib << 30)?;
                done("The disk is larger now. The guest has to grow its partition to use the space.")
            }
            Offline::Discard => {
                let saved = vm.status().config.saved_state;
                vm.edit(false, |c| c.saved_state = None)?;
                if let Some(saved) = saved.filter(|s| !s.shared) {
                    let _ = fs::remove_file(vm.folder().join(saved.file));
                }
                // The engine only looks for a saved state when it opens a machine.
                let mut open = lock(&self.open);
                if let Some(known) = open.get_mut(&vm.id) {
                    known.vm = Vm::open(self.env.clone(), &vm.file)?;
                }
                done("It starts fresh the next time.")
            }
            Offline::Delete => {
                self.delete(vm)?;
                Ok(Report::Deleted(vm.id))
            }
            Offline::Export => {
                let config = vm.status().config;
                self.complete(vm, &config)?;
                let to = self.place_for(&format!("{}.qcow2", file_stem_for(&config.name)))?;
                let disk = vm.status().config.disks.first().map(|disk| disk.id.clone());
                vm.export_disk(&disk.context("It has no disk.")?, &to)?;
                Ok(Report::Exported(to))
            }
            Offline::Duplicate(name) => {
                ensure!(
                    vm.power() == Power::Off,
                    "A suspended machine cannot be copied. Start it and shut it down, or discard its saved state."
                );
                self.complete(vm, &vm.status().config)?;
                let parent = self.folder();
                let folder = free_name(&parent, &name);
                let copy = self.add(&vm.clone_to(None, false, &folder, &parent)?)?;
                if folder != name {
                    copy.edit(false, |c| c.name.clone_from(&name))?;
                }
                Ok(Report::Duplicated(copy.id))
            }
        }
    }

    /// Deletes a machine that is off, with all of its files.
    pub fn delete(&self, vm: &Vm) -> Result<()> {
        if !vm.power().is_live() {
            let _ = fs::remove_file(vm.folder().join(NAMES));
        }
        vm.delete_from_disk()?;
        if let Some(known) = lock(&self.open).get_mut(&vm.id) {
            known.is_gone = true;
        }
        (self.env.sink)(Event::Changed(vm.id));
        Ok(())
    }

    /// Where machines are that were not made from nothing in the app. Each has a folder of its own.
    fn folder(&self) -> PathBuf {
        lock(&self.env.prefs).vm_folder()
    }

    /// Where images are kept that were downloaded, for the next machine that needs them.
    pub fn images(&self) -> PathBuf {
        self.dir.join("images")
    }

    /// Makes a machine with a system that its distribution has installed already. `told` hears how far that is, and ends
    /// it by returning `false`.
    pub fn prepare(&self, name: &str, guest: &str, account: Account, told: &dyn Fn(Progress) -> bool) -> Result<Uuid> {
        let ready = cloud::of(guest).context("This system is not one of those that are ready.")?;
        let total = ready.megabytes * 1_000_000;
        let goes_on = |done: u64| told(Progress { what: "Downloading", done, total: total.max(done) });
        let image = ready.get(&self.images(), &download, &goes_on)?;
        ensure!(told(Progress { what: "Making its disk", done: total, total }), "It was cancelled.");
        let answers = Answers { account, locale: "en-US".into(), ..Answers::default() };
        self.make(name, ready.guest, image, None, Some(&answers))
    }

    /// Android may give us a pipe. The desktop importer needs to seek to the disks.
    pub fn import_appliance(&self, mut file: impl Read) -> Result<Uuid> {
        fs::create_dir_all(self.images())?;
        let arrived = self.images().join(format!("{}.ova", Uuid::new_v4()));
        let mut out = File::create_new(&arrived)?;
        let made = (|| {
            io::copy(&mut file, &mut out).context("The device may be out of space")?;
            drop(out);
            let import = emupilot_core::ovf::Import::read(&arrived)?;
            fs::create_dir_all(self.folder())?;
            let path = import.create(&self.env.qemu()?, &self.folder(), false, &|_| {})?;
            Ok(self.add(&path)?.id)
        })();
        let _ = fs::remove_file(arrived);
        made
    }

    /// Makes a machine with a copy of a disk that somebody shared, whatever kind of file that is.
    pub fn import_disk(&self, mut file: impl Read, name: &str, x64: bool) -> Result<Uuid> {
        fs::create_dir_all(self.images())?;
        let arrived = self.images().join(format!("{}.shared", Uuid::new_v4()));
        let made = (|| {
            io::copy(&mut file, &mut File::create_new(&arrived)?).context("The device may be out of space")?;
            unpack(&arrived)?;
            let (guest, bus) = if x64 { ("other-x64", DiskBus::Sata) } else { ("other-arm64", DiskBus::Virtio) };
            self.make(name, guest, arrived.clone(), Some(bus), None)
        })();
        let _ = fs::remove_file(arrived);
        made
    }

    /// Makes a machine whose disk is a copy of `image`.
    fn make(
        &self,
        name: &str,
        guest: &str,
        image: PathBuf,
        bus: Option<DiskBus>,
        answers: Option<&Answers>,
    ) -> Result<Uuid> {
        let guest = GUESTS.iter().find(|g| g.id == guest).context("Nobody knows this system.")?;
        let folder = free_name(&self.folder(), name);
        let mut vm = NewVm::recommended(guest, name, self.folder().join(folder), self.env.host.cpus());
        vm.memory_mib = self.env.host.suits(guest);
        vm.disk = NewDisk::Copy { from: image, min_gib: if answers.is_some() { guest.disk_gib } else { 1 } };
        vm.disk_bus = bus.unwrap_or(vm.disk_bus);
        Ok(self.add(&setup::build(vm, &self.env.qemu()?, answers, None)?)?.id)
    }
}

/// Looks after the machines whenever one of them says that something is different.
fn attend(home: &Weak<Home>, events: &mpsc::Receiver<Happened>, happened: impl Fn(Happened)) {
    while let Ok(first) = events.recv() {
        let Some(home) = home.upgrade() else { break };
        home.tend();
        // Most come in groups, and one look is enough for all of them.
        let mut is_changed = false;
        for event in std::iter::once(first).chain(events.try_iter()) {
            match event {
                Happened::Changed => is_changed = true,
                problem => happened(problem),
            }
        }
        if is_changed {
            happened(Happened::Changed);
        }
    }
}

/// What a file is that somebody shares with the app, and all of it, because some apps only give it once.
pub fn kind_of<R: Read>(mut file: R) -> Result<(Image, impl Read + use<R>)> {
    let mut start = Vec::with_capacity(Image::START);
    file.by_ref().take(Image::START as u64).read_to_end(&mut start)?;
    let image = Image::of(&start).context(
        "Choose an OVA machine, virtual disk or ISO. Installation media end in .iso, and disks in .qcow2, .vmdk, .vhdx, .vdi or \
         .img.",
    )?;
    Ok((image, io::Cursor::new(start).chain(file)))
}

/// Copies an installation image that was shared with the app into the library.
pub fn import(mut file: impl Read, dir: &Path, name: String, x64: bool) -> Result<Iso> {
    let image = Iso { id: Uuid::new_v4(), name, x64 };
    let partial = dir.join(format!("{}.partial", image.id));
    let mut copy = || -> Result<()> {
        let mut out = File::create_new(&partial)?;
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

#[cfg(test)]
pub mod tests;
