//! What the tests with a real QEMU share.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emupilot_core::catalog::GUESTS;
use emupilot_core::hardware::{Hardware, Kind};
use emupilot_core::host::{Host, Qemu};
use emupilot_core::library::{NewDisk, NewVm};
use emupilot_core::model::VmConfig;
use emupilot_core::prefs::Prefs;
use emupilot_core::vm::{Env, Event, Vm};

/// A folder for the VMs of one test, removed when it succeeds.
pub struct Lab {
    pub dir: PathBuf,
    pub qemu: Qemu,
    pub env: Arc<Env>,
    pub problems: Arc<Mutex<Vec<String>>>,
    vms: Mutex<Vec<Arc<Vm>>>,
}

impl Lab {
    pub fn new(name: &str) -> Option<Self> {
        let Ok(qemu) = Qemu::locate(None) else {
            eprintln!("skipped: QEMU is not installed");
            return None;
        };
        let dir = std::env::temp_dir().join(format!("fte-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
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
            prefs: Mutex::new(Prefs::default()),
            sink: Box::new(move |event| {
                if let Event::Problem { title, detail, .. } = event {
                    seen.lock().unwrap().push(format!("{title}: {detail}"));
                }
            }),
        });
        Some(Self { dir, qemu, env, problems, vms: Mutex::default() })
    }

    pub fn create(&self, guest: &str, change: impl FnOnce(&mut VmConfig)) -> Arc<Vm> {
        let guest = GUESTS.iter().find(|g| g.id == guest).unwrap();
        let mut spec = NewVm::recommended(guest, guest.id, self.dir.join(guest.id), 4);
        spec.disk = NewDisk::Create { gib: 1, preallocate: false };
        spec.memory_mib = 512;
        let file = spec.create(&self.qemu).unwrap();
        let mut config = VmConfig::load(&file).unwrap();
        change(&mut config);
        config.save(&file).unwrap();
        let vm = Vm::open(self.env.clone(), &file).unwrap();
        self.vms.lock().unwrap().push(vm.clone());
        vm
    }
}

impl Lab {
    /// Guests can run on the processor itself through Windows' hypervisor.
    pub fn has_whpx(&self) -> bool {
        #[cfg(windows)]
        return self.env.host.whpx;
        #[cfg(unix)]
        false
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for vm in self.vms.lock().unwrap().drain(..) {
            // A failed restart assertion can leave a detached guest holding the test disk.
            if std::thread::panicking()
                && vm.session().is_none()
                && self.env.run_dir.join(format!("{}.json", vm.id.simple())).is_file()
            {
                vm.reattach();
            }
            let _ = vm.power_off();
        }
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Memory that the firmware leaves alone, with at least 64 MB behind it. The firmware is at both ends of the memory,
/// and how far it reaches differs between versions: in QEMU 11.2 it takes up to 128 MB at the start on ARM.
pub fn free_place(hardware: &Hardware) -> u64 {
    let map = hardware.map(false).unwrap();
    let ram = map.iter().filter(|r| r.kind == Kind::Ram).max_by_key(|r| r.last - r.start).unwrap();
    ram.start + (192 << 20)
}
