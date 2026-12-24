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
        Self {
            message: "Preparing Alpine Linux on this device. The first boot copies the installation media.".into(),
            dirty: true,
            ..Default::default()
        }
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
    fn tap(&mut self, s: &str) {
        match s {
            "Start VM" | "Retry" => {
                self.start = true;
                return;
            }
            "Keys" | "Hide" => {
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
        let command = match s {
            "Pause" => Some("stop"),
            "Resume" => Some("cont"),
            "Confirm" => Some("quit"),
            _ => None,
        };
        if let Some(cmd) = command {
            if cmd == "quit" && !self.armed.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) {
                return;
            }
            self.armed = None;
            let q = vm.qmp.clone();
            std::thread::spawn(move || {
                let _ = q.execute_for(cmd, serde_json::Value::Null, Duration::from_secs(3));
            });
            self.paused = cmd == "stop";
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
        let updates = self.vm.as_ref().map_or(0, |s| s.display.updates());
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
        let left = safe.left.clamp(0, w / 5) + u(10.);
        let right = if safe.right > left + w / 2 { safe.right.min(w) } else { w } - u(10.);
        let width = right - left;
        let top = safe.top.clamp(u(4.), h / 5);
        let bottom = if safe.bottom > h / 2 { safe.bottom.min(h) } else { h } - u(12.);
        let head = u(48.).min(h / 8);
        let running = self.vm.is_some();
        let row = u(48.).min((bottom - top - head) / if self.keyboard { 10 } else { 4 }).max(10);
        let dot = u(9.);
        c.block(
            Rect(left, top + (head - dot) / 2, dot, dot),
            dot,
            if running && !self.paused { MINT } else { 0xac9cf9 },
        );
        c.text("EmuPilot", Rect(left + u(16.), top, width / 2, head), u(20.).min(head / 2), WHITE, false);
        let state = if self.paused {
            "PAUSED"
        } else if running {
            "ARM64   /   LOCAL"
        } else {
            "DEVICE PREVIEW"
        };
        c.text(state, Rect(right - u(134.), top, u(134.), head), u(12.).min(head / 3), DIM, true);
        let mut rows: Vec<Vec<&str>> = vec![];
        if running {
            rows.push(vec![
                if self.paused { "Resume" } else { "Pause" },
                if self.keyboard { "Hide" } else { "Keys" },
                "Esc",
                "Enter",
                if self.armed.is_some() { "Confirm" } else { "Stop" },
            ]);
            if self.keyboard {
                rows.push(vec!["Ctrl", "Alt", "Tab", "Left", "Up", "Down", "Right"]);
                if self.symbols {
                    rows.push(vec!["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"]);
                    rows.push(vec!["-", "=", "[", "]", ";", "'", "\\", ",", ".", "/"]);
                    rows.push(vec!["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"]);
                } else {
                    rows.push(vec!["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]);
                    rows.push(vec!["a", "s", "d", "f", "g", "h", "j", "k", "l"]);
                    rows.push(vec!["z", "x", "c", "v", "b", "n", "m", ",", ".", "/"]);
                }
                rows.push(vec![if self.symbols { "ABC" } else { "123" }, "Shift", "Space", "Bksp", "Del"]);
            }
        } else if self.message.is_empty() {
            rows.push(vec!["Start VM"])
        } else if !self.message.starts_with("Preparing Alpine") {
            rows.push(vec!["Retry"])
        }
        let y0 = bottom - row * rows.len() as i32;
        let available = (y0 - top - head - u(10.)).max(1);
        if let Some(vm) = &self.vm {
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
        } else {
            let pad = u(14.);
            let y = top + head + u(8.);
            c.block(Rect(left, y, width, available - u(10.)), u(18.), 0x151e2c);
            let label = |a, b| Rect(left + pad, y + a, width - 2 * pad, b);
            c.text("Alpine Linux", label(pad, u(44.)), u(28.), WHITE, false);
            c.text("ARM64   /   2 vCPU   /   1 GiB RAM", label(pad + u(45.), u(24.)), u(13.), MINT, false);
            let text = if self.message.is_empty() {
                "Boot a local live session. Sign in as root with no password. Tap Keys to type. Rotate for a wider console."
            } else {
                &self.message
            };
            let mut line = String::new();
            let mut yy = pad + u(84.);
            for word in text.split_whitespace().chain([""]) {
                if word.is_empty() || line.len() + word.len() > ((width - 2 * pad) / u(9.)) as usize {
                    c.text(&line, label(yy, u(22.)), u(14.), DIM, false);
                    yy += u(22.);
                    line.clear();
                }
                if yy > available - u(30.) {
                    break;
                }
                line.push_str(word);
                line.push(' ');
            }
        }
        for (j, items) in rows.iter().enumerate() {
            let n = items.len() as i32;
            for (i, &name) in items.iter().enumerate() {
                let i = i as i32;
                let x = left + i * width / n;
                let r = Rect(x, y0 + j as i32 * row, left + (i + 1) * width / n - x, row);
                let active = matches!(name, "Keys" | "Start VM" | "Retry" | "Resume")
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
