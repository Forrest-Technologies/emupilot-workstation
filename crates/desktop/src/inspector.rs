use super::*;
use emupilot_core::hardware::{Hardware, Kind, Property, Region, RegionCoverage, Space, mapped_size, parse_address};
use serde_json::Value;

#[derive(Clone)]
pub(super) struct Inspector {
    cpu: u32,
    register: String,
    value: String,
    address: String,
    virtual_address: bool,
    read_length: usize,
    access_width: u8,
    instruction_count: u32,
    bytes: String,
}

impl Default for Inspector {
    fn default() -> Self {
        Self {
            cpu: 0,
            register: String::new(),
            value: String::new(),
            address: String::new(),
            virtual_address: false,
            read_length: 256,
            access_width: 1,
            instruction_count: 24,
            bytes: String::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Op {
    Processors,
    Registers,
    Step,
    Set,
    Read,
    Write,
    Code,
    Until,
    Map,
    Devices,
    Objects,
    Firmware,
    Changes,
}

fn processors(hardware: &Hardware, vm: &Vm) -> Result<String> {
    let status = vm.status();
    let accel = status.accel.map_or("Unavailable", |accel| accel.label());
    let mut lines = vec![format!("{} processors · {} · {}", hardware.cpus(), hardware.arch().label(), accel)];
    lines.push(if hardware.has_debugger() {
        "Instruction stepping and register editing are available.".into()
    } else {
        "The active accelerator provides read-only processor state.".into()
    });
    for cpu in 0..hardware.cpus() {
        let registers = hardware.registers(cpu)?;
        lines.push(format!(
            "CPU {cpu}  PC {:#018x}  SP {:#018x}  {} registers",
            registers.position(),
            registers.stack(),
            registers.values.len()
        ));
    }
    Ok(lines.join("\n"))
}

fn class_name(class: u64) -> String {
    match class >> 8 {
        0 => "Unclassified device".into(),
        1 => "Storage controller".into(),
        2 => "Network controller".into(),
        3 => "Display controller".into(),
        4 => "Multimedia device".into(),
        6 => "Bridge".into(),
        7 => "Communication controller".into(),
        9 => "Input device".into(),
        0xC => "Serial bus controller".into(),
        _ => format!("Device of class {class:04x}"),
    }
}

fn devices(devices: &[Value]) -> String {
    if devices.is_empty() {
        return "No PCI devices were reported. Devices may instead appear in the memory map.".into();
    }
    devices
        .iter()
        .map(|device| {
            let number = |name: &str| device[name].as_u64().unwrap_or(0);
            let class = device["class_info"]["class"].as_u64().unwrap_or(0);
            let name = device["class_info"]["desc"].as_str().map_or_else(|| class_name(class), str::to_owned);
            let id = |name: &str| device["id"][name].as_u64().unwrap_or(0);
            let qdev = device["qdev_id"].as_str().filter(|id| !id.is_empty()).unwrap_or("unnamed");
            let regions = device["regions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|region| region["address"].as_u64().is_some_and(|address| address != 0 && address != u64::MAX))
                .map(|region| {
                    format!(
                        "BAR {} {:#x}+{:#x}",
                        region["bar"].as_u64().unwrap_or(0),
                        region["address"].as_u64().unwrap_or(0),
                        region["size"].as_u64().unwrap_or(0)
                    )
                })
                .collect::<Vec<_>>();
            let regions = if regions.is_empty() { String::new() } else { format!("  {}", regions.join(", ")) };
            format!(
                "{:02x}:{:02x}.{}  {:04x}:{:04x}  {name}  {qdev}{regions}",
                number("bus"),
                number("slot"),
                number("function"),
                id("vendor"),
                id("device")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn property_text(property: &Property) -> String {
    let value = match &property.value {
        Value::Null => String::new(),
        Value::String(value) => format!(" = {value}"),
        value => format!(" = {value}"),
    };
    format!("{}  {}{value}", property.name, property.kind)
}

fn hardware_objects(hardware: &Hardware) -> Result<String> {
    const MOST: usize = 256;
    let mut pending = vec![("/machine".to_owned(), 0usize)];
    let mut lines = Vec::new();
    while lines.len() < MOST
        && let Some((path, depth)) = pending.pop()
    {
        lines.push(format!("{}{path}", "  ".repeat(depth)));
        if lines.len() >= MOST || depth == 3 {
            continue;
        }
        let properties = hardware.properties(&path)?;
        for property in properties.iter().filter(|property| !property.kind.starts_with("child<")) {
            lines.push(format!("{}{}", "  ".repeat(depth + 1), property_text(property)));
            if lines.len() >= MOST {
                break;
            }
        }
        for child in properties.iter().rev().filter(|property| property.kind.starts_with("child<")) {
            pending.push((format!("{path}/{}", child.name), depth + 1));
        }
    }
    if !pending.is_empty() {
        lines.push("… additional objects omitted".into());
    }
    Ok(lines.join("\n"))
}

fn region_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Ram => "RAM",
        Kind::Rom => "ROM",
        Kind::Flash => "flash",
        Kind::Device => "device",
    }
}

fn memory_map(regions: &[Region]) -> String {
    if regions.is_empty() {
        return "No memory regions were reported.".into();
    }
    let map = RegionCoverage::new(regions);
    let mut lines = vec![format!("Mapped physical addresses  {}", mapped_size(map.total))];
    for (kind, bytes) in map.kinds {
        if bytes > 0 {
            lines.push(format!("{:>6}  {}", region_label(kind), mapped_size(bytes)));
        }
    }
    if map.overlap {
        lines.push("Regions overlap. Each address counts once per type and once in the total.".into());
    }
    lines.push(String::new());
    for region in regions {
        let kind = region_label(region.kind);
        lines.push(format!("{:#018x} - {:#018x}  {:>6}  {}", region.start, region.last, kind, region.name));
    }
    lines.join("\n")
}

impl Inspector {
    #[cfg(all(test, unix))]
    pub(super) fn exercise(vm: &Arc<Vm>) -> Result<()> {
        let hw = vm.hardware()?;
        let address = 0x10000;
        let original = hw.read(Space::Physical, address, 2, 1)?;
        let form = Self {
            address: format!("{address:#x}"),
            bytes: "12 34".into(),
            register: "rax".into(),
            value: "0x25".into(),
            ..Default::default()
        };
        form.clone().perform(vm, Op::Read)?;
        form.clone().perform(vm, Op::Write)?;
        ensure!(hw.read(Space::Physical, address, 2, 1)? == [0x12, 0x34]);
        hw.write(Space::Physical, address, &original, 1)?;
        form.clone().perform(vm, Op::Code)?;
        let read = || -> Result<u64> {
            let regs = hw.registers(0)?;
            regs.get("rax").or_else(|| regs.get("eax")).context("Missing accumulator")
        };
        let before = read()?;
        form.perform(vm, Op::Set)?;
        ensure!(read()? == 0x25);
        hw.set_register(0, "rax", before)?;
        Ok(())
    }
    pub(super) fn perform(self, vm: &Arc<Vm>, op: Op) -> Result<Reply> {
        let hw = vm.hardware()?;
        let cpu = self.cpu;
        let space = if self.virtual_address { Space::Virtual { cpu, table: None } } else { Space::Physical };
        let address = || parse_address(&self.address);
        if matches!(op, Op::Step | Op::Write | Op::Set | Op::Until) {
            ensure!(vm.power() == Power::Paused, "Pause the guest first.");
        }
        let report = match op {
            Op::Processors => processors(&hw, vm)?,
            Op::Registers => hw.registers(cpu)?.text,
            Op::Set => {
                hw.set_register(cpu, self.register.trim(), parse_address(&self.value)?)?;
                hw.registers(cpu)?.text
            }
            Op::Step => {
                hw.step(cpu, 1)?;
                hw.registers(cpu)?.text
            }
            Op::Until => match hw.run_until(&[address()?], &[], Duration::from_secs(10))? {
                Some(stop) => format!("{stop:?}"),
                None => "Stopped after 10 seconds without reaching the breakpoint.".into(),
            },
            Op::Read => {
                let start = address()?;
                ensure!((1..=65_536).contains(&self.read_length), "Read 1 to 65536 bytes at a time.");
                ensure!(matches!(self.access_width, 1 | 2 | 4 | 8), "Access width must be 1, 2, 4 or 8 bytes.");
                let bytes = hw.read(space, start, self.read_length, self.access_width)?;
                bytes
                    .chunks(16)
                    .enumerate()
                    .map(|(i, row)| format!("{:016X}   {:02X?}", start + (i * 16) as u64, row))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            Op::Write => {
                let data =
                    self.bytes.split_whitespace().map(|s| u8::from_str_radix(s, 16)).collect::<Result<Vec<_>, _>>()?;
                ensure!((1..=256).contains(&data.len()), "Enter 1 to 256 space-separated hex bytes.");
                ensure!(matches!(self.access_width, 1 | 2 | 4 | 8), "Access width must be 1, 2, 4 or 8 bytes.");
                ensure!(
                    data.len().is_multiple_of(self.access_width.into()),
                    "Byte count must be a multiple of access width."
                );
                hw.write(space, address()?, &data, self.access_width)?;
                format!("Wrote {} bytes at {:#x}", data.len(), address()?)
            }
            Op::Code => {
                ensure!((1..=256).contains(&self.instruction_count), "Disassemble 1 to 256 instructions at a time.");
                hw.disassemble(space, address()?, self.instruction_count)?
            }
            Op::Map => memory_map(&hw.map(false)?),
            Op::Devices => devices(&hw.pci_devices()?),
            Op::Objects => hardware_objects(&hw)?,
            Op::Firmware => {
                let variables = vm.firmware_variables();
                let tables = hw.acpi_tables();
                let mut lines = tables
                    .as_ref()
                    .map(|tables| {
                        tables
                            .iter()
                            .map(|table| {
                                format!(
                                    "ACPI {}  revision {}  {} bytes  {}",
                                    table.signature,
                                    table.revision,
                                    table.content.len(),
                                    table.oem
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                lines.extend(
                    variables
                        .as_ref()
                        .map(|variables| {
                            variables
                                .iter()
                                .map(|variable| {
                                    let meaning =
                                        variable.meaning().map(|value| format!("  {value}")).unwrap_or_default();
                                    format!(
                                        "{}  {}  {} bytes  {}{}",
                                        variable.name,
                                        variable.access(),
                                        variable.data.len(),
                                        variable.vendor,
                                        meaning
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default(),
                );
                if lines.is_empty() {
                    match (variables, tables) {
                        (Err(error), Err(_)) => return Err(error),
                        _ => "No firmware tables or variables were reported.".into(),
                    }
                } else {
                    lines.join("\n")
                }
            }
            Op::Changes => {
                let changes = hw.changes();
                if changes.is_empty() {
                    "No hardware changes have been recorded.".into()
                } else {
                    changes
                        .iter()
                        .map(|change| {
                            let undone = change.undone_by.map(|id| format!("; undone by #{id}")).unwrap_or_default();
                            format!(
                                "#{}  {}  {} -> {}  by {} ({}){}",
                                change.id, change.path, change.was, change.now, change.who, change.why, undone
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
        };
        Ok(Reply::Inspection(report))
    }
}
impl Desktop {
    pub(super) fn inspect(&mut self, ui: &mut Ui, vm: &Arc<Vm>) {
        let paused = vm.power() == Power::Paused;
        let form = &mut self.inspector;
        let mut op = None;
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("CPU");
            ui.add(DragValue::new(&mut form.cpu).range(0..=vm.status().config.cpu.total().saturating_sub(1)));
            if ui.button("Read registers").clicked() {
                op = Some(Op::Registers);
            }
            if ui.add_enabled(paused, Button::new("Step")).clicked() {
                op = Some(Op::Step);
            }
            ui.add(TextEdit::singleline(&mut form.register).hint_text("Register").desired_width(90.));
            ui.add(TextEdit::singleline(&mut form.value).hint_text("Value").desired_width(158.));
            if ui.add_enabled(paused, Button::new("Set register")).clicked() {
                op = Some(Op::Set);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Processor overview").clicked() {
                op = Some(Op::Processors);
            }
            if ui.button("Memory map").clicked() {
                op = Some(Op::Map);
            }
            if ui.button("PCI devices").clicked() {
                op = Some(Op::Devices);
            }
            if ui.button("Hardware objects").clicked() {
                op = Some(Op::Objects);
            }
            if ui.button("Firmware").clicked() {
                op = Some(Op::Firmware);
            }
            if ui.button("Change history").clicked() {
                op = Some(Op::Changes);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(TextEdit::singleline(&mut form.address).hint_text("Address (0x...)").desired_width(170.));
            ui.checkbox(&mut form.virtual_address, "Virtual address");
            ui.label("Bytes");
            ui.add(DragValue::new(&mut form.read_length).range(1..=65_536));
            ComboBox::from_label("Width").selected_text(format!("{} byte", form.access_width)).show_ui(ui, |ui| {
                for width in [1, 2, 4, 8] {
                    ui.selectable_value(&mut form.access_width, width, format!("{width} byte"));
                }
            });
            if ui.button("Read memory").clicked() {
                op = Some(Op::Read);
            }
            if ui.button("Disassemble").clicked() {
                op = Some(Op::Code);
            }
            if ui
                .add_enabled(paused, Button::new("Run to PC"))
                .on_hover_text("Run until a CPU reaches this program counter, for up to 10 seconds")
                .clicked()
            {
                op = Some(Op::Until);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Instructions");
            ui.add(DragValue::new(&mut form.instruction_count).range(1..=256));
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(TextEdit::singleline(&mut form.bytes).hint_text("Hex bytes, e.g. 00 FF"));
            if ui.add_enabled(paused, Button::new("Write memory")).clicked() {
                op = Some(Op::Write);
            }
            if !paused {
                ui.label("Pause to step or edit.");
            }
        });
        if let Some(op) = op {
            let form = form.clone();
            let vm = vm.clone();
            let question = match op {
                Op::Write => Some(format!("Write {} at {} in {}?", form.bytes, form.address, vm.name())),
                Op::Set => {
                    Some(format!("Set {} to {} on CPU {} in {}?", form.register, form.value, form.cpu, vm.name()))
                }
                _ => None,
            };
            let job = move || form.perform(&vm, op);
            if let Some(message) = question {
                self.confirm = Some((message, Box::new(job)));
            } else {
                self.run(job);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_map_empty() {
        assert_eq!(memory_map(&[]), "No memory regions were reported.");
    }

    #[test]
    fn memory_map_counts_nested_and_cross_type_overlaps_once() {
        let regions = [
            Region { start: 7, last: 12, kind: Kind::Ram, name: "nested".into() },
            Region { start: 0, last: 15, kind: Kind::Ram, name: "main".into() },
            Region { start: 14, last: 18, kind: Kind::Device, name: "port".into() },
            Region { start: 22, last: 22, kind: Kind::Ram, name: "extra".into() },
        ];
        let shown = memory_map(&regions);
        assert!(shown.starts_with("Mapped physical addresses  20 B\n   RAM  17 B\ndevice  5 B\nRegions overlap."));
        assert!(shown.find("nested").unwrap() < shown.find("main").unwrap());
    }

    #[test]
    fn memory_map_counts_the_last_address() {
        let regions = [
            Region { start: 0, last: u64::MAX - 1, kind: Kind::Ram, name: "main".into() },
            Region { start: u64::MAX, last: u64::MAX, kind: Kind::Rom, name: "end".into() },
        ];
        let shown = memory_map(&regions);
        assert!(shown.starts_with("Mapped physical addresses  16 EiB"));
        assert!(shown.contains("ROM  1 B"));
        assert!(!shown.contains("overlap"));
    }

    #[test]
    fn memory_map_labels_every_region_kind() {
        let regions = [
            Region { start: 0, last: 0xff, kind: Kind::Ram, name: "main".into() },
            Region { start: 0x100, last: 0x1ff, kind: Kind::Rom, name: "boot".into() },
            Region { start: 0x200, last: 0x2ff, kind: Kind::Flash, name: "uefi".into() },
            Region { start: 0x300, last: 0x3ff, kind: Kind::Device, name: "timer".into() },
        ];
        let shown = memory_map(&regions);
        assert!(shown.starts_with("Mapped physical addresses  1 KiB"));
        assert!(!shown.contains("overlap"));
        for expected in ["RAM  main", "ROM  boot", "flash  uefi", "device  timer"] {
            assert!(shown.contains(expected), "{shown}");
        }
    }

    #[test]
    fn pci_devices_include_identity_location_and_bars() {
        let listed = [serde_json::json!({
            "bus": 0,
            "slot": 2,
            "function": 0,
            "class_info": { "class": 0x0300, "desc": "VGA compatible controller" },
            "id": { "vendor": 0x1234, "device": 0x1111 },
            "qdev_id": "video0",
            "regions": [
                { "bar": 0, "type": "memory", "address": 0xfd00_0000_u64, "size": 0x0100_0000_u64 },
                { "bar": 1, "type": "memory", "address": 0, "size": 0x1000 }
            ]
        })];
        let shown = devices(&listed);
        assert!(shown.contains("00:02.0  1234:1111"), "{shown}");
        assert!(shown.contains("VGA compatible controller  video0"), "{shown}");
        assert!(shown.contains("BAR 0 0xfd000000+0x1000000"), "{shown}");
        assert!(!shown.contains("BAR 1"), "{shown}");
    }

    #[test]
    fn pci_devices_explain_empty_non_pci_machines() {
        assert!(devices(&[]).contains("memory map"));
    }

    #[test]
    fn hardware_property_text_handles_values_and_children() {
        let value = Property { name: "ram-size".into(), kind: "uint64".into(), value: Value::from(4_294_967_296u64) };
        let child = Property { name: "peripheral".into(), kind: "child<container>".into(), value: Value::Null };
        assert_eq!(property_text(&value), "ram-size  uint64 = 4294967296");
        assert_eq!(property_text(&child), "peripheral  child<container>");
    }

    #[test]
    fn inspector_defaults_to_bounded_detailed_reads() {
        let inspector = Inspector::default();
        assert_eq!(inspector.read_length, 256);
        assert_eq!(inspector.access_width, 1);
        assert_eq!(inspector.instruction_count, 24);
    }
}
