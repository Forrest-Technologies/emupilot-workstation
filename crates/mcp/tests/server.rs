//! The server as agents use it, over a pair of pipes, and with a real QEMU where it is installed.

#[path = "../../core/tests/lab/mod.rs"]
mod lab;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use emupilot_core::agents::Right;
use emupilot_core::base64;
use emupilot_core::model::AccelChoice;
use emupilot_core::setup::Software;
use emupilot_core::vm::{Env, Power, Vm};
use emupilot_mcp::{Caller, Host, Server, transport};
use lab::Lab;
use serde_json::{Value, json};

/// Stands in for the application.
struct Site {
    env: Arc<Env>,
    vms: Mutex<Vec<Arc<Vm>>>,
    /// What the user has not allowed, by the first word of the right.
    denied: Mutex<HashSet<&'static str>>,
    asked: Mutex<Vec<String>>,
    noticed: Mutex<Vec<String>>,
    /// What there is on the internet. Without anything, it is the real one.
    web: Mutex<HashMap<String, Vec<u8>>>,
}

impl Site {
    fn new(env: Arc<Env>) -> Arc<Self> {
        Arc::new(Self {
            env,
            vms: Mutex::default(),
            denied: Mutex::default(),
            asked: Mutex::default(),
            noticed: Mutex::default(),
            web: Mutex::default(),
        })
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.vms.lock().unwrap().iter().for_each(|vm| drop(vm.power_off()));
    }
}

impl Host for Site {
    fn env(&self) -> Arc<Env> {
        self.env.clone()
    }

    fn vms(&self) -> Vec<Arc<Vm>> {
        self.vms.lock().unwrap().clone()
    }

    fn add(&self, _: &Caller, file: &Path) -> Result<Arc<Vm>> {
        let vm = Vm::open(self.env.clone(), file)?;
        self.vms.lock().unwrap().push(vm.clone());
        Ok(vm)
    }

    fn delete(&self, vm: &Arc<Vm>) -> Result<()> {
        self.vms.lock().unwrap().retain(|v| v.id != vm.id);
        vm.delete_from_disk()
    }

    fn download(&self, link: &str, target: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<()> {
        let web = self.web.lock().unwrap();
        if web.is_empty() {
            return emupilot_core::download::resume(link, target, goes_on);
        }
        let bytes = web.get(link).context("404")?;
        assert!(goes_on(bytes.len() as u64));
        Ok(std::fs::write(target, bytes)?)
    }

    fn software(&self) -> Result<Software> {
        bail!("There are no drivers.")
    }

    fn region(&self) -> (String, String) {
        ("en-US".into(), "UTC".into())
    }

    fn allow(&self, _: &Caller, right: &Right) -> Result<()> {
        let text = format!("{right:?}");
        let refused = self.denied.lock().unwrap().iter().any(|d| text.starts_with(d));
        self.asked.lock().unwrap().push(text);
        if refused { bail!("The user does not allow that.") } else { Ok(()) }
    }

    fn notice(&self, caller: &Caller, _: &Arc<Vm>, what: &str, acts: bool) -> Result<()> {
        self.noticed.lock().unwrap().push(format!("{}: {what} {acts}", caller.name));
        Ok(())
    }
}

struct Agent {
    output: PipeWriter,
    input: BufReader<PipeReader>,
    last: u64,
    progress: Vec<Value>,
}

impl Agent {
    fn connect(server: &Arc<Server>) -> Self {
        let (theirs, output) = std::io::pipe().unwrap();
        let (input, answers) = std::io::pipe().unwrap();
        transport::spawn(server, theirs, answers, || {});
        Self { output, input: BufReader::new(input), last: 0, progress: Vec::new() }
    }

    fn write(&mut self, line: &str) {
        self.output.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        assert!(self.input.read_line(&mut line).unwrap() > 0, "the server has hung up");
        serde_json::from_str(&line).unwrap()
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        self.last += 1;
        let message = json!({ "jsonrpc": "2.0", "id": self.last, "method": method, "params": params });
        self.write(&message.to_string());
        self.last
    }

    fn answer(&mut self, id: u64) -> Value {
        loop {
            let message = self.read();
            if message["id"] == id {
                return message;
            }
            assert_eq!(message["method"], "notifications/progress", "{message}");
            self.progress.push(message);
        }
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params);
        self.answer(id)
    }

    fn try_tool(&mut self, name: &str, arguments: Value) -> Outcome {
        let params = json!({ "name": name, "arguments": arguments, "_meta": { "progressToken": "t" } });
        let answer = self.ask("tools/call", params);
        let result = &answer["result"];
        assert!(result.is_object(), "{name}: {answer}");
        let parts = |kind: &str, key: &str| -> Vec<String> {
            let all = result["content"].as_array().unwrap().iter().filter(|c| c["type"] == kind);
            all.map(|c| c[key].as_str().unwrap().to_owned()).collect()
        };
        Outcome {
            text: parts("text", "text").join("\n"),
            pictures: parts("image", "data").iter().map(|p| base64::decode(p).unwrap()).collect(),
            failed: result["isError"] == true,
        }
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Outcome {
        let outcome = self.try_tool(name, arguments.clone());
        assert!(!outcome.failed, "{name} {arguments}: {}", outcome.text);
        outcome
    }

    fn data(&mut self, name: &str, arguments: Value) -> Value {
        serde_json::from_str(&self.tool(name, arguments).text).unwrap()
    }

    fn refusal(&mut self, name: &str, arguments: Value) -> String {
        let outcome = self.try_tool(name, arguments.clone());
        assert!(outcome.failed, "{name} {arguments}: {}", outcome.text);
        outcome.text
    }
}

struct Outcome {
    text: String,
    pictures: Vec<Vec<u8>>,
    failed: bool,
}

fn size_of(png: &[u8]) -> (u32, u32) {
    let number = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    (number(16), number(20))
}

#[test]
fn both_versions_of_the_protocol_are_spoken() {
    let Some(lab) = Lab::new("mcp-protocol") else { return };
    let site = Site::new(lab.env.clone());
    let server = Server::new(site.clone());
    let mut agent = Agent::connect(&server);

    // With a handshake, as older programs do.
    let client = json!({ "name": "test", "title": "Test Agent", "version": "1" });
    let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client });
    let answer = agent.ask("initialize", hello);
    assert_eq!(answer["result"]["protocolVersion"], "2025-06-18");
    assert!(answer["result"]["capabilities"]["tools"].is_object() && answer["result"]["instructions"].is_string());
    agent.write(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    assert_eq!(agent.ask("ping", json!({}))["id"], 2);
    let tools = agent.ask("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for name in ["list_vms", "create_vm", "computer", "read_screen", "run_command", "memory", "firmware"] {
        assert!(names.contains(&name), "{names:?}");
    }
    let whole = serde_json::to_string(tools).unwrap().len();
    println!("{} tools in {whole} bytes", tools.len());
    assert!(whole < 48_000, "the tools take too much space: {whole}");

    // Without one, as newer programs do.
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "newer" },
    });
    let answer = agent.ask("server/discover", json!({ "_meta": meta }));
    assert_eq!(answer["result"]["resultType"], "complete");
    assert_eq!(answer["result"]["supportedVersions"][0], "2026-07-28");
    let unknown = json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "1999-01-01" } });
    assert_eq!(agent.ask("tools/list", unknown)["error"]["code"], -32022);
    let incomplete = json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28" } });
    assert_eq!(agent.ask("tools/list", incomplete)["error"]["code"], -32602);

    // Mistakes.
    agent.write("nonsense");
    assert_eq!(agent.read()["error"]["code"], -32700);
    agent.write("[]");
    assert_eq!(agent.read()["error"]["code"], -32600);
    assert_eq!(agent.ask("tools/none", json!({}))["error"]["code"], -32601);
    assert_eq!(agent.ask("tools/call", json!({ "name": "none" }))["error"]["code"], -32602);
    assert_eq!(agent.ask("resources/read", json!({ "uri": "vm://none" }))["error"]["code"], -32602);
    let refusal = agent.refusal("list_vms", json!({ "all": true }));
    assert!(refusal.contains("unknown field"), "{refusal}");
    let refusal = agent.refusal("get_vm", json!({}));
    assert!(refusal.contains("create_vm"), "{refusal}");

    // Tools that nobody may use are not offered.
    lab.env.prefs.lock().unwrap().agents.hardware = emupilot_core::agents::Permission::Deny;
    let tools = agent.ask("tools/list", json!({}));
    let has = |name: &str| tools["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == name);
    assert!(has("computer") && !has("memory"));
}

#[test]
fn a_machine_from_beginning_to_end() {
    let Some(lab) = Lab::new("mcp-machine") else { return };
    lab.env.prefs.lock().unwrap().vm_folder = Some(lab.dir.clone());
    let site = Site::new(lab.env.clone());
    let server = Server::new(site.clone());
    let mut agent = Agent::connect(&server);
    agent.ask("initialize", json!({ "clientInfo": { "name": "Tester" } }));

    site.denied.lock().unwrap().insert("Create");
    let new = json!({ "name": "One", "guest": "linux-arm64", "disk_gb": 1, "memory_mb": 512, "cpus": 2 });
    assert!(agent.refusal("create_vm", new.clone()).contains("does not allow"));
    site.denied.lock().unwrap().clear();
    let made = agent.data("create_vm", new.clone());
    assert_eq!((&made["name"], &made["power"]), (&json!("One"), &json!("Powered on")));
    assert!(agent.refusal("create_vm", new).contains("already"));
    assert_eq!(agent.data("list_vms", json!({}))["virtual_machines"].as_array().unwrap().len(), 1);

    // The firmware needs a moment until there is a picture.
    let changed = agent.tool("wait_for", json!({ "event": "screen_change", "timeout_seconds": 60 }));
    assert!(changed.text.contains("happened"), "{}", changed.text);
    let still = json!({ "event": "screen_still", "timeout_seconds": 60, "screenshot": true });
    let shot = agent.tool("wait_for", still);
    let (width, height) = size_of(&shot.pictures[0]);
    assert!(width >= 640 && shot.text.contains(&format!("{width} x {height}")), "{}", shot.text);

    // Several actions at once, one of them impossible.
    let actions = json!([
        { "action": "key", "text": "down down" },
        { "action": "wait", "duration": 0.1 },
        { "action": "zoom", "region": [0, 0, 100, 50] },
        { "action": "left_click", "coordinate": [9999, 5] },
        { "action": "type", "text": "never" }
    ]);
    let outcome = agent.try_tool("computer", json!({ "actions": actions }));
    assert!(outcome.failed && outcome.text.contains("Action 4 of 5 (left_click)"), "{}", outcome.text);
    assert!(outcome.text.contains("Do not repeat completed actions"));
    assert_eq!(size_of(&outcome.pictures[0]), (400, 200));
    assert_eq!(outcome.pictures.len(), 2);
    let noticed = site.noticed.lock().unwrap().clone();
    assert!(noticed.contains(&"Tester: Pressing down down true".to_owned()), "{noticed:?}");
    assert!(!noticed.iter().any(|n| n.contains("Typing")), "{noticed:?}");
    let nothing = agent.tool("computer", json!({ "action": "key", "text": "up", "screenshot": false }));
    assert!(nothing.pictures.is_empty());

    // Nobody is in there to answer these.
    assert!(agent.refusal("read_screen", json!({})).contains("computer"));
    assert!(agent.refusal("run_command", json!({ "command": "ls" })).contains("guest agent"));

    let details = agent.data("get_vm", json!({ "log_lines": 0 }));
    assert_eq!((&details["memory_mb"], &details["processors"]), (&json!(512), &json!(2)));
    let forwarded = agent.tool("forward_port", json!({ "guest_port": 22 }));
    assert!(forwarded.text.starts_with("127.0.0.1:"), "{}", forwarded.text);
    agent.tool("change_vm", json!({ "description": "Made by a test", "connected": false }));
    assert!(agent.refusal("change_vm", json!({ "memory_mb": 1024 })).contains("powered off"));

    agent.tool("snapshots", json!({ "action": "take", "name": "First" }));
    let list = agent.data("snapshots", json!({ "action": "list" }));
    assert_eq!(list["snapshots"][0]["name"], "First");
    let copy = agent.data("clone_vm", json!({ "name": "Two", "snapshot": "first" }));
    assert_eq!(copy["power"], "Powered off");
    let reverted = agent.data("snapshots", json!({ "vm": "One", "action": "revert", "snapshot": "First" }));
    if list["snapshots"][0]["with_memory"] == true {
        assert_eq!(reverted["power"], "Powered on");
        agent.tool("set_power", json!({ "vm": "One", "action": "power_off" }));
    } else {
        assert_eq!(reverted["power"], "Powered off");
    }
    assert_eq!(agent.data("get_vm", json!({ "vm": "one" }))["name"], "One");

    let resources = agent.ask("resources/list", json!({}));
    assert_eq!(resources["result"]["resources"].as_array().unwrap().len(), 2);
    let uri = resources["result"]["resources"][0]["uri"].clone();
    let read = agent.ask("resources/read", json!({ "uri": uri }));
    assert!(read["result"]["contents"][0]["text"].as_str().unwrap().contains("One"), "{read}");

    agent.tool("delete_vm", json!({ "vm": "Two" }));
    agent.tool("delete_vm", json!({ "vm": "One" }));
    assert!(site.vms().is_empty() && !lab.dir.join("One").exists());
}

#[test]
fn compact_disk_requires_approval_and_a_powered_off_vm() {
    let Some(lab) = Lab::new("mcp-compact") else { return };
    let site = Site::new(lab.env.clone());
    let vm = lab.create("linux-arm64", |c| c.accel = AccelChoice::Emulated);
    site.vms.lock().unwrap().push(vm.clone());
    let server = Server::new(site.clone());
    let mut agent = Agent::connect(&server);
    agent.ask("initialize", json!({ "clientInfo": { "name": "Tester" } }));

    let disk = vm.status().config.disks.remove(0);
    let image = vm.folder().join(&disk.file);
    let io = |commands: &[&str]| {
        let mut cmd = std::process::Command::new(lab.qemu.dir.join(format!("qemu-io{}", std::env::consts::EXE_SUFFIX)));
        cmd.args(["-f", "qcow2"]);
        for command in commands {
            cmd.args(["-c", command]);
        }
        let output = cmd.arg(&image).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    io(&["write -P 0 0 8M", "write -P 0x57 8M 64k"]);
    let before = vm.disk_info(&disk.file).unwrap();
    let reserved = vm.folder().join(format!("{}.compact", disk.file));
    std::fs::write(&reserved, b"keep this file").unwrap();
    let args = json!({ "vm": vm.id, "disk": disk.id });

    site.denied.lock().unwrap().insert("Operate");
    assert!(agent.refusal("compact_disk", args.clone()).contains("does not allow"));
    site.denied.lock().unwrap().clear();
    assert_eq!(vm.disk_info(&disk.file).unwrap().actual_size, before.actual_size);

    vm.power_on(false).unwrap();
    assert!(agent.refusal("compact_disk", args.clone()).contains("powered off"));
    vm.power_off().unwrap();
    assert!(agent.refusal("compact_disk", json!({ "disk": "missing" })).contains("no longer exists"));

    let report = agent.data("compact_disk", args.clone());
    let after = vm.disk_info(&disk.file).unwrap();
    assert_eq!(report["disk"], disk.id);
    assert_eq!(report["bytes_before"], before.actual_size);
    assert_eq!(report["bytes_after"], after.actual_size);
    assert_eq!(report["bytes_saved"], before.actual_size - after.actual_size);
    assert!(before.actual_size > after.actual_size);
    assert_eq!(before.virtual_size, after.virtual_size);
    assert_eq!(std::fs::read(&reserved).unwrap(), b"keep this file");
    io(&["read -P 0 0 8M", "read -P 0x57 8M 64k"]);
    assert!(site.noticed.lock().unwrap().contains(&"Tester: Compacting a disk true".to_owned()));

    let img = |action| {
        let output = std::process::Command::new(lab.qemu.img())
            .args(["snapshot", action, "internal"])
            .arg(&image)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    img("-c");
    assert!(agent.refusal("compact_disk", args.clone()).contains("internal snapshots"));
    img("-d");
    vm.take_snapshot("Before compaction", "", false).unwrap();
    assert!(agent.refusal("compact_disk", args).contains("no snapshots"));
}

#[test]
fn hardware_from_the_outside() {
    let Some(lab) = Lab::new("mcp-hardware") else { return };
    let site = Site::new(lab.env.clone());
    for guest in ["linux-arm64", "linux-x64"] {
        let vm = lab.create(guest, |c| c.accel = AccelChoice::Emulated);
        site.vms.lock().unwrap().push(vm);
    }
    let server = Server::new(site.clone());
    let mut agent = Agent::connect(&server);

    let arm = "linux-arm64";
    agent.tool("firmware", json!({ "vm": arm, "action": "set_identity", "identity": { "product": "Test Bench" } }));
    let config = json!({ "vm": arm, "action": "set_config_file", "name": "opt/org.test/note", "text": "hello" });
    agent.tool("firmware", config);
    agent.tool("set_power", json!({ "vm": arm, "action": "start" }));
    agent.tool("wait_for", json!({ "vm": arm, "event": "screen_change", "timeout_seconds": 60 }));

    // A screen update can happen while UEFI is still executing from flash.
    let ready = |agent: &mut Agent, vm: &str| {
        let variables = json!({ "vm": vm, "action": "variables", "name": "Boot" });
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let result = agent.try_tool("firmware", variables.clone());
            if !result.failed && result.text.contains("BootOrder") {
                break;
            }
            // During boot both ARM and PC flash chips briefly reject reads.
            assert!(Instant::now() < deadline, "BootOrder unavailable on {vm}: {}", result.text);
            std::thread::sleep(Duration::from_millis(500));
        }
    };
    ready(&mut agent, arm);

    let map = agent.tool("memory", json!({ "vm": arm, "action": "map" })).text;
    assert!(map.contains("ram mach-virt.ram") && map.contains("flash"), "{map}");
    // Leave both ends of RAM to UEFI, as in lab::free_place.
    let write = json!({ "vm": arm, "action": "write", "address": "0x4c000000", "text": "needle in RAM" });
    agent.tool("memory", write);
    let read = agent.tool("memory", json!({ "vm": arm, "action": "read", "address": "0x4c000000", "length": 32 }));
    assert!(read.text.contains("|needle in RAM"), "{}", read.text);
    let search = json!({ "vm": arm, "action": "search", "bytes": "6e 65 65 64 6c 65 20 69 6e 20 52 41 4d" });
    assert!(agent.tool("memory", search).text.contains("0x4c000000"));
    // PL011: the identification registers of the serial port.
    let device = json!({ "vm": arm, "action": "read", "address": 0x0900_0fe0, "length": 4, "as": "words" });
    assert_eq!(agent.tool("memory", device).text, "9000fe0: 0x00000011\n");

    let registers = agent.tool("processor", json!({ "vm": arm, "action": "registers" })).text;
    assert!(registers.contains("PC="), "{registers}");
    let code = json!({ "vm": arm, "action": "disassemble", "address": "pc", "physical": true, "count": 3 });
    assert_eq!(agent.tool("processor", code).text.lines().count(), 3);

    let pci = agent.tool("devices", json!({ "vm": arm, "action": "pci" })).text;
    assert!(pci.contains("00:00.0 1b36:0008"), "{pci}");
    let config = json!({ "vm": arm, "action": "read_config", "slot": "00:00.0", "length": 4 });
    assert!(agent.tool("devices", config).text.starts_with("0: 36 1b 08 00"));
    let monitor = json!({ "vm": arm, "action": "monitor", "command": "info version" });
    assert!(agent.tool("devices", monitor).text.contains('.'));
    let escape = json!({ "vm": arm, "action": "monitor", "command": "migrate exec:calc" });
    assert!(agent.refusal("devices", escape).contains("Only these"));

    let tree = json!({ "vm": arm, "action": "device_tree", "name": "pl011@9000000" });
    assert!(agent.tool("firmware", tree).text.contains("compatible = \"arm,pl011\""));
    let tables = agent.tool("firmware", json!({ "vm": arm, "action": "acpi_tables" })).text;
    assert!(tables.contains("FACP"), "{tables}");
    let table = json!({ "vm": arm, "action": "read_acpi_table", "name": "facp" });
    assert!(agent.tool("firmware", table).text.contains("|FACP"));

    agent.tool("trace", json!({ "vm": arm, "action": "start_events", "patterns": ["pl011_*"] }));
    let port = json!({ "vm": arm, "action": "read", "address": "0x09000fe4", "length": 4 });
    agent.tool("memory", port);
    let recorded = agent.tool("trace", json!({ "vm": arm, "action": "read", "filter": "pl011_read" })).text;
    assert!(recorded.contains("0xfe4") || recorded.contains("fe4"), "{recorded}");
    assert!(agent.tool("trace", json!({ "vm": arm, "action": "stop_events" })).text.contains(".log"));

    let set = json!({ "vm": arm, "action": "set_variable", "name": "TestNote", "text": "hi", "wide": true });
    assert!(agent.refusal("firmware", set.clone()).contains("powered off"));
    agent.tool("set_power", json!({ "vm": arm, "action": "power_off" }));
    agent.tool("firmware", set);
    let note = agent.tool("firmware", json!({ "vm": arm, "action": "variables", "name": "TestNote" })).text;
    assert!(note.contains("(NV+BS+RT, 4 bytes) [68 00 69 00]"), "{note}");
    agent.tool("firmware", json!({ "vm": arm, "action": "delete_variable", "name": "TestNote" }));

    // An emulated PC can do more.
    let pc = "linux-x64";
    agent.tool("set_power", json!({ "vm": pc, "action": "start" }));
    agent.tool("wait_for", json!({ "vm": pc, "event": "screen_change", "timeout_seconds": 60 }));
    ready(&mut agent, pc);
    let stepped = agent.tool("processor", json!({ "vm": pc, "action": "step", "count": 2 })).text;
    assert!(stepped.contains("paused"), "{stepped}");
    agent.tool("processor", json!({ "vm": pc, "action": "set_register", "register": "rax", "value": "0x1234" }));
    let registers = agent.tool("processor", json!({ "vm": pc, "action": "registers" })).text;
    assert!(registers.contains("RAX=0000000000001234"), "{registers}");
    let port = agent.tool("devices", json!({ "vm": pc, "action": "read_port", "port": "0x64" })).text;
    assert!(port.starts_with("0x"), "{port}");
    let click = json!({ "vm": pc, "action": "key", "text": "a" });
    assert!(agent.refusal("computer", click).contains("paused"));
    agent.tool("set_power", json!({ "vm": pc, "action": "resume" }));

    // Things come out of memory as files, and code that was just written is caught when it runs.
    let extract =
        |action: &str, address: &str| json!({ "vm": pc, "action": action, "address": address, "physical": true });
    agent.tool("memory", json!({ "vm": pc, "action": "write", "address": "0x6000000", "text": "take me out" }));
    let found = agent.tool("extract", extract("identify", "0x6000000")).text;
    assert!(found.contains("length 0xb: End of the text"), "{found}");
    let mut wanted = extract("save", "0x6000000");
    (wanted["length"], wanted["as"]) = (11.into(), "rust".into());
    let saved = agent.tool("extract", wanted).text;
    assert!(saved.contains(".rs on this computer") && saved.contains("MEMORY_6000000: [u8; 11]"), "{saved}");
    let program =
        agent.tool("extract", json!({ "vm": pc, "action": "save", "address": "pc", "name": "driver.efi" })).text;
    assert!(program.contains("saved as program") && program.contains("driver.efi"), "{program}");
    let mut patient = extract("catch", "0x6000000");
    (patient["length"], patient["timeout_seconds"]) = (4096.into(), 1.into());
    let nothing = agent.tool("extract", patient).text;
    assert!(nothing.contains("No code that was written"), "{nothing}");

    // Firmware is all that runs, and programs that do not come are not waited for longer than asked.
    let programs = agent.tool("extract", json!({ "vm": pc, "action": "programs" })).text;
    assert!(programs.contains("Everything in memory") && programs.contains("on processor 0"), "{programs}");
    let unpack = json!({ "vm": pc, "action": "unpack", "program": "packed.exe", "timeout_seconds": 1 });
    let nobody = agent.refusal("extract", unpack.clone());
    assert!(nobody.contains("No program 'packed.exe' has started. Waited 1 seconds"), "{nobody}");
    let mut nameless = unpack;
    nameless.as_object_mut().unwrap().remove("program");
    assert!(agent.refusal("extract", nameless).contains("`program` is missing"));
    let read = json!({ "vm": pc, "action": "read", "address": "0x1000", "program": "notepad.exe" });
    assert!(agent.refusal("memory", read).contains("No program 'notepad.exe' is running"));

    // The same machine by names.
    let look = |path: &str| json!({ "vm": pc, "path": path });
    assert!(agent.tool("explore", json!({ "vm": pc })).text.contains("ioapic"));
    let gate = agent.tool("explore", look("cpu0/idt/#PF")).text;
    assert!(gate.starts_with("cpu0/idt/14: Page fault (#PF)") && gate.contains("handler"), "{gate}");
    let found = agent.tool("explore", json!({ "vm": pc, "action": "find", "text": "read-only pages" })).text;
    assert!(found.contains("cpu0/cr0/WP"), "{found}");
    let shape = "struct boot { u32 magic; char name[8]; struct boot *next; };";
    agent.tool("teach", json!({ "vm": pc, "action": "structures", "text": shape }));
    let bytes = "ef be ad de 6f 6e 65 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00";
    agent.tool("memory", json!({ "vm": pc, "action": "write", "address": "0x5000000", "bytes": bytes }));
    let boot = agent.tool("explore", look("physical/0x5000000/boot")).text;
    assert!(boot.contains("\"one\"") && boot.contains("0xdeadbeef"), "{boot}");
    let name = json!([{ "path": "physical/0x5000000/boot/name", "value": "two" }]);
    let preview = agent.tool("adjust", json!({ "vm": pc, "action": "preview", "changes": name })).text;
    assert!(preview.contains("\"one\" -> \"two\"") && preview.contains("Nothing was changed"), "{preview}");
    let set = json!({ "vm": pc, "action": "set", "changes": name });
    assert!(agent.refusal("adjust", set.clone()).contains("`why`"));
    let mut set = set;
    set["why"] = "to test it".into();
    agent.tool("adjust", set);
    let changes = agent.tool("explore", json!({ "vm": pc, "action": "changes" })).text;
    let last = changes.lines().next().unwrap();
    assert!(last.contains("\"two\"") && last.ends_with(": to test it"), "{changes}");
    let id: u32 = last.split('.').next().unwrap().parse().unwrap();
    agent.tool("adjust", json!({ "vm": pc, "action": "undo", "id": id }));
    assert!(agent.tool("explore", look("physical/0x5000000/boot/name")).text.contains("\"one\""));
    agent.tool("explore", json!({ "vm": pc, "action": "mark", "paths": ["physical/0x5000000/boot"] }));
    agent.tool("memory", json!({ "vm": pc, "action": "write", "address": "0x5000000", "bytes": "01 00 00 00" }));
    let compared = agent.tool("explore", json!({ "vm": pc, "action": "compare" })).text;
    assert!(
        compared.contains("physical/0x5000000/boot/magic: 3735928559") && compared.lines().count() == 1,
        "{compared}"
    );

    // Nothing below the system without that right.
    site.denied.lock().unwrap().insert("Hardware");
    assert!(agent.refusal("memory", json!({ "vm": pc, "action": "map" })).contains("does not allow"));
    assert_eq!(site.vms()[0].power(), Power::Off);
}

/// Makes a machine from a cloud image and works in it. `EMUPILOT_MCP_IMAGE` names the image and
/// `EMUPILOT_MCP_GUEST` the guest, such as `debian-arm64`. The machine downloads the guest agent. With
/// `EMUPILOT_MCP_EMULATE` it does without the hypervisor of this computer, which takes several times as long.
/// The internet has a small image of Debian, a disc that was made smaller, and a page.
#[test]
fn systems_come_from_distributions_and_from_links() {
    use sha2::Digest;
    let Some(lab) = Lab::new("mcp-web") else { return };
    lab.env.prefs.lock().unwrap().vm_folder = Some(lab.dir.clone());
    let site = Site::new(lab.env.clone());
    let server = Server::new(site.clone());
    let mut agent = Agent::connect(&server);

    let images = emupilot_core::image::Images { qemu: &lab.qemu, folder: &lab.dir };
    images.create("small.qcow2", 64 << 20, false).unwrap();
    let image = std::fs::read(lab.dir.join("small.qcow2")).unwrap();
    let sum: String = sha2::Sha512::digest(&image).iter().map(|b| format!("{b:02x}")).collect();
    let debian = "https://cloud.debian.org/images/cloud/trixie/latest";
    let mut disc = vec![0u8; 40 << 10];
    disc[32768..32774].copy_from_slice(b"CD001");
    disc[32808..32818].copy_from_slice(b"FREEDOS_14");
    let mut smaller = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    smaller.write_all(&disc).unwrap();
    *site.web.lock().unwrap() = [
        (
            format!("{debian}/SHA512SUMS"),
            format!(
                "{sum}  debian-13-generic-arm64.qcow2
"
            )
            .into_bytes(),
        ),
        (format!("{debian}/debian-13-generic-arm64.qcow2"), image),
        ("https://x.org/dos.iso.gz".into(), smaller.finish().unwrap()),
        ("https://x.org/page".into(), b"<!DOCTYPE html><html>".to_vec()),
    ]
    .into();

    let user = json!({ "name": "sam", "password": "secret" });
    let new = |name: &str, more: Value| {
        let mut all = json!({ "name": name, "start": false });
        all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        all
    };
    let made = agent.data("create_vm", new("Debian", json!({ "guest": "debian-arm64", "user": user, "disk_gb": 3 })));
    assert_eq!((&made["guest"], &made["power"]), (&json!("Debian 64-bit ARM"), &json!("Powered off")));
    let details = agent.data("get_vm", json!({ "vm": "Debian" }));
    assert_eq!(details["disks"][0]["size_gb"], 3, "{details}");
    assert!(site.vms()[0].status().config.setup_volume.is_some(), "it is told about its user");

    agent.data("create_vm", new("Dos", json!({ "iso": "https://x.org/dos.iso.gz" })));
    let details = agent.data("get_vm", json!({ "vm": "Dos" }));
    assert_eq!(details["guest"], "MS-DOS and FreeDOS", "the label of the disc says it: {details}");
    let file = details["drives"][0]["media"]["path"].as_str().unwrap_or_else(|| panic!("{details}")).to_owned();
    assert!(std::fs::read(&file).unwrap() == disc && file.ends_with("-dos.iso"), "{file}");
    // It is kept, so nobody asks for it again.
    site.web.lock().unwrap().remove("https://x.org/dos.iso.gz");
    agent.data("change_vm", json!({ "vm": "Debian", "iso": "https://x.org/dos.iso.gz" }));

    for (name, more, why) in [
        ("A", json!({ "iso": "https://x.org/page" }), "web page"),
        ("B", json!({ "iso": "https://x.org/gone.iso" }), "404"),
        ("C", json!({ "iso": "http://x.org/dos.iso" }), "Only https"),
        ("D", json!({ "guest": "windows11-arm64", "user": user }), "no image of Windows"),
        ("E", json!({ "guest": "debian-arm64", "user": { "name": "root", "password": "x" } }), "other than root"),
    ] {
        let refusal = agent.refusal("create_vm", new(name, more));
        assert!(refusal.contains(why), "{name}: {refusal}");
        assert!(!lab.dir.join(name).exists(), "{name} left something behind");
    }
}

/// With `EMUPILOT_MCP_GUEST` alone it is the official one of the distribution.
#[test]
#[ignore = "needs the internet and time"]
fn a_cloud_image_becomes_a_machine() {
    let image = std::env::var_os("EMUPILOT_MCP_IMAGE").map(PathBuf::from);
    let guest = std::env::var("EMUPILOT_MCP_GUEST").unwrap();
    let Some(lab) = Lab::new("mcp-cloud") else { return };
    lab.env.prefs.lock().unwrap().vm_folder = Some(lab.dir.clone());
    let site = Site::new(lab.env.clone());
    let server = Server::new(site.clone());
    let mut agent = Agent::connect(&server);
    let start = Instant::now();
    let mut new = json!({
        "name": "Cloud", "guest": guest, "disk_gb": 6,
        "emulate": std::env::var_os("EMUPILOT_MCP_EMULATE").is_some(),
        "user": { "name": "tester", "password": "secret-123" },
    });
    if let Some(image) = image {
        new["disk_image"] = json!(image);
    }
    while let outcome = agent.try_tool("create_vm", new.clone())
        && outcome.failed
    {
        assert!(outcome.text.contains("goes on by itself"), "{}", outcome.text);
        println!("{}", outcome.text);
    }
    println!("created after {:?}", start.elapsed());
    let mut state = Value::Null;
    for _ in 0..8 {
        state = agent.data("set_power", json!({ "action": "wait", "wait_seconds": 150 }));
        if state.get("note").is_none() {
            break;
        }
    }
    let shot = agent.tool("computer", json!({}));
    if let Some(folder) = std::env::var_os("EMUPILOT_UI_SHOTS") {
        std::fs::write(PathBuf::from(folder).join("mcp-cloud.png"), &shot.pictures[0]).unwrap();
    }
    println!("ready after {:?}: {state}", start.elapsed());
    assert!(state.get("note").is_none(), "{state}");

    let ran = agent.tool("run_command", json!({ "command": "id -un; uname -m; echo oops >&2; exit 3" })).text;
    assert!(ran.starts_with("root\naarch64\n[errors]\noops\n[exit code 3"), "{ran}");
    let input = json!({ "command": "tr a-z A-Z", "input": "hello", "environment": { "X": "1" }, "folder": "/tmp" });
    assert!(agent.tool("run_command", input).text.starts_with("HELLO\n"));
    let long = agent.tool("run_command", json!({ "command": "sleep 4; echo done", "wait_seconds": 1 })).text;
    assert!(long.contains("still running") && long.contains("command 3"), "{long}");
    let end = agent.tool("background_command", json!({ "command": 3, "wait_seconds": 20 })).text;
    assert!(end.starts_with("done\n[exit code 0"), "{end}");

    agent.tool("write_file", json!({ "path": "~/a/b.txt", "content": "one\ntwo\n" }));
    agent.tool("write_file", json!({ "path": "~/a/b.txt", "content": "2", "replace": "two" }));
    agent.tool("write_file", json!({ "path": "~/a/b.txt", "content": "three\n", "append": true }));
    let read = agent.tool("read_file", json!({ "path": "/root/a/b.txt" })).text;
    assert!(read.starts_with("one\n2\nthree\n"), "{read}");
    let listed = agent.tool("list_files", json!({ "path": "~", "depth": 2 })).text;
    assert!(listed.contains("a/\n  b.txt"), "{listed}");
    // Not next to the machines, where agents may not write.
    let to = std::env::temp_dir().join(format!("fte-mcp-out-{}", std::process::id()));
    std::fs::create_dir_all(&to).unwrap();
    let copy = json!({ "direction": "from_guest", "guest_path": "~/a", "host_path": to });
    agent.tool("copy_files", copy);
    assert_eq!(std::fs::read_to_string(to.join("a").join("b.txt")).unwrap(), "one\n2\nthree\n");
    let copy = json!({ "direction": "to_guest", "guest_path": "/srv/", "host_path": to.join("a") });
    agent.tool("copy_files", copy);
    assert!(agent.tool("run_command", json!({ "command": "cat /srv/a/b.txt" })).text.starts_with("one\n2\n"));

    let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_728_000_000);
    let big = to.join("big file's $name.bin");
    let bytes: Vec<u8> = (0..6u32 << 20).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    std::fs::write(&big, &bytes).unwrap();
    std::fs::File::options().write(true).open(&big).unwrap().set_modified(then).unwrap();
    let begun = Instant::now();
    agent.tool("copy_files", json!({ "direction": "to_guest", "guest_path": "/srv/big", "host_path": big }));
    println!("6 MB to the guest: {:?}", begun.elapsed());
    let about = agent.tool("run_command", json!({ "command": "stat -c '%s %Y' /srv/big" })).text;
    assert!(about.starts_with(&format!("{} 1728000000\n", bytes.len())), "{about}");
    let (back, begun) = (to.join("back.bin"), Instant::now());
    agent.tool("copy_files", json!({ "direction": "from_guest", "guest_path": "/srv/big", "host_path": back }));
    println!("6 MB back: {:?}, last heard {:?}", begun.elapsed(), agent.progress.last());
    assert!(std::fs::read(&back).unwrap() == bytes);
    assert_eq!(std::fs::metadata(&back).unwrap().modified().unwrap(), then);

    // Somebody changes their mind.
    let copy = json!({ "direction": "to_guest", "guest_path": "/srv/half", "host_path": big });
    let id = agent.send("tools/call", json!({ "name": "copy_files", "arguments": copy }));
    std::thread::sleep(Duration::from_millis(300));
    let cancel = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id } });
    agent.write(&cancel.to_string());
    let answer = agent.answer(id);
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    let left = agent.tool("run_command", json!({ "command": "ls /srv" })).text;
    assert!(left.contains("big") && !left.contains("half"), "{left}");

    // What people drop on the screen. It belongs to them, not to the agent that wrote it.
    let vm = site.vms().remove(0);
    vm.send_files(&[big.clone(), to.join("a")]).unwrap();
    agent.tool("run_command", json!({ "command": "su tester -c 'mkdir ~/Desktop'" }));
    vm.send_files(&[to.join("a")]).unwrap();
    vm.send_files(&[to.join("a"), big.clone()]).unwrap();
    // The find of Alpine knows less than others, so somebody else says whose they are.
    let find = r"cd /home/tester && find . -name '[aDb]*' ! -path './.*' -exec stat -c '%n %U:%G' {} \;";
    let found = agent.tool("run_command", json!({ "command": find })).text;
    let names = found.lines().filter(|l| l.starts_with("./"));
    let mut names: Vec<&str> = names.map(|l| l.strip_suffix(" tester:tester").expect(l)).collect();
    names.sort();
    let expected = [
        "./Desktop",
        "./Desktop/a",
        "./Desktop/a (2)",
        "./Desktop/a (2)/b.txt",
        "./Desktop/a/b.txt",
        "./Desktop/big file's $name.bin",
        "./a",
        "./a/b.txt",
        "./big file's $name.bin",
    ];
    assert_eq!(names, expected, "{found}");
    let refused = agent.refusal("clipboard", json!({}));
    assert!(refused.contains("EmuPilot Tools"), "{refused}");
    let refused = agent.refusal("clipboard", json!({ "text": "a", "files": ["/b"] }));
    assert!(refused.contains("one thing"), "{refused}");

    let _ = std::fs::remove_dir_all(&to);
    let who = agent.tool("run_command", json!({ "command": "su tester -c 'sudo -n id -un'" })).text;
    assert!(who.starts_with("root\n"), "{who}");
    let off = agent.data("set_power", json!({ "action": "shut_down", "wait_seconds": 90 }));
    assert_eq!(off["power"], "Powered off", "{off}");
}

#[test]
fn six_clients_share_one_guest_and_release_their_workers() {
    let Some(lab) = Lab::new("mcp-six") else {
        assert!(std::env::var_os("EMUPILOT_MEASURE_GUEST_MIB").is_none(), "QEMU required for measurement");
        return;
    };
    let site = Site::new(lab.env.clone());
    let measurement = std::env::var("EMUPILOT_MEASURE_GUEST_MIB").ok();
    let ram = if measurement.as_deref() == Some("8192") { 8192 } else { 512 };
    let measure = |stage: &str| {
        if cfg!(windows) && measurement.is_some() {
            let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/host-processes.ps1");
            let status = std::process::Command::new("pwsh")
                .args(["-NoProfile", "-File"])
                .arg(script)
                .args([
                    "-GuestTestPid",
                    &std::process::id().to_string(),
                    "-GuestMiB",
                    &ram.to_string(),
                    "-Stage",
                    stage,
                ])
                .status()
                .unwrap();
            assert!(status.success(), "Windows memory check failed at {stage}");
        }
    };
    let vm = lab.create("linux-arm64", |c| {
        c.accel = AccelChoice::Emulated;
        c.memory_mib = ram;
    });
    measure("before");
    site.vms.lock().unwrap().push(vm.clone());
    let server = Server::new(site);
    vm.power_on(false).unwrap();
    let session = vm.session().unwrap();
    for _ in 0..2 {
        let mut clients: Vec<_> = (0..6).map(|_| Agent::connect(&server)).collect();
        for agent in &mut clients {
            agent.ask("initialize", json!({ "clientInfo": { "name": "Watcher" } }));
            agent.send(
                "tools/call",
                json!({
                    "name": "wait_for",
                    "arguments": { "event": "screen_still", "timeout_seconds": 60, "screenshot": false }
                }),
            );
        }
        for agent in &mut clients {
            let answer = agent.answer(agent.last);
            assert!(
                answer["result"]["content"][0]["text"].as_str().is_some_and(|s| s.contains("happened")),
                "{answer}"
            );
        }
        // Issue all six captures before reading any replies. Each writer
        // must retain its budget until the corresponding pipe is drained.
        for agent in &mut clients {
            agent.send("resources/read", json!({"uri": format!("vm://{}/screen", vm.id)}));
        }
        for mut agent in clients {
            let answer = agent.answer(agent.last);
            let blob = &answer["result"]["contents"][0]["blob"];
            assert!(blob.as_str().is_some_and(|s| s.starts_with("iVBOR")), "screen read failed: {}", answer["error"]);
        }
        lab::until("screen workers released", || !server.is_working());
        assert!(Arc::ptr_eq(&session, &vm.session().unwrap()));
        measure("active");
    }
    drop(session);
    vm.power_off().unwrap();
    assert!(vm.session().is_none());
    measure("after");
}
