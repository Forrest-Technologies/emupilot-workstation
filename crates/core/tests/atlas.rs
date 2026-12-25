//! The machine by names, against a real QEMU. The guest is only the firmware, and small programs that are put into
//! its memory. Skipped when QEMU is not installed.

mod lab;

use std::sync::Arc;

use emupilot_core::hardware::atlas::{Place, Slide};
use emupilot_core::hardware::{Hardware, Kind, Space};
use emupilot_core::model::{AccelChoice, SerialPort, SerialTarget};
use emupilot_core::vm::{Power, Vm};
use lab::{Lab, until};

/// Memory that the firmware leaves alone, with room behind it.
fn free_place(hardware: &Hardware) -> u64 {
    let map = hardware.map(false).unwrap();
    let ram = map.iter().filter(|r| r.kind == Kind::Ram).max_by_key(|r| r.last - r.start).unwrap();
    ram.start + (64 << 20)
}

fn value<'a>(place: &'a Place, name: &str) -> &'a str {
    let field = place.fields.iter().find(|f| f.name == name);
    &field.unwrap_or_else(|| panic!("no {name} in\n{}", place.text(100))).value
}

fn word(hardware: &Hardware, address: u64) -> u32 {
    u32::from_le_bytes(hardware.read(Space::Physical, address, 4, 4).unwrap().try_into().unwrap())
}

fn put(hardware: &Hardware, address: u64, values: &[u64]) {
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    hardware.write(Space::Physical, address, &bytes, 1).unwrap();
}

fn start(lab: &Lab, guest: &str) -> Arc<Vm> {
    let vm = lab.create(guest, |c| {
        c.accel = AccelChoice::Emulated;
        c.cpu.cores = 2;
        if c.serial_ports.is_empty() {
            c.serial_ports.push(SerialPort { id: "serial0".into(), target: SerialTarget::File("serial.log".into()) });
        }
    });
    vm.power_on(false).unwrap();
    until("variables", || vm.firmware_variables().is_ok_and(|v| v.iter().any(|v| v.name == "BootOrder")));
    vm
}

/// Every place that is listed anywhere can be looked at.
fn everything_can_be_looked_at(hardware: &Hardware) {
    let mut waiting = vec![String::new()];
    let mut seen = Vec::new();
    while let Some(path) = waiting.pop() {
        let place = match hardware.look(&path, false) {
            Ok(place) => place,
            Err(e) if path.ends_with("/at") => {
                assert!(e.to_string().contains("Name an address"), "{e:#}");
                continue;
            }
            Err(e) if e.to_string().contains("flash") => continue,
            Err(e) => panic!("{path}: {e:#}"),
        };
        assert!(!place.text(20).is_empty());
        for field in &place.fields {
            if let Some(link) = &field.link {
                hardware.look(link, false).unwrap_or_else(|e| panic!("{path}/{} -> {link}: {e:#}", field.name));
            }
        }
        // A few of each kind are enough where there are hundreds.
        for entry in place.inside.iter().take(if path.is_empty() { 20 } else { 14 }) {
            if !seen.contains(&entry.path) && seen.len() < 400 && !path.contains("/at/") {
                seen.push(entry.path.clone());
                waiting.push(entry.path.clone());
            }
        }
    }
    assert!(seen.len() > 60, "{seen:?}");
}

const PROGRAM: &str = "
    enum state { READY, RUNNING = 4, WAITING };
    struct task {
        u32 pid;                // number of the task
        char name[12];
        enum state state;
        u32 is_kernel : 1, priority : 5;
        struct task *next;
        struct node { struct node *next, *prev; } siblings;
    };";

/// Tasks of a made-up system, in a list that ends and in one that goes around.
fn structures_can_be_read_changed_and_followed(vm: &Arc<Vm>) {
    let hardware = vm.hardware().unwrap().signed("Tester");
    let place = free_place(&hardware);
    let taught = vm.teach_structures("toy", PROGRAM).unwrap();
    assert!(taught.contains("task (48 bytes)"), "{taught}");
    let tasks = [place, place + 0x1000, place + 0x2000];
    for (index, name) in [(0, "idle"), (1, "init"), (2, "shell")] {
        let mut bytes = vec![0; 48];
        bytes[0] = index as u8 + 1;
        bytes[4..4 + name.len()].copy_from_slice(name.as_bytes());
        bytes[16] = 4;
        bytes[20] = 0b10_1011;
        let next = tasks.get(index + 1).copied().unwrap_or(0);
        bytes[24..32].copy_from_slice(&next.to_le_bytes());
        bytes[32..40].copy_from_slice(&(tasks[(index + 1) % 3] + 32).to_le_bytes());
        hardware.write(Space::Physical, tasks[index], &bytes, 1).unwrap();
    }
    let first = format!("physical/{place:#x}/task");
    let task = hardware.look(&first, false).unwrap();
    assert_eq!((value(&task, "pid"), value(&task, "name"), value(&task, "priority")), ("1", "\"idle\"", "21"));
    let state = task.fields.iter().find(|f| f.name == "state").unwrap();
    assert_eq!((state.meaning.as_str(), state.choices().len()), ("RUNNING", 3));
    assert!(task.text(50).contains("number of the task"));
    // Along pointers, without naming their addresses.
    assert_eq!(value(&hardware.look(&format!("{first}/next/next/name"), false).unwrap(), "name"), "\"shell\"");
    for list in ["next/each", "siblings/each"] {
        let list = hardware.look(&format!("{first}/{list}"), false).unwrap();
        assert_eq!(list.inside.len(), 3, "{}", list.text(20));
        assert!(list.inside[2].about.contains("name \"shell\"") && list.inside[2].about.contains("pid 3"));
        hardware.look(&list.inside[2].path, false).unwrap();
    }

    let wanted = [
        (format!("{first}/state"), "waiting".to_owned()),
        (format!("{first}/name"), "swapper".to_owned()),
        (format!("{first}/priority"), "31".to_owned()),
    ];
    let made = hardware.change(&wanted, "to see it").unwrap();
    assert_eq!((made.len(), made[0].was.as_str(), made[0].now.as_str()), (3, "4 (RUNNING)", "5 (WAITING)"));
    assert_eq!((made[0].who.as_str(), made[0].why.as_str()), ("Tester", "to see it"));
    let task = hardware.look(&first, false).unwrap();
    assert_eq!((value(&task, "name"), value(&task, "priority"), value(&task, "is_kernel")), ("\"swapper\"", "31", "1"));

    let too_much = hardware.plan(&format!("{first}/priority"), "32").unwrap_err().to_string();
    assert!(too_much.contains("does not fit"), "{too_much}");
    let unknown = hardware.plan(&format!("{first}/state"), "asleep").unwrap_err().to_string();
    assert!(unknown.contains("READY; RUNNING; WAITING"), "{unknown}");
    // All of them or none.
    let plans =
        [hardware.plan(&format!("{first}/pid"), "9").unwrap(), hardware.plan(&format!("{first}/state"), "0").unwrap()];
    hardware.write(Space::Physical, place + 16, &[4], 1).unwrap();
    let refused = hardware.apply(&plans, "").unwrap_err().to_string();
    assert!(refused.contains("Look again") && refused.contains("taken back"), "{refused}");
    assert_eq!(value(&hardware.look(&first, false).unwrap(), "pid"), "1");

    // What was written as bytes can be taken back as well, but not over something newer.
    let raw = hardware.changes().last().unwrap().clone();
    assert_eq!((raw.was.as_str(), raw.now.as_str(), raw.can_undo()), ("05", "04", true));
    assert_eq!(hardware.undo(raw.id).unwrap().now, "05");
    assert!(hardware.undo(raw.id).unwrap_err().to_string().contains("already"));
    hardware.write(Space::Physical, place + 4, b"another", 1).unwrap();
    let refused = hardware.undo(made[1].id).unwrap_err().to_string();
    assert!(refused.contains("Look again"), "{refused}");
    vm.forget("toy").unwrap();
    assert!(hardware.look(&first, false).is_err());
}

fn symbols_name_addresses(lab: &Lab, vm: &Arc<Vm>) {
    let hardware = vm.hardware().unwrap();
    let place = free_place(&hardware);
    let file = lab.dir.join("toy.map");
    std::fs::write(&file, "0000000000001000 T start\n0000000000001040 T tick\n0000000000003000 D ticks\n").unwrap();
    let slide = Slide::Anchor("start".into(), place + 0x1000);
    hardware.teach_symbols(&file, slide).unwrap();
    assert_eq!(hardware.evaluate(0, "ticks + 0x10").unwrap(), place + 0x3010);
    assert_eq!(hardware.symbol_at(place + 0x1044).as_deref(), Some("tick+0x4"));
    let found = hardware.find("tick", 20).unwrap();
    assert!(found.iter().any(|e| e.name == "ticks"), "{found:?}");
    assert_eq!(hardware.look("ticks", false).unwrap().title, "ticks");
    vm.forget("toy.map").unwrap();
}

/// Test the CPU on a fresh boot. A long walk through the inspector can leave
/// the firmware halted waiting for an interrupt, which the test masks.
#[test]
fn changes_to_page_tables_take_effect() {
    for guest in ["alpine-x64", "alpine-arm64"] {
        let Some(lab) = Lab::new("atlas-pages") else { return };
        let vm = start(&lab, guest);
        processors_notice_changed_page_tables(&vm, guest == "alpine-x64");
        vm.power_off().unwrap();
    }
}

/// A program that copies a number from one place to another, over and over, notices changes at once.
fn processors_notice_changed_page_tables(vm: &Arc<Vm>, is_pc: bool) {
    let hardware = vm.hardware().unwrap().signed("Tester");
    vm.pause().unwrap();
    let place = free_place(&hardware) + (16 << 20);
    let (one, two, result) = (place + (2 << 20), place + (4 << 20), place + (6 << 20));
    put(&hardware, one, &[0x1111]);
    put(&hardware, two, &[0x2222]);
    let set = |path: &str, value: &str| {
        // Setting something to what it is already is refused, and fine here.
        match hardware.change(&[(path.to_owned(), value.to_owned())], "for the test") {
            Err(e) if !e.to_string().contains("already") => panic!("{path} = {value}: {e:#}"),
            _ => {}
        }
    };
    let (seen_at, frame) = if is_pc {
        // Another address space, with one page more than the firmware's own.
        let old = hardware.evaluate(0, "cr3").unwrap() & !0xFFF;
        let top = hardware.read(Space::Physical, old, 4096, 8).unwrap();
        let tables = place + (8 << 20);
        hardware.write(Space::Physical, tables, &top, 1).unwrap();
        put(&hardware, tables + 100 * 8, &[tables + 0x1003]);
        for table in [0x1000, 0x2000, 0x3000] {
            hardware.write(Space::Physical, tables + table, &[0; 4096], 1).unwrap();
        }
        put(&hardware, tables + 0x1000, &[tables + 0x2003]);
        put(&hardware, tables + 0x2000, &[tables + 0x3003]);
        put(&hardware, tables + 0x3000, &[one | 3]);
        set("cr3/table", &format!("{tables:#x}"));
        let code = [0x8B, 0x03, 0x89, 0x01, 0xFF, 0xC2, 0xEB, 0xF8];
        hardware.write(Space::Physical, place, &code, 1).unwrap();
        let seen_at = 100u64 << 39;
        set("flags/IF", "off");
        set("registers/rbx", &format!("{seen_at:#x}"));
        set("registers/rcx", &format!("{result:#x}"));
        set(&format!("pages/{place:#x}/no_execute"), "code here can run");
        set("registers/rip", &format!("{place:#x}"));
        (seen_at, format!("cpu0/pages/{seen_at:#x}/frame"))
    } else {
        let code: Vec<u8> = [0xB940_0020u32, 0xB900_0040, 0x17FF_FFFE].iter().flat_map(|i| i.to_le_bytes()).collect();
        hardware.write(Space::Physical, place, &code, 1).unwrap();
        set("flags/I", "interrupts are held back");
        set("registers/x1", &format!("{one:#x}"));
        set("registers/x2", &format!("{result:#x}"));
        set(&format!("pages/{place:#x}/no_kernel_execute"), "off");
        set(&format!("pages/{place:#x}/no_user_execute"), "off");
        set("registers/pc", &format!("{place:#x}"));
        (one, format!("cpu0/pages/{one:#x}/frame"))
    };
    vm.resume().unwrap();
    until("the first number", || word(&hardware, result) == 0x1111);

    let mapping = hardware.look(&format!("cpu0/pages/{seen_at:#x}"), false).unwrap();
    assert_eq!(value(&mapping, "frame"), format!("{one:#x}"), "{}", mapping.text(50));
    let made = hardware.change(&[(frame, format!("{two:#x}"))], "leads to another page").unwrap();
    until("the second number", || word(&hardware, result) == 0x2222);
    assert_eq!(vm.power(), Power::Running);
    hardware.undo(made[0].id).unwrap();
    until("the first number again", || word(&hardware, result) == 0x1111);
}

#[test]
fn a_pc_by_names() {
    let Some(lab) = Lab::new("atlas-pc") else { return };
    let vm = start(&lab, "alpine-x64");
    let hardware = vm.hardware().unwrap().signed("Tester");
    everything_can_be_looked_at(&hardware);

    // The same place by a number, by a name, and with the processor left out.
    let gate = hardware.look("idt/#pf", false).unwrap();
    assert_eq!((gate.path.as_str(), gate.title.as_str()), ("cpu0/idt/14", "Page fault (#PF)"));
    let handler = hardware.evaluate(0, value(&gate, "handler")).unwrap();
    assert!(handler > 0x1000 && gate.raw.unwrap().1 == 128);
    assert_eq!(hardware.look("cr0/PG", false).unwrap().fields[0].meaning, "paging is on");
    let (parent, field) = hardware.look_in_context("cr0/pg").unwrap();
    assert_eq!(parent.path, "cpu0/cr0");
    assert_eq!(field.as_deref(), Some("PG"));
    assert!(parent.fields.len() > 1);
    assert!(hardware.look_in_context("cpu0").unwrap().1.is_none());
    let missing = hardware.look("cpu0/cr0/XX", false).unwrap_err().to_string();
    assert!(missing.contains("has no 'XX'") && missing.contains("PG"), "{missing}");
    assert!(hardware.look("cpu7", false).is_err() && hardware.look("nonsense", false).is_err());
    let here = hardware.look("pages/pc", false).unwrap();
    assert!(here.about.contains("execute"), "{}", here.text(50));
    let found = hardware.find("page fault", 20).unwrap();
    assert!(hardware.find("page fault", 0).unwrap().is_empty());
    let first = hardware.find("page fault", 1).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].path, found[0].path);
    assert!(found.iter().any(|e| e.path == "cpu0/idt/14") && found.iter().any(|e| e.path == "cpu0/cr2"), "{found:?}");

    // One interrupt line, while the guest is not looking.
    vm.pause().unwrap();
    let controls = ["cpu0/cr3".to_owned(), "cpu1/cr3".to_owned()];
    assert!(hardware.mark("controls", &controls).unwrap() > 0);
    assert!(hardware.compare("controls").unwrap().is_empty());
    let isolated = hardware.look("cpu0/registers/RIP", false).unwrap();
    let (context, _) = hardware.look_in_context("cpu0/registers/rip").unwrap();
    let rip = context.fields.iter().find(|f| f.name == "rip").unwrap();
    assert_eq!(isolated.fields[0].link, rip.link);
    assert_eq!(isolated.fields[0].value, rip.value);
    hardware.mark("before", &[]).unwrap();
    assert!(hardware.compare("before").unwrap().is_empty());
    let made = hardware.change(&[("ioapic/20/vector".into(), "0x55".into())], "moves an interrupt").unwrap();
    assert_eq!(made[0].now, "0x55");
    let nic = hardware.look("net0", false).unwrap();
    let was = value(&hardware.look("net0/command", false).unwrap(), "bus_master").to_owned();
    let other = if was == "1" { "off" } else { "on" };
    hardware.change(&[("net0/command/bus_master".into(), other.into())], "").unwrap();
    let different: Vec<_> = hardware.compare("before").unwrap().into_iter().map(|d| d.path).collect();
    assert!(different.contains(&"ioapic/20".to_owned()) || different.contains(&nic.path), "{different:?}");
    assert!(different.contains(&nic.path), "{different:?}");
    let undone = hardware.undo(made[0].id).unwrap();
    assert_eq!(value(&hardware.look("ioapic/20", false).unwrap(), "vector"), undone.now);
    assert!(hardware.compare("never").is_err());

    // What only the hardware changes stays as it is, and devices are not read unless asked for.
    let fixed = hardware.plan("efer/LMA", "off").unwrap_err().to_string();
    assert!(fixed.contains("Only the hardware"), "{fixed}");
    let apic = hardware.look("physical/0xfec00000", false).unwrap();
    assert_eq!(value(&apic, "u32"), "not read");
    assert_ne!(value(&hardware.look("physical/0xfec00000", true).unwrap(), "u32"), "not read");
    hardware.change(&[("serial/modem/loopback".into(), "hears only itself".into())], "").unwrap();
    assert_eq!(value(&hardware.look("serial/modem", false).unwrap(), "loopback"), "1");
    vm.resume().unwrap();

    structures_can_be_read_changed_and_followed(&vm);
    symbols_name_addresses(&lab, &vm);
    vm.power_off().unwrap();
}

#[test]
fn an_arm_machine_by_names() {
    let Some(lab) = Lab::new("atlas-arm") else { return };
    let vm = start(&lab, "alpine-arm64");
    let hardware = vm.hardware().unwrap().signed("Tester");
    everything_can_be_looked_at(&hardware);
    assert_eq!(hardware.look("sctlr_el1/M", false).unwrap().fields[0].meaning, "address translation is on");
    // QEMU would say that it did this.
    let refused = hardware.plan("sctlr_el1/WXN", "on").unwrap_err().to_string();
    assert!(refused.contains("does not change them"), "{refused}");
    until("still running", || vm.power() == Power::Running);
    assert_eq!(hardware.look("vectors", false).unwrap().inside.len(), 16);
    hardware.change(&[("serial/line/BRK".into(), "on".into())], "").unwrap();
    assert_eq!(value(&hardware.look("serial/line", false).unwrap(), "BRK"), "1");

    structures_can_be_read_changed_and_followed(&vm);
    symbols_name_addresses(&lab, &vm);
    vm.power_off().unwrap();
}

/// Types commands on the serial console of a guest.
struct Console {
    stream: std::net::TcpStream,
    log: String,
}

impl Console {
    fn wait(&mut self, wanted: &str) -> String {
        use std::io::Read;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        let mut buffer = [0; 65536];
        loop {
            if let Some(at) = self.log.find(wanted) {
                let rest = self.log.split_off(at + wanted.len());
                return std::mem::replace(&mut self.log, rest);
            }
            assert!(std::time::Instant::now() < deadline, "no '{wanted}' in\n{}", self.log);
            if let Ok(count) = self.stream.read(&mut buffer) {
                self.log += &String::from_utf8_lossy(&buffer[..count]);
            }
        }
    }

    fn run(&mut self, command: &str) -> String {
        use std::io::Write;
        self.stream.write_all(format!("{command}; echo do''ne\n").as_bytes()).unwrap();
        self.wait("done")
    }
}

/// A Linux that nobody prepared for this. `EMUPILOT_X64_ISO` is the image for virtual machines of Alpine Linux.
#[test]
#[ignore = "needs EMUPILOT_X64_ISO"]
fn a_running_linux_by_names() {
    use emupilot_core::model::Media;
    use std::io::Write;
    let Ok(iso) = std::env::var("EMUPILOT_X64_ISO") else { return };
    let Some(lab) = Lab::new("atlas-linux") else { return };
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let vm = lab.create("alpine-x64", |c| {
        c.accel = AccelChoice::Emulated;
        c.cpu.cores = 2;
        c.memory_mib = 1024;
        c.drives[0].media = Media::Image(iso.clone());
        c.serial_ports = vec![SerialPort { id: "serial0".into(), target: SerialTarget::Tcp(port) }];
    });
    vm.power_on(false).unwrap();
    let mut stream = None;
    until("the serial port", || {
        stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok();
        stream.is_some()
    });
    let stream = stream.unwrap();
    stream.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
    let mut console = Console { stream, log: String::new() };
    console.wait("localhost login:");
    console.stream.write_all(b"root\n").unwrap();
    console.wait(":~#");

    let hardware = vm.hardware().unwrap().signed("Tester");
    let start = std::time::Instant::now();
    println!("types: {} after {:?}", hardware.teach_linux().unwrap(), start.elapsed());
    let symbols = console.run("stty -echo; grep -E ' [TDBRdb] (init_task|modules|_text|asm_exc_page_fault|asm_sysvec_.*|jiffies|linux_banner|sys_call_table|current_task)$' /proc/kallsyms");
    println!("symbols: {}", hardware.teach_symbol_lines("kallsyms", &symbols, Slide::Find).unwrap());

    let first = hardware.look("init_task/task_struct", false).unwrap();
    assert!(value(&first, "comm").starts_with("\"swapper"), "{}", first.text(400));
    let tasks = hardware.look("init_task/task_struct/tasks/each", false).unwrap();
    println!("{}", tasks.text(200));
    let has = |name: &str| tasks.inside.iter().any(|t| t.about.contains(name));
    assert!(has("comm \"init\"") && has("comm \"kthreadd\"") && tasks.inside.len() > 20);

    // The guest sees the new name of one of its programs.
    let pid = console.run("sleep 1000 & echo pid=$!=");
    let pid = pid.split("pid=").nth(1).unwrap().split('=').next().unwrap().to_owned();
    let tasks = hardware.look("init_task/task_struct/tasks/each", false).unwrap();
    let sleeper = tasks.inside.iter().find(|t| t.about.contains("comm \"sleep\"")).expect("the program");
    let named = [(format!("{}/comm", sleeper.path), "renamed".to_owned())];
    hardware.change(&named, "to see it in the guest").unwrap();
    let seen = console.run(&format!("cat /proc/{pid}/comm"));
    assert!(seen.contains("renamed"), "{seen}");

    for path in ["cpu0", "idt/#PF", "pages/init_task", "pages/writable-code", "segments", "cr4", "net0"] {
        println!("{}", hardware.look(path, false).unwrap().text(12));
    }
    assert!(hardware.look("pages/linux_banner", false).unwrap().about.contains("read, kernel only"));
    hardware.mark("before", &[]).unwrap();
    console.run("ip link set eth0 up");
    console.run("modprobe -r pcspkr; rmmod psmouse");
    for d in hardware.compare("before").unwrap().iter().take(20) {
        println!("{d:?}");
    }
    vm.power_off().unwrap();
}
