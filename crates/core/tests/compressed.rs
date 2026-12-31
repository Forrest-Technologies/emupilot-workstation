//! Compressed disks with a real QEMU. Everything is checked by reading it back through QEMU as well.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};

use emupilot_core::catalog::guest;
use emupilot_core::host::{Host, Qemu};
use emupilot_core::image::Images;
use emupilot_core::library::{NewDisk, NewVm, inspect_disk};
use emupilot_core::model::{AccelChoice, Arch, Disk, Firmware, VmConfig};
use emupilot_core::ovf::Import;
use emupilot_core::packed::server;
use emupilot_core::prefs::Prefs;
use emupilot_core::vm::{Env, Event, Power, Vm};

const MIB: u64 = 1 << 20;

struct Lab {
    dir: PathBuf,
    qemu: Qemu,
    env: Arc<Env>,
    problems: Arc<Mutex<Vec<String>>>,
}

impl Lab {
    /// `None` when QEMU is not installed, so the suite still passes on a bare machine.
    fn new() -> Option<Self> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        // Where a test that does nothing must not pass.
        let required = std::env::var_os("EMUPILOT_REQUIRE_QEMU").is_some();
        let configured = std::env::var_os("EMUPILOT_QEMU_BIN").map(PathBuf::from);
        let Ok(qemu) = Qemu::locate(configured.as_deref()) else {
            assert!(!required, "QEMU is not installed");
            eprintln!("skipped: QEMU is not installed");
            return None;
        };
        assert!(!required || qemu.system_binary(Arch::X86_64).is_file(), "qemu-system-x86_64 is not installed");
        // The console or the app, to test with the server as a process of its own.
        if let Some(program) = std::env::var_os("EMUPILOT_DISK_SERVER") {
            let _ = server::PROGRAM.set(program.into());
        }
        let number = NUMBER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("epc-ü-{}-{number}", std::process::id()));
        std::fs::create_dir_all(dir.join("run")).unwrap();
        let problems = Arc::new(Mutex::new(Vec::new()));
        let seen = problems.clone();
        let env = Arc::new(Env {
            #[cfg(windows)]
            host: Host::probe(),
            #[cfg(unix)]
            host: Host,
            run_dir: dir.join("run"),
            #[cfg(windows)]
            switch_exe: PathBuf::from("unused"),
            prefs: Mutex::new(Prefs { qemu_dir: Some(qemu.dir.clone()), ..Default::default() }),
            sink: Box::new(move |event| {
                if let Event::Problem { title, detail, .. } = event {
                    seen.lock().unwrap().push(format!("{title}: {detail}"));
                }
            }),
        });
        Some(Self { dir, qemu, env, problems })
    }

    fn spec(&self, name: &str) -> NewVm {
        // With BIOS, which every installation of QEMU has.
        let mut spec = NewVm::recommended(guest("other-x64", Arch::X86_64), name, self.dir.join(name), 1);
        spec.firmware = Firmware::Bios;
        spec.disk = NewDisk::Create { gib: 1, preallocate: false };
        spec.memory_mib = 256;
        spec.network = None;
        spec
    }

    fn open(&self, file: &Path) -> Arc<Vm> {
        let mut config = VmConfig::load(file).unwrap();
        config.accel = AccelChoice::Emulated;
        config.sound = false;
        config.save(file).unwrap();
        Vm::open(self.env.clone(), file).unwrap()
    }

    fn create(&self, name: &str, compressed: bool) -> Arc<Vm> {
        let mut spec = self.spec(name);
        spec.compressed = compressed;
        self.open(&spec.create(&self.qemu).unwrap())
    }

    /// Runs `qemu-io` on the first disk, the way QEMU opens it.
    fn io(&self, vm: &Vm, commands: &[&str]) {
        self.io_on(vm.folder(), &vm.status().config.disks[0].file, commands);
    }

    fn io_on(&self, folder: &Path, file: &str, commands: &[&str]) {
        server::ensure(folder).unwrap();
        let mut command = Command::new(self.qemu.dir.join(format!("qemu-io{}", std::env::consts::EXE_SUFFIX)));
        for c in commands {
            command.args(["-c", c]);
        }
        let out = command.args(["-d", "unmap", "-f", "qcow2", file]).current_dir(folder).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !text.contains("ailed") && !text.contains("error"), "{commands:?}: {text}");
    }

    fn same(&self, vm: &Vm, original: &Path) {
        server::ensure(vm.folder()).unwrap();
        let mut command = Command::new(self.qemu.img());
        command.arg("compare").arg(&vm.status().config.disks[0].file).arg(original).current_dir(vm.folder());
        let out = command.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn length(vm: &Vm, file: &str) -> u64 {
    std::fs::metadata(vm.folder().join(file)).unwrap().len()
}

/// Size of the file that takes what the guest writes.
fn overlay(vm: &Vm) -> u64 {
    length(vm, &vm.status().config.disks[0].file)
}

fn compressed(vm: &Vm) -> String {
    vm.status().config.disks[0].compressed.clone().unwrap()
}

/// Data that looks like files: some of it repeats, some does not, and there are gaps.
fn sample(path: &Path, size: u64) {
    let mut state = 7u64;
    let mut data = vec![0u8; size as usize];
    for (n, chunk) in data.chunks_mut(50_000).enumerate() {
        for byte in chunk.iter_mut().take(if n % 5 == 4 { 0 } else { 47_111 }) {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            *byte = if n % 3 == 0 { (state >> 56) as u8 } else { b"the quick brown fox "[(state >> 60) as usize] };
        }
    }
    std::fs::write(path, data).unwrap();
}

#[test]
fn any_format_becomes_a_compressed_disk() {
    let Some(lab) = Lab::new() else { return };
    let raw = lab.dir.join("original.raw");
    sample(&raw, 24 * MIB);
    let images = Images { qemu: &lab.qemu, folder: &lab.dir };
    std::thread::scope(|scope| {
        for format in ["raw", "qcow2", "vmdk", "vhdx", "vdi", "vpc"] {
            let (lab, images, raw) = (&lab, &images, &raw);
            scope.spawn(move || {
                let file = format!("disk-{format}.{}", if format == "vpc" { "vhd" } else { format });
                images.convert("original.raw", &file, format, "", &|_| {}).unwrap();
                let import = Import::read(&lab.dir.join(&file)).unwrap();
                let vm = lab.open(&import.create(&lab.qemu, &lab.dir.join("imported"), true, &|_| {}).unwrap());
                let packed = compressed(&vm);
                assert!(length(&vm, &packed) < 14 * MIB, "{format}: {}", length(&vm, &packed));
                lab.same(&vm, raw);
                assert!(lab.dir.join(&file).exists(), "the original stays");

                // And once more from a compressed disk that belongs to nobody.
                if format == "raw" {
                    let loose = lab.dir.join("loose.brimg");
                    std::fs::copy(vm.folder().join(&packed), &loose).unwrap();
                    for compress in [true, false] {
                        let import = Import::read(&loose).unwrap();
                        let file = import.create(&lab.qemu, &lab.dir.join("again"), compress, &|_| {}).unwrap();
                        let again = lab.open(&file);
                        assert_eq!(again.status().config.disks[0].compressed.is_some(), compress);
                        lab.same(&again, raw);
                    }
                }
            });
        }
    });
}

#[test]
fn a_disk_can_be_compressed_changed_and_decompressed() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", false);
    lab.io(&vm, &["write -P 1 0 40M", "write -P 2 100M 64k"]);
    let before = vm.disk_info("A.qcow2").unwrap().actual_size;
    vm.compress_disk("disk0").unwrap();
    assert!(vm.compress_disk("disk0").is_err());
    assert_eq!(compressed(&vm), "A.brimg");
    let after = vm.disk_info("A.qcow2").unwrap();
    assert!(after.actual_size < MIB && before > 40 * MIB, "{before} {}", after.actual_size);
    assert_eq!(after.virtual_size, 1 << 30);
    lab.io(&vm, &["read -P 1 0 40M", "read -P 2 100M 64k", "read -P 0 200M 1M"]);

    // Overwritten in part, cleared, and added.
    lab.io(&vm, &["write -P 3 1M 5M", "write -z 10M 3000k", "write -P 4 100M 4k", "write -P 5 1000M 1M"]);
    lab.io(&vm, &["discard 20M 3M"]);
    let check = [
        "read -P 0 20M 3M",
        "read -P 1 23M 1M",
        "read -P 1 0 1M",
        "read -P 3 1M 5M",
        "read -P 1 6M 4M",
        "read -P 0 10M 3000k",
    ];
    let more = ["read -P 1 13312k 1M", "read -P 4 100M 4k", "read -P 2 102404k 60k", "read -P 5 1000M 1M"];
    vm.store_changes().unwrap();
    assert!(overlay(&vm) < MIB, "the overlay is empty again");
    lab.io(&vm, &check);
    lab.io(&vm, &more);

    vm.expand_disk("disk0", 2 << 30).unwrap();
    lab.io(&vm, &["write -P 6 1900M 8M"]);
    vm.compact_disk("disk0").unwrap();
    assert_eq!(vm.disk_info("A.qcow2").unwrap().virtual_size, 2 << 30);
    lab.io(&vm, &["read -P 6 1900M 8M", "read -P 0 1100M 8M"]);
    lab.io(&vm, &check);

    vm.decompress_disk("disk0").unwrap();
    assert!(vm.status().config.disks[0].compressed.is_none() && !vm.folder().join("A.brimg").exists());
    assert!(vm.disk_info("A.qcow2").unwrap().backing_filename.is_none());
    lab.io(&vm, &check);
    lab.io(&vm, &more);
    assert_eq!(*lab.problems.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn attached_disks_are_converted_in_place() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", false);
    let images = Images { qemu: &lab.qemu, folder: vm.folder() };
    lab.io(&vm, &["write -P 1 0 4M"]);
    images.convert("A.qcow2", "Inside.vmdk", "vmdk", "", &|_| {}).unwrap();
    let outside = lab.dir.join("Outside.vhdx");
    images.convert("A.qcow2", &outside.to_string_lossy(), "vhdx", "", &|_| {}).unwrap();
    for (file, stays) in [("Inside.vmdk".to_owned(), false), (outside.to_string_lossy().into_owned(), true)] {
        vm.edit(true, |c| (c.disks[0].file, c.disks[0].compressed) = (file.clone(), None)).unwrap();
        vm.compress_disk("disk0").unwrap();
        assert!(vm.status().config.disks[0].file.ends_with(".qcow2"));
        assert_eq!(vm.folder().join(file).exists(), stays);
        lab.io(&vm, &["read -P 1 0 4M", "read -P 0 4M 4M"]);
    }
}

#[test]
fn snapshots_and_clones_work_on_top() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 8M"]);
    vm.store_changes().unwrap();
    vm.take_snapshot("one", "", false).unwrap();
    let one = vm.status().config.snapshots.items[0].id;
    lab.io(&vm, &["write -P 2 0 5M"]);
    let packed = length(&vm, "A.brimg");
    vm.store_changes().unwrap();
    assert_eq!(length(&vm, "A.brimg"), packed, "a snapshot still needs what it holds");
    assert!(vm.compress_disk("disk0").is_err() && vm.decompress_disk("disk0").is_err());
    vm.take_snapshot("two", "", false).unwrap();
    let two = vm.status().config.snapshots.items[1].id;

    let linked = lab.open(&vm.clone_to(Some(one), true, "Linked", &lab.dir).unwrap());
    lab.io(&linked, &["read -P 1 0 8M", "write -P 3 0 6M"]);
    linked.store_changes().unwrap();
    assert!(linked.compress_disk("disk0").is_err() && linked.compact_disk("disk0").is_err());
    let full = lab.open(&vm.clone_to(Some(two), false, "Full", &lab.dir).unwrap());
    assert_eq!(compressed(&full), "Full.brimg");
    lab.io(&full, &["read -P 2 0 5M", "read -P 1 5M 3M"]);
    let ovf = full.export_ovf(&lab.dir.join("export")).unwrap();
    assert!(ovf.exists());

    vm.go_to_snapshot(one).unwrap();
    lab.io(&vm, &["read -P 1 0 8M", "write -P 4 7M 1M"]);
    linked.delete_from_disk().unwrap();
    assert!(!linked.folder().exists());
    // Two branches grow from this one, so both take a copy of what they inherit.
    vm.delete_snapshot(one).unwrap();
    lab.io(&vm, &["read -P 1 0 7M", "read -P 4 7M 1M"]);
    vm.go_to_snapshot(two).unwrap();
    lab.io(&vm, &["read -P 2 0 5M", "read -P 1 5M 3M"]);
    vm.delete_snapshot(two).unwrap();
    assert!(vm.status().config.snapshots.is_empty());
    vm.compact_disk("disk0").unwrap();
    assert!(overlay(&vm) < MIB && length(&vm, "A.brimg") < MIB);
    lab.io(&vm, &["read -P 2 0 5M", "read -P 1 5M 3M"]);

    // The folder can be moved, and leaves nothing behind when the machine is deleted.
    let moved = lab.dir.join("Moved somewhere else");
    server::dismiss(vm.folder());
    std::thread::sleep(Duration::from_secs(1));
    std::fs::rename(vm.folder(), &moved).unwrap();
    let vm = lab.open(&moved.join("A.ftvm"));
    lab.io(&vm, &["read -P 2 0 5M", "read -P 1 5M 3M"]);
    vm.delete_from_disk().unwrap();
    assert!(!moved.exists());
    assert_eq!(*lab.problems.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn changes_are_compressed_after_power_off() {
    let Some(lab) = Lab::new() else { return };
    if !lab.qemu.system_binary(Arch::X86_64).is_file() {
        eprintln!("skipped: qemu-system-x86_64 is not installed");
        return;
    }
    let vm = lab.create("A", true);
    let write = |vm: &Vm, command: &str| {
        let line = format!("qemu-io disk0 \"{command}\"");
        let session = vm.session().unwrap();
        session.qmp.execute("human-monitor-command", serde_json::json!({ "command-line": line })).unwrap();
    };
    vm.power_on(false).unwrap();
    write(&vm, "write -P 1 0 32M");
    let bytes = emupilot_core::compress::overlay_bytes(vm.folder(), &vm.status().config);
    assert_eq!(bytes, overlay(&vm));
    assert!(bytes >= 32 * MIB);
    // The snapshot is taken and merged again while everything is in use.
    vm.take_snapshot("live", "", false).unwrap();
    write(&vm, "write -P 2 1M 6M");
    vm.delete_snapshot(vm.status().config.snapshots.items[0].id).unwrap();
    vm.power_off().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while overlay(&vm) > MIB || vm.status().activity.is_some() {
        assert!(Instant::now() < deadline, "the changes were not compressed: {:?}", lab.problems.lock().unwrap());
        std::thread::sleep(Duration::from_millis(50));
    }
    lab.io(&vm, &["read -P 1 0 1M", "read -P 2 1M 6M", "read -P 1 7M 25M", "read -P 0 32M 1M"]);

    // Whoever wants to use the machine does not have to wait.
    vm.power_on(false).unwrap();
    write(&vm, "write -P 3 0 400M");
    vm.power_off().unwrap();
    for _ in 0..3 {
        vm.power_on(false).unwrap();
        assert_eq!(vm.power(), Power::Running);
        vm.power_off().unwrap();
    }
    vm.store_changes().unwrap();
    lab.io(&vm, &["read -P 3 0 400M", "read -P 0 400M 1M"]);
    assert!(overlay(&vm) < MIB);
    assert_eq!(*lab.problems.lock().unwrap(), Vec::<String>::new());
}

/// Reads the whole disk as a guest would see it.
fn contents(lab: &Lab, vm: &Vm) -> Vec<u8> {
    let images = Images { qemu: &lab.qemu, folder: vm.folder() };
    images.convert(&vm.status().config.disks[0].file, "contents.raw", "raw", "", &|_| {}).unwrap();
    let file = vm.folder().join("contents.raw");
    let data = std::fs::read(&file).unwrap();
    std::fs::remove_file(file).unwrap();
    data
}

#[test]
fn copies_of_a_compressed_disk_are_not_mistaken_for_it() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("M", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    vm.store_changes().unwrap();
    for copy in ["A.brimg", "M - Copy.brimg", "Z.brimg"] {
        std::fs::copy(vm.folder().join("M.brimg"), vm.folder().join(copy)).unwrap();
    }
    for n in 2..5 {
        lab.io(&vm, &[&format!("read -P {} 0 6M", n - 1), &format!("write -P {n} 0 6M")]);
        vm.store_changes().unwrap();
        assert!(overlay(&vm) < MIB);
    }
    lab.io(&vm, &["read -P 4 0 6M"]);
    assert_eq!(*lab.problems.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn contents_that_look_like_an_image_stay_contents() {
    let Some(lab) = Lab::new() else { return };
    std::fs::write(lab.dir.join("secret"), vec![b's'; MIB as usize]).unwrap();
    let images = Images { qemu: &lab.qemu, folder: &lab.dir };
    let secret = lab.dir.join("secret").to_string_lossy().into_owned();
    // What a guest could write to the start of its disk. The size is not a multiple of anything.
    images.create("evil.raw", MIB, false).unwrap();
    let mut evil = std::fs::read(lab.dir.join("evil.raw")).unwrap();
    let at = 60_000;
    evil[at..at + secret.len()].copy_from_slice(secret.as_bytes());
    evil[8..16].copy_from_slice(&(at as u64).to_be_bytes());
    evil[16..20].copy_from_slice(&(secret.len() as u32).to_be_bytes());
    evil.resize(3 * MIB as usize + 1536, 7);
    std::fs::write(lab.dir.join("evil.raw"), &evil).unwrap();

    let vm = lab.create("A", false);
    let attached = lab.dir.join("evil.raw").to_string_lossy().into_owned();
    vm.edit(true, |c| c.disks[0].file = attached).unwrap();
    vm.compress_disk("disk0").unwrap();
    assert!(contents(&lab, &vm) == evil);
    let loose = lab.dir.join("loose.brimg");
    std::fs::copy(vm.folder().join(compressed(&vm)), &loose).unwrap();
    for compress in [true, false] {
        let file = Import::read(&loose).unwrap().create(&lab.qemu, &lab.dir.join("B"), compress, &|_| {}).unwrap();
        assert!(contents(&lab, &lab.open(&file)) == evil, "compress: {compress}");
    }
    vm.decompress_disk("disk0").unwrap();
    assert!(contents(&lab, &vm) == evil);
}

#[test]
fn files_of_others_are_left_alone() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", false);
    let images = Images { qemu: &lab.qemu, folder: &lab.dir };
    images.convert("A/A.qcow2", "Other.vdi", "vdi", "", &|_| {}).unwrap();
    vm.edit(true, |c| c.disks[0].file = "../Other.vdi".into()).unwrap();
    assert!(vm.compress_disk("disk0").is_err());
    assert!(lab.dir.join("Other.vdi").is_file() && !vm.folder().join("Other.brimg").exists());

    #[cfg(unix)]
    {
        let vm = lab.create("B", true);
        lab.io(&vm, &["write -P 1 0 6M"]);
        let victim = lab.dir.join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, vm.folder().join("B.qcow2.new")).unwrap();
        vm.store_changes().unwrap();
        lab.io(&vm, &["read -P 1 0 6M"]);
        assert_eq!(std::fs::read_link(vm.folder().join("B.qcow2.new")).unwrap(), victim);
        vm.decompress_disk("disk0").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        lab.io(&vm, &["read -P 1 0 6M"]);
    }
}

#[test]
fn the_configuration_recovers_from_an_interruption() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    let file = vm.file.clone();
    lab.io(&vm, &["write -P 1 0 6M"]);
    let good = std::fs::read(&file).unwrap();
    // As if the disk had been compressed, but the configuration not been saved.
    vm.edit(true, |c| c.disks[0].compressed = None).unwrap();
    vm.store_changes().unwrap();
    assert_eq!(compressed(&vm), "A.brimg");
    assert!(overlay(&vm) < MIB);
    vm.decompress_disk("disk0").unwrap();
    std::fs::write(&file, good).unwrap();
    let vm = lab.open(&file);
    vm.store_changes().unwrap();
    assert_eq!(vm.status().config.disks[0].compressed, None);
    lab.io(&vm, &["read -P 1 0 6M"]);

    let vm = lab.create("B", true);
    std::fs::remove_file(vm.folder().join("B.brimg")).unwrap();
    assert!(vm.power_on(false).unwrap_err().to_string().contains("could not be found"));
    assert_eq!(vm.power(), Power::Off);
}

#[test]
fn powering_on_twice_while_changes_are_compressed() {
    let Some(lab) = Lab::new() else { return };
    if !lab.qemu.system_binary(Arch::X86_64).is_file() {
        return;
    }
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 600M"]);
    let fold = std::thread::spawn({
        let vm = vm.clone();
        move || vm.store_changes().unwrap()
    });
    while vm.status().activity.is_none() {
        std::thread::sleep(Duration::from_millis(1));
    }
    // Linux ends QEMU together with the thread that started it, so both stay until the machine is off.
    let done = Arc::new(Barrier::new(3));
    let (tell, started) = mpsc::channel();
    let threads = [tell.clone(), tell].map(|tell| {
        let (vm, done) = (vm.clone(), done.clone());
        std::thread::spawn(move || {
            tell.send(vm.power_on(false).is_ok()).unwrap();
            drop(tell);
            done.wait();
        })
    });
    let started: Vec<_> = started.iter().collect();
    fold.join().unwrap();
    let happened = || {
        let log = std::fs::read(vm.log_file()).unwrap_or_default();
        format!("{:?}\n{}", lab.problems.lock().unwrap(), String::from_utf8_lossy(&log))
    };
    assert_eq!(started.iter().filter(|ok| **ok).count(), 1, "{}", happened());
    assert_eq!(vm.power(), Power::Running, "{}", happened());
    vm.power_off().unwrap();
    done.wait();
    threads.into_iter().for_each(|t| t.join().unwrap());
    vm.store_changes().unwrap();
    lab.io(&vm, &["read -P 1 0 600M"]);
}

#[test]
fn a_copied_overlay_keeps_the_compressed_disk() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    vm.store_changes().unwrap();
    lab.io(&vm, &["write -P 2 0 5M"]);
    std::fs::copy(vm.folder().join("A.qcow2"), vm.folder().join("B.qcow2")).unwrap();
    assert!(inspect_disk(&lab.qemu, &vm.folder().join("B.qcow2"), vm.folder()).is_err());
    let away = lab.dir.join("away.qcow2");
    std::fs::copy(vm.folder().join("A.qcow2"), &away).unwrap();
    assert!(inspect_disk(&lab.qemu, &vm.folder().join("A.qcow2"), &lab.dir).is_err());
    assert!(inspect_disk(&lab.qemu, &away, vm.folder()).is_err());
    let mut second = vm.status().config.disks[0].clone();
    (second.id, second.file, second.compressed) = ("disk1".into(), "B.qcow2".into(), None);
    vm.edit(true, |c| c.disks.push(second)).unwrap();
    lab.io_on(vm.folder(), "B.qcow2", &["write -P 3 0 5M"]);

    let refused = vm.store_changes().unwrap_err().to_string();
    assert!(refused.contains("B.qcow2"), "{refused}");
    assert!(vm.compact_disk("disk0").is_err());
    assert_eq!(vm.status().config.disks[1].compressed, None);
    vm.decompress_disk("disk0").unwrap();
    assert!(vm.folder().join("A.brimg").exists());
    lab.io(&vm, &["read -P 2 0 5M", "read -P 1 5M 1M"]);
    lab.io_on(vm.folder(), "B.qcow2", &["read -P 3 0 5M", "read -P 1 5M 1M"]);
    // Now it is the only one.
    vm.store_changes().unwrap();
    assert_eq!(vm.status().config.disks[1].compressed.as_deref(), Some("A.brimg"));
    lab.io_on(vm.folder(), "B.qcow2", &["read -P 3 0 5M", "read -P 1 5M 1M"]);
    vm.delete_from_disk().unwrap();
    assert!(!vm.folder().exists());
}

#[test]
fn a_disk_that_was_added_again_can_be_cloned() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    let disk = vm.status().config.disks[0].clone();
    vm.edit(true, |c| c.disks.clear()).unwrap();
    inspect_disk(&lab.qemu, &vm.folder().join("A.qcow2"), vm.folder()).unwrap();
    vm.edit(true, |c| c.disks.push(Disk { compressed: None, ..disk })).unwrap();
    vm.take_snapshot("one", "", false).unwrap();
    let one = vm.status().config.snapshots.items[0].id;
    let linked = lab.open(&vm.clone_to(Some(one), true, "Linked", &lab.dir).unwrap());
    lab.io(&linked, &["read -P 1 0 6M"]);

    // The overlay of another machine is of no use alone, also further down.
    let import = Import::read(&vm.folder().join(&vm.status().config.disks[0].file)).unwrap();
    for compress in [true, false] {
        let refused = import.create(&lab.qemu, &lab.dir.join("B"), compress, &|_| {}).unwrap_err();
        assert!(format!("{refused:#}").contains("only holds the changes"), "{refused:#}");
    }
    linked.delete_from_disk().unwrap();
    vm.delete_from_disk().unwrap();
    assert!(!vm.folder().exists());
}

#[test]
fn a_snapshot_with_two_branches_is_deleted_while_running() {
    let Some(lab) = Lab::new() else { return };
    if !lab.qemu.system_binary(Arch::X86_64).is_file() {
        return;
    }
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    vm.store_changes().unwrap();
    vm.take_snapshot("one", "", false).unwrap();
    lab.io(&vm, &["write -P 2 0 1M"]);
    vm.take_snapshot("two", "", false).unwrap();
    let [one, two] = [0, 1].map(|n| vm.status().config.snapshots.items[n].id);
    vm.go_to_snapshot(one).unwrap();
    lab.io(&vm, &["write -P 3 1M 1M"]);
    vm.power_on(false).unwrap();
    vm.delete_snapshot(one).unwrap();
    vm.power_off().unwrap();
    lab.io(&vm, &["read -P 1 0 1M", "read -P 3 1M 1M", "read -P 1 2M 4M"]);
    vm.power_on(false).unwrap();
    vm.power_off().unwrap();
    vm.go_to_snapshot(two).unwrap();
    lab.io(&vm, &["read -P 2 0 1M", "read -P 1 1M 5M"]);
    assert_eq!(*lab.problems.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn copies_that_a_machine_uses_anyway_are_protected() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    let away = lab.dir.join("away.qcow2").to_string_lossy().into_owned();
    std::fs::copy(vm.folder().join("A.qcow2"), &away).unwrap();
    // As if the configuration had been edited by hand.
    let mut second = vm.status().config.disks[0].clone();
    (second.id, second.file, second.compressed) = ("disk1".into(), away.clone(), None);
    vm.edit(true, |c| c.disks.push(second)).unwrap();
    assert!(vm.store_changes().unwrap_err().to_string().contains("away.qcow2"));
    lab.io_on(vm.folder(), &away, &["read -P 1 0 6M"]);

    // Another machine in the same folder has a disk that this one compresses.
    let vm = lab.create("C", false);
    let images = Images { qemu: &lab.qemu, folder: vm.folder() };
    images.convert("C.qcow2", "Shared.vmdk", "vmdk", "", &|_| {}).unwrap();
    vm.edit(true, |c| c.disks[0].file = "Shared.vmdk".into()).unwrap();
    std::fs::copy(&vm.file, vm.folder().join("Other.ftvm")).unwrap();
    vm.compress_disk("disk0").unwrap();
    assert!(vm.folder().join("Shared.vmdk").exists());
}

#[test]
fn an_older_copy_does_not_replace_a_missing_disk() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("M", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    std::fs::copy(vm.folder().join("M.brimg"), vm.folder().join("M - Copy.brimg")).unwrap();
    vm.store_changes().unwrap();
    lab.io(&vm, &["write -P 2 0 5M"]);
    std::fs::rename(vm.folder().join("M.brimg"), lab.dir.join("M.brimg")).unwrap();
    let copy = std::fs::read(vm.folder().join("M - Copy.brimg")).unwrap();
    assert!(vm.store_changes().is_err());
    assert!(vm.power_on(false).is_err());
    assert_eq!(compressed(&vm), "M.brimg");
    assert!(std::fs::read(vm.folder().join("M - Copy.brimg")).unwrap() == copy);
    // Nothing may be made of the copy, also when the disk is there and damaged.
    let overlay = std::fs::read(vm.folder().join("M.qcow2")).unwrap();
    let refused = || {
        assert!(vm.power_on(false).is_err() && vm.decompress_disk("disk0").is_err());
        assert!(vm.compact_disk("disk0").is_err());
        assert!(vm.clone_to(None, false, "Full", &lab.dir).is_err());
        assert!(vm.export_ovf(&lab.dir.join("export")).is_err());
        assert!(std::fs::read(vm.folder().join("M.qcow2")).unwrap() == overlay);
        assert!(std::fs::read(vm.folder().join("M - Copy.brimg")).unwrap() == copy);
    };
    refused();
    std::fs::write(vm.folder().join("M.brimg"), "damaged").unwrap();
    refused();
    // Somebody restored the wrong file.
    let other = lab.create("Other", true);
    std::fs::copy(other.folder().join("Other.brimg"), vm.folder().join("M.brimg")).unwrap();
    refused();
    std::fs::remove_file(vm.folder().join("M.brimg")).unwrap();
    std::fs::rename(lab.dir.join("M.brimg"), vm.folder().join("M.brimg")).unwrap();
    vm.store_changes().unwrap();
    lab.io(&vm, &["read -P 2 0 5M", "read -P 1 5M 1M"]);
    std::fs::remove_file(vm.folder().join("M.brimg")).unwrap();
    vm.delete_from_disk().unwrap();
    assert!(std::fs::read(vm.folder().join("M - Copy.brimg")).unwrap() == copy);
}

#[test]
fn a_disk_added_again_below_snapshots_can_be_cloned() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    let disk = vm.status().config.disks[0].clone();
    vm.edit(true, |c| c.disks.clear()).unwrap();
    vm.take_snapshot("empty", "", false).unwrap();
    vm.edit(true, |c| c.disks.push(Disk { compressed: None, ..disk })).unwrap();
    vm.take_snapshot("one", "", false).unwrap();
    let one = vm.status().config.snapshots.items[1].id;
    let linked = lab.open(&vm.clone_to(Some(one), true, "Linked", &lab.dir).unwrap());
    lab.io(&linked, &["read -P 1 0 6M"]);
    if lab.qemu.system_binary(Arch::X86_64).is_file() {
        linked.power_on(false).unwrap();
        linked.power_off().unwrap();
    }
    linked.delete_from_disk().unwrap();
    vm.delete_from_disk().unwrap();
    assert!(!vm.folder().exists());
}

#[test]
fn raw_disks_are_never_taken_for_something_else() {
    let Some(lab) = Lab::new() else { return };
    let secret = lab.dir.join("secret");
    std::fs::write(&secret, vec![b's'; MIB as usize]).unwrap();
    let vm = lab.create("A", false);
    let run = |args: &[&str]| {
        assert!(Command::new(lab.qemu.img()).args(args).current_dir(vm.folder()).output().unwrap().status.success());
    };
    // What a guest could write to its disk: an image on top of a file of the host.
    run(&["create", "-q", "-f", "qcow2", "-b", &secret.to_string_lossy(), "-F", "raw", "disk.raw", "1M"]);
    let mut evil = std::fs::read(vm.folder().join("disk.raw")).unwrap();
    evil.resize(2 * MIB as usize, 7);
    std::fs::write(vm.folder().join("disk.raw"), &evil).unwrap();
    vm.edit(true, |c| c.disks[0].file = "disk.raw".into()).unwrap();

    assert_eq!(vm.disk_info("disk.raw").unwrap().virtual_size, 2 * MIB);
    vm.compact_disk("disk0").unwrap();
    assert!(contents(&lab, &vm) == evil);
    let full = lab.open(&vm.clone_to(None, false, "Full", &lab.dir).unwrap());
    assert!(contents(&lab, &full) == evil);
    let package = vm.export_ovf(&lab.dir.join("export")).unwrap();
    for compress in [true, false] {
        let import = Import::read(&package).unwrap();
        let file = import.create(&lab.qemu, &lab.dir.join("imported"), compress, &|_| {}).unwrap();
        assert!(contents(&lab, &lab.open(&file)) == evil);
        let import = Import::read(&vm.folder().join("disk.raw")).unwrap();
        let refused = import.create(&lab.qemu, &lab.dir.join("refused"), compress, &|_| {}).unwrap_err();
        assert!(format!("{refused:#}").contains("another image"), "{refused:#}");
    }
    vm.take_snapshot("one", "", false).unwrap();
    assert!(contents(&lab, &vm) == evil);
    let one = vm.status().config.snapshots.items[0].id;
    let linked = lab.open(&vm.clone_to(Some(one), true, "Linked", &lab.dir).unwrap());
    assert!(contents(&lab, &linked) == evil);
    linked.delete_from_disk().unwrap();
    vm.delete_snapshot(one).unwrap();
    assert!(contents(&lab, &vm) == evil);
}

#[test]
fn images_cannot_take_in_files_of_other_folders() {
    let Some(lab) = Lab::new() else { return };
    let secret = lab.dir.join("secret");
    std::fs::write(&secret, vec![b's'; MIB as usize]).unwrap();
    let folder = lab.dir.join("Bücher");
    std::fs::create_dir(&folder).unwrap();
    let images = Images { qemu: &lab.qemu, folder: &folder };
    let refused = |file: &str| {
        let import = Import::read(&folder.join(file)).unwrap();
        for compress in [true, false] {
            let e = import.create(&lab.qemu, &lab.dir.join("made"), compress, &|_| {}).unwrap_err();
            let e = format!("{e:#}");
            assert!(
                e.contains("in another folder")
                    || e.contains("not a file")
                    || e.contains("too many")
                    || e.contains("cannot be read"),
                "{e}"
            );
        }
    };
    let accepted = |file: &str| {
        let import = Import::read(&folder.join(file)).unwrap();
        import.create(&lab.qemu, &lab.dir.join("made"), true, &|_| {}).unwrap();
    };
    sample(&folder.join("a.raw"), 2 * MIB);
    images.convert("a.raw", "flat.vmdk", "vmdk", "subformat=monolithicFlat", &|_| {}).unwrap();
    images.convert("a.raw", "split.vmdk", "vmdk", "subformat=twoGbMaxExtentSparse", &|_| {}).unwrap();
    accepted("flat.vmdk");
    accepted("split.vmdk");
    // Another name that looks the same where such letters are lost does not matter.
    images.convert("a.raw", "Tür.vmdk", "vmdk", "", &|_| {}).unwrap();
    images.convert("a.raw", "Tör.vmdk", "vmdk", "", &|_| {}).unwrap();
    accepted("Tür.vmdk");
    let text = std::fs::read_to_string(folder.join("flat.vmdk")).unwrap();
    std::fs::write(folder.join("flat.vmdk"), text.replace("flat-flat.vmdk", "../secret")).unwrap();
    refused("flat.vmdk");

    let create = |options: &str, file: &str| {
        let mut command = Command::new(lab.qemu.img());
        command.args(["create", "-q", "-f", "qcow2", "-o", options, file, "1M"]).current_dir(&folder);
        assert!(command.output().unwrap().status.success());
    };
    create(&format!("data_file={}", folder.join("data.bin").display()), "good.qcow2");
    accepted("good.qcow2");
    // Creating it would clear the file, so it is only named afterwards.
    create(&format!("data_file={}", lab.dir.join("abcdef").display()), "evil.qcow2");
    let evil = std::fs::read(folder.join("evil.qcow2")).unwrap();
    let at = evil.windows(6).position(|w| w == b"abcdef").unwrap();
    std::fs::write(folder.join("evil.qcow2"), [&evil[..at], b"secret", &evil[at + 6..]].concat()).unwrap();
    refused("evil.qcow2");
    // A backing file elsewhere is fine if it is an image, as for a linked clone.
    let base = lab.dir.join("base.qcow2").to_string_lossy().into_owned();
    Images { qemu: &lab.qemu, folder: &lab.dir }.create(&base, MIB, false).unwrap();
    let overlay = |file: &str, backing: &str, format: &str| {
        let mut command = Command::new(lab.qemu.img());
        command.args(["create", "-q", "-u", "-f", "qcow2", "-b", backing, "-F", format, file, "2M"]);
        command.current_dir(&folder);
        assert!(command.output().unwrap().status.success());
    };
    overlay("clone.qcow2", &base, "qcow2");
    accepted("clone.qcow2");
    overlay("near.qcow2", "a.raw", "raw");
    accepted("near.qcow2");
    overlay("far.qcow2", &secret.to_string_lossy(), "raw");
    refused("far.qcow2");
    overlay("farther.qcow2", "far.qcow2", "qcow2");
    refused("farther.qcow2");
    overlay("circle.qcow2", "back.qcow2", "qcow2");
    overlay("back.qcow2", "circle.qcow2", "qcow2");
    refused("circle.qcow2");
    // Nobody may be made to connect to something either.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    for (n, format) in ["raw", "qcow2"].iter().enumerate() {
        overlay(&format!("net{n}.qcow2"), &format!("nbd://127.0.0.1:{port}/x"), format);
        refused(&format!("net{n}.qcow2"));
    }
    // QEMU opens these parts already to describe the image.
    let extent = format!("RW 2048 FLAT \"nbd://127.0.0.1:{port}/x\" 0\n");
    let description =
        format!("# Disk DescriptorFile\nversion=1\nCID=1\nparentCID=ffffffff\ncreateType=\"monolithicFlat\"\n{extent}");
    std::fs::write(folder.join("net.vmdk"), &description).unwrap();
    refused("net.vmdk");
    let mut packed = vec![0; 512];
    packed[..5].copy_from_slice(b"KDMV\x01");
    packed[28] = 1;
    std::fs::write(folder.join("inner.vmdk"), [&packed[..], description.as_bytes()].concat()).unwrap();
    refused("inner.vmdk");
    let outer = description
        .replace(&format!("nbd://127.0.0.1:{port}/x"), "inner.vmdk")
        .replace("FLAT", "SPARSE")
        .replace("\" 0\n", "\"\n");
    std::fs::write(folder.join("outer.vmdk"), outer).unwrap();
    refused("outer.vmdk");
    // QEMU lets the place of the description overflow.
    packed[28..36].copy_from_slice(&(1u64 << 55 | 1).to_le_bytes());
    std::fs::write(folder.join("overflow.vmdk"), [&packed[..], description.as_bytes()].concat()).unwrap();
    refused("overflow.vmdk");
    // Names in a part begin at the folder of the whole image.
    std::fs::create_dir(folder.join("sub")).unwrap();
    let naming = |extent: &str| {
        description.replace("FLAT", "SPARSE").replace(&format!("nbd://127.0.0.1:{port}/x\" 0"), &format!("{extent}\""))
    };
    packed[28..36].copy_from_slice(&1u64.to_le_bytes());
    std::fs::write(folder.join("nested.vmdk"), naming("sub/part.vmdk")).unwrap();
    std::fs::write(folder.join("sub/part.vmdk"), [&packed[..], naming("inner.vmdk").as_bytes()].concat()).unwrap();
    refused("nested.vmdk");
    std::fs::write(folder.join("text"), format!("createType=\"monolithicFlat\"\n{extent}")).unwrap();
    overlay("forced.qcow2", "text", "vmdk");
    refused("forced.qcow2");
    let patched = |file: &str, from: &[u8], to: &[u8]| {
        let data = std::fs::read(folder.join(file)).unwrap();
        let at = data.windows(from.len()).position(|w| w == from).unwrap();
        std::fs::write(folder.join(file), [&data[..at], to, &data[at + from.len()..]].concat()).unwrap();
    };
    let address = format!("nbd://127.0.0.1:{port}/x");
    create(&format!("data_file={}", "d".repeat(address.len())), "data.qcow2");
    patched("data.qcow2", "d".repeat(address.len()).as_bytes(), address.as_bytes());
    refused("data.qcow2");
    // A name that is not text must not lead to a harmless file that is only shown the same.
    images.create("plain.qcow2", MIB, false).unwrap();
    std::fs::copy(folder.join("plain.qcow2"), folder.join("\u{FFFD}.qcow2")).unwrap();
    overlay("bytes.qcow2", "Y.qcow2", "qcow2");
    patched("bytes.qcow2", b"Y.qcow2", b"\xFF.qcow2");
    refused("bytes.qcow2");
    #[cfg(windows)]
    {
        images.create("ü.qcow2", MIB, false).unwrap();
        overlay("decoy.qcow2", "YY.qcow2", "qcow2");
        patched("decoy.qcow2", b"YY.qcow2", "ü.qcow2".as_bytes());
        refused("decoy.qcow2");
    }
    assert!(listener.accept().is_err());
}

#[test]
fn names_can_have_letters_outside_of_ascii() {
    let Some(lab) = Lab::new() else { return };
    for (name, older) in [("Büro, größer", false), ("Älter", true)] {
        let vm = lab.create(name, false);
        if older {
            // Earlier versions named the disk like the machine, which QEMU cannot start with on Windows.
            std::fs::rename(vm.folder().join(&vm.status().config.disks[0].file), vm.folder().join("Größer, ä.qcow2"))
                .unwrap();
            vm.edit(true, |c| c.disks[0].file = "Größer, ä.qcow2".into()).unwrap();
        }
        lab.io(&vm, &["write -P 1 0 12M"]);
        vm.compress_disk("disk0").unwrap();
        lab.io(&vm, &["write -P 2 4M 6M"]);
        vm.store_changes().unwrap();
        assert!(overlay(&vm) < MIB);
        vm.take_snapshot("one", "", false).unwrap();
        let one = vm.status().config.snapshots.items[0].id;
        lab.io(&vm, &["write -P 3 8M 1M"]);
        let check = ["read -P 1 0 4M", "read -P 2 4M 4M", "read -P 3 8M 1M", "read -P 2 9M 1M", "read -P 1 10M 2M"];
        if lab.qemu.system_binary(Arch::X86_64).is_file() && !(older && cfg!(windows)) {
            vm.power_on(false).unwrap();
            vm.power_off().unwrap();
            vm.store_changes().unwrap();
        }
        let linked = lab.open(&vm.clone_to(Some(one), true, &format!("{name}, verknüpft"), &lab.dir).unwrap());
        lab.io(&linked, &["read -P 2 4M 6M", "read -P 1 10M 2M"]);
        linked.delete_from_disk().unwrap();
        vm.delete_snapshot(one).unwrap();
        vm.compact_disk("disk0").unwrap();
        lab.io(&vm, &check);
        vm.decompress_disk("disk0").unwrap();
        lab.io(&vm, &check);
    }

    // An image that builds on another one, next to a name that looks the same where such letters are lost.
    let images = Images { qemu: &lab.qemu, folder: &lab.dir };
    for name in ["Tür.qcow2", "Tor.qcow2", "Tör.qcow2"] {
        images.create(name, MIB, false).unwrap();
    }
    images.create_overlay("Tär.qcow2", "Tür.qcow2").unwrap();
    let below = images.inspect("Tär.qcow2").unwrap().backing_filename;
    assert_eq!(below.as_deref(), Some("Tür.qcow2"));
    let path = lab.dir.join("Tär.qcow2").to_string_lossy().into_owned();
    images.compress(&path, None, "Packed.qcow2", "Packed.brimg", &|_| {}).unwrap();
    assert_eq!(*lab.problems.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn firmware_settings_are_found_under_either_name() {
    let Some(lab) = Lab::new() else { return };
    for name in ["Büro.nvram", "B_fcro.nvram"] {
        let vm = lab.create("Büro", false);
        std::fs::write(vm.folder().join(name), name).unwrap();
        assert_eq!(vm.nvram_file(), name);
        vm.take_snapshot("one", "", false).unwrap();
        let kept = vm.status().config.snapshots.items[0].nvram.clone().unwrap();
        assert_eq!(std::fs::read(vm.folder().join(kept)).unwrap(), name.as_bytes());
        vm.delete_from_disk().unwrap();
        assert!(!vm.folder().exists());
    }
    let vm = lab.create(&"日本".repeat(40), false);
    lab.io(&vm, &["write -P 1 0 1M"]);
    vm.take_snapshot("one", "", false).unwrap();
}

#[test]
fn a_disk_of_two_machines_keeps_its_changes() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    lab.io(&vm, &["write -P 1 0 6M"]);
    let second = vm.folder().join("B").with_extension(vm.file.extension().unwrap());
    std::fs::copy(&vm.file, &second).unwrap();
    let before = std::fs::read(vm.folder().join("A.qcow2")).unwrap();
    vm.store_changes().unwrap();
    assert!(vm.compact_disk("disk0").is_err() && vm.decompress_disk("disk0").is_err());
    assert!(std::fs::read(vm.folder().join("A.qcow2")).unwrap() == before);
    std::fs::remove_file(second).unwrap();
    vm.store_changes().unwrap();
    assert!(std::fs::metadata(vm.folder().join("A.qcow2")).unwrap().len() < MIB);
    lab.io(&vm, &["read -P 1 0 6M"]);
}

#[test]
fn a_missing_disk_does_not_affect_other_machines() {
    let Some(lab) = Lab::new() else { return };
    let broken = lab.create("B", true);
    let folder = broken.folder().to_owned();
    std::fs::remove_file(folder.join("B.brimg")).unwrap();
    let vm = lab.open(&NewVm { folder, ..lab.spec("A") }.create(&lab.qemu).unwrap());
    lab.io(&vm, &["write -P 1 0 6M"]);
    let before = std::fs::read(&vm.file).unwrap();
    vm.compress_disk("disk0").unwrap();
    // As if this had been interrupted before the configuration was saved.
    std::fs::write(&vm.file, before).unwrap();
    let vm = lab.open(&vm.file);
    vm.store_changes().unwrap();
    assert_eq!(compressed(&vm), "A.brimg");
    lab.io(&vm, &["read -P 1 0 6M"]);
    assert!(broken.power_on(false).is_err());
}

#[test]
fn a_disk_with_snapshots_can_be_attached_again() {
    let Some(lab) = Lab::new() else { return };
    let vm = lab.create("A", true);
    vm.take_snapshot("one", "", false).unwrap();
    let file = vm.status().config.disks[0].file.clone();
    assert_ne!(file, "A.qcow2");
    inspect_disk(&lab.qemu, &vm.folder().join(&file), vm.folder()).unwrap();
    assert!(inspect_disk(&lab.qemu, &vm.folder().join(&file), &lab.dir).is_err());
}
