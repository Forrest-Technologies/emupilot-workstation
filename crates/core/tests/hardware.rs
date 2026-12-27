//! Access to the hardware of a guest, against a real QEMU. The guest is only the firmware, which waits at its
//! menu. Skipped when QEMU is not installed.

mod lab;

use std::sync::Arc;
use std::time::Duration;

use emupilot_core::hardware::firmware::{GLOBAL, Variable};
use emupilot_core::hardware::{Hardware, Kind, Slot, Space, Trap};
use emupilot_core::model::{AccelChoice, Arch};
use emupilot_core::vm::{Power, Vm};
use lab::{Lab, until};

/// Memory that the firmware leaves alone.
fn free_place(hardware: &Hardware) -> u64 {
    let map = hardware.map(false).unwrap();
    let ram = map.iter().filter(|r| r.kind == Kind::Ram).max_by_key(|r| r.last - r.start).unwrap();
    ram.start + (64 << 20)
}

fn memory_and_devices_work(vm: &Arc<Vm>) {
    let hardware = vm.hardware().unwrap();
    let place = free_place(&hardware);
    let text = b"written from outside, across the end of a page";
    let across = place + 4096 - 10;
    hardware.write(Space::Physical, across, text, 1).unwrap();
    assert_eq!(hardware.read(Space::Physical, across, text.len(), 1).unwrap(), text);
    let found = hardware.search(text, 0..u64::MAX, 10).unwrap();
    assert!(found.contains(&across), "{found:x?}");
    let nowhere = hardware.read(Space::Physical, 0x7F_FFFF_0000, 4, 4).unwrap_err();
    assert!(nowhere.to_string().contains("Nothing is at"), "{nowhere}");

    // Watching stops where a device begins, and says so instead of reading it.
    let seen = hardware.glance(Space::Physical, across, text.len()).unwrap();
    assert_eq!((seen.physical, seen.kind, seen.bytes.as_slice()), (across, Kind::Ram, text.as_slice()));
    // Flash and the memory of the display turn from devices into memory and back while the firmware uses them.
    vm.pause().unwrap();
    let map = hardware.map(false).unwrap();
    let device = map.iter().find(|r| r.kind == Kind::Device).unwrap();
    let seen = hardware.glance(Space::Physical, device.start, 16).unwrap();
    assert_eq!((seen.kind, seen.name.as_str(), seen.bytes.len()), (Kind::Device, device.name.as_str(), 0));
    // The memory of the machine itself, because the firmware may still be moving that of its devices.
    let ram = map.iter().filter(|r| r.kind == Kind::Ram).max_by_key(|r| r.last - r.start).unwrap();
    assert_eq!(hardware.glance(Space::Physical, ram.last - 7, 64).unwrap().bytes.len(), 8);
    assert!(hardware.glance(Space::Physical, 0x7F_FFFF_0000, 4).is_err());

    // Still paused, because the firmware could be setting up the same devices.
    // The first device on the first bus is the host bridge, and the network adapter is somewhere behind it.
    let bridge = hardware.read_config(Slot { bus: 0, device: 0, function: 0 }, 0, 4).unwrap();
    assert!([0x1B36, 0x8086].contains(&u16::from_le_bytes([bridge[0], bridge[1]])), "{bridge:x?}");
    let devices = hardware.pci_devices().unwrap();
    let nic = devices.iter().find(|d| d["qdev_id"] == "net0-dev").expect("the network adapter");
    let slot =
        Slot { bus: nic["bus"].as_u64().unwrap() as u8, device: nic["slot"].as_u64().unwrap() as u8, function: 0 };
    let line = hardware.read_config(slot, 0x3C, 1).unwrap()[0];
    hardware.write_config(slot, 0x3C, 1, (line ^ 0x5A) as u32).unwrap();
    assert_eq!(hardware.read_config(slot, 0x3C, 1).unwrap()[0], line ^ 0x5A);
    vm.resume().unwrap();

    let tables = hardware.acpi_tables().unwrap();
    assert!(tables.iter().any(|t| t.signature == "DSDT") && tables.iter().any(|t| t.signature == "FACP"));
    let properties = hardware.properties("/machine/peripheral/net0-dev").unwrap();
    assert!(properties.iter().any(|p| p.name == "mac" && p.value.is_string()));
    hardware.set_interrupt(20, true).unwrap();
    hardware.set_interrupt(20, false).unwrap();
    let missing = hardware.set_interrupt(9999, true).unwrap_err();
    assert!(missing.to_string().contains("no interrupt line"), "{missing}");
    assert!(hardware.ask_monitor(None, "info version").unwrap().contains("11."));
    assert!(hardware.ask_monitor(None, "quit").is_err());

    let file = hardware.save_memory(place, 8192, "piece.bin").unwrap();
    assert_eq!(&std::fs::read(file).unwrap()[4086..4086 + text.len()], text);

    let recording = hardware.record_events(&["memory_region_ops_read".into()], &["guest_errors".into()]).unwrap();
    until("events", || {
        std::fs::metadata(&recording).is_ok_and(|m| m.len() > 0) || {
            let _ = hardware.read(
                Space::Physical,
                hardware.map(false).unwrap().iter().find(|r| r.kind == Kind::Device).unwrap().start,
                4,
                4,
            );
            false
        }
    });
    assert!(hardware.record_events(&["memory_region_ops_read".into()], &[]).is_err());
    assert!(hardware.stop_events().unwrap().bytes > 0);
    hardware.record_packets("net0").unwrap();
    assert!(hardware.stop_packets().unwrap().file.extension().unwrap() == "pcap");
}

fn processors_stop(vm: &Arc<Vm>) {
    let hardware = vm.hardware().unwrap();
    // Once the firmware only waits, it is in the same place most of the time.
    let mut seen = Vec::new();
    until("an idle loop", || {
        seen.push(hardware.registers(0).unwrap().position());
        seen.iter().filter(|p| *p == seen.last().unwrap()).count() > 10
    });
    let here = *seen.last().unwrap();
    let virtually = Space::Virtual { cpu: 0, table: None };
    let listing = hardware.disassemble(virtually, here, 4).unwrap();
    assert!(listing.starts_with(&format!("{here:#x}:")), "{listing}");
    let earlier = hardware.instructions_before(virtually, here, 4);
    assert_eq!(earlier.last().map(|i| i.end()), Some(here), "{earlier:x?}");
    let before = hardware.read(virtually, here, 16, 4).unwrap();

    let stop = hardware.run_until(&[here], &[], Duration::from_secs(20)).unwrap().expect("a stop");
    assert_eq!((stop.cpu, stop.address), (0, here));
    until("pause", || vm.power() == Power::Paused);
    let mut path = vec![here];
    for _ in 0..20 {
        path.push(hardware.step(0, 1).unwrap());
    }
    assert!(path.windows(2).filter(|p| p[0] != p[1]).count() >= 19, "{path:x?}");
    assert_eq!(hardware.registers(0).unwrap().position(), *path.last().unwrap());
    // Going on from the very place it stopped at has to work as well.
    let again = hardware.run_until(&[here], &[], Duration::from_secs(20)).unwrap().expect("another stop");
    assert_eq!(again.address, here);
    assert_eq!(hardware.read(virtually, here, 16, 4).unwrap(), before, "the code is as it was");
    vm.resume().unwrap();
    until("resume", || vm.power() == Power::Running);
    let never = hardware.run_until(&[free_place(&hardware)], &[], Duration::from_millis(500));
    assert!(matches!(never, Ok(None) | Err(_)), "{never:?}");
    until("still running", || vm.power() == Power::Running);
}

/// A small program that does nothing but write to one place is caught when it does. What the firmware itself writes
/// next cannot be told: once it only waits, it does not come back to most of its stack.
fn a_write_is_caught(vm: &Arc<Vm>, is_pc: bool) {
    let hardware = vm.hardware().unwrap().signed("Tester");
    vm.pause().unwrap();
    let place = free_place(&hardware) + (32 << 20);
    let written = place + 0x2000;
    let (code, page, target, position) = if is_pc {
        // mov [rbx], rax; jmp back
        (vec![0x48, 0x89, 0x03, 0xEB, 0xFB], ("no_execute", "code here can run"), "rbx", "rip")
    } else {
        // str x20, [x21]; b back
        let code = [0xF900_02B4u32, 0x17FF_FFFF].iter().flat_map(|i| i.to_le_bytes()).collect();
        (code, ("no_kernel_execute", "off"), "x21", "pc")
    };
    hardware.write(Space::Physical, place, &code, 1).unwrap();
    for change in [
        (format!("pages/{place:#x}/{}", page.0), page.1.to_owned()),
        (format!("registers/{target}"), format!("{written:#x}")),
        (format!("registers/{position}"), format!("{place:#x}")),
    ] {
        match hardware.change(std::slice::from_ref(&change), "for the test") {
            Err(e) if !e.to_string().contains("already") => panic!("{change:?}: {e:#}"),
            _ => {}
        }
    }
    let beside = hardware.run_until(&[], &[(Trap::Write(8), written + 8)], Duration::from_millis(500)).unwrap();
    assert_eq!(beside, None, "nothing is written there");
    let watch = [(Trap::Write(8), written)];
    let stop = hardware.run_until(&[], &watch, Duration::from_secs(20)).unwrap().expect("a write");
    assert_eq!((stop.cpu, stop.watched), (0, Some(written)), "{stop:x?}");
    assert!((place..place + code.len() as u64).contains(&stop.address), "{stop:x?}");
}

/// The variables of a running machine are those that can be edited when it is off.
fn variables_can_be_edited(vm: &Arc<Vm>) {
    until("variables", || vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "BootOrder")));
    let running = vm.firmware_variables().unwrap();
    let refused = vm.edit_firmware_variables(|_| Ok(())).unwrap_err();
    assert!(refused.to_string().contains("powered off"), "{refused}");
    vm.power_off().unwrap();
    vm.edit_firmware_variables(|variables| {
        variables.push(Variable::new("FromOutside", GLOBAL, 7, b"yes".to_vec()));
        Ok(())
    })
    .unwrap();
    let stored = vm.firmware_variables().unwrap();
    assert!(running.iter().all(|r| stored.iter().any(|s| s.name == r.name)));
    vm.power_on(false).unwrap();
    until("the added variable", || {
        vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "FromOutside" && v.data == b"yes"))
    });
}

fn hardware_text(vm: &Arc<Vm>, command: &str) -> String {
    vm.hardware().unwrap().ask_monitor(None, command).unwrap()
}

#[test]
fn hardware_of_an_accelerated_arm_machine() {
    let Some(lab) = Lab::new("low") else { return };
    if !lab.has_whpx() || Arch::HOST != Arch::Aarch64 {
        return eprintln!("skipped: needs hardware virtualization on ARM64");
    }
    let vm = lab.create("alpine-arm64", |c| c.cpu.cores = 2);
    vm.power_on(false).unwrap();
    until("variables", || vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "BootOrder")));
    memory_and_devices_work(&vm);
    processors_stop(&vm);
    let hardware = vm.hardware().unwrap();
    // The clock of the board, whose registers identify it.
    assert_eq!(hardware.read(Space::Physical, 0x901_0FE0, 4, 4).unwrap()[0], 0x31);
    assert!(hardware.set_register(0, "x0", 1).is_err());
    assert!(hardware.save_device_tree().unwrap().is_file());
    variables_can_be_edited(&vm);

    let port = vm.forward_port(22, None, false, "test").unwrap();
    assert_eq!(vm.forward_port(22, None, false, "").unwrap(), port);
    assert!(vm.forward_port(23, Some(port), false, "").is_err());
    assert!(hardware_text(&vm, "info usernet").contains(&port.to_string()));
    vm.stop_forwarding(port, false).unwrap();
    assert!(!hardware_text(&vm, "info usernet").contains(&port.to_string()));
    vm.power_off().unwrap();

    let usual = std::fs::read(lab.qemu.share("edk2-aarch64-code.fd")).unwrap();
    vm.replace_firmware(Some(&usual[..usual.iter().rposition(|b| *b != 0).unwrap() + 1])).unwrap();
    vm.edit(true, |c| {
        c.options.board.identity.insert("product".into(), "Test Bench".into());
    })
    .unwrap();
    vm.power_on(false).unwrap();
    until("own firmware", || {
        vm.hardware().unwrap().search(b"Test Bench", 0..u64::MAX, 1).is_ok_and(|found| !found.is_empty())
    });
    vm.power_off().unwrap();
    vm.replace_firmware(None).unwrap();
    assert!(vm.hardware().is_err());
}

#[test]
fn hardware_of_emulated_machines() {
    for guest in ["alpine-arm64", "alpine-x64"] {
        let Some(lab) = Lab::new(&format!("low-{guest}")) else { return };
        let vm = lab.create(guest, |c| {
            c.accel = AccelChoice::Emulated;
            c.cpu.cores = 2;
        });
        vm.power_on(false).unwrap();
        until("variables", || vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "BootOrder")));
        memory_and_devices_work(&vm);
        processors_stop(&vm);

        let hardware = vm.hardware().unwrap();
        vm.pause().unwrap();
        let name = if guest == "alpine-x64" { "rbx" } else { "x20" };
        let value = hardware.registers(0).unwrap().get(name);
        let value = value.or_else(|| hardware.registers(0).unwrap().get("X20")).unwrap();
        hardware.set_register(0, name, 0x1234_5678_9ABC).unwrap();
        assert_eq!(hardware.registers(0).unwrap().get(name), Some(0x1234_5678_9ABC));
        hardware.set_register(0, name, value).unwrap();
        assert!(hardware.set_register(0, "cr99", 0).is_err());

        a_write_is_caught(&vm, guest == "alpine-x64");
        vm.power_off().unwrap();
    }
}

/// Every adapter that can be chosen is one that QEMU builds into that kind of machine.
#[test]
fn every_network_adapter_is_plugged_in() {
    use emupilot_core::model::NicModel;
    for guest in ["alpine-arm64", "alpine-x64", "other-old-pc"] {
        let Some(lab) = Lab::new(&format!("adapters-{guest}")) else { return };
        let vm = lab.create(guest, |c| c.accel = AccelChoice::Emulated);
        let arch = vm.status().config.arch;
        for model in NicModel::choices(arch) {
            vm.edit(true, |c| c.nics[0].model = *model).unwrap();
            vm.power_on(false).unwrap_or_else(|e| panic!("{guest} with {}: {e:#}", model.id()));
            let tree = hardware_text(&vm, "info qtree");
            let device = format!("dev: {}, id \"", model.device());
            assert!(tree.contains(&device), "{guest} has no {}", model.device());
            assert!(tree.contains("netdev = \"net0\""), "{guest}: {} is not on the network", model.id());
            if model.is_isa() {
                assert!(tree.contains("iobase = 768 (0x300)") && tree.contains("irq = 10 (0xa)"), "{tree}");
            } else if *model != NicModel::UsbNet {
                let devices = vm.hardware().unwrap().pci_devices().unwrap();
                assert!(
                    devices.iter().any(|d| d["qdev_id"] == "net0-dev"),
                    "{guest}: {} is not on the PCI bus",
                    model.id()
                );
            }
            vm.power_off().unwrap();
        }
    }
}
