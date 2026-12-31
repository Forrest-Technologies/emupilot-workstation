//! Works the Hardware Inspector on guests that are only firmware, which needs QEMU and no disc.

use emupilot_core::hardware::extract::{Form, Image};
use emupilot_core::hardware::running::{Kept, Running, System, Unpacked};
use emupilot_core::hardware::{Kind, Slot, Space};
use emupilot_core::model::AccelChoice;
use emupilot_core::vm::Power;

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_RIGHT};

use super::*;
use crate::inspector::{Inspector, Page, Spot};

fn boot(f: &Fixture, guest: &str, accel: AccelChoice, label: &str) -> Option<Arc<Vm>> {
    let guest = catalog::guest(guest, Arch::HOST);
    let mut new = NewVm::recommended(guest, guest.name, f.folder.join("Virtual Machines").join(label), 4);
    new.disk = NewDisk::Create { gib: 1, preallocate: false };
    let vm = f.app.add_to_library(&new.create(&f.app.env.qemu().ok()?).unwrap()).unwrap();
    vm.edit(false, |c| {
        c.accel = accel;
        c.cpu.cores = 2;
    })
    .unwrap();
    f.app.run(Cmd::PowerOn, Some(vm.clone()));
    f.wait("power on", 60, &|| vm.power() == Power::Running);
    f.wait("the firmware", 90, &|| vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "BootOrder")));
    Some(vm)
}

/// Lets the window finish what it is doing and paint the result.
fn rest(f: &Fixture, i: &Inspector) {
    f.settle(Duration::from_millis(50));
    f.wait("the inspector", 40, &|| i.is_idle());
    f.settle(Duration::from_millis(100));
    f.wait("the inspector", 40, &|| i.is_idle());
}

fn work(f: &Fixture, vm: &Arc<Vm>, label: &str) {
    let app = &f.app;
    app.run(Cmd::InspectHardware, Some(vm.clone()));
    app.run(Cmd::InspectHardware, Some(vm.clone()));
    assert_eq!(app.inspectors.borrow().len(), 1, "one window for each machine");
    let i = app.inspectors.borrow()[0].clone();
    let hardware = vm.hardware().unwrap();
    let shot = |name: &str| {
        f.settle(Duration::from_millis(100));
        capture(i.hwnd(), &format!("inspector-{label}-{name}"));
    };
    let click = |spot: Spot| {
        // What can be clicked is what was painted last.
        f.settle(Duration::from_millis(50));
        i.click(spot);
        rest(f, &i);
    };
    // Clicks something that asks for text, and answers.
    let answer = |spot: Spot, title: &'static str, text: &str| {
        f.settle(Duration::from_millis(50));
        let (text, picture) =
            (text.to_owned(), format!("inspector-{label}-{}", title.to_lowercase().replace(' ', "-")));
        let script = move |d: &Driver| {
            let dialog = d.dialog(title);
            d.set(dialog, 10, &text);
            d.shot(dialog, &picture);
            d.click(dialog, OK);
        };
        f.with(script, |_| i.click(spot));
        rest(f, &i);
    };
    let press =
        |key: VIRTUAL_KEY, times: usize| (0..times).for_each(|_| _ = send(i.hwnd(), WM_KEYDOWN, key.0 as usize, 0));
    let (is_emulated, is_arm) = (hardware.has_debugger(), hardware.arch() == Arch::Aarch64);
    let can_step = is_emulated || is_arm;
    let position = if is_arm { "PC" } else { "RIP" };
    rest(f, &i);
    assert!(i.place().0.is_empty() && i.offers(|s| matches!(s, Spot::Visit(_))) > 4, "{}", i.message());
    shot("machine");
    i.check_navigation_queue();
    rest(f, &i);
    click(Spot::Visit("cpu0".into()));
    assert!(i.place().1.iter().any(|(name, _)| name == "position"), "{:?}", i.place());
    shot("machine-cpu");
    click(Spot::Page(Page::Processor));
    shot("running");
    capture(app.hwnd.get(), &format!("inspector-{label}-main"));
    assert!(i.register(position).is_some_and(|p| p != 0));
    assert!(i.listing().is_empty(), "code is only shown while it stands still");

    // Pausing is allowed at once, and everything else is not.
    click(Spot::Pause);
    f.wait("pause", 10, &|| vm.power() == Power::Paused && i.is_idle());
    f.settle(Duration::from_millis(200));
    if can_step {
        f.wait("a listing", 20, &|| i.listing().len() > 10);
        assert_eq!(i.listing()[0], i.register(position).unwrap());
        shot("paused");
        let before = i.register(position);
        click(Spot::Step);
        assert!(i.message().contains("only looks"), "{}", i.message());
        assert_eq!(i.register(position), before);
        click(Spot::Lock);
        let code = hardware.read(Space::Virtual { cpu: 0, table: None }, before.unwrap(), 4, 1).unwrap();
        click(Spot::Step);
        assert!(i.message().contains("is at"), "{}", i.message());
        // A PC takes one step for each time that it repeats an instruction, and stays there.
        let is_repeated = !is_arm && matches!(code[0], 0xF2 | 0xF3);
        assert!(is_repeated || i.register(position) != before, "{before:x?}: {code:x?}, {}", i.message());
        f.wait("a listing", 20, &|| i.listing().first().copied() == i.register(position));
        shot("stepped");
        // Whether the guest comes by depends on what it does, but it is paused again either way.
        let next = i.listing()[1];
        click(Spot::Line(next));
        assert!(i.message().contains(&format!("{next:#x}")), "{}", i.message());
        f.wait("pause", 10, &|| vm.power() == Power::Paused);
        click(Spot::Lock);
    } else {
        assert_eq!(i.offers(|s| matches!(s, Spot::Step | Spot::Line(_))), 0);
        shot("paused");
    }
    assert_eq!(i.offers(|s| matches!(s, Spot::Register(_))) > 0, is_emulated);
    if is_emulated {
        let name = if is_arm { "X20" } else { "RBX" };
        let old = i.register(name).unwrap();
        click(Spot::Lock);
        answer(Spot::Register(name.into()), "Change Register", "0x123456789abc");
        click(Spot::Lock);
        assert_eq!(hardware.registers(0).unwrap().get(name), Some(0x1234_5678_9ABC));
        assert_eq!(i.register(name), Some(0x1234_5678_9ABC));
        shot("register");
        hardware.set_register(0, name, old).unwrap();
    }
    click(Spot::Cpu(1));
    click(Spot::Cpu(0));

    // Memory: typed digits only reach the guest once they are written, and never while only looking.
    let map = hardware.map(false).unwrap();
    let ram = map.iter().filter(|r| r.kind == Kind::Ram).max_by_key(|r| r.last - r.start).unwrap();
    let place = ram.start + (64 << 20);
    hardware.write(Space::Physical, place, b"The guest keeps this text here.\0\0\0", 1).unwrap();
    click(Spot::Page(Page::Memory));
    shot("memory-start");
    answer(Spot::GoTo, "Go to Address", &format!("{place:#x}"));
    let (base, bytes, _) = i.memory();
    assert_eq!((base, &bytes[..9]), (place, b"The guest".as_slice()));
    let type_digits = |text: &str| text.chars().for_each(|c| _ = send(i.hwnd(), WM_CHAR, c as usize, 0));
    type_digits("4a");
    assert_eq!(i.memory().2, 0);
    assert!(i.message().contains("only looks"));
    click(Spot::Lock);
    type_digits("4A6b");
    assert_eq!(i.memory().2, 2);
    assert_eq!(hardware.read(Space::Physical, place, 3, 1).unwrap(), b"The");
    f.settle(Duration::from_millis(100));
    shot("memory-staged");
    click(Spot::Write);
    assert_eq!(hardware.read(Space::Physical, place, 3, 1).unwrap(), b"Jke");
    assert_eq!((i.memory().2, &i.memory().1[..3]), (0, b"Jke".as_slice()));
    shot("memory-written");
    type_digits("00");
    click(Spot::Discard);
    assert_eq!(i.memory().2, 0);
    assert_eq!(hardware.read(Space::Physical, place, 3, 1).unwrap()[0], b'J');

    answer(Spot::Find, "Find in Memory", "guest keeps this text");
    assert!(i.message().contains("Match 1"), "{}", i.message());
    assert_eq!(i.memory().0, place);

    // Registers of a device are not touched without being asked for.
    i.show_at(i.some_device().unwrap(), false);
    rest(f, &i);
    assert_eq!((i.kind(), i.memory().1.len()), (Some(Kind::Device), 0));
    shot("memory-device");
    if is_arm {
        // The clock of the board, whose registers identify it.
        i.show_at(0x901_0FE0, false);
        rest(f, &i);
        click(Spot::ReadDevice);
        assert_eq!(i.memory().1.first(), Some(&0x31), "{}", i.message());
        shot("memory-device-read");
    }
    if can_step {
        i.show_at(place, false);
        rest(f, &i);
        click(Spot::Virtual);
        assert!(!i.memory().1.is_empty(), "{}", i.message());
        assert_eq!(i.memory().0, i.register(position).unwrap() & !15);
        shot("memory-virtual");
        click(Spot::Physical);
        assert!(!i.memory().1.is_empty(), "{}", i.message());
    }

    click(Spot::Page(Page::Devices));
    let (devices, config, _) = i.counts();
    assert!(devices > 2 && config == 256, "{devices} devices, {config} bytes: {}", i.message());
    click(Spot::Item(1));
    assert_eq!(i.counts().1, 256);
    shot("devices");
    // The number of the interrupt line is a byte that devices only keep for the guest.
    let slot = Slot { bus: 0, device: 1, function: 0 };
    let old = hardware.read_config(slot, 0x3C, 1).unwrap()[0];
    press(VK_DOWN, 3);
    press(VK_RIGHT, 12);
    type_digits(&format!("{:02x}", old ^ 0x5A));
    click(Spot::Write);
    assert_eq!(hardware.read_config(slot, 0x3C, 1).unwrap()[0], old ^ 0x5A, "{}", i.message());
    hardware.write_config(slot, 0x3C, 1, old as u32).unwrap();
    answer(Spot::Interrupt, "Raise Interrupt", "20");
    assert!(i.message().contains("line 20"), "{}", i.message());
    click(Spot::Page(Page::Firmware));
    assert!(i.counts().2 > 5, "{}", i.message());
    shot("firmware");
    // All of what is shown is taken out if nothing is selected.
    click(Spot::ExtractAs);
    assert_eq!(i.offers(|s| matches!(s, Spot::Extract(Form::Program | Form::Code))), 0);
    shot("firmware-extract");
    press(VK_ESCAPE, 1);
    let file = f.folder.join(format!("{label}.table"));
    i.save(Form::Raw, file.clone());
    rest(f, &i);
    assert!(std::fs::read(&file).is_ok_and(|b| !b.is_empty()), "{}", i.message());

    click(Spot::Pause);
    f.wait("resume", 10, &|| vm.power() == Power::Running);
    // What the guest does itself lights up. Rebuild the list of variables only when asked to.
    click(Spot::Page(Page::Memory));
    i.show_at(place, false);
    rest(f, &i);
    hardware.write(Space::Physical, place + 0x20, &[0xEE; 24], 1).unwrap();
    f.wait("the change to show", 5, &|| i.memory().1[0x20] == 0xEE);
    shot("memory-live");
    place_window(&i, 930, 600);
    shot("small");
    click(Spot::Page(Page::Devices));
    shot("small-devices");
    click(Spot::Page(Page::Processor));
    shot("small-processor");

    vm.power_off().unwrap();
    f.wait("power off", 20, &|| vm.power() == Power::Off);
    f.settle(Duration::from_millis(500));
    assert_eq!(i.offers(|s| !matches!(s, Spot::Page(_))), 0, "nothing works without a machine");
    shot("off");
    app.remove_from_library(vm);
    f.settle(Duration::from_millis(200));
    assert!(app.inspectors.borrow().is_empty(), "the window goes with its machine");
}

/// The pages that show the machine in words, on a machine where everything can be changed.
fn work_in_words(f: &Fixture, vm: &Arc<Vm>) {
    let app = &f.app;
    app.run(Cmd::InspectHardware, Some(vm.clone()));
    let i = app.inspectors.borrow()[0].clone();
    let hardware = vm.hardware().unwrap();
    let shot = |name: &str| {
        f.settle(Duration::from_millis(100));
        capture(i.hwnd(), &format!("inspector-words-{name}"));
    };
    let click = |spot: Spot| {
        f.settle(Duration::from_millis(50));
        i.click(spot);
        rest(f, &i);
    };
    let answer = |spot: Spot, title: &'static str, text: &str| {
        f.settle(Duration::from_millis(50));
        let text = text.to_owned();
        let script = move |d: &Driver| {
            let dialog = d.dialog(title);
            d.set(dialog, 10, &text);
            d.click(dialog, OK);
        };
        f.with(script, |_| i.click(spot));
        rest(f, &i);
    };
    let go = |path: &str| {
        click(Spot::Page(Page::Explore));
        answer(Spot::GoTo, "Go to Place", path);
    };
    let value = |name: &str| i.place().1.into_iter().find(|f| f.0 == name).map(|f| f.1).unwrap_or_default();
    rest(f, &i);
    click(Spot::Pause);
    f.wait("pause", 10, &|| vm.power() == Power::Paused && i.is_idle());

    // A short name leads to a place, whose fields say what they mean.
    go("cr0");
    assert_eq!((i.place().0.as_str(), value("WP").as_str()), ("cpu0/cr0", "1"), "{}", i.message());
    click(Spot::Field("WP".into()));
    shot("field");
    click(Spot::Choice(0));
    assert!(i.message().contains("only looks") && i.plans() == 0, "{}", i.message());
    click(Spot::Lock);
    click(Spot::Choice(0));
    assert_eq!((i.plans(), value("WP").as_str()), (1, "1"), "{}", i.message());
    shot("planned");
    click(Spot::Discard);
    assert_eq!(i.plans(), 0);
    click(Spot::Choice(0));
    // Another place does not make it forget what waits.
    click(Spot::Visit("cpu0".into()));
    click(Spot::Back);
    assert_eq!((i.place().0.as_str(), i.plans()), ("cpu0/cr0", 1));
    click(Spot::Write);
    assert_eq!((i.plans(), value("WP").as_str()), (0, "0"), "{}", i.message());
    assert_eq!(hardware.registers(0).unwrap().get("CR0").unwrap() >> 16 & 1, 0);

    // Whatever was changed is on record and can be taken back.
    click(Spot::Page(Page::Changes));
    let changes = i.changes();
    assert_eq!((changes[0].1.as_str(), changes[0].2.as_str()), ("the user", "cpu0/cr0/WP"));
    shot("changes");
    // It leads to where it is, with all that is around it.
    click(Spot::Visit("cpu0/cr0/WP".into()));
    assert_eq!((i.place().0.as_str(), i.place().1.len()), ("cpu0/cr0", 11));
    assert_eq!(i.offers(|s| matches!(s, Spot::Choice(_))), 2, "the field is chosen");
    click(Spot::Page(Page::Changes));
    click(Spot::Undo(changes[0].0));
    assert_eq!(hardware.registers(0).unwrap().get("CR0").unwrap() >> 16 & 1, 1, "{}", i.message());
    shot("undone");

    // Memory has the structures it was taught about.
    let place = 0x500_0000;
    let page = b"\xEF\xBE\xAD\xDEone\0\0\0\0\0\0\0\0\x05\0\0\0\0";
    hardware.write(Space::Physical, place, page, 1).unwrap();
    let file = f.folder.join("boot.h");
    std::fs::write(&file, "struct boot { u32 magic; char name[8]; struct boot *next; };").unwrap();
    i.teach(file);
    rest(f, &i);
    assert!(i.message().contains("boot (24 bytes)"), "{}", i.message());
    go("physical/0x5000000/boot");
    assert_eq!(value("name"), "\"one\"");
    click(Spot::Page(Page::Changes));
    click(Spot::Mark);
    assert!(i.message().contains("Mark 1"), "{}", i.message());
    click(Spot::Page(Page::Explore));
    assert_eq!(value("magic"), "3735928559", "{:?}", i.place());
    click(Spot::Field("name".into()));
    answer(Spot::Value, "Change Value", "three");
    click(Spot::Field("magic".into()));
    answer(Spot::Value, "Change Value", "0x1234");
    assert_eq!(i.plans(), 2, "{}", i.message());
    shot("structure");
    click(Spot::Write);
    assert_eq!(hardware.read(Space::Physical, place, 8, 1).unwrap(), b"\x34\x12\0\0thre");
    click(Spot::Bytes);
    assert_eq!((i.memory().0, i.memory().1[0]), (place, 0x34));
    click(Spot::Explain);
    assert_eq!(i.place().0, "physical/0x5000000");

    // A mark finds what is different later, whoever has changed it.
    let old = hardware.registers(0).unwrap().get("CR0").unwrap();
    hardware.set_register(0, "CR0", old ^ 1 << 16).unwrap();
    click(Spot::Page(Page::Changes));
    click(Spot::Compare("Mark 1".into()));
    assert!(i.differences().iter().any(|d| d == "cpu0/cr0/WP"), "{:?}", i.differences());
    shot("different");
    click(Spot::AllChanges);
    hardware.set_register(0, "CR0", old).unwrap();

    click(Spot::Page(Page::Explore));
    answer(Spot::Find, "Find in the Machine", "write protect");
    shot("found");
    click(Spot::Visit("cpu0/cr0/WP".into()));
    assert_eq!(i.place().0, "cpu0/cr0", "{}", i.message());
    for (path, name) in
        [("idt/#PF", "gate"), ("idt", "gates"), ("pages", "pages"), ("ioapic", "ioapic"), ("pci", "pci")]
    {
        go(path);
        shot(name);
    }
    // Some firmware runs without an address map. When paging is on, the paused map should stay unchanged.
    let programs = hardware.programs().unwrap().programs;
    if let Some(program) = programs.iter().find(|p| p.table().is_some() || p.part.is_some()) {
        go(&format!("programs/{}/footprint", program.key()));
        match value("coverage").as_str() {
            "Complete" => {
                click(Spot::PinBaseline);
                click(Spot::Refresh);
                assert!(i.coverage().ends_with("Added 0 B   ·   Removed 0 B"), "{}", i.coverage());
                click(Spot::ClearBaseline);
                assert!(i.coverage().is_empty());
                assert_eq!(i.offers(|spot| *spot == Spot::ClearBaseline), 0);
            }
            "Partial" => assert_eq!(i.offers(|spot| *spot == Spot::PinBaseline), 0),
            other => panic!("unexpected coverage {other:?} {}", i.message()),
        }
    }
    work_on_bytes(f, vm, &i);
    work_with_programs(f, vm, &i);
    place_window(&i, 930, 600);
    go("cr4");
    click(Spot::Field("PAE".into()));
    shot("small-field");
    go("nowhere/at/all");
    shot("small-nowhere");
    click(Spot::Page(Page::Changes));
    shot("small-changes");
    vm.power_off().unwrap();
    f.wait("power off", 20, &|| vm.power() == Power::Off);
    app.remove_from_library(vm);
    f.settle(Duration::from_millis(200));
}

/// Selecting memory, finding where things end, taking them out, and catching a program that unpacks itself.
fn work_on_bytes(f: &Fixture, vm: &Arc<Vm>, i: &Inspector) {
    let hardware = vm.hardware().unwrap();
    let shot = |name: &str| {
        f.settle(Duration::from_millis(100));
        capture(i.hwnd(), &format!("inspector-bytes-{name}"));
    };
    let click = |spot: Spot| {
        f.settle(Duration::from_millis(50));
        i.click(spot);
        rest(f, i);
    };
    let show = |address: u64, virtually: bool| {
        i.show_at(address, virtually);
        rest(f, i);
    };
    let save = |form: Form, name: &str| {
        let file = f.folder.join(name);
        i.save(form, file.clone());
        rest(f, i);
        std::fs::read(file).unwrap_or_else(|_| panic!("{}", i.message()))
    };
    let escape = || {
        send(i.hwnd(), WM_KEYDOWN, VK_ESCAPE.0 as usize, 0);
        f.settle(Duration::from_millis(50));
    };
    let drag = |from: u64, to: u64| {
        f.settle(Duration::from_millis(100));
        i.drag(from, to);
    };
    let place = 0x600_0000;
    hardware.write(Space::Physical, place, &[0; 0x9000], 1).unwrap();
    hardware.write(Space::Physical, place, b"Everything has an end", 1).unwrap();
    show(place, false);
    assert_eq!(i.selection(), None);
    drag(place + 0x23, place + 4);
    assert_eq!(i.selection(), Some((place + 4, 0x20)));
    shot("selected");
    drag(place + 11, place + 13);
    assert_eq!(save(Form::Raw, "three"), b"has");
    escape();
    assert_eq!(i.selection(), None, "nothing was staged, so the selection goes");

    // An end can be found, and is shown.
    show(place, false);
    click(Spot::SelectTo);
    assert_eq!(i.ends()[0], "End of the text");
    shot("ends");
    escape();
    assert_eq!((i.selection(), i.offers(|s| matches!(s, Spot::End(_)))), (None, 0));
    click(Spot::SelectTo);
    let far = i.ends().iter().position(|e| e.starts_with("End of ") && !e.contains("text")).unwrap();
    click(Spot::End(far));
    let (first, length) = i.selection().unwrap();
    assert!(first == place && length > 1 << 20, "{length:#x}");
    let (base, bytes, _) = i.memory();
    assert!((base..base + bytes.len() as u64).contains(&(place + length - 1)), "the end is on display");
    shot("end");
    click(Spot::SeekStart);
    assert_eq!((i.memory().0, i.selection()), (place, Some((place, length))));
    click(Spot::SeekEnd);
    assert_eq!(i.memory().0, base);

    // The firmware's own driver comes out as a program.
    let pc = hardware.registers(0).unwrap().position();
    show(pc, true);
    click(Spot::ExtractAs);
    assert_eq!(i.offers(|s| *s == Spot::Extract(Form::Program)), 1, "{}", i.message());
    shot("forms");
    assert_eq!(save(Form::Program, "driver.efi")[..2], *b"MZ");
    // What is written goes to the clipboard as well, which belongs to whoever runs this test.
    click(Spot::ExtractAs);
    assert!(i.offers(|s| matches!(s, Spot::Copy(_))) > 5);
    escape();

    // A program that decodes the next one and jumps there.
    let hidden = place + 0x2040;
    let stub = [0x80, 0x33, 0x5A, 0x48, 0xFF, 0xC3, 0xFF, 0xC9, 0x75, 0xF6, 0xFF, 0xE0];
    let payload = [0xC7, 0x02, 0x34, 0x12, 0, 0, 0xEB, 0xFE];
    hardware.write(Space::Physical, place, &stub, 1).unwrap();
    hardware.write(Space::Physical, hidden, &payload.map(|b: u8| b ^ 0x5A), 1).unwrap();
    let registers = [("RBX", hidden), ("RCX", 8), ("RAX", hidden), ("RDX", place + 0x8000), ("RIP", place)];
    let change = |path: String, value: &str| match hardware.change(&[(path, value.to_owned())], "for the test") {
        Err(e) if !e.to_string().contains("already") => panic!("{e:#}"),
        _ => {}
    };
    change("cpu0/flags/IF".into(), "off");
    change(format!("cpu0/pages/{place:#x}/no_execute"), "code here can run");
    registers.iter().for_each(|(name, value)| hardware.set_register(0, name, *value).unwrap());
    show(place, true);
    let script = |d: &Driver| {
        let dialog = d.dialog("Select To");
        d.set(dialog, 10, "+0x4000");
        d.click(dialog, OK);
    };
    click(Spot::SelectTo);
    f.with(script, |_| i.click(Spot::EndAt));
    rest(f, i);
    assert_eq!(i.selection(), Some((place, 0x4000)), "{}", i.message());
    click(Spot::Catch);
    assert!(i.message().contains(&format!("began to run at {hidden:#x}")), "{}", i.message());
    assert_eq!((i.selection(), i.memory().0), (Some((hidden, 0x40)), hidden & !15), "{}", i.message());
    assert_eq!(i.memory().1[..8], payload);
    assert_eq!(vm.power(), Power::Paused);
    shot("caught");
}

#[test]
#[ignore = "opens windows and needs QEMU"]
fn ui_inspector_in_words() {
    let f = Fixture::start("inspector-words");
    match boot(&f, "alpine-x64", AccelChoice::Emulated, "words") {
        Some(vm) => work_in_words(&f, &vm),
        None => eprintln!("skipped: QEMU is not installed"),
    }
}

/// The firmware is one program that is all there is, which says little about lists. So this shows some that are made up.
fn work_with_programs(f: &Fixture, vm: &Arc<Vm>, i: &Inspector) {
    let shot = |name: &str| {
        f.settle(Duration::from_millis(100));
        capture(i.hwnd(), &format!("inspector-programs-{name}"));
    };
    let click = |spot: Spot| {
        f.settle(Duration::from_millis(50));
        i.click(spot);
        rest(f, i);
    };
    let press = |key: VIRTUAL_KEY| {
        send(i.hwnd(), WM_KEYDOWN, key.0 as usize, 0);
        f.settle(Duration::from_millis(50));
    };
    let rows = || i.offers(|s| matches!(s, Spot::Images(_)));
    let shows = |index: usize| i.offers(|s| *s == Spot::Images(index)) == 1;

    // The guest itself. The button next to its memory leads there too.
    let known = vm.hardware().unwrap().programs().unwrap().programs.len();
    click(Spot::Page(Page::Memory));
    click(Spot::Programs);
    assert_eq!(rows(), known, "{}", i.message());
    assert_eq!(i.offers(|s| *s == Spot::UnpackLater), 1);
    shot("firmware");
    // It is kept up to date without anybody asking.
    let looked = i.last_look();
    f.wait("another look", 20, &|| i.last_look() > looked);

    // Many of them do not fit.
    let table = vm.hardware().unwrap().registers(0).unwrap().get("CR3").unwrap() & !0xFFF;
    let space = Space::Virtual { cpu: 0, table: Some(table) };
    let running = |n: u32| Running {
        name: ["init", "sshd", "a-program-with-quite-a-long-name", "nginx", "packed"][n as usize % 5].into(),
        id: Some(n * 37 + 1),
        space,
        cpu: (n == 3).then_some(1),
        command: if n % 5 == 3 {
            "nginx: worker process --config /etc/nginx/nginx.conf".repeat(3)
        } else {
            String::new()
        },
        image: None,
        entry: None,
        part: None,
        record: None,
    };
    let system = System { name: "Linux", programs: (0..40).map(running).collect() };
    let at = vm.hardware().unwrap().registers(0).unwrap().position() & !0xFFF;
    let found = |start: u64, is_made: bool| {
        let nature = emupilot_core::hardware::extract::Nature::Other { extension: "bin" };
        let what = "Linux program, 64-bit".to_owned();
        let thing = emupilot_core::hardware::extract::Thing { start, length: 0x1234, what, nature, inside: Vec::new() };
        Image { thing, is_made }
    };
    i.pretend(system.clone(), vec![found(at, false), found(at + 0x2000, true)], None);
    f.settle(Duration::from_millis(50));
    let fit = rows();
    assert!((8..40).contains(&fit) && shows(0) && !shows(39), "{fit}");
    assert_eq!(i.offers(|s| matches!(s, Spot::Unpack(Some(_)))), fit, "each has a button");
    shot("many");
    press(VK_END);
    assert_eq!((rows(), shows(0), shows(39)), (fit, false, true));
    shot("end");
    press(VK_DOWN);
    assert!(shows(39), "there is nothing after the last");
    press(VK_HOME);
    assert!(shows(0));
    // Two notches of the wheel towards the user.
    send(i.hwnd(), WM_MOUSEWHEEL, ((-240i32 as u32 as usize) << 16) & 0xFFFF_0000, 0);
    f.settle(Duration::from_millis(50));
    assert!(!shows(5) && shows(6) && shows(5 + fit));
    // In the smallest window fewer fit, and the list still ends where the window does.
    place_window(i, 930, 600);
    f.settle(Duration::from_millis(100));
    press(VK_END);
    assert!(rows() < fit && shows(39), "{}", rows());
    shot("small");
    place_window(i, 1120, 780);

    // What one has in memory leads there, as that program sees it.
    i.pretend_images(3);
    f.settle(Duration::from_millis(50));
    assert_eq!(i.offers(|s| matches!(s, Spot::Image(_))), 2);
    assert_eq!((i.offers(|s| *s == Spot::Unpack(None)), i.offers(|s| *s == Spot::Programs)), (1, 1));
    assert_eq!(i.offers(|s| matches!(s, Spot::SaveImage(_))), 2);
    shot("images");
    press(VK_ESCAPE);
    rest(f, i);
    assert!(rows() > 0, "this leads back to the list");
    i.pretend(system.clone(), vec![found(at, false), found(at + 0x2000, true)], None);
    i.pretend_images(3);
    f.settle(Duration::from_millis(50));
    click(Spot::Image(0));
    assert_eq!((i.memory().0, i.selection()), (at, Some((at, 0x1234))), "{}", i.message());
    assert_eq!(i.memory().1[..16], vm.hardware().unwrap().read(space, at, 16, 1).unwrap());
    assert_eq!(i.seen().as_deref(), Some("nginx"));
    assert_eq!(i.offers(|s| matches!(s, Spot::Sheet)), 0, "nothing covers it");
    shot("image");
    click(Spot::Virtual);
    assert_eq!(i.seen(), None, "this is what the processor sees again");

    // What comes out is listed as files.
    click(Spot::Page(Page::Programs));
    let kept = |name: &str, entry: Option<u64>| Kept {
        file: f.folder.join(name),
        what: "Linux program".into(),
        start: at,
        length: 0x1234,
        entry,
        notes: vec!["2 of its pages were not in memory. They are filled with zeros.".into()],
    };
    let kept = vec![kept("packed-unpacked.elf", Some(at + 0x40)), kept("packed-hidden-1.bin", None)];
    i.pretend(system, Vec::new(), Some(Unpacked { program: running(4), stages: Vec::new(), kept }));
    f.settle(Duration::from_millis(50));
    assert_eq!(i.offers(|s| matches!(s, Spot::Reveal(_))), 4, "the rows and their buttons");
    shot("unpacked");
    click(Spot::Refresh);
    assert_eq!(i.offers(|s| matches!(s, Spot::Reveal(_))), 4, "that nobody has read yet");
    press(VK_ESCAPE);
    rest(f, i);
    assert_eq!(rows(), known, "{}", i.message());
}

fn place_window(i: &Inspector, width: i32, height: i32) {
    let k = dpi_scale(i.hwnd());
    place(i.hwnd(), RECT { left: 0, top: 0, right: (width as f32 * k) as i32, bottom: (height as f32 * k) as i32 });
}

#[test]
#[ignore = "opens windows and needs QEMU"]
fn ui_inspector() {
    let f = Fixture::start("inspector");
    for (guest, accel, label) in [
        ("alpine-arm64", AccelChoice::Auto, "arm"),
        ("alpine-arm64", AccelChoice::Emulated, "arm-emulated"),
        ("alpine-x64", AccelChoice::Auto, "pc"),
    ] {
        let Some(vm) = boot(&f, guest, accel, label) else { return eprintln!("skipped: QEMU is not installed") };
        work(&f, &vm, label);
    }
}
