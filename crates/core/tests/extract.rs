//! Taking things out of a guest's memory, against a real QEMU. The guest is only the firmware, and small programs
//! that are put into its memory. Skipped when QEMU is not installed.

mod lab;

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use emupilot_core::hardware::extract::{Form, Nature, Wanted};
use emupilot_core::hardware::{Hardware, Kind, Space};
use emupilot_core::model::AccelChoice;
use emupilot_core::vm::{Power, Vm};
use lab::{Lab, until};

const HERE: Space = Space::Virtual { cpu: 0, table: None };

fn start(lab: &Lab, guest: &str) -> Arc<Vm> {
    let vm = lab.create(guest, |c| c.accel = AccelChoice::Emulated);
    vm.power_on(false).unwrap();
    until("variables", || vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "BootOrder")));
    vm
}

/// Memory that the firmware leaves alone.
fn free_place(hardware: &Hardware) -> u64 {
    let map = hardware.map(false).unwrap();
    let ram = map.iter().filter(|r| r.kind == Kind::Ram).max_by_key(|r| r.last - r.start).unwrap();
    ram.start + (80 << 20)
}

fn wanted(space: Space, start: u64, length: Option<u64>, form: Form) -> Wanted {
    Wanted { space, start, length, form, entry: None }
}

/// The driver that the processor is in the middle of comes out as a file that starts with the same code.
fn programs_become_files(hardware: &Hardware) {
    let pc = hardware.registers(0).unwrap().position();
    let found = hardware.examine(HERE, pc).unwrap();
    let thing = found.thing.as_ref().unwrap_or_else(|| panic!("nothing at {pc:#x}: {found:?}"));
    let Nature::Program(program) = &thing.nature else { panic!("{thing:?}") };
    assert!(program.is_loaded && program.what.contains("UEFI"), "{thing:?}");
    assert!((program.start..program.start + program.length).contains(&pc));
    assert!(found.ends.iter().any(|e| e.what.starts_with("End of the section")), "{:?}", found.ends);
    assert_eq!(found.form(), Form::Program);
    let made = hardware.extract(&wanted(HERE, pc, None, Form::Program)).unwrap();
    assert_eq!((&made.bytes[..2], made.extension, made.start), (&b"MZ"[..], "efi", program.start));
    let code = hardware.read(HERE, pc, 32, 4).unwrap();
    assert!(made.bytes.windows(32).any(|w| w == code), "the code is in the file");
}

fn data_is_recognized_and_unpacked(hardware: &Hardware) {
    let place = free_place(hardware);
    let text: Vec<u8> = (0..9000u32).flat_map(|i| format!("{i} bottles\n").into_bytes()).collect();
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    packed.write_all(&text).unwrap();
    let packed = packed.finish().unwrap();
    hardware.write(Space::Physical, place, &[0; 0x2_0000], 1).unwrap();
    hardware.write(Space::Physical, place + 0x123, &packed, 1).unwrap();
    let found = hardware.examine(Space::Physical, place + 0x123).unwrap();
    assert_eq!((found.ends[0].length, found.form()), (packed.len() as u64, Form::Unpacked), "{found:?}");
    let made = hardware.extract(&wanted(Space::Physical, place + 0x123, None, Form::Unpacked)).unwrap();
    assert!(made.bytes == text, "{:?}", made.notes);

    hardware.write(Space::Physical, place, b"a line of text\0", 1).unwrap();
    let ends = hardware.examine(Space::Physical, place).unwrap().ends;
    assert_eq!((ends[0].what.as_str(), ends[0].length), ("End of the text", 14));
    assert!(ends.last().unwrap().what.starts_with("End of ") && ends.last().unwrap().length > 1 << 20, "{ends:?}");
    let c = hardware.extract(&wanted(Space::Physical, place, Some(14), Form::C)).unwrap();
    assert!(String::from_utf8(c.bytes.clone()).unwrap().contains("[14] = {\n    0x61, 0x20,"));
    let file = hardware.keep(None, &c).unwrap();
    assert!(file.extension().is_some_and(|e| e == "h") && std::fs::read(&file).unwrap() == c.bytes);
    let again = hardware.keep(None, &c).unwrap();
    assert_ne!(file, again, "nothing is overwritten unless somebody names it");
    assert!(hardware.keep(Some("../x"), &c).is_err());

    let unknown = hardware.extract(&wanted(Space::Physical, place + 0x50, None, Form::Raw)).unwrap_err().to_string();
    assert!(unknown.contains("Say how much"), "{unknown}");
    let map = hardware.map(false).unwrap();
    let device = map.iter().find(|r| r.kind == Kind::Device).unwrap();
    let refused = hardware.examine(Space::Physical, device.start).unwrap_err().to_string();
    assert!(refused.contains("device"), "{refused}");
}

/// The code of the first program, what it decodes, with which key, and what the registers hold at first.
type Packed = (Vec<u8>, Vec<u8>, u8, [(&'static str, u64); 5]);

/// A program that decodes another one behind itself and jumps there.
fn code_that_was_just_made_is_caught(vm: &Arc<Vm>, is_pc: bool) {
    let hardware = vm.hardware().unwrap().signed("Tester");
    vm.pause().unwrap();
    let place = free_place(&hardware) + (32 << 20);
    let (hidden, result) = (place + 0x2040, place + 0x8000);
    let words = |all: &[u32]| all.iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>();
    let (stub, payload, key, registers): Packed = if is_pc {
        let stub = vec![0x80, 0x33, 0x5A, 0x48, 0xFF, 0xC3, 0xFF, 0xC9, 0x75, 0xF6, 0xFF, 0xE0];
        let payload = vec![0xC7, 0x02, 0x34, 0x12, 0, 0, 0xEB, 0xFE];
        let registers = [("rbx", hidden), ("rcx", 8), ("rax", hidden), ("rdx", result), ("rip", place)];
        (stub, payload, 0x5A, registers)
    } else {
        let stub = words(&[0x3940_0024, 0x5200_1C84, 0x3800_1424, 0xF100_0442, 0x54FF_FF81, 0xD61F_0060]);
        let payload = words(&[0xB900_00A2, 0x1400_0000]);
        (stub, payload, 0xFF, [("x1", hidden), ("x2", 8), ("x3", hidden), ("x5", result), ("pc", place)])
    };
    let encoded: Vec<u8> = payload.iter().map(|b| b ^ key).collect();
    hardware.write(Space::Physical, place, &[0; 0x9000], 1).unwrap();
    hardware.write(Space::Physical, place, &stub, 1).unwrap();
    hardware.write(Space::Physical, hidden, &encoded, 1).unwrap();
    hardware.write(Space::Physical, result, &[0xFF; 4], 1).unwrap();
    let mut changes: Vec<(String, String)> =
        registers.iter().map(|(name, value)| (format!("registers/{name}"), format!("{value:#x}"))).collect();
    if is_pc {
        changes.insert(0, ("flags/IF".into(), "off".into()));
        changes.insert(1, (format!("pages/{place:#x}/no_execute"), "code here can run".into()));
    } else {
        changes.insert(0, ("flags/I".into(), "interrupts are held back".into()));
        for page in [place, hidden] {
            changes.insert(1, (format!("pages/{page:#x}/no_kernel_execute"), "off".into()));
        }
    }
    let begin = || {
        vm.pause().unwrap();
        hardware.write(Space::Physical, hidden, &encoded, 1).unwrap();
        for change in &changes {
            match hardware.change(std::slice::from_ref(change), "for the test") {
                Err(e) if !e.to_string().contains("already") => panic!("{change:?}: {e:#}"),
                _ => {}
            }
        }
    };
    for space in [HERE, Space::Physical] {
        begin();
        let found = hardware.run_until_fresh(space, place, 0x4000, Duration::from_secs(20)).unwrap();
        let found = found.expect("it was not caught");
        assert_eq!(found.entry, hidden, "{found:x?}");
        assert!(found.start <= hidden && hidden < found.start + found.length, "{found:x?}");
        assert_eq!(found.written, [(hidden, hidden + 63)], "only what was decoded was written: {found:x?}");
        assert_eq!(found.at.map(|(_, at)| at & !0xF), Some(hidden), "{found:x?}");
        until("paused", || vm.power() == Power::Paused);
        assert_eq!(hardware.read(space, hidden, 8, 1).unwrap(), payload);
    }
    // Code that only runs is nothing new, and the guest goes on.
    vm.resume().unwrap();
    assert!(hardware.run_until_fresh(HERE, place, 0x4000, Duration::from_secs(1)).unwrap().is_none());
    until("running", || vm.power() == Power::Running);
    let leftovers = std::fs::read_dir(vm.capture_folder().unwrap()).unwrap().flatten();
    assert!(leftovers.into_iter().all(|f| !f.file_name().to_string_lossy().starts_with("events")));
}

fn everything(name: &str, guest: &str, is_pc: bool) {
    let Some(lab) = Lab::new(name) else { return };
    let vm = start(&lab, guest);
    let hardware = vm.hardware().unwrap().signed("Tester");
    programs_become_files(&hardware);
    data_is_recognized_and_unpacked(&hardware);
    code_that_was_just_made_is_caught(&vm, is_pc);
    vm.power_off().unwrap();
}

#[test]
fn things_come_out_of_a_pc() {
    everything("extract-pc", "alpine-x64", true);
}

#[test]
fn things_come_out_of_an_arm_machine() {
    everything("extract-arm", "alpine-arm64", false);
}
