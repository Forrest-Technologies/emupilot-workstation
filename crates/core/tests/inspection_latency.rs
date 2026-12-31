//! Measure real monitor round trips on a disposable four-CPU guest.
//! Run with cargo test -p emupilot-core --test inspection_latency -- --ignored --nocapture.

mod lab;

use emupilot_core::hardware::Space;
use lab::{Lab, until};
use std::time::Instant;

#[test]
#[ignore = "benchmarks a local QEMU"]
fn inspector_latency() {
    let Some(lab) = Lab::new("inspector-latency") else { return };
    let vm = lab.create("alpine-x64", |c| c.cpu.cores = 4);
    vm.power_on(false).unwrap();
    until("firmware", || vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "BootOrder")));
    // Let the firmware finish its startup burst. Alternate operations so that
    // a slow interval is shared across them instead of biasing just one path.
    std::thread::sleep(std::time::Duration::from_secs(6));
    let controls: Vec<_> = (0..4).map(|cpu| format!("cpu{cpu}/cr3")).collect();
    let flags = ["cpu0/flags".to_string()];
    vm.hardware().unwrap().mark("controls", &controls).unwrap();
    vm.hardware().unwrap().mark("flags", &flags).unwrap();
    let paths = [
        "compare-controls",
        "compare-flags",
        "mark-controls",
        "search",
        "physical/0x4000000",
        "context",
        "first-preview",
        "handle",
        "cpu0/registers",
        "cpu0/flags",
        "cpu0/cr3",
        "memory",
        "glance",
        "",
        "cpu0/registers/rax",
    ];
    let mut times = paths.map(|_| Vec::with_capacity(101));
    for round in 0..101 {
        for step in 0..paths.len() {
            let index = (round + step) % paths.len();
            let path = paths[index];
            let now = Instant::now();
            let hw = vm.hardware().unwrap();
            match path {
                "compare-controls" => {
                    std::hint::black_box(hw.compare("controls").unwrap());
                }
                "compare-flags" => {
                    std::hint::black_box(hw.compare("flags").unwrap());
                }
                "mark-controls" => {
                    assert!(hw.mark("controls", &controls).unwrap() > 0);
                }
                "search" => {
                    assert_eq!(hw.find("paging", 1).unwrap().len(), 1);
                }
                "context" => {
                    let (place, field) = hw.look_in_context("cpu0/registers/rax").unwrap();
                    assert_eq!(field.as_deref(), Some("rax"));
                    assert!(place.fields.len() > 1);
                }
                "first-preview" => {
                    let view = hw.view().unwrap();
                    std::hint::black_box(view.regions().to_vec());
                    assert_eq!(view.glance(Space::Physical, 64 << 20, 512).unwrap().bytes.len(), 512);
                }
                "handle" => {
                    std::hint::black_box(hw);
                }
                "glance" => {
                    assert_eq!(hw.glance(Space::Physical, 64 << 20, 512).unwrap().bytes.len(), 512);
                }
                _ => {
                    std::hint::black_box(hw.look(path, false).unwrap());
                }
            }
            times[index].push(now.elapsed().as_nanos());
        }
    }
    for (path, mut samples) in paths.into_iter().zip(times) {
        samples.sort_unstable();
        println!("BENCH {path:?} median {} ns p90 {}", samples[50], samples[90]);
    }
    vm.power_off().unwrap();
}

/// How long the questions about programs take in a Linux that nobody prepared. `EMUPILOT_X64_ISO` is the image for
/// virtual machines of Alpine Linux.
#[test]
#[ignore = "benchmarks a local QEMU, needs EMUPILOT_X64_ISO"]
fn program_latency() {
    use emupilot_core::model::{AccelChoice, Media};
    let Ok(iso) = std::env::var("EMUPILOT_X64_ISO") else { return };
    let Some(lab) = Lab::new("program-latency") else { return };
    let vm = lab.create("alpine-x64", |c| {
        c.accel = AccelChoice::Emulated;
        c.cpu.cores = 2;
        c.memory_mib = 1024;
        c.drives[0].media = Media::Image(iso.clone());
    });
    vm.power_on(false).unwrap();
    let hw = vm.hardware().unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(300);
    while !hw.programs().is_ok_and(|s| s.programs.iter().any(|p| p.name.contains("getty"))) {
        assert!(Instant::now() < deadline, "Linux did not start");
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    let timed = |what: &str, rounds: usize, work: &mut dyn FnMut()| {
        let mut samples: Vec<_> = (0..rounds)
            .map(|_| {
                let now = Instant::now();
                work();
                now.elapsed().as_micros()
            })
            .collect();
        samples.sort_unstable();
        println!("BENCH {what:?} median {} us worst {}", samples[rounds / 2], samples[rounds - 1]);
    };
    let here = Space::Virtual { cpu: 0, table: None };
    let kernel = hw.registers(0).unwrap().position() & !0xF_FFFF;
    timed("programs", 11, &mut || drop(std::hint::black_box(hw.programs().unwrap())));
    let all = hw.programs().unwrap();
    println!("{}: {} programs", all.name, all.programs.len());
    let key = all.programs.iter().find(|p| p.name.contains("getty")).unwrap().key();
    timed("program by name", 11, &mut || drop(std::hint::black_box(hw.program(&key).unwrap())));
    let getty = hw.program(&key).unwrap();
    timed("images", 11, &mut || drop(std::hint::black_box(hw.images(&getty).unwrap())));
    timed("read 1 MB of the kernel", 11, &mut || {
        std::hint::black_box(hw.read(here, kernel, 1 << 20, 1).unwrap());
    });
    timed("read 256 bytes of the kernel", 51, &mut || {
        std::hint::black_box(hw.read(here, kernel, 256, 1).unwrap());
    });
    let image = hw.images(&getty).unwrap()[0].thing.start;
    timed("read 64 KB of a program", 11, &mut || {
        std::hint::black_box(hw.read(getty.space, image, 64 << 10, 1).unwrap());
    });
    timed("examine", 11, &mut || drop(std::hint::black_box(hw.examine(getty.space, image).unwrap())));
    timed("search all memory", 5, &mut || {
        std::hint::black_box(hw.search(b"Linux version", 0..u64::MAX, 1000).unwrap());
    });
    timed("modules, looked for anew", 11, &mut || drop(std::hint::black_box(hw.modules(&getty, true).unwrap())));
    timed("modules", 11, &mut || drop(std::hint::black_box(hw.modules(&getty, false).unwrap())));
    timed("areas", 11, &mut || drop(std::hint::black_box(hw.areas(&getty).unwrap())));
    timed("address of a function by name", 51, &mut || {
        std::hint::black_box(hw.address_in(&getty, 0, "libc.musl-x86_64.so.1!malloc+0x10").unwrap());
    });
    let malloc = hw.address_in(&getty, 0, "libc!malloc").unwrap();
    timed("name of an address", 51, &mut || drop(std::hint::black_box(hw.name_of(&getty, malloc + 3))));
    timed("search a program", 11, &mut || {
        std::hint::black_box(hw.search_in(getty.space, b"/bin/", None, 1000).unwrap());
    });

    // What all that says about a program that nobody prepared.
    let modules = hw.modules(&getty, true).unwrap();
    let names: Vec<_> = modules.all.iter().map(|m| (m.name.as_str(), m.start, m.is_library)).collect();
    println!("{names:x?}");
    assert!(modules.all.iter().any(|m| m.name == "libc.musl-x86_64.so.1"), "{names:?}");
    assert!(modules.all.iter().any(|m| !m.is_library && m.name == getty.name), "{names:?}");
    assert_eq!(hw.name_of(&getty, malloc + 3).as_deref(), Some("libc.musl-x86_64.so.1!malloc+0x3"));
    let (libc, offered) = hw.functions(&getty, "libc").unwrap();
    assert!(offered.named().count() > 500 && libc.start < malloc, "{}", offered.named().count());
    let (areas, is_cut) = hw.areas(&getty).unwrap();
    for area in &areas {
        println!("{:#x} {}", area.start, area.text());
    }
    assert!(!is_cut && areas.iter().any(|a| a.what.starts_with("libc.musl") && a.rights.contains("execute")));
    assert!(areas.iter().any(|a| a.what.starts_with(&getty.name)), "its own program is among them");
    let found = hw.search_in(getty.space, b"/bin/", None, 1000).unwrap();
    assert!(!found.is_empty() && found.windows(2).all(|f| f[0] < f[1]), "{found:x?}");
    assert!(found.iter().all(|at| hw.read(getty.space, *at, 5, 1).unwrap() == b"/bin/"));
    let place = hw.look(&format!("programs/{key}/functions/libc/malloc"), false).unwrap();
    assert!(place.inside.iter().any(|e| e.name == "malloc"), "{:?}", place.inside);
    let place = hw.look(&format!("programs/{key}/at/libc!malloc"), false).unwrap();
    assert_eq!(place.title, "libc.musl-x86_64.so.1!malloc");
    vm.pause().unwrap();
    let (areas, is_cut) = hw.areas(&getty).unwrap();
    let page = hw.look(&format!("programs/{key}/footprint"), false).unwrap();
    let footprint = page.footprint.unwrap().footprint;
    assert_eq!(footprint, emupilot_core::hardware::running::Footprint::from_areas(&areas, is_cut));
    assert!(hw.look(&format!("programs/{key}/areas"), false).unwrap().inside.len() == areas.len());
    vm.power_off().unwrap();
}
