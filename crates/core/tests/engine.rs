//! The VM lifecycle against a real QEMU. Skipped when QEMU is not installed.

mod lab;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use emupilot_core::catalog::{self, GUESTS};
use emupilot_core::display::{Area, Frame};
use emupilot_core::host::Accel;
use emupilot_core::model::{AccelChoice, Arch, Media, Network};
use emupilot_core::ovf::Import;
use emupilot_core::vm::{Power, Vm};
use lab::{Lab, until};

fn has_picture(vm: &Vm) -> bool {
    let whole = |f: &Frame| f.read(&Area { x: 0, y: 0, w: f.width, h: f.height });
    vm.session().is_some_and(|s| s.display.with_frame(whole).iter().any(|p| p & 0xff_ffff != 0))
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn automatic_uses_available_native_engine_and_preserves_it_on_reattach() {
    let Some(lab) = Lab::new("auto-native") else { return };
    let Ok(native) = lab.env.host.resolve_accel(AccelChoice::Hardware, Arch::HOST, &lab.qemu) else {
        return eprintln!("skipped: no native accelerator");
    };
    let guest = if Arch::HOST == Arch::Aarch64 { "alpine-arm64" } else { "alpine-x64" };
    let vm = lab.create(guest, |c| c.accel = AccelChoice::Auto);
    vm.power_on(false).unwrap();
    assert_eq!(vm.status().accel, Some(native));
    vm.detach();
    vm.reattach();
    assert_eq!(vm.status().accel, Some(native));
    vm.power_off().unwrap();
}

#[test]
fn accelerated_machine_runs_pauses_snapshots_and_stops() {
    let Some(lab) = Lab::new("hw") else { return };
    if !lab.has_whpx() || Arch::HOST != Arch::Aarch64 {
        return eprintln!("skipped: needs hardware virtualization on ARM64");
    }
    let vm = lab.create("alpine-arm64", |_| {});
    vm.power_on(false).unwrap();
    assert_eq!(vm.power(), Power::Running);
    assert_eq!(vm.status().accel, Some(Accel::Whpx));
    until("firmware output", || has_picture(&vm));

    vm.pause().unwrap();
    until("pause", || vm.power() == Power::Paused);
    vm.resume().unwrap();
    until("resume", || vm.power() == Power::Running);

    // QEMU cannot save WHPX state on ARM yet; if that changes this test should be revisited.
    assert!(vm.suspend().unwrap_err().to_string().contains("cannot save the memory"));
    assert_eq!(vm.power(), Power::Running);

    vm.take_snapshot("live", "", false).unwrap();
    assert_eq!(vm.power(), Power::Running);
    let snapshot = vm.status().config.snapshots.items[0].clone();
    assert!(snapshot.memory.is_none() && snapshot.nvram.is_some());

    let picture = lab.dir.join("shot.png");
    vm.screenshot(&picture).unwrap();
    assert!(std::fs::read(&picture).unwrap().starts_with(b"\x89PNG"));

    vm.set_nic_connected("net0", false).unwrap();
    vm.set_nic_connected("net0", true).unwrap();
    vm.power_off().unwrap();
    assert_eq!(vm.power(), Power::Off);
    vm.go_to_snapshot(snapshot.id).unwrap();
    assert_eq!(vm.power(), Power::Off);
    vm.delete_snapshot(snapshot.id).unwrap();
    assert!(lab.problems.lock().unwrap().is_empty(), "{:?}", lab.problems.lock().unwrap());

    vm.delete_from_disk().unwrap();
    assert!(!vm.folder().exists());
}

#[test]
fn accelerated_machine_restarts() {
    let Some(lab) = Lab::new("restart") else { return };
    if !lab.has_whpx() || Arch::HOST != Arch::Aarch64 {
        return eprintln!("skipped: needs hardware virtualization on ARM64");
    }
    let vm = lab.create("alpine-arm64", |_| {});
    vm.power_on(false).unwrap();
    until("firmware output", || has_picture(&vm));
    let volume = emupilot_core::setup::fat_volume("EMUPILOT", &[("a.txt".into(), b"hi".to_vec())]).unwrap();
    vm.insert_drive(&volume).unwrap();
    vm.set_game_mouse(true).unwrap();
    for _ in 0..3 {
        let first = vm.session().unwrap();
        vm.reset().unwrap();
        until("another session", || vm.session().is_some_and(|s| !Arc::ptr_eq(&s, &first)));
        until("firmware output", || has_picture(&vm));
        until("the second mouse", || vm.status().game_mouse);
        assert_eq!(vm.power(), Power::Running);
    }
    until("the drive", || vm.eject_drive().is_ok());

    // Powering off while it restarts means off.
    vm.reset().unwrap();
    until("the restart", || vm.power() == Power::Restarting);
    vm.power_off().unwrap();
    assert_eq!(vm.power(), Power::Off);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(vm.power(), Power::Off);
    assert!(lab.problems.lock().unwrap().is_empty(), "{:?}", lab.problems.lock().unwrap());
}

#[test]
fn emulated_machine_suspends_and_snapshots_its_memory() {
    let Some(lab) = Lab::new("tcg") else { return };
    let vm = lab.create("other-arm64", |c| c.accel = AccelChoice::Emulated);
    vm.power_on(false).unwrap();
    assert_eq!(vm.status().state_blocker, None);
    until("firmware output", || has_picture(&vm));

    let volume = emupilot_core::setup::fat_volume("EMUPILOT", &[("a.txt".into(), b"hi".to_vec())]).unwrap();
    vm.insert_drive(&volume).unwrap();
    vm.insert_drive(&volume).unwrap();
    // Suspending takes the drive out first; otherwise resuming could not match the hardware.
    vm.suspend().unwrap();
    assert_eq!(vm.power(), Power::Suspended);
    let saved = vm.status().config.saved_state.unwrap();
    assert_eq!(saved.accelerator.as_deref(), Some("tcg"));
    assert!(vm.folder().join(&saved.file).exists());
    // A suspended VM is recognised after the app restarts.
    assert_eq!(Vm::open(lab.env.clone(), &vm.file).unwrap().power(), Power::Suspended);

    vm.power_on(false).unwrap();
    assert_eq!(vm.power(), Power::Running);
    assert!(!vm.folder().join(&saved.file).exists());
    until("restored picture", || has_picture(&vm));

    vm.take_snapshot("with memory", "", false).unwrap();
    assert_eq!(vm.power(), Power::Running);
    let snapshot = vm.status().config.snapshots.items[0].clone();
    let memory = snapshot.memory.clone().expect("memory was captured");
    assert_eq!(snapshot.accelerator.as_deref(), Some("tcg"));
    vm.edit(false, |config| config.snapshots.items[0].accelerator = Some("unknown".into())).unwrap();
    let before = std::fs::read(&vm.file).unwrap();
    let layers = files(vm.folder());
    assert!(vm.go_to_snapshot(snapshot.id).is_err());
    assert_eq!(vm.power(), Power::Running);
    assert_eq!(std::fs::read(&vm.file).unwrap(), before);
    assert_eq!(files(vm.folder()), layers);
    vm.edit(false, |config| config.snapshots.items[0].accelerator = Some("tcg".into())).unwrap();
    for _ in 0..2 {
        // Going back continues from the captured moment, as often as wanted.
        vm.go_to_snapshot(snapshot.id).unwrap();
        assert_eq!(vm.power(), Power::Running);
        assert!(vm.folder().join(&memory).exists());
    }
    vm.power_off().unwrap();
    vm.delete_snapshot(snapshot.id).unwrap();
    let left = files(vm.folder());
    assert!(!left.iter().any(|f| f.ends_with(".vmsn") || f.ends_with(".partial")), "{left:?}");
    assert!(lab.problems.lock().unwrap().is_empty(), "{:?}", lab.problems.lock().unwrap());
}

#[test]
fn survives_an_app_restart() {
    let Some(lab) = Lab::new("reattach") else { return };
    let vm = lab.create("other-arm64", |c| c.accel = AccelChoice::Emulated);
    vm.power_on(false).unwrap();
    vm.detach();
    let again = Vm::open(lab.env.clone(), &vm.file).unwrap();
    let error = again.power_on(false).unwrap_err().to_string();
    assert!(error.contains("already running"), "{error}");
    again.reattach();
    assert_eq!(again.power(), Power::Running);
    until("a picture", || has_picture(&again));
    again.power_off().unwrap();
    again.reattach();
    assert_eq!(again.power(), Power::Off);
}

#[test]
fn failures_are_explained() {
    let Some(lab) = Lab::new("fail") else { return };
    let vm = lab.create("other-arm64", |c| {
        c.accel = AccelChoice::Emulated;
        c.options.extra_args = vec!["-device".into(), "no-such-device".into()];
    });
    let error = vm.power_on(false).unwrap_err().to_string();
    assert!(error.contains("no-such-device"), "{error}");
    assert_eq!(vm.power(), Power::Off);

    vm.edit(true, |c| {
        c.options.extra_args.clear();
        c.drives[0].media = Media::Image(r"C:\missing.iso".into());
    })
    .unwrap();
    assert!(vm.power_on(false).unwrap_err().to_string().contains("missing.iso"));
    assert!(vm.power_off().is_err());
}

/// Every guest in the catalog must produce a command line QEMU accepts.
#[test]
fn every_catalog_guest_starts() {
    let Some(lab) = Lab::new("all") else { return };
    for guest in GUESTS {
        let vm = lab.create(guest.id, |c| {
            c.accel = AccelChoice::Emulated;
            c.nics[0].forwards.clear();
        });
        vm.power_on(true).unwrap_or_else(|e| panic!("{}: {e:#}", guest.id));
        assert_eq!(vm.power(), Power::Running, "{}", guest.id);
        vm.power_off().unwrap();
    }
}

#[test]
fn every_device_choice_starts() {
    use emupilot_core::model::{Adapter, Disk, DiskBus, Firmware, MediaDrive, NicModel, SerialPort, SerialTarget};
    let Some(lab) = Lab::new("dev") else { return };
    for (guest, firmwares) in [
        ("other-arm64", &[Firmware::Uefi][..]),
        ("other-x64", &[Firmware::Bios, Firmware::Uefi, Firmware::UefiSecure][..]),
        ("windows7-x64", &[Firmware::Bios][..]),
        ("other-old-pc", &[Firmware::Bios, Firmware::Uefi][..]),
    ] {
        let vm = lab.create(guest, |c| c.accel = AccelChoice::Emulated);
        let arch = vm.status().config.arch;
        let old_pc = vm.status().config.is_old_pc();
        for &bus in DiskBus::choices(arch).iter().filter(|bus| old_pc || **bus != DiskBus::Ide) {
            let file = vm.create_disk(1, false).unwrap();
            vm.edit(true, |c| {
                c.disks.push(Disk { id: c.free_id("disk"), file, bus, independent: false, compressed: None })
            })
            .unwrap();
        }
        vm.edit(true, |c| {
            (c.sound, c.usb) = (true, true);
            if arch == Arch::X86_64 {
                c.drives.push(MediaDrive::floppy("floppy1", Media::None));
                c.drives.push(MediaDrive::disc("cd1", Media::None));
            }
            for model in NicModel::choices(arch) {
                let mut nic = c.nics[0].clone();
                (nic.id, nic.model) = (c.free_id("net"), *model);
                nic.network = Network::HostOnly;
                nic.mac = emupilot_core::model::random_mac();
                c.nics.push(nic);
            }
            c.serial_ports.push(SerialPort { id: "com0".into(), target: SerialTarget::File("serial.log".into()) });
            c.serial_ports.push(SerialPort { id: "com1".into(), target: SerialTarget::Tcp(47_123) });
        })
        .unwrap();
        for firmware in firmwares {
            for adapter in Adapter::choices(arch) {
                vm.edit(true, |c| (c.firmware, c.display.adapter) = (*firmware, *adapter)).unwrap();
                vm.power_on(false).unwrap_or_else(|e| panic!("{guest} {firmware:?} {adapter:?}: {e:#}"));
                vm.power_off().unwrap();
            }
        }
        let _: Vec<Disk> = vm.status().config.disks;
    }
}

#[test]
fn clones_and_exports() {
    let Some(lab) = Lab::new("clone") else { return };
    let vm = lab.create("alpine-arm64", |c| c.accel = AccelChoice::Emulated);
    vm.take_snapshot("base", "", false).unwrap();
    let base = vm.status().config.snapshots.items[0].id;

    let linked = vm.clone_to(Some(base), true, "Linked", &lab.dir).unwrap();
    let full = vm.clone_to(None, false, "Full", &lab.dir).unwrap();
    assert!(vm.clone_to(None, true, "Nope", &lab.dir).is_err());
    assert!(!lab.dir.join("Nope").exists());
    assert!(vm.delete_snapshot(base).unwrap_err().to_string().contains("Linked"));
    assert!(vm.delete_from_disk().unwrap_err().to_string().contains("Linked"));

    let linked = Vm::open(lab.env.clone(), &linked).unwrap();
    let full = Vm::open(lab.env.clone(), &full).unwrap();
    let (a, b) = (linked.status().config, vm.status().config);
    assert!(a.id != b.id && a.nics[0].mac != b.nics[0].mac && a.snapshots.is_empty());
    let disk = |vm: &Vm| vm.disk_info(&vm.status().config.disks[0].file).unwrap();
    assert!(disk(&linked).backing_filename.is_some() && disk(&full).backing_filename.is_none());
    for clone in [&linked, &full] {
        clone.power_on(false).unwrap();
        clone.power_off().unwrap();
    }

    let ovf = full.export_ovf(&lab.dir.join("export")).unwrap();
    let import = Import::read(&ovf).unwrap();
    assert_eq!(import.guest.arch, Arch::Aarch64);
    let imported = import.create(&lab.qemu, &lab.dir.join("imported"), false, &|_| {}).unwrap();
    let imported = Vm::open(lab.env.clone(), &imported).unwrap();
    assert_eq!(disk(&imported).virtual_size, 1 << 30);
    imported.power_on(false).unwrap();
    imported.power_off().unwrap();

    linked.delete_from_disk().unwrap();
    vm.delete_snapshot(base).unwrap();
    full.expand_disk("disk0", 2 << 30).unwrap();
    full.compact_disk("disk0").unwrap();
    assert_eq!(disk(&full).virtual_size, 2 << 30);
    assert_eq!(catalog::guest("alpine-arm64", Arch::Aarch64).id, "alpine-arm64");
}
