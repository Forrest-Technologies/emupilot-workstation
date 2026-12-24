use crate::host::Session;
use android_activity::{AndroidApp, input::MotionAction};
use emupilot_machine::{display::Area, keys};
use fontdue::{Font, Metrics};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default)]
struct Rect(i32, i32, i32, i32);
impl Rect {
    fn hit(self, x: i32, y: i32) -> bool {
        x >= self.0 && y >= self.1 && x < self.0 + self.2 && y < self.1 + self.3
    }
}
const BG: u32 = 0x0c1018;
const PANEL: u32 = 0x1e2939;
const WHITE: u32 = 0xecf2fc;
const MINT: u32 = 0x68e6c0;
const DIM: u32 = 0xa5b4c8;
fn rgba(c: u32) -> u32 {
    0xff000000 | ((c & 255) << 16) | (c & 0xff00) | ((c >> 16) & 255)
}
type Cache = HashMap<(char, i32), (Metrics, Vec<u8>)>;
struct Canvas<'a> {
    pixels: &'a mut [u32],
    stride: usize,
    w: i32,
    h: i32,
    font: &'a Font,
    glyphs: &'a mut Cache,
}
impl Canvas<'_> {
    fn block(&mut self, Rect(x, y, w, h): Rect, r: i32, color: u32) {
        let r = r.min(w / 2).min(h / 2).max(0);
        for row in y.max(0)..(y + h).min(self.h) {
            let dy = (r - (row - y).min(y + h - 1 - row)).max(0);
            let dx = r - ((r * r - dy * dy) as f32).sqrt() as i32;
            let a = (x + dx).max(0);
            let b = (x + w - dx).min(self.w);
            if a < b {
                let start = row as usize * self.stride;
                self.pixels[start + a as usize..start + b as usize].fill(rgba(color));
            }
        }
    }
    fn text(&mut self, s: &str, rect: Rect, size: i32, color: u32, center: bool) {
        let size = size.max(8);
        let len = s.chars().map(|ch| self.font.metrics(ch, size as f32).advance_width).sum::<f32>();
        let mut x = rect.0 as f32 + if center { (rect.2 as f32 - len) * 0.5 } else { 0. };
        let base = rect.1 + rect.3 / 2 + size * 35 / 100;
        for ch in s.chars() {
            let (m, mask) = self.glyphs.entry((ch, size)).or_insert_with(|| self.font.rasterize(ch, size as f32));
            let left = x.round() as i32 + m.xmin;
            if left + m.width as i32 > rect.0 + rect.2 + 1 {
                break;
            }
            for j in 0..m.height {
                let py = base - m.ymin - m.height as i32 + j as i32;
                if !(0..self.h).contains(&py) {
                    continue;
                }
                for i in 0..m.width {
                    let px = left + i as i32;
                    if !(0..self.w).contains(&px) {
                        continue;
                    }
                    let a = mask[j * m.width + i] as u32;
                    let p = &mut self.pixels[py as usize * self.stride + px as usize];
                    let mix = |shift: u32| {
                        ((((rgba(color) >> shift) & 255) * a + ((*p >> shift) & 255) * (255 - a)) / 255) << shift
                    };
                    *p = 0xff000000 | mix(0) | mix(8) | mix(16);
                }
            }
            x += m.advance_width;
        }
    }
}
#[derive(Default)]
pub struct Ui {
    pub vm: Option<Session>,
    pub message: String,
    pub start: bool,
    pub graphics: bool,
    pub library: crate::library::Library,
    pub importing: bool,
    pub ime: Option<bool>,
    menu: bool,
    settings: bool,
    checkpoints: bool,
    checkpoint: usize,
    pub restore: Option<uuid::Uuid>,
    fit: bool,
    operation: Option<std::sync::mpsc::Receiver<String>>,
    notice: String,
    pub dirty: bool,
    paused: bool,
    keyboard: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
    symbols: bool,
    actions: Vec<(Rect, String)>,
    screen: Rect,
    drag: Option<(i32, i32)>,
    armed: Option<Instant>,
    frame: u32,
    glyphs: Cache,
}
impl Ui {
    pub fn loading() -> Self {
        Self { message: "Preparing the virtual machine and its storage.".into(), dirty: true, ..Default::default() }
    }
    pub fn release(&mut self) {
        if self.drag.take().is_some()
            && let Some(vm) = &self.vm
        {
            vm.display.pointer_relative(0, 0, 0);
        }
    }
    pub fn touch(&mut self, act: MotionAction, x: i32, y: i32) {
        if act == MotionAction::Down {
            if let Some((_, s)) = self.actions.iter().find(|(r, _)| r.hit(x, y)) {
                let s = s.clone();
                self.tap(&s);
                self.dirty = true;
                return;
            }
            if self.screen.hit(x, y) {
                self.drag = Some((x, y));
            }
        }
        if act == MotionAction::Cancel || act == MotionAction::PointerDown {
            self.release();
            return;
        }
        if let (Some((prev_x, prev_y)), Some(vm)) = (self.drag, &self.vm) {
            let d = &vm.display;
            let (w, h) = d.size();
            let r = self.screen;
            let buttons = if act == MotionAction::Up { 0 } else { 1 };
            if d.is_absolute() {
                let pos =
                    |v: i32, n: i32, l: usize| ((v.clamp(0, n - 1) as usize) * l / n as usize).min(l.saturating_sub(1));
                d.pointer(pos(x - r.0, r.2, w), pos(y - r.1, r.3, h), buttons);
            } else {
                d.pointer_relative(x - prev_x, y - prev_y, buttons)
            }
            self.drag = if buttons == 0 { None } else { Some((x, y)) };
        }
    }
    pub fn hardware(&mut self, scan: u8, down: bool) {
        if self.graphics {
            if let Some(vm) = &self.vm {
                vm.display.key(scan, false, down);
            }
            return;
        }
        match scan {
            42 | 54 => self.shift = down,
            29 => self.ctrl = down,
            56 => self.alt = down,
            _ if down => {
                let key = match scan {
                    1 => "Esc",
                    14 => "Bksp",
                    15 => "Tab",
                    28 => "Enter",
                    57 => "Space",
                    2..=13 => &"1234567890-="[(scan - 2) as usize..(scan - 1) as usize],
                    16..=27 => &"qwertyuiop[]"[(scan - 16) as usize..(scan - 15) as usize],
                    30..=40 => &"asdfghjkl;'"[(scan - 30) as usize..(scan - 29) as usize],
                    43..=53 => &"\\zxcvbnm,./"[(scan - 43) as usize..(scan - 42) as usize],
                    _ => return,
                };
                let mods = (self.shift, self.ctrl, self.alt);
                self.tap(key);
                (self.shift, self.ctrl, self.alt) = mods;
            }
            _ => {}
        }
        self.dirty = true;
    }
    pub fn android_key(&mut self, k: u32, down: bool) -> bool {
        let scan = match k {
            29..=54 => {
                [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44]
                    [(k - 29) as usize]
            }
            7 => 11,
            8..=16 => k as u8 - 6,
            55 => 51,
            56 => 52,
            59 => 42,
            60 => 54,
            61 => 15,
            62 => 57,
            66 => 28,
            67 => 14,
            69 => 12,
            70 => 13,
            71 => 26,
            72 => 27,
            73 => 43,
            74 => 39,
            75 => 40,
            76 => 53,
            _ => return false,
        };
        self.hardware(scan, down);
        true
    }
    fn tap(&mut self, s: &str) {
        if self.vm.is_none() {
            match s {
                "ARM64" | "x86_64" => {
                    self.library.import_x64 = s == "x86_64";
                    self.importing = true;
                }
                "Cancel" => {
                    self.library.incoming = None;
                }
                "Snapshots" | "Back" => {
                    self.checkpoints = !self.checkpoints;
                    self.checkpoint = 0;
                    self.armed = None;
                }
                "Older" | "Newer" => {
                    let n = self.library.checkpoints().len();
                    if n > 0 {
                        self.checkpoint = (self.checkpoint + if s == "Older" { n - 1 } else { 1 }) % n;
                    }
                    self.armed = None;
                }
                "Restore" => self.armed = Some(Instant::now()),
                "Discard & restore" if self.armed.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) => {
                    if let Some(point) = self.library.checkpoints().get(self.checkpoint) {
                        self.restore = Some(point.id);
                        self.start = true;
                    }
                }
                "Settings" | "Done" => self.settings = !self.settings,
                "Start VM" | "Resume VM" | "Retry" => self.start = true,
                "Dismiss" => {
                    self.message.clear();
                    self.library.failure.clear();
                }
                _ => self.library.change(s),
            }
            return;
        }
        match s {
            "Video" | "Serial" => {
                self.release();
                self.screen = Rect::default();
                self.graphics = !self.graphics;
                return;
            }
            "Type" => {
                self.keyboard = false;
                self.ime = Some(true);
                return;
            }
            "More" | "Close" => {
                self.menu = !self.menu;
                self.ime = Some(false);
                self.keyboard = false;
                return;
            }
            "Fit" | "Read" => {
                self.fit = !self.fit;
                return;
            }
            "Keys" | "Hide" => {
                self.ime = Some(false);
                self.menu = false;
                self.keyboard = !self.keyboard;
                return;
            }
            "Shift" => {
                self.shift = !self.shift;
                return;
            }
            "Ctrl" => {
                self.ctrl = !self.ctrl;
                return;
            }
            "Alt" => {
                self.alt = !self.alt;
                return;
            }
            "123" | "ABC" => {
                self.symbols = !self.symbols;
                return;
            }
            "Stop" => {
                self.armed = Some(Instant::now());
                return;
            }
            _ => {}
        }
        let Some(vm) = &self.vm else { return };
        if matches!(s, "Pause" | "Resume" | "Confirm" | "Snapshot" | "Restart" | "Suspend" | "Shutdown") {
            if self.operation.is_some()
                || (s == "Confirm" && !self.armed.is_some_and(|t| t.elapsed() < Duration::from_secs(4)))
            {
                return;
            }
            self.armed = None;
            let vm = vm.vm.clone();
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            self.operation = Some(rx);
            self.notice = format!("{s}...");
            let action = s.to_owned();
            std::thread::spawn(move || {
                let r = match action.as_str() {
                    "Pause" => vm.pause(),
                    "Resume" => vm.resume(),
                    "Confirm" => vm.power_off(),
                    "Restart" => vm.reset(),
                    "Suspend" => vm.suspend(),
                    "Shutdown" => vm.shut_down_guest(false),
                    _ => vm.take_snapshot(
                        &format!("Checkpoint {}", vm.status().config.snapshots.items.len() + 1),
                        "",
                        false,
                    ),
                };
                let _ = tx.send(match r {
                    Ok(()) => format!("{action} complete"),
                    Err(e) => format!("{e:#}"),
                });
            });
            return;
        }
        if !self.graphics {
            let mut bytes = match s {
                "Enter" => vec![13],
                "Tab" => vec![9],
                "Esc" => vec![27],
                "Bksp" => vec![127],
                "Space" => vec![32],
                "Left" => b"\x1b[D".to_vec(),
                "Right" => b"\x1b[C".to_vec(),
                "Up" => b"\x1b[A".to_vec(),
                "Down" => b"\x1b[B".to_vec(),
                "Del" => b"\x1b[3~".to_vec(),
                _ if s.starts_with('F') => {
                    let n = s[1..].parse::<usize>().unwrap_or_default();
                    if !(1..=12).contains(&n) {
                        return;
                    }
                    format!("\x1b[{}~", [11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24][n - 1]).into_bytes()
                }
                _ if s.len() == 1 => {
                    let mut b = s.as_bytes()[0];
                    if self.shift {
                        b = b"1234567890-=[];'\\,./"
                            .iter()
                            .position(|c| *c == b)
                            .map_or(b.to_ascii_uppercase(), |i| b"!@#$%^&*()_+{}:\"|<>?"[i]);
                    }
                    if self.ctrl {
                        b &= 31;
                    }
                    vec![b]
                }
                _ => return,
            };
            if self.alt {
                bytes.insert(0, 27);
            }
            vm.terminal.send(bytes);
            self.ctrl = false;
            self.alt = false;
            self.shift = false;
            return;
        }
        let code = match s {
            "Bksp" => "backspace",
            "Del" => "delete",
            _ => s,
        };
        if let Some(k) = keys::find(code) {
            let press = |n, down| vm.display.key(n, false, down);
            for (on, n) in [(self.ctrl, 29), (self.alt, 56), (self.shift, 42)] {
                if on {
                    press(n, true)
                }
            }
            vm.display.key(k.scancode, k.extended, true);
            vm.display.key(k.scancode, k.extended, false);
            for (on, n) in [(self.shift, 42), (self.alt, 56), (self.ctrl, 29)] {
                if on {
                    press(n, false)
                }
            }
            self.ctrl = false;
            self.alt = false;
            self.shift = false;
        }
    }

    pub fn paint(&mut self, app: &AndroidApp, font: &Font) {
        if self.armed.is_some_and(|t| t.elapsed() > Duration::from_secs(4)) {
            self.armed = None;
            self.dirty = true
        }
        if let Some(rx) = &self.operation
            && let Ok(text) = rx.try_recv()
        {
            self.notice = text;
            self.operation = None;
            self.dirty = true;
        }
        if let Some(vm) = &self.vm {
            let paused = vm.vm.power() == emupilot_core::vm::Power::Paused;
            if paused != self.paused {
                self.paused = paused;
                self.dirty = true;
            }
        }
        let updates = self.vm.as_ref().map_or(0, |s| {
            if self.graphics {
                s.display.updates()
            } else {
                s.terminal.revision.load(std::sync::atomic::Ordering::Acquire)
            }
        });
        if !self.dirty && self.frame == updates {
            return;
        }
        let Some(win) = app.native_window() else { return };
        let Ok(mut lock) = win.lock(None) else { return };
        let (w, h, stride) = (lock.width() as i32, lock.height() as i32, lock.stride());
        if w < 100
            || h < 100
            || stride < w as usize
            || lock.format() != ndk::hardware_buffer_format::HardwareBufferFormat::R8G8B8A8_UNORM
        {
            return;
        }
        // The locked RGBA surface owns stride * height pixels until the guard posts it.
        let pixels = unsafe { std::slice::from_raw_parts_mut(lock.bits().cast::<u32>(), stride * h as usize) };
        pixels.fill(rgba(BG));
        self.dirty = false;
        self.frame = updates;
        self.actions.clear();
        let mut c = Canvas { pixels, stride, w, h, font, glyphs: &mut self.glyphs };
        let dp = (app.config().density().unwrap_or(320) as f32 / 160.)
            .clamp(1., 5.)
            .min(w as f32 / 300.)
            .min(h as f32 / 270.);
        let u = |v: f32| (v * dp).round() as i32;
        let safe = app.content_rect();
        let left = safe.left.clamp(0, w / 5) + if w > h { u(38.) } else { u(10.) };
        let right = if safe.right > left + w / 2 { safe.right.min(w) } else { w } - u(10.);
        let width = right - left;
        let top = safe.top.clamp(u(48.), h / 5);
        let bottom = if safe.bottom > top + u(110.) { safe.bottom.min(h) } else { h }.min(h - u(32.)) - u(6.);
        let head = u(48.).min(h / 8);
        let running = self.vm.is_some();
        let row = u(48.).min((bottom - top - head) / if self.keyboard { 10 } else { 4 }).max(10);
        let dot = u(9.);
        c.block(Rect(left, top + (head - dot) / 2, dot, dot), dot, if self.paused { 0xffbc82 } else { MINT });
        let title = if running { self.library.selected().name.as_str() } else { "EmuPilot" };
        c.text(title, Rect(left + u(17.), top, width - u(125.), head), u(20.), WHITE, false);
        let label = if self.paused {
            "PAUSED"
        } else if self.graphics {
            "DISPLAY"
        } else if running {
            "TERMINAL"
        } else {
            "WORKSTATION"
        };
        c.text(label, Rect(right - u(108.), top, u(108.), head), u(11.), MINT, true);
        let mut rows: Vec<Vec<&str>> = vec![];
        if running {
            if self.menu {
                rows.push(vec![if self.paused { "Resume" } else { "Pause" }, "Restart", "Shutdown"]);
                rows.push(vec!["Snapshot", "Suspend", if self.armed.is_some() { "Confirm" } else { "Stop" }]);
                rows.push(vec!["Keys", if self.fit { "Read" } else { "Fit" }, "Close"]);
            } else {
                rows.push(vec![
                    "Type",
                    if self.keyboard { "Hide" } else { "Keys" },
                    if self.graphics { "Serial" } else { "Video" },
                    "More",
                ]);
            }
            if self.keyboard {
                rows.push(vec!["Ctrl", "Alt", "Tab", "Esc", "Left", "Up", "Down", "Right"]);
                if self.symbols {
                    rows.push(vec!["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"]);
                    rows.push(vec!["-", "=", "[", "]", ";", "'", "\\", ",", ".", "/"]);
                    rows.push(vec!["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"]);
                } else {
                    rows.push(vec!["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]);
                    rows.push(vec!["a", "s", "d", "f", "g", "h", "j", "k", "l"]);
                    rows.push(vec!["z", "x", "c", "v", "b", "n", "m", ",", ".", "/"]);
                }
                rows.push(vec![if self.symbols { "ABC" } else { "123" }, "Shift", "Space", "Bksp", "Del", "Enter"]);
            }
        } else if !self.library.machines.is_empty()
            && !self.importing
            && !self.message.starts_with("Preparing the virtual machine")
        {
            if !self.message.is_empty() || !self.library.failure.is_empty() {
                rows.push(vec!["Dismiss"])
            } else if self.library.incoming.is_some() {
                rows.push(vec!["Cancel", "ARM64", "x86_64"])
            } else if self.checkpoints {
                if !self.library.checkpoints().is_empty() {
                    rows.push(vec!["Older", "Newer"]);
                    rows.push(vec!["Back", if self.armed.is_some() { "Discard & restore" } else { "Restore" }]);
                } else {
                    rows.push(vec!["Back"]);
                }
            } else if self.settings {
                rows.push(vec!["Snapshots", "Done"])
            } else {
                if self.library.machines.len() > 1 {
                    rows.push(vec!["Previous", "Next"])
                }
                rows.push(vec![
                    "+ New",
                    "Settings",
                    if self.library.selected().frozen(&self.library.dir) { "Resume VM" } else { "Start VM" },
                ]);
            }
        }
        let y0 = bottom - row * rows.len() as i32;
        let available = (y0 - top - head - u(10.)).max(1);
        if let Some(vm) = &self.vm {
            if !self.graphics {
                let parser = vm.terminal.parser.lock().unwrap();
                let term = parser.screen();
                let (cy, cx) = term.cursor_position();
                let cw = if self.fit { width / 80 } else { u(8.8).min(width / 32) }.max(1);
                let cols = (width / cw).clamp(1, 80);
                let rh = if self.fit { (available / 24).min(cw * 2) } else { u(19.) }.max(1);
                let mut lines = Vec::new();
                let mut cursor = 0;
                for row in 0..24u16 {
                    let mut end = (0..80u16)
                        .rev()
                        .find(|&col| term.cell(row, col).is_some_and(|t| t.has_contents()))
                        .map_or(0, |n| i32::from(n) + 1);
                    if row == cy {
                        end = end.max(i32::from(cx) + 1);
                        cursor = lines.len() + cx as usize / cols as usize;
                    }
                    if row > cy && end == 0 && !self.fit {
                        continue;
                    }
                    for part in 0..((end + cols - 1) / cols).max(1) {
                        lines.push((row, part * cols));
                    }
                }
                let message = if !self.notice.is_empty() {
                    &self.notice
                } else if updates == 0 {
                    "Waiting for kernel outputÃ¢â‚¬Â¦"
                } else {
                    ""
                };
                let reserved = if message.is_empty() { 0 } else { u(30.) };
                let visible = ((available - reserved) / rh).max(1) as usize;
                let first = lines.len().saturating_sub(visible).min(cursor);
                let x = left + (width - cw * cols) / 2;
                let y = top + head + u(6.);
                if !message.is_empty() {
                    c.text(message, Rect(left, y0 - reserved, width, reserved), u(12.), MINT, false);
                }
                for (idx, &(row, offset)) in lines.iter().skip(first).take(visible).enumerate() {
                    for col in 0..cols.min(80 - offset) {
                        let r = Rect(x + col * cw, y + idx as i32 * rh, cw, rh);
                        let at = (offset + col) as u16;
                        if let Some(cell) = term.cell(row, at)
                            && cell.has_contents()
                        {
                            c.text(
                                cell.contents(),
                                Rect(r.0 - cw / 4, r.1, cw * 3 / 2, r.3),
                                (cw * 3 / 2).min(rh),
                                if row == cy { WHITE } else { 0xb7c9dc },
                                true,
                            );
                        }
                        if (row, at) == (cy, cx) && !term.hide_cursor() {
                            c.block(Rect(r.0, r.1 + rh - 3, cw, 3), 0, MINT);
                        }
                    }
                }
            } else {
                vm.display.with_frame(|f| {
                    if f.width == 0 || f.height == 0 {
                        return;
                    }
                    let scale = (width as f32 / f.width as f32).min(available as f32 / f.height as f32);
                    let dw = ((f.width as f32 * scale) as i32).max(1);
                    let dh = ((f.height as f32 * scale) as i32).max(1);
                    let ox = left + (width - dw) / 2;
                    let oy = top + head + (available - dh) / 2;
                    self.screen = Rect(ox, oy, dw, dh);
                    let data = f.read(&Area { x: 0, y: 0, w: f.width, h: f.height });
                    for y in 0..dh {
                        let src = y as usize * f.height / dh as usize * f.width;
                        let dst = (oy + y) as usize * stride + ox as usize;
                        for x in 0..dw as usize {
                            c.pixels[dst + x] = rgba(data[src + x * f.width / dw as usize]);
                        }
                    }
                });
            }
        } else {
            let y = top + head + u(8.);
            let pad = u(16.);
            let message = if self.importing {
                "Copying installation media into private storageÃ¢â‚¬Â¦"
            } else if !self.library.failure.is_empty() {
                &self.library.failure
            } else if !self.message.is_empty() {
                &self.message
            } else if self.library.incoming.is_some() {
                "Choose the architecture of the ISO. For a PC image labeled AMD64 or x64, choose x86_64. Software emulation is slower. The ISO will be copied to private storage."
            } else {
                ""
            };
            if !message.is_empty() {
                let mut pos = y;
                let size = u(15.);
                for part in message.chars().collect::<Vec<_>>().chunks((width / u(9.)).max(1) as usize) {
                    c.text(&part.iter().collect::<String>(), Rect(left, pos, width, u(24.)), size, DIM, false);
                    pos += u(24.);
                    if pos > y0 - u(24.) {
                        break;
                    }
                }
            } else if self.checkpoints {
                let list = self.library.checkpoints();
                c.text("Snapshots", Rect(left, y, width, u(48.)), u(24.), WHITE, false);
                if let Some(point) = list.get(self.checkpoint) {
                    let label = format!("{} / {}     {}", self.checkpoint + 1, list.len(), point.name);
                    c.text(&label, Rect(left, y + u(54.), width, u(36.)), u(16.), MINT, false);
                    c.text(
                        "Restoring discards current changes.",
                        Rect(left, y + u(94.), width, u(28.)),
                        u(14.),
                        DIM,
                        false,
                    );
                } else {
                    c.text(
                        "Take a snapshot from More while running.",
                        Rect(left, y + u(60.), width, u(32.)),
                        u(13.),
                        DIM,
                        false,
                    );
                }
            } else if !self.library.machines.is_empty() {
                let m = self.library.selected();
                let frozen = m.frozen(&self.library.dir);
                let boot = match m.boot {
                    0 => "Linux kernel",
                    1 if m.bios => "BIOS + ISO",
                    2 if m.bios => "BIOS + disk",
                    2 if m.x64 => "UEFI + disk",
                    1 => "UEFI + ISO",
                    _ => "Disk only",
                };
                let status = if frozen { "Suspended" } else { "Powered off" };
                let heading = if self.settings {
                    "Machine settings".to_owned()
                } else {
                    format!("Library    {} / {}", self.library.index + 1, self.library.machines.len())
                };
                let title_h = (available / 9).min(u(58.));
                c.text(&heading, Rect(left, y, width, title_h), u(24.).min(title_h * 3 / 4), WHITE, false);
                let y = y + title_h;
                let height = (available - title_h).max(1);
                let compact = height < u(330.);
                let hero = if compact {
                    0
                } else if self.settings {
                    u(74.)
                } else {
                    (height / 3).min(u(155.))
                };
                if hero > 0 {
                    c.block(Rect(left, y, width, hero), u(18.), 0x152539);
                    if !self.settings {
                        for i in 0..width / 2 {
                            let t = i as f32 / (width / 2) as f32;
                            let h1 = ((0.85 - (t - 0.57).abs() * 1.9).max(0.) * (hero - u(12.)) as f32) as i32;
                            let h2 = ((0.62 - (t - 0.78).abs() * 1.45).max(0.) * (hero - u(12.)) as f32) as i32;
                            let x = right - width / 2 + i;
                            c.block(Rect(x, y + hero - h1 - u(6.), 1, h1), 0, 0x24566a);
                            c.block(Rect(x, y + hero - h2 - u(6.), 1, h2), 0, 0x328779);
                        }
                    }
                    c.text(
                        &m.name,
                        Rect(left + pad, y + hero / 2 - u(26.), width - 2 * pad, u(30.)),
                        u(20.),
                        WHITE,
                        false,
                    );
                    c.text(
                        status,
                        Rect(left + pad, y + hero / 2 + u(4.), width - 2 * pad, u(22.)),
                        u(13.),
                        MINT,
                        false,
                    );
                }
                let values = [
                    ("CPU", format!("{} cores   /   {}", m.cpus, if m.x64 { "x86_64" } else { "ARM64" })),
                    ("Memory", format!("{} MiB", m.ram)),
                    ("Disk", format!("{} GiB   /   qcow2", m.gib)),
                    ("Boot", boot.into()),
                    ("Network", if m.network { "NAT" } else { "Offline" }.into()),
                ];
                let line = ((height - hero) / 6).min(u(54.));
                for (i, (key, value)) in values.iter().enumerate() {
                    let r = Rect(left, y + hero + line * i as i32, width, line);
                    let editable =
                        self.settings && !frozen && (*key != "Disk" || !self.library.dir.join(m.disk()).exists());
                    if editable {
                        self.actions.push((r, key.to_string()));
                        c.block(Rect(left, r.1 + 2, width, line - 4), u(9.), PANEL);
                    }
                    c.text(key, Rect(left + pad, r.1, width / 3, line), u(14.).min(line * 2 / 3), DIM, false);
                    c.text(
                        value,
                        Rect(left + width / 3, r.1, width * 2 / 3 - pad, line),
                        u(15.).min(line * 2 / 3),
                        if editable { MINT } else { WHITE },
                        false,
                    );
                }
                let hint = if frozen {
                    "Resume before editing hardware."
                } else if self.settings {
                    "Tap a value to change it."
                } else {
                    "Share an ISO from Files to import."
                };
                c.text(hint, Rect(left, y + hero + 5 * line, width, line), u(12.).min(line * 2 / 3), DIM, true);
            }
        }
        for (j, items) in rows.iter().enumerate() {
            let n = items.len() as i32;
            for (i, &name) in items.iter().enumerate() {
                let i = i as i32;
                let x = left + i * width / n;
                let r = Rect(x, y0 + j as i32 * row, left + (i + 1) * width / n - x, row);
                let active = matches!(name, "Type" | "Start VM" | "Resume VM" | "Done" | "x86_64" | "ARM64" | "Resume")
                    || name == "Shift" && self.shift
                    || name == "Ctrl" && self.ctrl
                    || name == "Alt" && self.alt;
                let gap = u(2.);
                c.block(
                    Rect(r.0 + gap, r.1 + gap, r.2 - 2 * gap, row - 2 * gap),
                    u(9.),
                    if active { MINT } else { PANEL },
                );
                let text = if self.shift && name.len() == 1 { name.to_uppercase() } else { name.to_owned() };
                let size = u(if name.len() == 1 { 18. } else { 14. })
                    .min(row / 2)
                    .min((r.2 - 2 * gap) * 16 / (10 * name.len() as i32));
                c.text(
                    &text,
                    r,
                    size,
                    if active {
                        BG
                    } else if name == "Confirm" || name == "Stop" {
                        0xff9aab
                    } else {
                        WHITE
                    },
                    true,
                );
                self.actions.push((r, name.into()));
            }
        }
    }
}
