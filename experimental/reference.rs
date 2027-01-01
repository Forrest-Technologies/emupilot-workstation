use emupilot_machine::{base64, keys};
use emupilot_workspace_ui::*;
use std::fmt::Write as _;
use std::io::{Read, Write};

fn codes(items: Option<impl Iterator<Item = u16>>) -> String {
    let Some(items) = items else { return "invalid".into() };
    let mut result = String::new();
    for item in items {
        write!(result, "{item} ").unwrap();
    }
    result
}

fn key(k: keys::Key) -> u16 {
    u16::from(k.scancode) + 256 * u16::from(k.extended)
}

fn snapshot(input: &str) -> Result<(), String> {
    use emupilot_core::{
        host::Host,
        vm::{Env, Vm},
    };
    use emupilot_machine::{host::Qemu, image::Images, model::VmConfig, snapshot::Snapshots};

    let fields: Vec<_> = input.split('\0').collect();
    let &[expected, action, id, name] = fields.as_slice() else {
        return Err("Invalid snapshot request.".into());
    };
    let folder = std::env::current_dir().unwrap();
    let path = folder.join("saved.ftvm");
    let mut config = VmConfig::load(&path).map_err(|e| e.to_string())?;
    if config.id.simple().to_string() != expected {
        return Err("The virtual machine identity changed.".into());
    }
    if action == "list" {
        for item in &config.snapshots.items {
            let current = config.snapshots.current == Some(item.id);
            println!("{}|{}|{}|{current}", item.id, item.name, item.created.date());
        }
        return Ok(());
    }
    let parse = || id.parse().map_err(|_| "Invalid snapshot id.");
    if action == "rename" {
        let id = parse()?;
        let item = config.snapshots.get(id).map_err(|e| e.to_string())?;
        let env = Env { host: Host, run_dir: folder, prefs: Default::default(), sink: Box::new(|_| {}) };
        return Vm::open(env.into(), &path)
            .and_then(|vm| vm.rename_snapshot(id, name, &item.description))
            .map_err(|e| e.to_string());
    }
    let qemu = Qemu::locate(None).map_err(|e| e.to_string())?;
    let images = Images { qemu: &qemu, folder: &folder };
    let snapshots = Snapshots { images: &images, live: None, save: &|c| c.save(&path), progress: &|_| {} };
    match action {
        "power-off" => {
            use emupilot_machine::model::OnPowerOff;
            match config.options.on_power_off {
                OnPowerOff::Nothing => Ok(()),
                OnPowerOff::TakeSnapshot => {
                    let label = config.snapshots.suggest_name();
                    snapshots.take(&mut config, &label, "", false, Default::default()).map(|_| ())
                }
                OnPowerOff::RevertToSnapshot => match config.snapshots.current {
                    Some(current) => snapshots.go_to(&mut config, current, Some("saved.nvram")),
                    None => Ok(()),
                },
            }
        }
        "take" => snapshots.take(&mut config, name, "", false, Default::default()).map(|_| ()),
        "restore" => snapshots.go_to(&mut config, parse()?, Some("saved.nvram")),
        "delete" => snapshots.delete(&mut config, parse()?),
        _ => return Err("Invalid snapshot action.".into()),
    }
    .map_err(|e| e.to_string())
}

mod inspector {
    use emupilot_core::hardware::{Kind, Property, Region, RegionCoverage, Registers, mapped_size};
    use serde_json::Value;

    include!(concat!(env!("OUT_DIR"), "/inspector.rs"));

    pub fn report(mode: &str, input: &str) -> String {
        if mode == "inspect-processor" {
            let registers = Registers {
                text: input.to_owned(),
                values: parse_registers(input),
            };
            return format!(
                "CPU 0  PC {:#018x}  SP {:#018x}  {} registers",
                registers.position(),
                registers.stack(),
                registers.values.len()
            );
        }
        if mode == "inspect-map" {
            return memory_map(&parse_map(input, false));
        }
        let raw: Value = serde_json::from_str(input).unwrap();
        if mode == "inspect-pci" {
            let mut found = Vec::new();
            for bus in raw.as_array().unwrap() {
                collect_devices(&bus["devices"], &mut found);
            }
            return devices(&found);
        }
        property_text(&Property {
            name: raw["name"].as_str().unwrap().to_owned(),
            kind: raw["type"].as_str().unwrap().to_owned(),
            value: raw["value"].clone(),
        })
    }
}

#[cfg(unix)]
fn inventory_reference(input: &str) {
    use emupilot_core::{agents::Right, host::Host, setup::Software, vm::{Env, Vm}};
    use emupilot_mcp::{Caller, Link, Server};
    use std::{path::Path, sync::{Arc, Mutex}};

    struct Inventory(Arc<Env>, Vec<Arc<Vm>>);
    impl emupilot_mcp::Host for Inventory {
        fn env(&self) -> Arc<Env> { self.0.clone() }
        fn vms(&self) -> Vec<Arc<Vm>> { self.1.clone() }
        fn offers(&self, name: &str) -> bool { matches!(name, "list_vms" | "get_vm" | "compact_disk") }
        fn add(&self, _: &Caller, _: &Path) -> anyhow::Result<Arc<Vm>> { anyhow::bail!("Read-only fixture") }
        fn delete(&self, _: &Arc<Vm>) -> anyhow::Result<()> { anyhow::bail!("Read-only fixture") }
        fn software(&self) -> anyhow::Result<Software> { anyhow::bail!("Read-only fixture") }
        fn region(&self) -> (String, String) { Default::default() }
        fn allow(&self, _: &Caller, right: &Right) -> anyhow::Result<()> {
            use emupilot_core::agents::Permission;
            anyhow::ensure!(matches!(right, Right::Operate(_)), "Read-only fixture");
            anyhow::ensure!(self.0.prefs.lock().unwrap().agents.decide(right) == Permission::Allow, "Permission was not granted.");
            Ok(())
        }
        fn notice(&self, _: &Caller, _: &Arc<Vm>, _: &str, _: bool) -> anyhow::Result<()> { Ok(()) }
    }
    let doc: serde_json::Value = serde_json::from_str(input).unwrap();
    let env = Arc::new(Env {
        host: Host,
        run_dir: std::env::current_dir().unwrap().join("run"),
        prefs: Mutex::new(Default::default()),
        sink: Box::new(|_| {}),
    });
    env.prefs.lock().unwrap().agents = serde_json::from_value(doc["agents"].clone()).unwrap();
    let machines = (0..2).map(|i| {
        let file = std::env::current_dir().unwrap().join(format!("machine{i}.ftvm"));
        Vm::open(env.clone(), &file).unwrap()
    }).collect();
    let server = Server::new(Arc::new(Inventory(env, machines)));
    let link = Link::new(|_| {});
    for message in doc["messages"].as_array().unwrap() {
        match message["method"].as_str().unwrap_or_default() {
            "resources/read" => {
                let id = message["params"]["uri"].as_str().unwrap().strip_prefix("vm://").unwrap();
                if let Some((_, part)) = id.split_once('/') {
                    assert!(matches!(part, "log" | "screen" | "bad" | ""));
                }
            }
            "tools/call" => assert!(matches!(message["params"]["name"].as_str(), Some("list_vms" | "get_vm"))),
            "initialize" | "ping" | "notifications/initialized" | "resources/list" | "tools/list"
            | "resources/templates/list" | "server/discover" | "unknown" => {}
            _ => panic!("Unsupported inventory fixture"),
        }
        if let Some(reply) = server.answer(&link, message) {
            println!("{reply}");
        }
    }
    server.close(&link);
}

fn footprint_report(input: &str) -> Option<String> {
    use emupilot_core::hardware::running::{Area, Footprint};
    let parse = |line: &str| {
        let mut words = line.split_whitespace();
        let partial = match words.next()? {
            "full" => false,
            "partial" => true,
            _ => return None,
        };
        let mut areas = Vec::new();
        for pair in words {
            let (start, last) = pair.split_once('-')?;
            areas.push(Area {
                start: start.parse().ok()?,
                last: last.parse().ok()?,
                rights: String::new(),
                what: String::new(),
            });
        }
        Some(Footprint::from_areas(&areas, partial))
    };
    let (before, after) = input.split_once('\n')?;
    let base = parse(before)?;
    let current = parse(after)?;
    let changes = match current.changes_since(&base) {
        Some((added, removed)) => format!("{added} {removed} {}", base.mapped.max(current.mapped)),
        None => "unavailable".into(),
    };
    Some(format!("{} {} {} {} {changes}", current.mapped, current.spans, current.gaps, current.largest))
}

fn main() {
    let mode = std::env::args().nth(1).unwrap();
    if mode == "--lan-switch" {
        let key = std::env::args().nth(2).unwrap();
        assert!(key.len() == 8 && key.bytes().all(|b| b.is_ascii_hexdigit()));
        let socket = std::env::current_dir().unwrap().join(format!("lan-{key}"));
        emupilot_machine::lan::serve(&socket).unwrap();
        return;
    }
    if mode == "mac-audio" || mode == "linux-audio" {
        for arch in ["aarch64", "x86_64", "aarch64", "x86_64"] {
            let binary = format!("qemu-system-{arch}");
            println!("{}", emupilot_machine::host::audio(std::path::Path::new(&binary)));
        }
        return;
    }
    if mode == "workspace" {
        println!("{BRAND}|{TITLE}|{WIDTH}|{PAGE}|{BAR}|{TEXT}|{MUTED}|{HEADING}|{ACCENT}");
        for action in HOME {
            let (bg, fg) = action.colors();
            println!("{}|{}|{}|{bg}|{fg}", action.title(), action.detail(), action.shortcut());
        }
        return;
    }
    if mode == "hold-guest" {
        use emupilot_core::{host::Host, vm::{Env, Vm}};
        let folder = std::env::current_dir().unwrap();
        let path = folder.join("saved.ftvm");
        let env = Env { host: Host, run_dir: folder, prefs: Default::default(), sink: Box::new(|_| {}) };
        let vm = Vm::open(env.into(), &path).unwrap();
        vm.power_on(false).unwrap();
        println!("{}", vm.id.simple());
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().read(&mut [0]);
        vm.power_off().unwrap();
        return;
    }
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    let text = || std::str::from_utf8(&input).unwrap();
    match mode.as_str() {
        "hw-footprint" => print!("{}", footprint_report(text()).unwrap_or_else(|| "invalid".into())),
        "overlay-size" => {
            let config = serde_json::from_slice(&input).unwrap();
            print!("{}", emupilot_core::compress::overlay_bytes(std::path::Path::new("."), &config));
        }
        "overlay-notice" => {
            let tree: serde_json::Value = serde_json::from_slice(&input).unwrap();
            let snapshots = tree["snapshots"]["items"].as_array().is_some_and(|items| !items.is_empty());
            let mut threshold = 1 << 30;
            for size in [(1 << 30) - 1, 1 << 30, 1 << 30, 2 << 30] {
                if let Some(note) = emupilot_core::compress::growth_notice(size, &mut threshold, snapshots) {
                    print!("{note}");
                }
            }
        }
        "engine" => {
            use emupilot_core::host::{Accel, Host, Qemu};
            let config = serde_json::from_slice(&input).unwrap();
            let qemu = Qemu::locate(None).unwrap();
            print!("{}", match Host.resolve_config_accel(&config, &qemu) {
                Ok(Accel::Tcg) => "tcg",
                #[cfg(target_os = "macos")]
                Ok(Accel::Hvf) => "hvf",
                #[cfg(target_os = "linux")]
                Ok(Accel::Kvm) => "kvm",
                _ => "unavailable",
            });
        }
        "inspect-processor" | "inspect-pci" | "inspect-map" | "inspect-property" => print!("{}", inspector::report(&mode, text())),
        "import-review" | "import-machine" | "import-packed" => {
            let spec = emupilot_core::ovf::Import::read(std::path::Path::new(text())).unwrap();
            if mode != "import-review" {
                let qemu = emupilot_core::host::Qemu::locate(None).unwrap();
                print!("{}", spec.create(&qemu, &std::env::current_dir().unwrap(), mode == "import-packed", &|_| {}).unwrap().display());
            } else {
                let buses: Vec<_> = spec.disks.iter().map(|d| d.bus).collect();
                print!(
                    "{}",
                    serde_json::json!([
                        spec.name,
                        spec.guest.id,
                        spec.firmware,
                        spec.cpu.sockets,
                        spec.cpu.cores,
                        spec.memory_mib,
                        buses,
                        spec.networks,
                        spec.notes
                    ])
                );
            }
        }
        "offline-devices" => {
            use emupilot_core::{
                host::Host,
                vm::{Env, Vm},
            };
            use emupilot_machine::model::Media;
            let folder = std::env::current_dir().unwrap();
            let path = folder.join("saved.ftvm");
            let image = folder.join("café, test.iso");
            assert!(image.symlink_metadata().unwrap().is_file());
            let env = Env { host: Host, run_dir: folder, prefs: Default::default(), sink: Box::new(|_| {}) };
            let vm = Vm::open(env.into(), &path).unwrap();
            assert_eq!(vm.id.simple().to_string(), text());
            let file = image.display().to_string();
            vm.set_media("cd0", Media::Image(file.clone()), true).unwrap();
            let inserted = vm.status().config.drives.remove(0);
            assert!(matches!(inserted.media, Media::Image(path) if path == file) && inserted.connect_at_power_on);
            vm.set_media("cd0", Media::None, false).unwrap();
            vm.set_nic_connected("net0", true).unwrap();
        }
        "launch-fixture" => {
            use emupilot_core::{host::Host, vm::{Env, Vm}};
            let folder = std::env::current_dir().unwrap();
            let path = folder.join("saved.ftvm");
            let env = Env { host: Host, run_dir: folder.join("run"), prefs: Default::default(), sink: Box::new(|_| {}) };
            let vm = Vm::open(env.into(), &path).unwrap();
            assert_eq!(vm.id.simple().to_string(), text());
            match vm.power_on(false) {
                Ok(()) => {
                    vm.power_off().unwrap();
                    print!("launched");
                }
                Err(error) => print!("{error}"),
            }
        }
        "compact-disk" | "compress-disk" | "decompress-disk" | "store-changes" | "disk-usage" => {
            use emupilot_core::{
                host::Host,
                vm::{Env, Vm},
            };
            let folder = std::env::current_dir().unwrap();
            let path = folder.join("saved.ftvm");
            assert!(path.symlink_metadata().unwrap().is_file());
            let env = Env { host: Host, run_dir: folder, prefs: Default::default(), sink: Box::new(|_| {}) };
            if mode == "compact-disk" {
                env.prefs.lock().unwrap().qemu_dir = std::env::var_os("EMUPILOT_QEMU_BIN").map(Into::into);
            }
            let vm = Vm::open(env.into(), &path).unwrap();
            assert_eq!(vm.id.simple().to_string(), text());
            let result = match mode.as_str() {
                "disk-usage" => {
                    let config = vm.status().config;
                    let disk = &config.disks[0];
                    let info = vm.disk_info(&disk.file).unwrap();
                    print!("{}", serde_json::json!({
                        "size_gb": info.virtual_size >> 30,
                        "compressed": disk.compressed.is_some(),
                        "used_gb": (info.actual_size as f64 / f64::from(1 << 30) * 10.0).round() / 10.0,
                    }));
                    return;
                }
                "compact-disk" => vm.compact_disk_with_savings("disk0").map(|(before, after)| {
                    print!("{}", serde_json::json!({
                        "disk": "disk0",
                        "bytes_before": before,
                        "bytes_after": after,
                        "bytes_saved": before.saturating_sub(after),
                    }));
                }),
                "compress-disk" => vm.compress_disk("disk0"),
                "decompress-disk" => vm.decompress_disk("disk0"),
                _ => vm.store_changes(),
            };
            if let Err(error) = result {
                print!("{error}");
            }
        }
        "delete-fixture" => {
            use emupilot_core::{
                host::Host,
                vm::{Env, Vm},
            };
            let expected = text();
            let folder = std::env::current_dir().unwrap();
            let path = folder.join("disposable/saved.ftvm");
            assert!(folder.join("disposable").symlink_metadata().unwrap().is_dir());
            assert!(path.symlink_metadata().unwrap().is_file());
            assert_eq!(std::fs::read_to_string(folder.join(".deletion-fixture")).unwrap(), expected);
            let env = Env { host: Host, run_dir: folder, prefs: Default::default(), sink: Box::new(|_| {}) };
            let vm = Vm::open(env.into(), &path).unwrap();
            let config = vm.status().config;
            assert_eq!(config.id.simple().to_string(), expected);
            if let Err(error) = vm.delete_from_disk() {
                print!("{error}");
            }
        }
        "clone" => {
            use emupilot_core::{
                host::Host,
                vm::{Env, Vm},
            };
            let fields: Vec<_> = text().split('\0').collect();
            let (expected, name, kind, snapshot) = match fields.as_slice() {
                [id, name, kind] => (id, name, kind, None),
                [id, name, kind, from] => (id, name, kind, Some(from.parse().unwrap())),
                _ => panic!("Invalid clone request"),
            };
            let folder = std::env::current_dir().unwrap();
            let path = folder.join("saved.ftvm");
            let env = Env { host: Host, run_dir: folder, prefs: Default::default(), sink: Box::new(|_| {}) };
            let vm = Vm::open(env.into(), &path).unwrap();
            let config = vm.status().config;
            assert_eq!(config.id.simple().to_string(), *expected);
            match vm.clone_to(snapshot, *kind == "linked", name, path.parent().unwrap()) {
                Ok(_) => print!("ok"),
                Err(error) => print!("{error}"),
            }
        }
        "export" => {
            use emupilot_core::{
                host::Host,
                vm::{Env, Vm},
            };
            let fields: Vec<_> = text().split('\0').collect();
            let [expected, disk, destination] = fields.as_slice() else { panic!("Invalid export request") };
            let folder = std::env::current_dir().unwrap();
            let path = folder.join("saved.ftvm");
            let env = Env { host: Host, run_dir: folder, prefs: Default::default(), sink: Box::new(|_| {}) };
            let vm = Vm::open(env.into(), &path).unwrap();
            let config = vm.status().config;
            assert_eq!(config.id.simple().to_string(), *expected);
            let target = std::path::Path::new(destination);
            if disk.is_empty() {
                let directory = target.join(&config.name);
                std::fs::create_dir(&directory).unwrap();
                vm.export_ovf(&directory).unwrap();
            } else {
                assert!(!target.exists());
                vm.export_disk(disk, target).unwrap();
            }
        }
        "ovf" => {
            let config = serde_json::from_slice(&input).unwrap();
            print!("{}", emupilot_core::ovf::write(&config, &[("a&<b>\".vmdk".into(), 123456, 1 << 36)]));
        }
        "snapshot" => {
            if let Err(problem) = snapshot(text()) {
                print!("{problem}");
            }
        }
        "snapshot-config" => {
            let config = emupilot_machine::model::VmConfig::load(std::path::Path::new("saved.ftvm")).unwrap();
            print!("{}", serde_json::to_string(&config).unwrap());
        }
        "desktop-script" => {
            let source = include_str!("../crates/core/src/transfer.rs");
            let (_, start) = source.split_once("const FIND_DESKTOP: &str = r#\"").unwrap();
            print!("{}", start.split_once("\"#;").unwrap().0);
        }
        "file-routes" => {
            use emupilot_machine::catalog::{Family, GUESTS};
            for guest in GUESTS {
                println!("{}|{}", guest.id, guest.family != Family::Windows);
            }
        }
        "file-names" => {
            use emupilot_core::{remote::join_guest, transfer::free_name};
            let mut fields = text().split('\0');
            let folder = fields.next().unwrap();
            let name = fields.next().unwrap();
            let taken: Vec<_> = fields.map(str::to_owned).collect();
            print!(
                "{}|{}|{}",
                emupilot_tools_proto::is_plain_name(name),
                join_guest(folder, name),
                free_name(name, &taken)
            );
        }
        "file-wire" => {
            use emupilot_tools_proto::{GuestMessage, HostMessage};
            for line in text().lines() {
                if let Some(header) = line.strip_prefix('>') {
                    let msg: HostMessage = serde_json::from_str(header).unwrap();
                    println!("{}", serde_json::to_string(&msg).unwrap());
                } else {
                    let msg: GuestMessage = serde_json::from_str(&line[1..]).unwrap();
                    println!("{}", serde_json::to_string(&msg).unwrap());
                }
            }
        }
        #[cfg(unix)]
        "agent-inventory" => inventory_reference(text()),
        #[cfg(unix)]
        "agent-addresses" => {
            let agent = emupilot_machine::guest::Agent(std::path::Path::new("guest.sock"));
            print!("{}", serde_json::to_string(&agent.addresses().unwrap()).unwrap());
        }
        "guest-addresses" => {
            let frame: serde_json::Value = serde_json::from_str(text()).unwrap();
            let ips = serde_json::from_value(frame["ips"].clone()).unwrap();
            let addresses = emupilot_machine::guest::rank_addresses(ips);
            print!("{}", serde_json::to_string(&addresses).unwrap());
        }
        "agent-policy" => {
            use emupilot_machine::agents::{Agents, Permission, Right, real_path};
            let mut a = Agents::default();
            let id = "abcdef01-2345-6789-abcd-ef0123456789".parse().unwrap();
            let other = "abcdef01-2345-6789-abcd-ef0123456780".parse().unwrap();
            for step in 0..7 {
                match step {
                    1 => a.remember(&Right::Hardware(id), Permission::Allow),
                    2 => a.remember(&Right::Operate(id), Permission::Deny),
                    3 => a.adopt(id),
                    4 => a.remember(&Right::Create, Permission::Deny),
                    5 => a.remember(&Right::Delete(other), Permission::Allow),
                    6 => a.enabled = false,
                    _ => {}
                }
                for vm in [id, other] {
                    for action in [Right::Operate(vm), Right::Hardware(vm), Right::Delete(vm), Right::Create] {
                        print!("{}", a.decide(&action).label());
                    }
                }
            }
            a.enabled = true;
            let root = real_path(text().lines().next().unwrap()).unwrap();
            for write in [false, true] {
                a.remember(&Right::Files { path: root.clone(), write }, Permission::Allow);
                print!("{}", a.folders.len());
                for file in text().lines() {
                    for write in [false, true] {
                        let p = real_path(file).map_or(Permission::Deny, |path| a.decide(&Right::Files { path, write }));
                        print!("{}", p.label());
                    }
                }
            }
        }
        "seamless-session" => {
            use emupilot_tools_proto::{GuestMessage, HostMessage, PROTOCOL, Rect, WindowAction, read_frame, write_frame};
            let mut wire = std::os::unix::net::UnixStream::connect("guest.sock").unwrap();
            write_frame(&mut wire, &HostMessage::Hello { protocol: PROTOCOL, version: "test".into() }, &[]).unwrap();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
            write_frame(
                &mut wire,
                &HostMessage::SetTime { secs: now.as_secs() as i64, nanos: now.subsec_nanos() },
                &[],
            )
            .unwrap();
            while !matches!(read_frame::<GuestMessage>(&mut wire).unwrap().0, GuestMessage::Hello { unity: true, .. }) {}
            let work_area = Rect { x: 0, y: 0, w: 1280, h: 720 };
            write_frame(&mut wire, &HostMessage::Unity { enabled: true, work_area, scale: 200 }, &[]).unwrap();
            write_frame(&mut wire, &HostMessage::ListApps, &[]).unwrap();
            let GuestMessage::Windows { active, windows, .. } = read_frame(&mut wire).unwrap().0 else {
                panic!("expected guest windows")
            };
            let GuestMessage::Apps { apps } = read_frame(&mut wire).unwrap().0 else {
                panic!("expected guest applications")
            };
            let window = &windows[0];
            let app = &apps[0];
            println!("{active} {} {} {} {}", window.title, window.rect.x, app.name, app.folder);
            if window.minimized {
                write_frame(&mut wire, &HostMessage::WindowAction { id: window.id, action: WindowAction::Restore }, &[])
                    .unwrap();
            }
            for action in [WindowAction::Activate, WindowAction::Close] {
                write_frame(&mut wire, &HostMessage::WindowAction { id: window.id, action }, &[]).unwrap();
            }
            write_frame(&mut wire, &HostMessage::Launch { path: app.path.clone() }, &[]).unwrap();
            let off = HostMessage::Unity { enabled: false, work_area: Rect::default(), scale: 100 };
            write_frame(&mut wire, &off, &[]).unwrap();
        }
        "tools-session" => {
            use emupilot_tools_proto::{ClipboardKind, GuestMessage, HostMessage, PROTOCOL, read_frame, write_frame};
            let mut wire = std::os::unix::net::UnixStream::connect("guest.sock").unwrap();
            write_frame(&mut wire, &HostMessage::Hello { protocol: PROTOCOL, version: "test".into() }, &[]).unwrap();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
            write_frame(
                &mut wire,
                &HostMessage::SetTime { secs: now.as_secs() as i64, nanos: now.subsec_nanos() },
                &[],
            )
            .unwrap();
            while !matches!(read_frame::<GuestMessage>(&mut wire).unwrap().0, GuestMessage::Hello { .. }) {}
            let (GuestMessage::Clipboard { kind: ClipboardKind::Text }, payload) =
                read_frame::<GuestMessage>(&mut wire).unwrap()
            else {
                panic!("expected guest clipboard text")
            };
            print!("{}", String::from_utf8_lossy(&payload));
            write_frame(&mut wire, &HostMessage::SetResolution { width: 1280, height: 720 }, &[]).unwrap();
            write_frame(
                &mut wire,
                &HostMessage::Clipboard { kind: ClipboardKind::Text },
                "Étage 🩸\n第二行".as_bytes(),
            )
            .unwrap();
            write_frame(&mut wire, &HostMessage::Clipboard { kind: ClipboardKind::Image }, &input).unwrap();
            write_frame(&mut wire, &HostMessage::Shutdown { reboot: true }, &[]).unwrap();
        }
        "agent" | "tools" => {
            use emupilot_machine::guest::Agent;
            use emupilot_tools_proto::{HostMessage, write_frame};
            let reboot = text() == "reboot";
            let result = if mode == "agent" {
                let args = serde_json::json!({"mode": if reboot { "reboot" } else { "powerdown" }});
                Agent(std::path::Path::new("guest.sock")).send("guest-shutdown", args).is_ok()
            } else {
                let mut wire = std::os::unix::net::UnixStream::connect("guest.sock").unwrap();
                write_frame(&mut wire, &HostMessage::Shutdown { reboot }, &[]).is_ok()
            };
            print!("{}", if result { "sent" } else { "unavailable" });
        }
        "attach" | "import" | "import-grow" | "preallocate" => {
            use emupilot_core::library::{NewDisk, NewVm};
            use emupilot_machine::{catalog::GUESTS, host::Qemu};
            let folder = std::env::current_dir().unwrap();
            let qemu = Qemu::locate(None).unwrap();
            let mut new = NewVm::recommended(&GUESTS[1], "Storage test", folder, 4);
            new.disk = match mode.as_str() {
                "attach" => NewDisk::Existing(text().into()),
                "preallocate" => NewDisk::Create { gib: 1, preallocate: true },
                _ => NewDisk::Copy { from: text().into(), min_gib: u64::from(mode == "import-grow") },
            };
            if let Err(error) = new.create(&qemu) {
                let message = error.to_string();
                if message.contains("Unsupported preallocation mode: falloc") {
                    println!("unsupported-preallocation");
                } else if message.contains("only holds the differences") {
                    println!("dependent");
                } else if message.contains("could not be found") {
                    println!("missing");
                } else if message.contains("already exists") {
                    println!("occupied");
                } else {
                    panic!("{error:#}");
                }
            }
        }
        "draft" | "packed" => {
            use emupilot_core::library::{NewDisk, NewVm};
            use emupilot_machine::{
                catalog::GUESTS,
                host::Qemu,
                model::{DiskBus, Firmware, Media, Network, NicModel},
            };
            let folder = std::env::current_dir().unwrap().join("Custom VM");
            assert!(!folder.exists());
            let mut spec = NewVm::recommended(&GUESTS[1], "Custom VM", folder, 4);
            spec.cpu.cores = 3;
            spec.memory_mib = 3072;
            spec.firmware = Firmware::UefiSecure;
            spec.disk_bus = DiskBus::Scsi;
            spec.disk = NewDisk::Create { gib: 2, preallocate: false };
            spec.compressed = mode == "packed";
            spec.network = (!spec.compressed).then(|| Network::LanSegment("Lab \"A\"".into()));
            spec.nic_model = NicModel::UsbNet;
            spec.media = Media::Image("/Volumes/Guest 雪.iso".into());
            spec.create(&Qemu::locate(None).unwrap()).unwrap();
        }
        "packed-info" => {
            use emupilot_machine::packed::Image;
            match Image::open(std::path::Path::new("Custom VM.brimg")) {
                Ok(image) => print!("{} {} {}", image.id().simple(), image.size(), image.live_bytes()),
                Err(_) => print!("invalid"),
            }
        }
        "packed-block" => {
            use emupilot_machine::packed::{BLOCK, Image};
            let mut data = vec![0; BLOCK];
            let disk = Image::open(std::path::Path::new("Custom VM.brimg"));
            if disk.is_ok_and(|image| image.read_block(0, &mut data).is_ok()) {
                for byte in data {
                    print!("{byte:02x}");
                }
            } else {
                print!("invalid");
            }
        }
        "read-packed" => {
            use emupilot_machine::packed::{Image, server};
            let folder = std::env::current_dir().unwrap();
            let image = Image::open(&folder.join("Custom VM.brimg")).unwrap();
            assert_eq!(image.size(), 2 << 30);
            assert!(image.is_zero(0));
            server::ensure(&folder).unwrap();
            let output = std::process::Command::new("qemu-io")
                .args([
                    "-r",
                    "-f",
                    "qcow2",
                    "-c",
                    "read -P 0 0 4096",
                    "-c",
                    "read -P 0 2147479552 4096",
                    "Custom VM.qcow2",
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        "create" | "create-disks" => {
            use emupilot_core::library::{NewDisk, NewVm};
            use emupilot_machine::{catalog::GUESTS, host::Qemu};
            let folder = std::env::current_dir().unwrap();
            assert!(folder.read_dir().unwrap().next().is_none());
            let qemu = if mode == "create-disks" {
                Qemu::locate(None).unwrap()
            } else {
                Qemu { dir: folder.clone(), version: (11, 2, 0) }
            };
            for (index, guest) in GUESTS.iter().enumerate() {
                let mut new = NewVm::recommended(guest, guest.name, folder.clone(), (index % 5) as u32);
                if mode == "create-disks" {
                    new.setup_volume = Some(vec![0, 255, index as u8, 13, 10]);
                } else {
                    new.disk = NewDisk::None;
                }
                new.create(&qemu).unwrap();
            }
        }
        "library" => {
            let mut paths = Vec::new();
            emupilot_core::library::find_configurations(
                std::path::Path::new("machines"),
                input.len() as u32,
                &mut paths,
            );
            paths.sort_by(|a, b| a.as_os_str().as_encoded_bytes().cmp(b.as_os_str().as_encoded_bytes()));
            for path in paths {
                for byte in path.as_os_str().as_encoded_bytes() {
                    print!("{byte:02x}");
                }
                println!();
            }
        }
        "subnet" => {
            let (base, first) = text().split_once('\0').unwrap();
            match emupilot_machine::prefs::Subnet::parse(base, first) {
                Ok(net) => print!("net={},dhcpstart={}", net.cidr(), net.dhcp_start()),
                Err(error) => print!("{error}"),
            }
        }
        "plan" | "problems" | "subnet-plan" | "hvf-plan" | "kvm-plan" | "whpx-plan" => {
            use emupilot_machine::model::VmConfig;
            let path = std::path::Path::new("fixture.ftvm");
            std::fs::File::create_new(path).unwrap().write_all(&input).unwrap();
            let loaded = VmConfig::load(path);
            std::fs::remove_file(path).unwrap();
            if mode != "problems" {
                use emupilot_machine::{
                    host::{Accel, Qemu},
                    plan::{self, PlanInput, Sockets},
                    prefs::Networks,
                };
                let config = loaded.unwrap();
                let run_dir = std::path::Path::new("/run");
                let qemu = Qemu { dir: "/fixture/bin".into(), version: (0, 0, 0) };
                let sockets = Sockets::new(run_dir, config.id);
                let mut networks = Networks::default();
                if mode == "subnet-plan" {
                    use emupilot_machine::prefs::Subnet;
                    networks.nat = Subnet::parse("172.31.3.0", "239").unwrap();
                    networks.host_only = Subnet::parse("10.0.1.0", "4").unwrap();
                }
                let (accel, audio) = match mode.as_str() {
                    #[cfg(target_os = "macos")]
                    "hvf-plan" => (Accel::Hvf, "coreaudio"),
                    #[cfg(target_os = "linux")]
                    "kvm-plan" => (Accel::Kvm, "pa"),
                    "whpx-plan" => (Accel::Whpx, "dsound"),
                    "plan" | "subnet-plan" => (Accel::Tcg, "none"),
                    _ => panic!("Unavailable host accelerator"),
                };
                let args = plan::command_line(&PlanInput {
                    config: &config,
                    qemu: &qemu,
                    accel,
                    sockets: &sockets,
                    run_dir,
                    networks: &networks,
                    audio,
                    nvram: Some("machine.nvram"),
                    seed: config.setup_volume.as_deref(),
                    restore: false,
                    enter_firmware: false,
                });
                for arg in args {
                    print!("{arg}\0");
                }
                return;
            }
            match loaded {
                Ok(config) => {
                    for problem in config.problems() {
                        println!("{problem}");
                    }
                }
                Err(error) if error.to_string().contains("created by a newer version") => println!("{error}"),
                Err(_) => print!("invalid"),
            }
        }
        "model" => {
            use emupilot_machine::model::{ascii_only, is_own_file, is_valid_mac, validate_name};
            let name = text();
            let problem = validate_name(name).err().map(|e| e.to_string()).unwrap_or_default();
            print!("{problem}\n{}\n{}\n{}", is_valid_mac(name), is_own_file(name), ascii_only(name));
        }
        "disk" => disk_cycle(),
        "vm-arm64" | "vm-x64" => lifecycle(mode == "vm-arm64"),
        "cloud-cache" | "cloud-install" | "cloud-packed" => {
            use emupilot_core::{
                cloud, download,
                library::{NewDisk, NewVm},
                setup::{self, Account, Answers},
            };
            use emupilot_machine::host::Qemu;
            let root = std::env::current_dir().unwrap();
            let Some(image) = cloud::of(text()) else {
                print!("failed");
                return;
            };
            let Ok(from) = image.get(&root.join(".images"), &download::download, &|_| true) else {
                print!("failed");
                return;
            };
            if mode == "cloud-cache" {
                print!("{}", from.file_name().unwrap().to_string_lossy());
                return;
            }
            let mut spec = NewVm::recommended(image.system(), "Cloud test", root.join("Cloud test"), 4);
            spec.disk = NewDisk::Copy { from, min_gib: 2 };
            spec.compressed = mode == "cloud-packed";
            let account = Account { user: "fixture".into(), password: "fixture \"雪\"".into(), ..Default::default() };
            let answers = Answers { account, locale: "en-US".into(), ..Default::default() };
            setup::build(spec, &Qemu::locate(None).unwrap(), Some(&answers), None).unwrap();
        }
        "cloud" => {
            for image in emupilot_core::cloud::READY {
                println!("{}|{}|{}", image.guest, image.name, image.megabytes);
            }
        }
        "catalog" | "media" | "hardware" => catalog_query(&mode, text()),
        "iso" => {
            use emupilot_machine::iso::Iso;
            let listing = Iso::open(std::path::Path::new("media.iso")).and_then(|mut image| {
                let mut result = format!("{}\n", image.label);
                for (name, content) in image.files_in(text())? {
                    writeln!(result, "{name}|{}", base64::encode(&content)).unwrap();
                }
                Ok(result)
            });
            print!("{}", listing.as_deref().unwrap_or("invalid"));
        }
        "settings" => {
            use emupilot_machine::{
                host::Qemu,
                model::{Arch, Firmware, fixtures},
                settings::{Template, template},
            };
            let mut config = fixtures::sample();
            if !text().contains("arm") {
                config.arch = Arch::X86_64;
            }
            if text().contains("bios") {
                config.firmware = Firmware::Bios;
            }
            let qemu = Qemu { dir: std::env::current_dir().unwrap(), version: (11, 2, 0) };
            match template(&config, &qemu) {
                None => (),
                Some(Template::File(path)) => print!("{}", path.file_name().unwrap().to_str().unwrap()),
                Some(Template::Blank(bytes)) => std::io::stdout().write_all(&bytes).unwrap(),
            }
        }
        "encode" => std::io::stdout().write_all(base64::encode(&input).as_bytes()).unwrap(),
        "decode" => match base64::decode(text()) {
            Some(bytes) => std::io::stdout().write_all(&bytes).unwrap(),
            None => eprintln!("invalid base64"),
        },
        "keys" => {
            let mut result = String::new();
            for line in text().split('\n') {
                let name = keys::find(line).map(key).unwrap_or_default();
                let chord = keys::chord(line).ok().map(|items| items.into_iter().map(key));
                writeln!(result, "{name}|{}", codes(chord)).unwrap();
            }
            print!("{result}");
        }
        "type" => {
            let items = keys::us_layout(text())
                .ok()
                .map(|items| items.into_iter().map(|k| u16::from(k.scancode) + 256 * u16::from(k.shift)));
            print!("{}", codes(items));
        }
        _ => panic!("unknown mode"),
    }
}

use emupilot_machine::{
    catalog,
    model::{Arch, fixtures},
    plan,
};
fn catalog_query(mode: &str, text: &str) {
    if mode == "catalog" {
        for g in catalog::GUESTS {
            println!(
                "{}|{}|{:?}|{:?}|{}|{}|{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{}|{:?}",
                g.id,
                g.name,
                g.family,
                g.arch,
                g.memory_mib,
                g.min_memory_mib,
                g.disk_gib,
                g.cores,
                g.firmware,
                g.disk_bus,
                g.nic,
                g.adapter,
                g.usb,
                g.old_pc,
                g.processor.unwrap_or(""),
                g.easy_install
            );
        }
        return;
    }
    for label in text.split('\n') {
        if mode == "media" {
            println!(
                "{}|{}",
                catalog::detect(label).map_or("", |g| g.id),
                catalog::suggest(label).map_or("", |g| g.id)
            );
        } else {
            for arch in [Arch::X86_64, Arch::Aarch64] {
                let mut c = fixtures::sample();
                c.guest = label.to_owned();
                c.arch = arch;
                c.display.adapter = emupilot_machine::model::Adapter::Auto;
                println!(
                    "{}|{}|{}|{:?}",
                    catalog::guest(label, arch).id,
                    plan::input_port(&c),
                    plan::drive_port(&c),
                    plan::effective_adapter(&c)
                );
            }
        }
    }
}

fn lifecycle(arm: bool) {
    use emupilot_machine::qmp::Qmp;
    use std::{
        path::Path,
        process::{Child, Command, Stdio},
        time::Duration,
    };

    struct Machine(Child);
    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let (binary, machine, cpu) = if arm {
        ("qemu-system-aarch64", "virt,gic-version=3", "cortex-a72")
    } else {
        ("qemu-system-x86_64", "q35,vmport=off", "qemu64")
    };
    let socket = Path::new("benchmark.qmp");
    assert!(!socket.exists());
    let mut child = Machine(
        Command::new(binary)
            .args([
                "-nodefaults",
                "-no-user-config",
                "-M",
                machine,
                "-cpu",
                cpu,
                "-accel",
                "tcg",
                "-m",
                "128",
                "-display",
                "none",
                "-S",
                "-qmp",
                "unix:benchmark.qmp,server=on,wait=off",
            ])
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let qmp = Qmp::connect_retry(socket, Duration::from_secs(10), || true, |_| {}).unwrap();
    for command in
        ["query-status", "cont", "query-status", "stop", "query-status", "system_reset", "query-status", "quit"]
    {
        let value = qmp.execute(command, Default::default()).unwrap();
        if command == "query-status" {
            println!("{}", value["status"].as_str().unwrap());
        }
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn disk_cycle() {
    use emupilot_machine::{host::Qemu, image::Images};
    let folder = std::env::current_dir().unwrap();
    assert!(folder.read_dir().unwrap().next().is_none());
    let qemu = Qemu::locate(None).unwrap();
    let images = Images { qemu: &qemu, folder: &folder };
    let describe = |path| {
        let info = images.info(path).unwrap();
        println!("{}|{}|{}", info.format, info.virtual_size, info.backing_filename.unwrap_or_default());
    };
    let write_pattern = |path: &str, operation: &str| {
        let output =
            std::process::Command::new("qemu-io").args(["-f", "qcow2", "-c", operation, path]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    images.create("base.qcow2", 4 << 20, false).unwrap();
    describe("base.qcow2");
    write_pattern("base.qcow2", "write -P 0x57 0 4096");
    images.resize("base.qcow2", 8 << 20).unwrap();
    describe("base.qcow2");
    images.create_overlay("layer.qcow2", "base.qcow2").unwrap();
    describe("layer.qcow2");
    write_pattern("layer.qcow2", "write -P 0xa3 65536 4096");
    images.convert("layer.qcow2", "flat.qcow2", "qcow2", "", &|_| {}).unwrap();
    describe("flat.qcow2");
    images.rebase("layer.qcow2", None, &|_| {}).unwrap();
    describe("layer.qcow2");
}
