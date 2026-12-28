use super::*;
use emupilot_core::hardware::{Space, parse_address};

#[derive(Default, Clone)]
pub(super) struct Inspector {
    cpu: u32,
    register: String,
    value: String,
    address: String,
    virtual_address: bool,
    bytes: String,
}

#[derive(Clone, Copy)]
pub(super) enum Op {
    Registers,
    Step,
    Set,
    Read,
    Write,
    Code,
    Until,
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
                let bytes = hw.read(space, start, 256, 1)?;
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
                hw.write(space, address()?, &data, 1)?;
                format!("Wrote {} bytes at {:#x}", data.len(), address()?)
            }
            Op::Code => hw.disassemble(space, address()?, 24)?,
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
            ui.add(TextEdit::singleline(&mut form.address).hint_text("Address (0x...)").desired_width(170.));
            ui.checkbox(&mut form.virtual_address, "Virtual address");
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
