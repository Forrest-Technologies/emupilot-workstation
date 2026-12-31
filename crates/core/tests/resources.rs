//! Launch admission and rollback with disposable, firmware-only machines.
mod lab;

use emupilot_core::model::AccelChoice;
use emupilot_core::vm::Power;
use lab::Lab;

#[test]
fn refused_launch_preserves_configuration_and_never_creates_a_process() {
    let Some(lab) = Lab::new("budget") else { return };
    let vm = lab.create("other-x64", |c| {
        c.accel = AccelChoice::Emulated;
        c.cpu.cores = 1;
        c.memory_mib = u64::MAX;
    });
    let contents = std::fs::read(&vm.file).unwrap();
    let error = vm.power_on(false).unwrap_err().to_string();
    assert!(error.contains("MiB"), "{error}");
    assert_eq!(vm.power(), Power::Off);
    assert!(vm.session().is_none());
    assert_eq!(std::fs::read(&vm.file).unwrap(), contents);
    assert!(std::fs::read_dir(&lab.env.run_dir).unwrap().next().is_none());
}

#[test]
fn failed_record_write_reaps_qemu_and_allows_an_immediate_retry() {
    let Some(lab) = Lab::new("rollback") else { return };
    let vm = lab.create("other-x64", |c| {
        c.accel = AccelChoice::Emulated;
        c.cpu.cores = 1;
        c.cpu.sockets = 1;
        c.sound = false;
    });
    let blocker = lab.env.run_dir.join(format!("{}.json.tmp", vm.id.simple()));
    std::fs::create_dir(&blocker).unwrap();
    let error = vm.power_on(false).unwrap_err().to_string();
    assert!(error.contains("writing"), "{error}");
    assert_eq!(vm.power(), Power::Off);
    assert!(vm.session().is_none());
    std::fs::remove_dir(blocker).unwrap();
    vm.power_on(false).unwrap();
    assert_eq!(vm.power(), Power::Running);
    vm.power_off().unwrap();
    assert_eq!(vm.power(), Power::Off);
    assert!(std::fs::read_dir(&lab.env.run_dir).unwrap().next().is_none());
}

#[test]
fn repeated_detach_keeps_the_guest_alive_and_releases_its_slot_on_exit() {
    let Some(lab) = Lab::new("reattach-slot") else { return };
    let vm = lab.create("other-x64", |c| {
        c.accel = AccelChoice::Emulated;
        c.cpu.cores = 1;
        c.cpu.sockets = 1;
        c.sound = false;
    });
    vm.power_on(false).unwrap();
    let accelerator = vm.status().accel.unwrap();
    for _ in 0..3 {
        vm.detach();
        assert!(vm.session().is_none());
        vm.reattach();
        assert_eq!(vm.status().accel, Some(accelerator), "{:?}", lab.problems.lock().unwrap());
        vm.pause().unwrap();
        lab::until("paused after reconnect", || vm.power() == Power::Paused);
        vm.resume().unwrap();
        lab::until("running after reconnect", || vm.power() == Power::Running);
    }
    vm.power_off().unwrap();
    vm.power_on(false).unwrap();
    vm.power_off().unwrap();
}
