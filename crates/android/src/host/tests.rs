//! Machines as the app and as agents make them. Those that start take a QEMU, in the folder `EMUPILOT_QEMU_BIN`.

use super::*;
use crate::inspect::{Seen, Spot};
use emupilot_space::space::Device;
use std::time::{Duration, Instant};

/// The machines of an app that has its files in `dir`. Whether they can start depends on where this runs.
pub fn home(dir: &Path) -> Arc<Home> {
    let qemu = std::env::var_os("EMUPILOT_QEMU_BIN").map(PathBuf::from);
    Home::new(dir, qemu, dir.join("run"), Box::new(|_, _| Ok(())), |_| {}).unwrap()
}

pub fn has_qemu() -> bool {
    let is_there = std::env::var_os("EMUPILOT_QEMU_BIN").is_some();
    if !is_there {
        eprintln!("EMUPILOT_QEMU_BIN names no folder, so no machine is started.");
    }
    is_there
}

struct Lab {
    home: Arc<Home>,
    library: Library,
}

impl Lab {
    fn new() -> Self {
        // Sockets have short paths, so this has one as well.
        let dir = std::env::temp_dir().join(format!("eph-{}", &Uuid::new_v4().simple().to_string()[..8]));
        fs::create_dir_all(&dir).unwrap();
        let (home, library) = (home(&dir), Library::open(&dir).unwrap());
        let mut lab = Self { home, library };
        lab.library.machines.clear();
        lab
    }

    fn add(&mut self, name: &str, x64: bool) -> Uuid {
        let machine = Machine { gib: 1, ram: 256, cpus: 1, ..Machine::blank(name, x64) };
        let id = self.library.add(machine);
        self.settle();
        id
    }

    fn settle(&mut self) -> bool {
        let is_changed = self.home.settle(&mut self.library);
        assert_eq!(self.library.failure, "");
        is_changed
    }

    fn machine(&mut self, id: Uuid) -> &mut Machine {
        self.library.machines.iter_mut().find(|m| m.id == id).unwrap()
    }

    fn config(&self, id: Uuid) -> VmConfig {
        self.home.vm(id).unwrap().status().config
    }

    fn work(&self, id: Uuid, work: Offline) -> Report {
        match self.home.work(id, work) {
            Report::Failed(why) => panic!("{why}"),
            report => report,
        }
    }

    fn live(&self, id: Uuid, work: Live) {
        if let Report::Failed(why) = self.home.live(id, work) {
            panic!("{why}");
        }
    }

    /// Waits for what happens on another thread.
    fn until(&self, what: &str, mut done: impl FnMut(&Home) -> bool) {
        let start = Instant::now();
        while !done(&self.home) {
            assert!(start.elapsed() < Duration::from_secs(60), "{what}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.home.power_off_all();
        let _ = fs::remove_dir_all(&self.home.dir);
    }
}

#[test]
fn what_either_side_changes_reaches_the_other() {
    let mut lab = Lab::new();
    let id = lab.add("One", false);
    assert_eq!((lab.config(id).name.as_str(), lab.config(id).memory_mib), ("One", 256));
    assert!(!lab.settle(), "nothing happened since");

    // The app changes one thing, and an agent another.
    lab.machine(id).ram = 512;
    lab.home.vm(id).unwrap().edit(true, |c| c.cpu.cores = 2).unwrap();
    assert!(lab.settle());
    assert_eq!((lab.machine(id).ram, lab.machine(id).cpus), (512, 2));
    assert_eq!((lab.config(id).memory_mib, lab.config(id).cpu.total()), (512, 2));

    // What the engine does not take is not shown as if it had.
    lab.machine(id).ram = 1;
    lab.home.settle(&mut lab.library);
    assert_eq!(lab.config(id).memory_mib, lab.machine(id).ram);
    lab.library.failure.clear();

    // One that is deleted by an agent disappears, and one that they make appears.
    let guest = GUESTS.iter().find(|g| g.id == "linux-arm64").unwrap();
    let vm = NewVm { disk: NewDisk::None, ..NewVm::recommended(guest, "Two", lab.home.folder().join("Two"), 4) };
    let file = setup::build(vm, &no_qemu(), None, None).unwrap();
    let two = lab.home.add(&file).unwrap();
    assert!(lab.settle());
    assert_eq!(lab.library.machines.iter().map(|m| &m.name[..]).collect::<Vec<_>>(), ["One", "Two"]);
    assert_eq!(lab.machine(two.id).file.as_deref(), Some(&*file));
    lab.home.delete(&two).unwrap();
    assert!(lab.settle() && lab.library.machine(two.id).is_none() && !file.exists());

    // The next time that the app starts, all of it is still so. What changed meanwhile, on one side, is taken over.
    lab.library.save();
    let dir = lab.home.dir.clone();
    let mut library = Library::open(&dir).unwrap();
    let again = home(&dir);
    assert!(!again.settle(&mut library), "{:?}", library.machines);
    assert_eq!(library.machines, lab.library.machines);

    // Android may end the app before the library has heard of a machine. Its files are found the next time.
    let vm = NewVm { disk: NewDisk::None, ..NewVm::recommended(guest, "Three", lab.home.folder().join("Three"), 4) };
    setup::build(vm, &no_qemu(), None, None).unwrap();
    assert!(home(&dir).settle(&mut library));
    assert_eq!(library.machines.iter().map(|m| &m.name[..]).collect::<Vec<_>>(), ["One", "Three"]);
}

/// For machines without a disk, which take no program to be made.
fn no_qemu() -> emupilot_core::host::Qemu {
    emupilot_core::host::Qemu { dir: PathBuf::new(), version: (11, 0, 0) }
}

#[test]
fn the_package_has_all_that_machines_start_with() {
    let script = include_str!("../../stage.sh");
    let files = script.lines().find(|line| line.starts_with("for file in edk2-")).unwrap();
    let files: Vec<_> = files.trim_end_matches("; do").split(' ').collect();
    for name in ROMS.iter().chain(&PC_FIRMWARE).chain(&ARM_FIRMWARE) {
        assert!(files.contains(name), "{name} is missing in stage.sh");
    }
}

/// Android has no `/etc/resolv.conf`, so QEMU of the package looks into the folder of the machine.
#[cfg(unix)]
#[test]
fn machines_know_who_knows_the_addresses_of_names() {
    assert!(include_str!("../../stage.sh").contains(&format!("ours={NAMES}\n")));
    let mut lab = Lab::new();
    let spaces = lab.library.shelf.clone();
    spaces.set_device(&emupilot_space::space::Device { dns: vec!["9.9.9.9".into()], ..Device::default() }).unwrap();
    let guest = GUESTS.iter().find(|g| g.id == "linux-arm64").unwrap();
    let vm = NewVm { disk: NewDisk::None, ..NewVm::recommended(guest, "One", lab.home.folder().join("One"), 4) };
    setup::build(vm, &no_qemu(), None, None).unwrap();
    lab.settle();
    let vm = lab.home.vms().pop().unwrap();
    for _ in 0..2 {
        lab.home.complete(&vm, &vm.status().config).unwrap();
        assert_eq!(fs::read_to_string(vm.folder().join(NAMES)).unwrap(), "nameserver 9.9.9.9\n");
    }
    lab.home.delete(&vm).unwrap();
    assert!(!vm.folder().exists() && lab.home.dir.join("spaces").join(NAMES).is_file());
}

#[test]
fn a_machine_whose_files_are_gone_is_no_machine() {
    let mut lab = Lab::new();
    let id = lab.add("Far", false);
    lab.machine(id).file = Some("/nowhere/Far.ftvm".into());
    let again = home(&lab.home.dir);
    again.settle(&mut lab.library);
    assert!(lab.library.machines.is_empty() && lab.library.failure.contains("'Far' are gone"));
}

#[test]
fn machines_start_side_by_side() {
    if !has_qemu() {
        return;
    }
    let mut lab = Lab::new();
    let (arm, pc) = (lab.add("Arm", false), lab.add("PC", true));
    for id in [arm, pc] {
        lab.machine(id).boot = crate::model::boot::DISK;
    }
    lab.settle();
    lab.home.boot(arm, (800, 600), None).unwrap();
    lab.home.boot(pc, (0, 0), None).unwrap();
    assert!(lab.library.machine(arm).unwrap().exists(&lab.home.dir), "it has a disk now");
    lab.until("both have a console", |home| home.attached().len() == 2);
    let (_, guest) = lab.home.attached().into_iter().find(|(id, _)| *id == arm).unwrap();
    lab.until("it has a screen", |_| guest.size().0 > 0);
    // Nothing about the hardware changes while it runs, but its name does.
    lab.machine(arm).name = "Leg".into();
    lab.settle();
    assert_eq!(lab.config(arm).name, "Leg");

    lab.live(arm, Live::Pause);
    lab.until("it pauses", |_| guest.is_paused());
    lab.live(arm, Live::Resume);
    lab.live(arm, Live::Snapshot("Here".into()));
    lab.live(arm, Live::Suspend);
    lab.until("one is left", |home| home.attached().len() == 1);
    assert_eq!(lab.home.vm(arm).unwrap().power(), Power::Suspended);
    // It goes on where it was, and returns to where it was before that.
    lab.home.boot(arm, (800, 600), None).unwrap();
    lab.live(arm, Live::PowerOff);
    let snapshots = lab.library.snapshots(lab.library.machine(arm).unwrap());
    assert_eq!(snapshots.iter().map(|s| &s.name[..]).collect::<Vec<_>>(), ["Here"]);
    lab.home.boot(arm, (800, 600), Some(snapshots[0].id)).unwrap();
    assert!(lab.home.vm(arm).unwrap().power().is_live());

    lab.home.power_off_all();
    assert!(lab.home.attached().is_empty());
    let Report::Duplicated(copy) = lab.work(arm, Offline::Duplicate("Leg 2".into())) else { panic!() };
    lab.work(arm, Offline::DeleteSnapshot(snapshots[0].id));
    lab.work(arm, Offline::Grow(2));
    lab.settle();
    // A copy for others stands for itself, and the second one leaves the first alone.
    for name in ["Leg.qcow2", "Leg 2.qcow2"] {
        let Report::Exported(file) = lab.work(arm, Offline::Export) else { panic!() };
        assert_eq!(file, lab.home.dir.join("spaces/.shared").join(name));
        let qemu = lab.home.env.qemu().unwrap();
        let info = Images { qemu: &qemu, folder: &lab.home.dir }.info(&file.to_string_lossy()).unwrap();
        assert_eq!((info.virtual_size, &info.format[..]), (2 << 30, "qcow2"));
    }
    assert_eq!((lab.machine(arm).gib, lab.machine(copy).gib, lab.machine(copy).boot), (2, 1, crate::model::boot::DISK));
    lab.home.boot(copy, (0, 0), None).unwrap();
    lab.live(copy, Live::PowerOff);
    for id in [arm, copy, pc] {
        lab.work(id, Offline::Delete);
    }
    lab.settle();
    assert!(lab.library.machines.is_empty());
    let left: Vec<_> = fs::read_dir(&lab.home.dir).unwrap().map(|f| f.unwrap().file_name()).collect();
    assert!(!left.iter().any(|name| name.to_string_lossy().contains(&arm.to_string())), "{left:?}");
}

/// What somebody sees of a machine in the Inspector.
fn seen(lab: &Lab, id: Uuid, spot: Spot) -> Seen {
    match lab.home.inspect(id, Probe::See(spot.clone())) {
        Finding::Seen(of, seen, _) if of == spot => seen.unwrap_or_else(|why| panic!("{spot:?}: {why}")),
        other => panic!("{spot:?}: {other:?}"),
    }
}

fn done(lab: &Lab, id: Uuid, probe: Probe) -> String {
    match lab.home.inspect(id, probe.clone()) {
        Finding::Done(text) => text,
        other => panic!("{probe:?}: {other:?}"),
    }
}

#[test]
fn somebody_looks_inside_a_machine_and_changes_it() {
    if !has_qemu() {
        return;
    }
    let mut lab = Lab::new();
    for (name, x64) in [("Arm", false), ("PC", true)] {
        let id = lab.add(name, x64);
        lab.machine(id).boot = crate::model::boot::DISK;
        lab.settle();
        assert!(
            matches!(lab.home.inspect(id, Probe::See(Spot::place(""))), Finding::Seen(_, seen, _) if seen.is_err())
        );
        lab.home.boot(id, (800, 600), None).unwrap();
        lab.until("its firmware is at work", |home| {
            let Finding::Seen(_, seen, _) = home.inspect(id, Probe::See(Spot::Firmware)) else { return false };
            matches!(*seen, Ok(Seen::Place(place)) if place.rows.iter().any(|row| row.name == "BootOrder"))
        });

        let Seen::Place(root) = seen(&lab, id, Spot::place("")) else { panic!() };
        assert!(root.inside.iter().any(|entry| entry.path == "cpu0"), "{root:?}");
        let Seen::Found(found) = seen(&lab, id, Spot::Found("ram".into())) else { panic!() };
        assert!(!found.is_empty());

        // A processor goes one step at a time, and everything between is as it is read.
        let here = Spot::Code { of: "cpu0".into(), at: None, up: false };
        let code = |lab: &Lab, spot: &Spot| match seen(lab, id, spot.clone()) {
            Seen::Code(code) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(done(&lab, id, Probe::Step(0, 1)), "");
        let guest = lab.home.attached().into_iter().find(|(of, _)| *of == id).unwrap().1;
        lab.until("it stands still", |_| guest.is_paused());
        let first = code(&lab, &here);
        assert_eq!((first.now, first.lines.len()), (Some(first.at), 72), "{first:?}");
        assert!(first.lines.windows(2).all(|two| two[0].address < two[1].address));
        assert!(first.lines.iter().any(|line| line.address == first.at && !line.text.is_empty()));
        let mut places = vec![first.at];
        for _ in 0..12 {
            done(&lab, id, Probe::Step(0, 1));
            places.push(code(&lab, &here).at);
        }
        assert!(places.windows(2).filter(|two| two[0] != two[1]).count() > 8, "{places:x?}");
        let up = Spot::Code { of: "cpu0".into(), at: Some(format!("{:#x}", places[0])), up: true };
        let up = code(&lab, &up);
        assert!(up.lines.iter().filter(|line| line.address < places[0]).count() > 16, "{up:?}");

        // Someone changes a register, has second thoughts, and sees both in the list.
        let register = if x64 { "cpu0/registers/r11" } else { "cpu0/registers/x9" };
        let value = |lab: &Lab| {
            let Seen::Place(place) = seen(lab, id, Spot::place("cpu0/registers")) else { panic!() };
            let row = place.rows.iter().find(|row| register.ends_with(&format!("/{}", row.name)));
            row.unwrap_or_else(|| panic!("{place:?}")).value.clone()
        };
        let before = value(&lab);
        assert!(done(&lab, id, Probe::Mark("Before".into())).contains("'Before'"));
        let (path, wanted) = (register.to_owned(), "0x1234567".to_owned());
        let Finding::Planned { was, now, .. } =
            lab.home.inspect(id, Probe::Plan { path: path.clone(), value: wanted.clone() })
        else {
            panic!()
        };
        assert_eq!((was, now, value(&lab)), (before.clone(), wanted.clone(), before.clone()));
        done(&lab, id, Probe::Change { path: path.clone(), value: wanted.clone() });
        assert_eq!(value(&lab), wanted);
        let Seen::Since(all) = seen(&lab, id, Spot::Since("Before".into())) else { panic!() };
        assert!(all.iter().all(|one| one.path != register), "those always change, so nobody remembers them: {all:?}");
        let Seen::Changes(made, marks) = seen(&lab, id, Spot::Changes) else { panic!() };
        assert_eq!((made.len(), &made[0].who[..], marks), (1, "the user", vec!["Before".to_owned()]));
        done(&lab, id, Probe::Undo(made[0].id));
        assert_eq!(value(&lab), before);

        // Bytes are the same whoever looks at them, and those on the way to a file as well.
        let Seen::Bytes(bytes) = seen(&lab, id, Spot::Bytes { of: "cpu0".into(), at: "pc".into() }) else { panic!() };
        assert_eq!((bytes.bytes.len(), bytes.is_device), (512, false));
        let physical = Spot::Bytes { of: crate::inspect::PHYSICAL.into(), at: format!("{:#x}", bytes.physical) };
        let Seen::Bytes(same) = seen(&lab, id, physical) else { panic!() };
        assert_eq!(same.bytes, bytes.bytes);
        let Finding::Saved(file, _) = lab.home.inspect(id, Probe::Save { of: "cpu0".into(), at: bytes.start }) else {
            panic!()
        };
        assert!(file.starts_with(lab.home.dir.join("spaces/.shared")) && fs::metadata(&file).unwrap().len() >= 512);

        // What cannot be answered says why, and leaves the machine alone.
        let nowhere = lab.home.inspect(id, Probe::Plan { path: "cpu9/registers/pc".into(), value: "1".into() });
        assert!(matches!(nowhere, Finding::Failed(why) if !why.is_empty()));
        lab.live(id, Live::Resume);
        lab.until("it goes on", |_| !guest.is_paused());
        let next = places[places.len() - 1];
        let ran = done(&lab, id, Probe::Run(next));
        assert!(ran.contains("came to") || ran.starts_with("Nothing came"), "{ran}");
        lab.live(id, Live::PowerOff);
    }
}

#[test]
fn a_shared_disk_becomes_a_machine() {
    if !has_qemu() {
        return;
    }
    let mut lab = Lab::new();
    let qemu = lab.home.env.qemu().unwrap();
    Images { qemu: &qemu, folder: &lab.home.dir }.create("old.qcow2", 3 << 30, false).unwrap();
    let file = lab.home.dir.join("old.qcow2");
    let (kind, shared) = kind_of(File::open(&file).unwrap()).unwrap();
    assert_eq!(kind, Image::Disk);
    let id = lab.home.import_disk(shared, "Old PC", true).unwrap();
    lab.settle();
    let machine = lab.machine(id).clone();
    assert_eq!(
        (&machine.name[..], machine.x64, machine.gib, machine.boot),
        ("Old PC", true, 3, crate::model::boot::DISK)
    );
    assert!(machine.exists(&lab.home.dir) && fs::read_dir(lab.home.images()).unwrap().next().is_none());
    lab.home.boot(id, (0, 0), None).unwrap();
    assert!(kind_of(io::empty()).is_err());
}
