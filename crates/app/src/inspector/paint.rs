//! What the Hardware Inspector looks like.

mod explore;
mod extract;
mod programs;

use std::time::Instant;

use emupilot_core::hardware::{Kind, Region, can_change_register};
use emupilot_core::model::Arch;
use emupilot_core::vm::Power;

use super::hex::{GLOW, Hex, ROW};
use super::{Grid, Inspector, PAGES, Page, Spot, State, flags, privilege};
use crate::gfx::{Align, Canvas, Color, Font, Rect};
use crate::icons::Icon;
use crate::surface::{Target, color};

const RED: Color = 0xFF8F86;
const KINDS: [(Kind, &str, Color); 4] = [
    (Kind::Ram, "RAM", color::ACCENT),
    (Kind::Rom, "ROM", 0xE88BC4),
    (Kind::Flash, "Flash", 0xA3ACFF),
    (Kind::Device, "Devices", 0x5F86B5),
];

fn color_of(kind: Kind) -> Color {
    KINDS.iter().find(|k| k.0 == kind).map_or(color::FADED, |k| k.2)
}

/// `amount` runs from 0, which hides the color, to 1.
fn see_through(color: Color, amount: f32) -> Color {
    ((amount * 254.0) as u32 + 1).min(255) << 24 | color
}

pub(super) fn size_text(bytes: u64) -> String {
    let units = [(30, "GB"), (20, "MB"), (10, "KB")];
    let unit = units.into_iter().find(|(shift, _)| bytes >> shift > 0);
    let Some((shift, unit)) = unit else { return format!("{bytes} byte{}", if bytes == 1 { "" } else { "s" }) };
    let text = format!("{:.1}", bytes as f64 / (1u64 << shift) as f64);
    format!("{} {unit}", text.trim_end_matches(".0"))
}

/// The regions as widths next to each other. Real proportions would leave nothing of the devices to see.
fn widths(map: &[Region], room: f32, least: f32) -> Vec<f32> {
    let weight = |r: &Region| {
        let size = ((r.last - r.start).max(1) as f32).log2();
        (size - 11.0).max(1.0) * if r.kind == Kind::Ram { 4.0 } else { 1.0 }
    };
    let least = least.min(room / map.len().max(1) as f32);
    let spare = room - least * map.len() as f32;
    let total: f32 = map.iter().map(weight).sum();
    map.iter().map(|r| least + spare * weight(r) / total).collect()
}

struct Painter<'a> {
    i: &'a Inspector,
    c: &'a Canvas,
    s: &'a State,
    arch: Arch,
    is_emulated: bool,
    cpus: u32,
    now: Instant,
}

impl Inspector {
    pub(super) fn paint(&self) {
        let status = self.vm.status();
        let s = self.state.borrow();
        let now = Instant::now();
        Canvas::paint(&self.surface.canvas, self.hwnd(), |c| {
            self.surface.begin();
            self.grid.set(Grid::default());
            let p = Painter {
                i: self,
                c,
                s: &s,
                arch: status.config.arch,
                is_emulated: self.is_emulated(),
                cpus: status.config.cpu.total(),
                now,
            };
            p.window(&status.config.name);
        });
    }
}

impl Painter<'_> {
    fn window(&self, name: &str) {
        let c = self.c;
        c.clear(color::PAGE);
        let (top, side, bottom) = (c.u(56.0), c.u(150.0), c.u(42.0));
        self.header(Rect::new(0.0, 0.0, c.width, top), name);
        self.rail(Rect::new(0.0, top, side, c.height - top));
        let middle = Rect::new(side, top, c.width - side, c.height - top - bottom);
        if self.s.is_on() {
            let pad = c.u(16.0);
            let body = Rect::new(middle.x + pad, middle.y + pad, middle.w - 2.0 * pad, middle.h - 1.5 * pad);
            match self.s.page {
                Page::Explore => self.explore(body),
                Page::Programs => self.programs(body),
                Page::Changes => self.changes(body),
                Page::Processor => self.processor(body),
                Page::Memory => self.memory(body),
                Page::Devices => self.devices(body),
                Page::Firmware => self.firmware(body),
            }
        } else {
            self.nothing(middle);
        }
        self.footer(Rect::new(side, c.height - bottom, c.width - side, bottom));
        if self.s.page != Page::Programs {
            self.sheet(middle);
        }
    }

    fn nothing(&self, r: Rect) {
        let c = self.c;
        let size = c.u(48.0);
        let y = (r.y + r.h / 2.0 - c.u(60.0)).floor();
        c.icon(Icon::Cpu, (r.x + (r.w - size) / 2.0).floor(), y, size, true);
        let line = Rect::new(r.x, y + c.u(58.0), r.w, c.u(24.0));
        c.text(self.s.power.label(), line, Font::Heading, color::HEADING, Align::Center);
        if matches!(self.s.power, Power::Off | Power::Suspended) {
            let text = "Power it on to look at its hardware.";
            c.text(text, Rect { y: line.bottom(), ..line }, Font::Normal, color::MUTED, Align::Center);
        }
    }

    // ---- Parts ---------------------------------------------------------------------------------------

    fn is_hot(&self, spot: &Spot) -> bool {
        self.i.surface.is_hot(&Target::Inspect(spot.clone()))
    }

    fn add(&self, r: Rect, spot: Spot, tip: impl Into<String>) {
        self.i.surface.add(r, Target::Inspect(spot), tip);
    }

    /// Whether a button is lit, and whether it reacts. In a window that only looks, one that would change
    /// something reacts by saying so.
    fn is_able(&self, spot: &Spot) -> (bool, bool) {
        match spot {
            Spot::Lock | Spot::Refresh | Spot::Discard => (self.s.is_on(), self.s.is_on()),
            _ if spot.changes() => (self.s.may_change(), self.s.is_ready()),
            _ => (self.s.is_ready(), self.s.is_ready()),
        }
    }

    fn button_width(&self, icon: Option<Icon>, label: &str) -> f32 {
        self.c.measure(label, Font::Bold) + self.c.u(if icon.is_some() { 42.0 } else { 24.0 })
    }

    /// A button that starts at `x`, which moves past it.
    fn button(&self, x: &mut f32, y: f32, icon: Option<Icon>, label: &str, spot: Spot, tip: &str) {
        let c = self.c;
        let area = Rect::new(*x, y, self.button_width(icon, label), c.u(28.0));
        *x += area.w + c.u(6.0);
        let (lit, reacts) = self.is_able(&spot);
        let target = Target::Inspect(spot.clone());
        let fill = if reacts && self.i.surface.is_pressed(&target) {
            color::PRESSED
        } else if lit && self.is_hot(&spot) {
            color::HOVER
        } else {
            color::TAB
        };
        c.round(area, 4.0, fill);
        let mut text = area;
        let mut align = Align::Center;
        if let Some(icon) = icon {
            let size = c.u(16.0);
            c.icon(icon, area.x + c.u(10.0), area.y + ((area.h - size) / 2.0).floor(), size, !lit);
            text = Rect::new(area.x + c.u(32.0), area.y, area.w - c.u(32.0), area.h);
            align = Align::Left;
        }
        c.text(label, text, Font::Bold, if lit { color::TEXT } else { color::FADED }, align);
        if reacts {
            self.add(area, spot, tip);
        }
    }

    /// Something to pick that shows whether it is picked.
    fn chip(&self, area: Rect, label: &str, chosen: bool, spot: Option<Spot>, tip: &str) {
        let c = self.c;
        let hot = spot.as_ref().is_some_and(|s| self.is_hot(s));
        let fill = if chosen {
            color::ACCENT
        } else if hot {
            color::HOVER
        } else {
            color::TAB
        };
        c.round(area, 4.0, fill);
        let text = if chosen {
            color::PAGE
        } else if spot.is_some() {
            color::TEXT
        } else {
            color::FADED
        };
        c.text(label, area, if chosen { Font::Bold } else { Font::Normal }, text, Align::Center);
        if let Some(spot) = spot {
            self.add(area, spot, tip);
        }
    }

    fn title(&self, r: Rect, text: &str) -> f32 {
        let h = self.c.u(24.0);
        self.c.text(text, Rect { h, ..r }, Font::Heading, color::HEADING, Align::Left);
        r.y + h
    }

    fn text_right(&self, text: &str, r: Rect, font: Font, color: Color) {
        let w = self.c.measure(text, font).min(r.w);
        self.c.text(text, Rect::new(r.right() - w, r.y, w, r.h), font, color, Align::Left);
    }

    /// Width of one character where all have the same.
    fn cell(&self) -> f32 {
        self.c.measure(&"0".repeat(100), Font::Mono) / 100.0
    }

    fn mono(&self, text: &str, x: f32, y: f32, h: f32, color: Color) {
        let w = self.cell() * (text.chars().count() + 1) as f32;
        self.c.text(text, Rect::new(x, y, w, h), Font::Mono, color, Align::Left);
    }

    /// A number with all its digits, of which those that say nothing stay in the background.
    fn number(&self, value: u64, digits: usize, x: f32, y: f32, h: f32, color: Color) {
        let text = format!("{value:0digits$x}");
        let zeros = (text.len() - text.trim_start_matches('0').len()).min(text.len() - 1);
        self.mono(&text[..zeros], x, y, h, see_through(color::FADED, 0.45));
        self.mono(&text[zeros..], x + self.cell() * zeros as f32, y, h, color);
    }

    // ---- Around the page -----------------------------------------------------------------------------

    fn header(&self, r: Rect, name: &str) {
        let (c, s) = (self.c, self.s);
        c.fill(r, color::BAR);
        let line = c.u(if s.unlocked { 2.0 } else { 1.0 }).max(1.0);
        let shade = if s.unlocked { color::AMBER } else { color::LINE };
        c.fill(Rect::new(r.x, r.bottom() - line, r.w, line), shade);

        let y = r.y + c.u(14.0);
        let (lock, label) = match s.unlocked {
            true => (Icon::Unlocked, "Changes Allowed"),
            false => (Icon::Lock, "Allow Changes"),
        };
        let mut x = r.right() - c.u(16.0) - self.button_width(Some(lock), label);
        let left = x;
        if s.unlocked {
            let w = self.button_width(Some(lock), label);
            let edge = c.u(1.0).max(1.0);
            c.round(Rect::new(x, y, w, c.u(28.0)).inset(-edge), 4.0, color::AMBER);
        }
        let tip = match s.unlocked {
            true => "Go back to only looking (Ctrl+L)",
            false => {
                "Let this window change registers, memory and devices. That can crash the guest or damage its data. (Ctrl+L)"
            }
        };
        self.button(&mut x, y, Some(lock), label, Spot::Lock, tip);

        let paused = s.is_paused();
        let (icon, label) = if paused { (Icon::Play, "Resume") } else { (Icon::Pause, "Pause") };
        let mut buttons = vec![(icon, label, Spot::Pause, "Pause or resume the virtual machine (F8)")];
        if self.i.can_step() {
            buttons.push((Icon::Step, "Step", Spot::Step, "Execute one instruction (F10)"));
        }
        buttons.push((Icon::Refresh, "Refresh", Spot::Refresh, "Look at everything again (F5)"));
        let gap = c.u(6.0);
        let widths: f32 = buttons.iter().map(|b| self.button_width(Some(b.0), b.1) + gap).sum();
        let start = left - c.u(12.0) - widths;
        let mut x = start;
        for (icon, label, spot, tip) in buttons {
            self.button(&mut x, y, Some(icon), label, spot, tip);
        }

        let dot = c.u(10.0);
        let shade = match s.power {
            Power::Running => color::ACCENT,
            Power::Paused => color::AMBER,
            _ => color::FADED,
        };
        c.round(Rect::new(r.x + c.u(18.0), r.y + c.u(16.0), dot, dot), 5.0, shade);
        let text = Rect::new(r.x + c.u(38.0), r.y + c.u(9.0), (start - c.u(50.0)).max(0.0), c.u(22.0));
        c.text(name, text, Font::Heading, color::HEADING, Align::Left);
        let how = if self.is_emulated { "emulated" } else { "accelerated" };
        let state = if s.is_on() { format!("{}, {how}", self.arch.label()) } else { self.arch.label().into() };
        let state = format!("{}, {state}", s.power.label());
        c.text(
            &state,
            Rect { y: text.bottom() - c.u(2.0), h: c.u(18.0), ..text },
            Font::Small,
            color::MUTED,
            Align::Left,
        );
    }

    fn rail(&self, r: Rect) {
        let c = self.c;
        c.fill(r, color::WINDOW);
        c.fill(Rect::new(r.right() - 1.0, r.y, 1.0, r.h), color::LINE);
        let mut y = r.y + c.u(10.0);
        for (index, page) in PAGES.into_iter().enumerate() {
            let (icon, label) = match page {
                Page::Explore => (Icon::Compass, "Explore"),
                Page::Programs => (Icon::Seamless, "Programs"),
                Page::Processor => (Icon::Cpu, "Processor"),
                Page::Memory => (Icon::Memory, "Memory"),
                Page::Devices => (Icon::Board, "Devices"),
                Page::Firmware => (Icon::Firmware, "Firmware"),
                Page::Changes => (Icon::SnapRevert, "Changes"),
            };
            let row = Rect::new(r.x, y, r.w - 1.0, c.u(40.0));
            let spot = Spot::Page(page);
            if self.s.page == page {
                c.fill(row, color::TAB);
                c.fill(Rect { w: c.u(3.0), ..row }, color::ACCENT);
            } else if self.is_hot(&spot) {
                c.fill(row, color::BAR);
            }
            let size = c.u(20.0);
            c.icon(icon, row.x + c.u(16.0), row.y + ((row.h - size) / 2.0).floor(), size, false);
            let (font, shade) = match self.s.page == page {
                true => (Font::Bold, color::HEADING),
                false => (Font::Normal, color::TEXT),
            };
            let text = Rect::new(row.x + c.u(46.0), row.y, row.w - c.u(50.0), row.h);
            c.text(label, text, font, shade, Align::Left);
            self.add(row, spot, format!("Ctrl+{}", index + 1));
            y += row.h;
        }
    }

    fn footer(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        c.fill(r, color::BAR);
        c.fill(Rect::new(r.x, r.y, r.w, c.u(1.0).max(1.0)), color::LINE);
        let mut right = r.right() - c.u(16.0);
        let staged = s.staged();
        if staged > 0 && s.is_on() {
            let (write, discard) = ("Write", "Discard");
            let y = r.y + c.u(7.0);
            let width = self.button_width(None, write) + self.button_width(None, discard) + c.u(6.0);
            let mut x = right - width;
            self.button(&mut x, y, None, write, Spot::Write, "Write all of it together (Enter)");
            self.button(&mut x, y, None, discard, Spot::Discard, "Forget what was not written (Esc)");
            let what = if s.page == Page::Explore { "change" } else { "byte" };
            let text = format!("{staged} {what}{} to write", if staged == 1 { "" } else { "s" });
            let area = Rect::new(r.x, r.y, right - width - c.u(12.0) - r.x, r.h);
            self.text_right(&text, area, Font::Bold, color::AMBER);
            right = area.right() - c.measure(&text, Font::Bold) - c.u(12.0);
        }
        let area = Rect::new(r.x + c.u(16.0), r.y, right - r.x - c.u(16.0), r.h);
        let (text, shade) = match &s.busy {
            Some(what) => (format!("{what}..."), color::ACCENT),
            None => (s.message.clone(), if s.is_problem { RED } else { color::MUTED }),
        };
        if c.measure(&text, Font::Small) > area.w {
            let area = Rect::new(area.x, area.y + c.u(6.0), area.w, area.h - c.u(8.0));
            c.text(&text, area, Font::Small, shade, Align::Wrap);
        } else {
            c.text(&text, area, Font::Small, shade, Align::Left);
        }
    }

    // ---- Processor -----------------------------------------------------------------------------------

    fn processor(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let mut x = r.x;
        let label = Rect::new(x, r.y, c.u(34.0), c.u(26.0));
        c.text("CPU", label, Font::Bold, color::MUTED, Align::Left);
        x += label.w;
        let step = c.u(34.0).min((r.w - label.w) / self.cpus as f32);
        for cpu in 0..self.cpus {
            let area = Rect::new(x, r.y, step - c.u(4.0).min(step / 4.0), label.h);
            self.chip(area, &cpu.to_string(), s.cpu == cpu, Some(Spot::Cpu(cpu)), &format!("Show processor {cpu}"));
            x += step;
        }
        let Some(registers) = &s.registers else { return };

        let y = label.bottom() + c.u(14.0);
        let levels = match self.arch {
            Arch::Aarch64 => [
                (0, "EL0", "Applications"),
                (1, "EL1", "Kernel"),
                (2, "EL2", "Hypervisor"),
                (3, "EL3", "Secure firmware"),
            ],
            Arch::X86_64 => [
                (3, "Ring 3", "Applications"),
                (2, "Ring 2", "Rarely used"),
                (1, "Ring 1", "Rarely used"),
                (0, "Ring 0", "Kernel"),
            ],
        };
        let current = privilege(self.arch, registers);
        let (w, h) = (c.u(112.0), c.u(42.0));
        let mut x = r.x;
        for (level, name, who) in levels {
            let area = Rect::new(x, y, w - c.u(3.0), h);
            let is_current = current == Some(level);
            c.round(area, 4.0, if is_current { color::ACCENT } else { color::BAR });
            let half = Rect::new(area.x + c.u(10.0), area.y + c.u(4.0), area.w - c.u(12.0), c.u(18.0));
            let (first, second) = match is_current {
                true => (color::PAGE, color::PAGE),
                false => (color::MUTED, color::FADED),
            };
            c.text(name, half, Font::Bold, first, Align::Left);
            c.text(who, Rect { y: half.bottom() - c.u(1.0), ..half }, Font::Small, second, Align::Left);
            x += w;
        }
        x += c.u(14.0);
        for (name, meaning, set) in flags(self.arch, registers) {
            let area = Rect::new(x, y + c.u(9.0), c.u(28.0), c.u(24.0));
            c.round(area, 4.0, if set { color::PRESSED } else { color::BAR });
            let shade = if set { color::HEADING } else { see_through(color::FADED, 0.6) };
            c.text(name, area, Font::Bold, shade, Align::Center);
            // Nothing happens on a click, but the letters need an explanation.
            self.add(area, Spot::Hex, format!("{meaning}: {}", if set { "yes" } else { "no" }));
            x += area.w + c.u(4.0);
        }

        let y = y + h + c.u(16.0);
        let cell = self.cell();
        let left = (cell * 54.0 + c.u(20.0)).min(r.w * 0.55).round();
        self.registers(Rect::new(r.x, y, left, r.bottom() - y));
        let x = r.x + left + c.u(20.0);
        self.code(Rect::new(x, y, r.right() - x, r.bottom() - y));
    }

    fn registers(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let Some(registers) = &s.registers else { return };
        let top = self.title(r, "Registers") + c.u(4.0);
        let (row, cell) = (c.u(22.0), self.cell());
        let rows = registers.values.len().div_ceil(2);
        let visible = (((r.bottom() - top) / row) as usize).max(1);
        self.i.most.set(rows.saturating_sub(visible));
        let first = s.scroll.min(rows.saturating_sub(visible));
        let width = (r.w / 2.0).floor();
        for (index, (name, value)) in registers.values.iter().enumerate() {
            let (line, column) = (index % rows, index / rows);
            if line < first || line >= first + visible {
                continue;
            }
            let area = Rect::new(r.x + width * column as f32, top + row * (line - first) as f32, width - c.u(4.0), row);
            let spot = Spot::Register(name.clone());
            if let Some(since) = s.changed.get(name) {
                let age = self.now.saturating_duration_since(*since).as_secs_f32() / GLOW.as_secs_f32();
                c.round(area, 3.0, see_through(color::ACCENT, 0.35 * (1.0 - age).max(0.0)));
            }
            let can_change = self.is_emulated && can_change_register(self.arch, name);
            if can_change && self.is_hot(&spot) {
                c.round(area, 3.0, color::HOVER);
            }
            self.mono(name, area.x + c.u(6.0), area.y, row, color::MUTED);
            let digits = if *value > u32::MAX as u64 || width > cell * 26.0 { 16 } else { 8 };
            self.number(*value, digits, area.x + c.u(6.0) + cell * 8.0, area.y, row, color::TEXT);
            let tip = match (can_change, self.is_emulated) {
                (true, _) => format!("Change {name}"),
                (_, true) => format!("{name} cannot be changed from outside"),
                _ => "Registers can only be changed on an emulated processor".into(),
            };
            self.add(area, if can_change { spot } else { Spot::Hex }, tip);
        }
    }

    fn code(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let top = self.title(r, "Next Instructions") + c.u(4.0);
        let area = Rect::new(r.x, top, r.w, r.bottom() - top);
        let note = |text: &str| {
            c.round(area, 4.0, color::WINDOW);
            c.text(text, area.inset(c.u(14.0)), Font::Normal, color::MUTED, Align::Wrap);
        };
        let lines = match &s.code {
            _ if !s.is_paused() => return note("Pause the virtual machine to see what this processor is executing."),
            Err(e) => return note(e),
            Ok(lines) if lines.is_empty() => return note("Looking..."),
            Ok(lines) => lines,
        };
        c.round(area, 4.0, color::WINDOW);
        let (row, cell) = (c.u(21.0), self.cell());
        let visible = ((area.h - c.u(12.0)) / row) as usize;
        for (index, line) in lines.iter().take(visible).enumerate() {
            let area = Rect::new(area.x + c.u(6.0), area.y + c.u(6.0) + row * index as f32, area.w - c.u(12.0), row);
            let spot = Spot::Line(line.address);
            if index == 0 {
                c.round(area, 3.0, see_through(color::ACCENT, 0.18));
                c.fill(Rect { w: c.u(3.0), ..area }, color::ACCENT);
            } else if self.i.can_step() && self.is_hot(&spot) {
                c.round(area, 3.0, color::HOVER);
            }
            let x = area.x + c.u(10.0);
            self.mono(&format!("{:x}", line.address), x, area.y, row, color::FADED);
            // The bytes of an instruction come first, at least two spaces apart from it.
            let text = line.text.split_once("  ").map_or(line.text.as_str(), |(_, text)| text.trim());
            let x = x + cell * 18.0;
            let shade = if index == 0 { color::HEADING } else { color::TEXT };
            let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            c.text(&text, Rect::new(x, area.y, area.right() - x, row), Font::Mono, shade, Align::Left);
            if index > 0 && self.i.can_step() {
                self.add(area, spot, "Run until a processor gets here");
            }
        }
    }

    // ---- Memory --------------------------------------------------------------------------------------

    fn memory(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let strip = Rect::new(r.x, r.y, r.w, c.u(34.0));
        self.map(strip);
        let mut x = r.x;
        let line = Rect::new(x, strip.bottom() + c.u(5.0), 0.0, c.u(18.0));
        for (_, name, shade) in KINDS.into_iter().filter(|k| s.map.iter().any(|r| r.kind == k.0)) {
            let side = c.u(9.0);
            c.round(Rect::new(x, line.y + c.u(5.0), side, side), 2.0, shade);
            let w = c.measure(name, Font::Small);
            c.text(name, Rect::new(x + side + c.u(5.0), line.y, w, line.h), Font::Small, color::MUTED, Align::Left);
            x += side + w + c.u(18.0);
        }

        let y = line.bottom() + c.u(10.0);
        let mut x = r.x;
        for (spot, label, chosen, tip) in [
            (Spot::Physical, "Physical", !s.virtually, "Addresses of the machine"),
            (
                Spot::Virtual,
                "Virtual",
                s.virtually && s.seen.is_none(),
                "Addresses as the chosen processor sees them right now",
            ),
        ] {
            let area = Rect::new(x, y, c.u(70.0), c.u(28.0));
            // The page tables of an accelerated PC are out of reach.
            let reacts = spot == Spot::Physical || self.i.can_step();
            self.chip(area, label, chosen, reacts.then_some(spot), tip);
            x += area.w + c.u(2.0);
        }
        x += c.u(10.0);
        let tip = "Choose a program that runs in the guest, to see its memory or what it unpacks (Ctrl+P)";
        self.button(&mut x, y, None, "Programs...", Spot::Programs, tip);
        self.button(&mut x, y, None, "Go To...", Spot::GoTo, "Show an address or where a register points (Ctrl+G)");
        self.button(&mut x, y, Some(Icon::Search), "Find...", Spot::Find, "Find text or bytes in memory (Ctrl+F)");
        if s.matches.len() > 1 {
            self.button(&mut x, y, None, "Next", Spot::FindNext, "Show the next match (F3)");
        }
        self.button(&mut x, y, None, "Explain", Spot::Explain, "Show what is at the cursor in words (Ctrl+E)");
        if let Some(about) = &s.about {
            let mut text = about.name.clone();
            if s.virtually {
                text += &format!(", physical {:#x}", about.physical);
            }
            if let Some(seen) = &s.seen {
                text = format!("Memory of {}: {text}", seen.name);
            }
            let area = Rect::new(x + c.u(8.0), y, r.right() - x - c.u(8.0), c.u(28.0));
            self.text_right(&text, area, Font::Normal, color::MUTED);
        }

        let y = y + c.u(28.0) + c.u(8.0);
        let y = self.selection(Rect::new(r.x, y, r.w, c.u(28.0))) + c.u(10.0);
        let body = Rect::new(r.x, y, r.w, r.bottom() - y);
        if s.on_device() && s.memory.bytes.is_empty() {
            return self.untouched(body);
        }
        let used = self.hex(body, &s.memory, 16, 0);
        let panel = Rect::new(body.x + used + c.u(20.0), y, body.w - used - c.u(20.0), body.h);
        if panel.w >= c.u(170.0) {
            self.meanings(panel);
        }
    }

    /// Stands in for the registers of a device that nobody has asked to read.
    fn untouched(&self, r: Rect) {
        let c = self.c;
        c.round(r, 4.0, color::WINDOW);
        let name = self.s.about.as_ref().map_or("", |a| a.name.as_str());
        let y = r.y + (r.h / 2.0 - c.u(60.0)).max(c.u(10.0));
        let line = Rect::new(r.x, y, r.w, c.u(24.0));
        c.text(&format!("{name} is a device"), line, Font::Heading, color::HEADING, Align::Center);
        let line = Rect { y: line.bottom(), ..line };
        let text = "Reading its registers can change what it does, so that only happens when you ask for it.";
        c.text(text, line, Font::Normal, color::MUTED, Align::Center);
        let label = "Read Registers";
        let mut x = (r.x + (r.w - self.button_width(None, label)) / 2.0).floor();
        self.button(
            &mut x,
            line.bottom() + c.u(12.0),
            None,
            label,
            Spot::ReadDevice,
            "Read the registers from here on once",
        );
    }

    fn map(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        c.round(r, 4.0, color::WINDOW);
        let r = r.inset(c.u(3.0));
        let here = s.about.as_ref().map(|a| a.physical);
        let mut x = r.x;
        for (region, w) in s.map.iter().zip(widths(&s.map, r.w, c.u(4.0))) {
            let area = Rect::new(x, r.y, w - (w / 4.0).min(c.k.floor().max(1.0)), r.h);
            x += w;
            let spot = Spot::Place(region.start);
            let is_here = here.is_some_and(|a| region.start <= a && a <= region.last);
            let shade = color_of(region.kind);
            let amount = if is_here || self.is_hot(&spot) { 1.0 } else { 0.55 };
            c.fill(area, see_through(shade, amount));
            if is_here {
                c.fill(Rect::new(area.x, r.bottom(), area.w, c.u(3.0)), color::HEADING);
            }
            let size = size_text((region.last - region.start).saturating_add(1));
            let label = format!("{size} {}", region.name);
            if c.measure(&label, Font::Small) + c.u(12.0) < area.w {
                let text = if is_here { color::PAGE } else { color::HEADING };
                c.text(&label, area, Font::Small, text, Align::Center);
            }
            self.add(area, spot, format!("{}: {size} at {:#x} to {:#x}", region.name, region.start, region.last));
        }
    }

    /// The bytes at the cursor as numbers and text.
    fn meanings(&self, r: Rect) {
        let c = self.c;
        let hex = &self.s.memory;
        let y = self.title(r, "At the Cursor");
        let line = Rect::new(r.x, y, r.w, c.u(20.0));
        self.mono(&format!("{:#x}", hex.cursor), line.x, line.y, line.h, color::LINK);
        let mut y = line.bottom() + c.u(8.0);
        for width in [1, 2, 4, 8] {
            let Some(value) = hex.number(width) else { break };
            let label = Rect::new(r.x, y, r.w, c.u(18.0));
            c.text(&format!("{} bits", width * 8), label, Font::Small, color::FADED, Align::Left);
            let digits = width as usize * 2;
            self.number(value, digits, r.x, label.bottom(), c.u(18.0), color::TEXT);
            let x = r.x + self.cell() * (digits + 2) as f32;
            let decimal = value.to_string();
            // Next to it when there is room, and otherwise not at all.
            if self.cell() * decimal.len() as f32 <= r.right() - x {
                self.mono(&decimal, x, label.bottom(), c.u(18.0), color::MUTED);
            }
            y = label.bottom() + c.u(24.0);
        }
    }

    /// Bytes in rows, with an address of so many `digits` in front and characters behind. Returns the width.
    fn hex(&self, r: Rect, hex: &Hex, digits: usize, skipped: usize) -> f32 {
        let c = self.c;
        let (cell, row) = (self.cell(), c.u(21.0));
        let pad = c.u(12.0);
        let bytes = r.x + pad + cell * (digits + 3) as f32;
        let text = bytes + cell * 51.0;
        let width = text + cell * 16.0 + pad - r.x;
        let area = Rect { w: width, ..r };
        c.round(area, 4.0, color::WINDOW);
        let head = "00 01 02 03 04 05 06 07  08 09 0a 0b 0c 0d 0e 0f ";
        self.mono(head, bytes, r.y + c.u(4.0), row, see_through(color::FADED, 0.6));
        let top = r.y + c.u(8.0) + row;
        let rows = (((r.bottom() - top - c.u(4.0)) / row) as usize).max(1);
        if self.s.page == Page::Memory { &self.i.rows } else { &self.i.other_rows }.set(rows);
        let skipped = skipped.min(hex.bytes.len().div_ceil(ROW).saturating_sub(rows));
        let base = hex.base + (skipped * ROW) as u64;
        let inside = Rect::new(area.x, top, area.w, row * rows as f32);
        self.i.grid.set(Grid { area: inside, bytes, text, cell, row, base });
        // The gap in the middle makes columns easier to count.
        let column = |i: usize| bytes + cell * (i * 3 + (i >= 8) as usize) as f32;

        // Reuse the three color layers across rows. No per-byte formatting allocations.
        let mut layers = [const { (String::new(), String::new()) }; 3];
        for (line, chunk) in hex.bytes.chunks(ROW).skip(skipped).take(rows).enumerate() {
            let y = top + row * line as f32;
            let first = base.wrapping_add((line * ROW) as u64);
            self.number(first, digits, r.x + pad, y, row, color::MUTED);
            // Characters of one color are drawn together, which is much faster than each on its own.
            if let Some((from, to)) = hex.selection().filter(|s| s.1 >= first && s.0 <= first.saturating_add(15)) {
                let (from, to) = (from.saturating_sub(first) as usize, (to - first).min(15) as usize);
                let (left, right) = (column(from) - cell * 0.4, column(to) + cell * 2.4);
                let shade = see_through(color::ACCENT, 0.28);
                c.fill(Rect::new(left, y, right - left, row), shade);
                c.fill(Rect::new(text + cell * from as f32, y, cell * (to + 1 - from) as f32, row), shade);
            }
            let shades = [color::TEXT, see_through(color::FADED, 0.5), color::AMBER];
            for (numbers, letters) in &mut layers {
                numbers.clear();
                letters.clear();
            }
            for (i, byte) in chunk.iter().enumerate() {
                let address = first.wrapping_add(i as u64);
                let staged = hex.staged.get(&address);
                let value = *staged.unwrap_or(byte);
                let is_staged = staged.is_some();
                let (at, letter) = (Rect::new(column(i) - cell * 0.4, y, cell * 2.8, row), text + cell * i as f32);
                let glow = hex.glow((skipped + line) * ROW + i, self.now);
                let tint = match (is_staged, glow > 0.0) {
                    (true, _) => Some(see_through(color::AMBER, 0.2)),
                    (_, true) => Some(see_through(color::ACCENT, 0.45 * glow)),
                    _ => None,
                };
                if let Some(tint) = tint {
                    c.fill(Rect { y: y + 1.0, h: row - 2.0, ..at }, tint);
                    c.fill(Rect::new(letter, y + 1.0, cell, row - 2.0), tint);
                }
                if address == hex.cursor {
                    c.fill(at, color::PRESSED);
                    c.frame(at, color::ACCENT);
                    c.fill(Rect::new(letter, y, cell, row), color::PRESSED);
                }
                let printable = (0x20..0x7F).contains(&value);
                let of_byte = if is_staged { 2 } else { (value == 0) as usize };
                let of_letter = if is_staged { 2 } else { !printable as usize };
                for (layer, (numbers, letters)) in layers.iter_mut().enumerate() {
                    if i == 8 {
                        numbers.push(' ');
                    }
                    if layer == of_byte {
                        const DIGITS: &[u8; 16] = b"0123456789abcdef";
                        numbers.push(DIGITS[(value >> 4) as usize] as char);
                        numbers.push(DIGITS[(value & 15) as usize] as char);
                        numbers.push(' ');
                    } else {
                        numbers.push_str("   ");
                    }
                    letters.push(match (layer == of_letter, printable) {
                        (true, true) => value as char,
                        (true, false) => '.',
                        _ => ' ',
                    });
                }
            }
            for ((numbers, letters), shade) in layers.iter().zip(shades) {
                if !numbers.trim().is_empty() {
                    self.mono(numbers.trim_end(), bytes, y, row, shade);
                }
                if !letters.trim().is_empty() {
                    self.mono(letters.trim_end(), text, y, row, shade);
                }
            }
        }
        self.add(inside, Spot::Hex, "");
        width
    }

    // ---- Devices and firmware ------------------------------------------------------------------------

    /// A list to pick from: heading, name and detail of each entry.
    fn list<'t>(&self, r: Rect, title: &str, chosen: usize, items: impl ExactSizeIterator<Item = (&'t str, &'t str)>) {
        let c = self.c;
        let top = self.title(r, title) + c.u(4.0);
        let row = c.u(40.0);
        let visible = (((r.bottom() - top) / row) as usize).max(1);
        let most = items.len().saturating_sub(visible);
        self.i.most.set(most);
        let first = self.s.scroll.min(most);
        for (index, (name, detail)) in items.enumerate().skip(first).take(visible) {
            let area = Rect::new(r.x, top + row * (index - first) as f32, r.w, row - c.u(2.0));
            let spot = Spot::Item(index);
            if index == chosen {
                c.round(area, 4.0, color::TAB);
                c.fill(Rect { w: c.u(3.0), ..area }, color::ACCENT);
            } else if self.is_hot(&spot) {
                c.round(area, 4.0, color::BAR);
            }
            let line = Rect::new(area.x + c.u(12.0), area.y + c.u(2.0), area.w - c.u(16.0), c.u(18.0));
            c.text(name, line, Font::Bold, color::TEXT, Align::Left);
            c.text(detail, Rect { y: line.bottom() - c.u(1.0), ..line }, Font::Small, color::MUTED, Align::Left);
            self.add(area, spot, "");
        }
    }

    /// Splits off the list. Bytes in rows need a fixed width.
    fn beside_list(&self, r: Rect, digits: usize) -> (Rect, Rect) {
        let c = self.c;
        let needed = self.cell() * (digits + 70) as f32 + c.u(24.0);
        let list = (r.w - needed - c.u(20.0)).clamp(c.u(170.0), c.u(300.0)).round();
        let x = r.x + list + c.u(20.0);
        (Rect { w: list, ..r }, Rect::new(x, r.y, r.right() - x, r.h))
    }

    fn devices(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let (list, r) = self.beside_list(r, 3);
        let details: Vec<String> = s.devices.iter().map(|d| format!("{}  {}", d.place, d.detail)).collect();
        let items = s.devices.iter().zip(&details).map(|(d, detail)| (d.name.as_str(), detail.as_str()));
        self.list(list, "PCI Devices", s.device, items);

        let mut x = r.x;
        self.button(
            &mut x,
            r.y,
            None,
            "Raise Interrupt...",
            Spot::Interrupt,
            "Pulse a line of the interrupt controller",
        );
        if self.arch == Arch::X86_64 {
            self.button(&mut x, r.y, None, "Send NMI", Spot::Nmi, "Send the interrupt that cannot be masked");
        }
        let Some(device) = s.devices.get(s.device) else { return };
        self.button(&mut x, r.y, None, "Explain", Spot::Explain, "Show this device in words (Ctrl+E)");
        self.extract_button(&mut x, r.y);
        let mut y = r.y + c.u(28.0) + c.u(14.0);
        y = self.title(Rect { y, ..r }, &device.name);
        c.text(&details[s.device], Rect::new(r.x, y, r.w, c.u(20.0)), Font::Normal, color::MUTED, Align::Left);
        y += c.u(24.0);
        for bar in &device.bars {
            let line = Rect::new(r.x, y, r.w, c.u(20.0));
            let label = c.u(50.0);
            c.text(&bar.label, Rect { w: label, ..line }, Font::Normal, color::FADED, Align::Left);
            let text = format!("{} at {:#x}", size_text(bar.size), bar.address);
            let area = Rect::new(line.x + label, y, line.w - label, line.h);
            self.i.surface.link(c, area, &text, Target::Inspect(Spot::Place(bar.address)), s.is_ready());
            y += line.h;
        }
        y = self.title(Rect { y: y + c.u(10.0), ..r }, "Configuration Space") + c.u(4.0);
        if !s.config.bytes.is_empty() {
            self.hex(
                Rect::new(r.x, y, r.w, (r.bottom() - y).min(c.u(21.0) * 17.0 + c.u(16.0))),
                &s.config,
                3,
                s.skipped,
            );
        }
    }

    fn firmware(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let (list, r) = self.beside_list(r, 5);
        let items = s.firmware.iter().map(|p| (p.name.as_str(), p.detail.as_str()));
        self.list(list, "Tables and Variables", s.piece, items);
        let Some(piece) = s.firmware.get(s.piece) else { return };
        let room = self.button_width(None, "Extract As...") + c.u(12.0);
        let y = self.title(Rect { w: r.w - room, ..r }, &piece.name);
        let text = format!("{}, {}", piece.detail, size_text(piece.bytes.len() as u64));
        c.text(&text, Rect::new(r.x, y, r.w - room, c.u(20.0)), Font::Normal, color::MUTED, Align::Left);
        let mut x = r.right() - self.button_width(None, "Extract As...");
        self.extract_button(&mut x, r.y);
        let y = y + c.u(28.0);
        self.hex(Rect::new(r.x, y, r.w, r.bottom() - y), &s.content, 5, s.skipped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_short() {
        let sizes = [size_text(1), size_text(512), size_text(4096), size_text(3 << 19), size_text(4 << 30)];
        assert_eq!(sizes, ["1 byte", "512 bytes", "4 KB", "1.5 MB", "4 GB"]);
    }

    #[test]
    fn every_region_gets_a_place_on_the_map() {
        let region = |start: u64, size: u64, kind| Region { start, last: start + size - 1, kind, name: String::new() };
        let map = [
            region(0, 64 << 20, Kind::Flash),
            region(0x900_0000, 0x1000, Kind::Device),
            region(0x4000_0000, 4 << 30, Kind::Ram),
        ];
        let all = widths(&map, 900.0, 4.0);
        assert!((all.iter().sum::<f32>() - 900.0).abs() < 0.1, "{all:?}");
        assert!(all[1] >= 4.0 && all[1] < all[0] && all[0] < all[2], "{all:?}");
        let crowd: Vec<_> = (0..500).map(|i| region(i << 16, 0x1000, Kind::Device)).collect();
        assert!((widths(&crowd, 900.0, 4.0).iter().sum::<f32>() - 900.0).abs() < 1.0);
        assert!(widths(&[], 900.0, 4.0).is_empty());
    }

    #[test]
    fn colors_never_become_opaque_by_accident() {
        // Without anything in the highest byte, a color hides what is below it.
        assert_eq!(see_through(0x123456, 0.0), 0x0112_3456);
        assert_eq!(see_through(0x123456, 1.0), 0xFF12_3456);
    }
}
