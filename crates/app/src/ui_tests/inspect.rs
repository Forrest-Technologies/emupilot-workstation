//! Works the Hardware Inspector on guests that are only firmware, which needs QEMU and no disc.

use emupilot_core::hardware::{Kind, Slot, Space};
use emupilot_core::model::AccelChoice;
use emupilot_core::vm::Power;

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_RIGHT};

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
        click(Spot::Step);
        assert!(i.message().contains("is at"), "{}", i.message());
        assert_ne!(i.register(position), before);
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
