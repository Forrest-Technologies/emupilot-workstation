//! The screen of a running guest, or the terminal on its serial line, and what fingers and keys do to it.

use crate::{
    canvas::{Align, Canvas, Rect},
    keys::{self, Press},
    model,
};
use emupilot_machine::{
    display::button,
    keys::{Key, find},
};
use std::{sync::Arc, time::Duration};

/// What a console needs of a running machine. The app has the real one; tests have one that remembers.
pub trait Guest: Send + Sync {
    /// The picture as `0xRRGGBB`, its width and its height.
    fn frame(&self) -> (Vec<u32>, usize, usize);
    fn size(&self) -> (usize, usize);
    /// Grows whenever the picture changes.
    fn updates(&self) -> u32;
    /// False for a guest that only has a mouse, which moves by distances.
    fn is_absolute(&self) -> bool;
    fn key(&self, key: Key, down: bool);
    fn pointer(&self, x: usize, y: usize, buttons: u8);
    fn motion(&self, dx: i32, dy: i32, buttons: u8);
    /// Asks the guest for another resolution. Ones that cannot change it ignore that.
    fn resize(&self, width: usize, height: usize);
    fn terminal(&self, read: &mut dyn FnMut(&vt100::Screen));
    fn terminal_updates(&self) -> u32;
    fn send(&self, bytes: Vec<u8>);
    /// Shows earlier lines of the terminal, and says how many it went back.
    fn scroll_back(&self, rows: usize) -> usize;
    fn is_paused(&self) -> bool;
}

/// A finger on the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Finger {
    pub id: i32,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Down,
    Move,
    Up,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    None,
    One {
        start: (f32, f32),
        last: (f32, f32),
        since: Duration,
        moved: bool,
        /// The left button is held.
        dragging: bool,
        /// The long press already did its work.
        used: bool,
    },
    Two {
        centre: (f32, f32),
        spread: f32,
        since: Duration,
        zoom: f32,
        moved: bool,
        zooming: bool,
        scroll: f32,
    },
    /// Wait until every finger is up.
    Spent,
}

const LONG_PRESS: Duration = Duration::from_millis(500);
const DOUBLE_TAP: Duration = Duration::from_millis(350);
/// The sixteen colours of a terminal.
const PALETTE: [u32; 16] = [
    0x1d2230, 0xe5626f, 0x7ad69a, 0xe6c56f, 0x6ea8f2, 0xc38df0, 0x5ed3d1, 0xc9d3e2, 0x56617a, 0xff8a94, 0x9df0b7,
    0xffe08f, 0x94c2ff, 0xdcb1ff, 0x8beeea, 0xffffff,
];
const TERMINAL: u32 = 0x0b0e14;
const COLUMNS: i32 = 80;
const ROWS: i32 = 24;

pub struct Console {
    pub guest: Arc<dyn Guest>,
    pub name: String,
    /// The display, as opposed to the terminal.
    pub graphics: bool,
    /// A finger moves the pointer like on the pad of a laptop, instead of pressing where it is.
    pub trackpad: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// One fits the whole picture into the space.
    pub zoom: f32,
    pan: (f32, f32),
    /// Where the pointer is, in pixels of the guest.
    pub pointer: (f32, f32),
    held: u8,
    gesture: Gesture,
    tapped: Option<(Duration, (f32, f32))>,
    /// Where the picture or the terminal was drawn.
    area: Rect,
    shown: Rect,
    /// Size of the letters of the terminal compared to the usual one.
    pub letters: f32,
    scroll: (f32, f32),
    /// The terminal shows where the cursor is, until someone moves it.
    follows: bool,
    back: usize,
    back_part: f32,
    /// The resolution follows the space there is.
    pub matches: bool,
    wanted: ((u32, u32), Duration),
    asked: (u32, u32),
    /// Said once, below the picture, until it is taken.
    pub notice: Option<String>,
    /// A tap on the terminal asks for the keyboard.
    pub wants_keyboard: bool,
    drawn: (u32, u32, bool),
}

impl Console {
    pub fn new(guest: Arc<dyn Guest>, name: &str, graphics: bool, matches: bool) -> Self {
        Self {
            guest,
            name: name.to_owned(),
            graphics,
            trackpad: false,
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            zoom: 1.0,
            pan: (0.0, 0.0),
            pointer: (0.0, 0.0),
            held: 0,
            gesture: Gesture::None,
            tapped: None,
            area: Rect::default(),
            shown: Rect::default(),
            letters: 1.0,
            scroll: (0.0, 0.0),
            follows: true,
            back: 0,
            back_part: 0.0,
            matches,
            wanted: ((0, 0), Duration::ZERO),
            asked: (0, 0),
            notice: None,
            wants_keyboard: false,
            drawn: (u32::MAX, u32::MAX, false),
        }
    }

    /// Where the guest was drawn.
    pub fn area(&self) -> Rect {
        self.area
    }

    /// Whether the guest shows something that was not drawn yet.
    pub fn has_news(&self) -> bool {
        (self.guest.updates(), self.guest.terminal_updates(), self.guest.is_paused()) != self.drawn
    }

    /// A finger moves the pointer by distances: because that was chosen, or because the guest knows nothing else.
    pub fn is_pad(&self) -> bool {
        self.trackpad || !self.guest.is_absolute()
    }

    pub fn zoom_label(&self) -> String {
        if (self.zoom - 1.0).abs() < 0.01 {
            "Fit".into()
        } else if (self.zoom - self.exact()).abs() < 0.01 {
            "1:1".into()
        } else {
            format!("{}%", (self.zoom * 100.0).round())
        }
    }

    /// The zoom at which one pixel of the guest is one pixel of the screen.
    fn exact(&self) -> f32 {
        let (w, h) = self.guest.size();
        if w == 0 || h == 0 || self.area.w == 0 || self.area.h == 0 {
            return 1.0;
        }
        1.0 / (self.area.w as f32 / w as f32).min(self.area.h as f32 / h as f32)
    }

    /// Fit, then exact pixels, then twice as large.
    pub fn next_zoom(&mut self) {
        let exact = self.exact();
        self.zoom = if (self.zoom - 1.0).abs() < 0.01 && (exact - 1.0).abs() > 0.05 {
            exact
        } else if self.zoom < 1.99 {
            2.0
        } else {
            1.0
        };
        self.pan = (0.0, 0.0);
    }

    /// Stops what fingers were doing, for when the app loses the screen.
    pub fn release(&mut self) {
        if self.held != 0 {
            self.held = 0;
            self.buttons(0);
        }
        self.gesture = Gesture::None;
    }

    fn scale(&self) -> f32 {
        let (w, h) = self.guest.size();
        if w == 0 || h == 0 {
            return 1.0;
        }
        (self.area.w as f32 / w as f32).min(self.area.h as f32 / h as f32) * self.zoom
    }

    /// Where the picture goes. One that is larger than the space can be moved, but never out of it.
    fn place(&mut self) -> Rect {
        let (w, h) = self.guest.size();
        let scale = self.scale();
        let (wide, high) = ((w as f32 * scale).round().max(1.0), (h as f32 * scale).round().max(1.0));
        let limit = |pan: f32, picture: f32, space: i32| {
            let free = ((picture - space as f32) / 2.0).max(0.0);
            pan.clamp(-free, free)
        };
        self.pan = (limit(self.pan.0, wide, self.area.w), limit(self.pan.1, high, self.area.h));
        let x = self.area.x as f32 + (self.area.w as f32 - wide) / 2.0 + self.pan.0;
        let y = self.area.y as f32 + (self.area.h as f32 - high) / 2.0 + self.pan.1;
        self.shown = Rect::new(x.round() as i32, y.round() as i32, wide as i32, high as i32);
        self.shown
    }

    /// The pixel of the guest below a point of the screen.
    fn to_guest(&self, at: (f32, f32)) -> (f32, f32) {
        let (w, h) = self.guest.size();
        let scale = self.scale();
        let x = ((at.0 - self.shown.x as f32) / scale).clamp(0.0, w.saturating_sub(1) as f32);
        let y = ((at.1 - self.shown.y as f32) / scale).clamp(0.0, h.saturating_sub(1) as f32);
        (x, y)
    }

    fn buttons(&mut self, buttons: u8) {
        if self.guest.is_absolute() {
            self.guest.pointer(self.pointer.0 as usize, self.pointer.1 as usize, buttons);
        } else {
            self.guest.motion(0, 0, buttons);
        }
    }

    fn click(&mut self, button: u8) {
        self.buttons(self.held | button);
        self.buttons(self.held);
    }

    /// Moves the pointer to a pixel of the guest. A guest with only a mouse is told the distance instead.
    fn go(&mut self, to: (f32, f32)) {
        let (w, h) = self.guest.size();
        let to = (to.0.clamp(0.0, w.saturating_sub(1) as f32), to.1.clamp(0.0, h.saturating_sub(1) as f32));
        let by = ((to.0 - self.pointer.0).round() as i32, (to.1 - self.pointer.1).round() as i32);
        self.pointer = to;
        if self.guest.is_absolute() {
            self.guest.pointer(to.0 as usize, to.1 as usize, self.held);
        } else if by != (0, 0) {
            self.guest.motion(by.0, by.1, self.held);
        }
    }

    /// What fingers do. `fingers` are those on the screen after the event. Says whether something changed to draw.
    pub fn touch(&mut self, phase: Phase, fingers: &[Finger], now: Duration, dp: f32) -> bool {
        let slop = 9.0 * dp;
        let centre = |f: &[Finger]| {
            let n = f.len().max(1) as f32;
            (f.iter().map(|f| f.x).sum::<f32>() / n, f.iter().map(|f| f.y).sum::<f32>() / n)
        };
        let spread = |f: &[Finger]| ((f[0].x - f[1].x).powi(2) + (f[0].y - f[1].y).powi(2)).sqrt().max(1.0);
        if phase == Phase::Cancel {
            self.release();
            return true;
        }
        match (self.gesture, fingers.len()) {
            (Gesture::Spent, 0) => self.gesture = Gesture::None,
            (Gesture::Spent, _) => {}
            (gesture, n) if n >= 2 => {
                if self.held != 0 {
                    self.held = 0;
                    self.buttons(0);
                }
                if let Gesture::Two { .. } = gesture
                    && phase == Phase::Move
                {
                    self.two(centre(fingers), spread(fingers), dp);
                } else {
                    let zoom = if self.graphics { self.zoom } else { self.letters };
                    self.gesture = Gesture::Two {
                        centre: centre(fingers),
                        spread: spread(fingers),
                        since: now,
                        zoom,
                        moved: false,
                        zooming: false,
                        scroll: 0.0,
                    };
                }
            }
            (Gesture::None, 1) if phase == Phase::Down => {
                let at = (fingers[0].x, fingers[0].y);
                // A second tap shortly after the first begins a drag on a pad, like on a laptop.
                let again = self.tapped.is_some_and(|(when, _)| now.saturating_sub(when) < DOUBLE_TAP);
                let dragging = self.graphics && self.is_pad() && again;
                if dragging {
                    self.held = button::LEFT;
                    self.buttons(self.held);
                } else if self.graphics && !self.is_pad() {
                    self.go(self.to_guest(at));
                }
                self.gesture = Gesture::One { start: at, last: at, since: now, moved: false, dragging, used: false };
            }
            (Gesture::One { start, last, since, mut moved, mut dragging, used }, 1) => {
                let at = (fingers[0].x, fingers[0].y);
                let by = (at.0 - last.0, at.1 - last.1);
                moved |= (at.0 - start.0).abs() > slop || (at.1 - start.1).abs() > slop;
                if moved && !used {
                    if !self.graphics {
                        self.drag_terminal(by, dp);
                    } else if self.is_pad() {
                        let speed = 1.6 / self.scale().max(0.05);
                        self.go((self.pointer.0 + by.0 * speed, self.pointer.1 + by.1 * speed));
                    } else {
                        if !dragging {
                            // The button goes down where the finger did, so that what was there is what moves.
                            dragging = true;
                            self.go(self.to_guest(start));
                            self.held = button::LEFT;
                            self.buttons(self.held);
                        }
                        self.go(self.to_guest(at));
                    }
                }
                self.gesture = Gesture::One { start, last: at, since, moved, dragging, used };
            }
            (Gesture::One { start, moved, dragging, used, .. }, 0) => {
                self.gesture = Gesture::None;
                if dragging {
                    self.held = 0;
                    self.buttons(0);
                } else if !moved && !used {
                    self.tap(start, now, dp);
                }
            }
            (Gesture::Two { since, moved, zooming, .. }, _) => {
                // Two fingers that only touched for a moment are the right button.
                if self.graphics && !moved && !zooming && now.saturating_sub(since) < DOUBLE_TAP {
                    self.click(button::RIGHT);
                }
                self.gesture = if fingers.is_empty() { Gesture::None } else { Gesture::Spent };
            }
            _ => {}
        }
        true
    }

    fn tap(&mut self, at: (f32, f32), now: Duration, dp: f32) {
        if !self.graphics {
            self.wants_keyboard = true;
            return;
        }
        if !self.is_pad() {
            // The second tap of a double click goes where the first went: fingers are less exact than guests expect.
            let near = |a: (f32, f32)| (a.0 - at.0).abs() < 24.0 * dp && (a.1 - at.1).abs() < 24.0 * dp;
            let at = match self.tapped {
                Some((when, first)) if now.saturating_sub(when) < DOUBLE_TAP && near(first) => first,
                _ => at,
            };
            self.go(self.to_guest(at));
            self.tapped = Some((now, at));
        } else {
            self.tapped = Some((now, at));
        }
        self.click(button::LEFT);
    }

    fn two(&mut self, centre: (f32, f32), spread: f32, dp: f32) {
        let Gesture::Two { centre: before, spread: first, since, zoom, mut moved, mut zooming, mut scroll } =
            self.gesture
        else {
            return;
        };
        let by = (centre.0 - before.0, centre.1 - before.1);
        zooming |= (spread / first - 1.0).abs() > 0.12;
        if zooming && self.graphics {
            // The pixel between the fingers stays between them.
            let below = self.to_guest(before);
            self.zoom = (zoom * spread / first).clamp(self.exact().min(1.0), 8.0);
            let scale = self.scale();
            let (w, h) = self.guest.size();
            self.pan.0 =
                centre.0 - below.0 * scale - self.area.x as f32 - (self.area.w as f32 - w as f32 * scale) / 2.0;
            self.pan.1 =
                centre.1 - below.1 * scale - self.area.y as f32 - (self.area.h as f32 - h as f32 * scale) / 2.0;
            self.place();
        } else if zooming {
            self.letters = (zoom * spread / first).clamp(0.5, 3.0);
        } else if !self.graphics {
            self.drag_terminal(by, dp);
        } else if self.shown.w > self.area.w || self.shown.h > self.area.h {
            self.pan = (self.pan.0 + by.0, self.pan.1 + by.1);
            moved |= by != (0.0, 0.0);
        } else {
            // What is on the screen follows the fingers, as it does everywhere else on a phone.
            scroll += by.1;
            let step = 22.0 * dp;
            while scroll.abs() >= step {
                self.click(if scroll > 0.0 { button::WHEEL_UP } else { button::WHEEL_DOWN });
                scroll -= step.copysign(scroll);
                moved = true;
            }
        }
        self.gesture = Gesture::Two { centre, spread: first, since, zoom, moved, zooming, scroll };
    }

    /// Moves the terminal below the finger, and goes back to earlier lines once its top is reached.
    fn drag_terminal(&mut self, by: (f32, f32), dp: f32) {
        self.follows = false;
        self.scroll.0 += by.0;
        let (_, high) = self.cell(dp);
        if self.scroll.1 + by.1 > 0.0 || self.back > 0 {
            self.back_part += by.1;
            let rows = (self.back_part / high as f32).trunc();
            self.back_part -= rows * high as f32;
            self.back = self.guest.scroll_back((self.back as f32 + rows).max(0.0) as usize);
            self.scroll.1 = 0.0;
        } else {
            self.scroll.1 += by.1;
        }
    }

    /// What has to happen without a finger moving. Says whether something changed to draw.
    pub fn tick(&mut self, now: Duration) -> bool {
        if let Gesture::One { start, last, since, moved: false, dragging: false, used: false } = self.gesture
            && self.graphics
            && now.saturating_sub(since) >= LONG_PRESS
        {
            if !self.is_pad() {
                self.go(self.to_guest(start));
            }
            self.click(button::RIGHT);
            self.gesture = Gesture::One { start, last, since, moved: false, dragging: false, used: true };
            self.notice = Some("Right click".into());
            return true;
        }
        if self.matches
            && self.graphics
            && self.wanted.0 != self.asked
            && now.saturating_sub(self.wanted.1) >= LONG_PRESS
        {
            self.asked = self.wanted.0;
            self.guest.resize(self.asked.0 as usize, self.asked.1 as usize);
        }
        false
    }

    fn modifiers(&self, shift: bool) -> Vec<Key> {
        let held = [(self.ctrl, "ctrl"), (self.alt, "alt"), (self.win, "win"), (self.shift || shift, "shift")];
        held.into_iter().filter(|(on, _)| *on).filter_map(|(_, name)| find(name)).collect()
    }

    fn release_modifiers(&mut self) {
        (self.ctrl, self.alt, self.shift, self.win) = (false, false, false, false);
    }

    fn strike(&mut self, key: Key, shift: bool) {
        let held = self.modifiers(shift);
        held.iter().for_each(|k| self.guest.key(*k, true));
        self.guest.key(key, true);
        self.guest.key(key, false);
        held.iter().rev().for_each(|k| self.guest.key(*k, false));
        self.release_modifiers();
    }

    fn type_bytes(&mut self, mut bytes: Vec<u8>, alt: bool) {
        if alt {
            bytes.insert(0, 0x1b);
        }
        self.guest.send(bytes);
        self.release_modifiers();
        self.follows = true;
        self.back = self.guest.scroll_back(0);
    }

    /// Presses a key by its name, such as `esc`, `f5` or `ctrl+alt+delete`, with the modifiers that wait for one.
    pub fn press_named(&mut self, name: &str) {
        if !self.graphics {
            if let Some(bytes) = keys::bytes_of(name) {
                self.type_bytes(bytes, self.alt);
            }
            return;
        }
        let Ok(chord) = emupilot_machine::keys::chord(name) else { return };
        if let [key] = chord.as_slice() {
            self.strike(*key, false);
        } else {
            chord.iter().for_each(|k| self.guest.key(*k, true));
            chord.iter().rev().for_each(|k| self.guest.key(*k, false));
        }
    }

    /// Writes a character, with the modifiers that wait for one.
    pub fn write(&mut self, letter: char) {
        if !self.graphics {
            let letter = if self.shift { letter.to_ascii_uppercase() } else { letter };
            self.type_bytes(keys::bytes_for(letter, self.ctrl, false), self.alt);
        } else if let Some((key, shift)) = keys::stroke(letter) {
            self.strike(key, shift);
        } else {
            self.notice = Some(format!(
                "'{letter}' is not on a US keyboard, which is what the display types with. The terminal takes it."
            ));
        }
    }

    /// A key of Android. Says whether it was one for the guest.
    pub fn key(&mut self, press: Press) -> bool {
        let named = keys::name(press.code);
        let letter = press.letter.or_else(|| keys::letter(press.code, press.shift));
        if self.graphics {
            // A real keyboard is passed on as it is: every key, held as long as it is held.
            if let Some(key) = keys::hardware(press.scan) {
                self.guest.key(key, press.down);
                return true;
            }
            match (named, letter) {
                (Some(name @ ("shift" | "shiftr" | "ctrl" | "ctrlr" | "alt" | "altr" | "win" | "superr")), _) => {
                    find(name).into_iter().for_each(|k| self.guest.key(k, press.down));
                }
                (Some(name), _) if press.down => self.press_named(name),
                (None, Some(letter)) if press.down => self.write(letter),
                (None, None) => return false,
                _ => {}
            }
            return true;
        }
        match (named, letter) {
            (Some("shift" | "shiftr" | "ctrl" | "ctrlr" | "alt" | "altr" | "win" | "superr" | "capslock"), _) => {}
            (Some(name), _) if press.down && name != "space" => {
                if let Some(bytes) = keys::bytes_of(name) {
                    self.type_bytes(bytes, self.alt || press.alt);
                }
            }
            (_, Some(letter)) if press.down => {
                let bytes = keys::bytes_for(letter, self.ctrl || press.ctrl, false);
                self.type_bytes(bytes, self.alt || press.alt);
            }
            (None, None) => return false,
            _ => {}
        }
        true
    }

    /// Width and height of a cell of the terminal, and the size of its letters.
    fn cell(&self, dp: f32) -> (i32, i32) {
        let size = self.letter_size(dp);
        ((size as f32 * 0.6).round().max(1.0) as i32, (size as f32 * 1.3).round().max(1.0) as i32)
    }

    fn letter_size(&self, dp: f32) -> i32 {
        // All eighty columns if they can still be read, and otherwise letters one can read and a view that moves.
        let fits = self.area.w as f32 / COLUMNS as f32 / 0.6;
        (fits.clamp(11.0 * dp, 16.0 * dp) * self.letters).round().max(6.0) as i32
    }

    /// Draws the guest into `area`.
    pub fn paint(&mut self, c: &mut Canvas, area: Rect, dp: f32, now: Duration) {
        if area != self.area {
            self.area = area;
            self.wanted = (model::fitting(area.w, area.h, dp), now);
        }
        self.drawn = (self.guest.updates(), self.guest.terminal_updates(), self.guest.is_paused());
        let before = c.clip(area);
        if self.graphics {
            self.paint_display(c, dp);
        } else {
            self.paint_terminal(c, dp);
        }
        if self.guest.is_paused() {
            c.shade(area, 0x0c1018, 150);
            c.text("Paused", area, (22.0 * dp) as i32, 0xffffff, Align::Center);
        }
        c.clip(before);
    }

    fn paint_display(&mut self, c: &mut Canvas, dp: f32) {
        let (pixels, wide, high) = self.guest.frame();
        if wide == 0 || high == 0 {
            c.text("Waiting for the display of the guest.", self.area, (15.0 * dp) as i32, 0xa5b4c8, Align::Center);
            return;
        }
        let to = self.place();
        let scale = self.scale();
        let smooth = (scale - scale.round()).abs() > 0.01 || scale < 1.0;
        c.picture(&pixels, wide, high, to, smooth);
        // The guest draws no pointer of its own into the picture.
        let (x, y) = (to.x + (self.pointer.0 * scale) as i32, to.y + (self.pointer.1 * scale) as i32);
        let size = (13.0 * dp) as i32;
        for (grow, color) in [(dp.ceil() as i32, 0x101010), (0, 0xffffff)] {
            for row in -grow..size + grow {
                let wide = if row < size * 3 / 4 { row * 2 / 3 + 1 } else { (size - row) * 2 };
                c.fill(Rect::new(x - grow, y + row, wide.max(1) + 2 * grow, 1), color);
            }
        }
    }

    fn paint_terminal(&mut self, c: &mut Canvas, dp: f32) {
        let area = self.area;
        c.fill(area, TERMINAL);
        let (wide, high) = self.cell(dp);
        let size = self.letter_size(dp);
        let margin = (6.0 * dp) as i32;
        let (content_w, content_h) = (COLUMNS * wide + 2 * margin, ROWS * high + 2 * margin);
        let (follows, back) = (self.follows, self.back);
        let mut scroll = self.scroll;
        self.guest.terminal(&mut |screen| {
            let (row, column) = screen.cursor_position();
            if follows && back == 0 {
                // The cursor stays in view: at the bottom if there are more rows than fit, and not behind the edge.
                scroll.1 = (area.h - (row as i32 + 1) * high - 2 * margin).min(0) as f32;
                scroll.0 = (area.w - (column as i32 + 2) * wide - 2 * margin).min(0) as f32;
            }
            scroll.0 = scroll.0.clamp((area.w - content_w).min(0) as f32, 0.0);
            scroll.1 = scroll.1.clamp((area.h - content_h).min(0) as f32, 0.0);
            let (left, top) = (area.x + margin + scroll.0 as i32, area.y + margin + scroll.1 as i32);
            let color = |color: vt100::Color, usual: u32, bright: bool| match color {
                vt100::Color::Default => usual,
                vt100::Color::Idx(i @ 0..=7) => PALETTE[i as usize + if bright { 8 } else { 0 }],
                vt100::Color::Idx(i @ 8..=15) => PALETTE[i as usize],
                vt100::Color::Idx(i @ 16..=231) => {
                    let level = |v: u8| if v == 0 { 0 } else { 55 + v as u32 * 40 };
                    let i = i - 16;
                    level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6)
                }
                vt100::Color::Idx(i) => (8 + (i as u32 - 232) * 10) * 0x010101,
                vt100::Color::Rgb(r, g, b) => (r as u32) << 16 | (g as u32) << 8 | b as u32,
            };
            for r in 0..ROWS {
                let y = top + r * high;
                if y + high <= area.y || y >= area.bottom() {
                    continue;
                }
                for col in 0..COLUMNS {
                    let Some(cell) = screen.cell(r as u16, col as u16) else { continue };
                    let at = Rect::new(left + col * wide, y, wide, high);
                    let (mut ink, mut paper) =
                        (color(cell.fgcolor(), 0xc9d3e2, cell.bold()), color(cell.bgcolor(), TERMINAL, false));
                    if cell.inverse() {
                        (ink, paper) = (paper, ink);
                    }
                    if paper != TERMINAL {
                        c.fill(at, paper);
                    }
                    if (r as u16, col as u16) == (row, column) && !screen.hide_cursor() && back == 0 {
                        c.fill(at, 0x68e6c0);
                        ink = TERMINAL;
                    }
                    if let Some(sign) = cell.contents().chars().next().filter(|s| *s != ' ') {
                        c.cell(sign, at, size, ink);
                    }
                    if cell.underline() {
                        c.fill(Rect::new(at.x, at.bottom() - 2, wide, 1), ink);
                    }
                }
            }
        });
        self.scroll = scroll;
        if self.back > 0 {
            let line = (24.0 * dp) as i32;
            let label = Rect::new(area.x, area.bottom() - line, area.w, line);
            c.shade(label, 0x1e2939, 230);
            let text = format!("{} lines back. Type to return.", self.back);
            c.text(&text, label, (12.0 * dp) as i32, 0x68e6c0, Align::Center);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A guest that remembers what it was told.
    pub struct Fake {
        pub size: (usize, usize),
        pub absolute: bool,
        pub heard: Mutex<Vec<String>>,
        pub parser: Mutex<vt100::Parser>,
    }

    impl Fake {
        pub fn new(absolute: bool) -> Arc<Self> {
            let parser = Mutex::new(vt100::Parser::new(24, 80, 100));
            Arc::new(Self { size: (800, 600), absolute, heard: Mutex::new(Vec::new()), parser })
        }

        pub fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.heard.lock().unwrap())
        }

        fn hear(&self, what: String) {
            self.heard.lock().unwrap().push(what);
        }
    }

    impl Guest for Fake {
        fn frame(&self) -> (Vec<u32>, usize, usize) {
            let pixels = (0..self.size.0 * self.size.1).map(|i| if i % 7 == 0 { 0x3a6ea5 } else { 0x1f3d5c });
            (pixels.collect(), self.size.0, self.size.1)
        }
        fn size(&self) -> (usize, usize) {
            self.size
        }
        fn updates(&self) -> u32 {
            1
        }
        fn is_absolute(&self) -> bool {
            self.absolute
        }
        fn key(&self, key: Key, down: bool) {
            self.hear(format!("key {:#04x}{} {}", key.scancode, if key.extended { "e" } else { "" }, down as u8));
        }
        fn pointer(&self, x: usize, y: usize, buttons: u8) {
            self.hear(format!("at {x},{y} {buttons}"));
        }
        fn motion(&self, dx: i32, dy: i32, buttons: u8) {
            self.hear(format!("by {dx},{dy} {buttons}"));
        }
        fn resize(&self, width: usize, height: usize) {
            self.hear(format!("size {width}x{height}"));
        }
        fn terminal(&self, read: &mut dyn FnMut(&vt100::Screen)) {
            read(self.parser.lock().unwrap().screen());
        }
        fn terminal_updates(&self) -> u32 {
            1
        }
        fn send(&self, bytes: Vec<u8>) {
            self.hear(format!("sent {bytes:?}"));
        }
        fn scroll_back(&self, rows: usize) -> usize {
            let mut parser = self.parser.lock().unwrap();
            parser.screen_mut().set_scrollback(rows);
            parser.screen().scrollback()
        }
        fn is_paused(&self) -> bool {
            false
        }
    }

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// A console whose guest of 800 by 600 is drawn at twice its size from the corner of the screen.
    fn console(absolute: bool, graphics: bool) -> (Console, Arc<Fake>) {
        let guest = Fake::new(absolute);
        let mut console = Console::new(guest.clone(), "Test", graphics, false);
        let mut fonts = crate::canvas::Fonts::default();
        let mut pixels = vec![0; 1600 * 1200];
        let mut canvas = Canvas::new(&mut pixels, 1600, 1600, 1200, &mut fonts);
        console.paint(&mut canvas, Rect::new(0, 0, 1600, 1200), 2.0, MS(0));
        guest.take();
        (console, guest)
    }

    fn finger(x: f32, y: f32) -> [Finger; 1] {
        [Finger { id: 0, x, y }]
    }

    fn two(a: (f32, f32), b: (f32, f32)) -> [Finger; 2] {
        [Finger { id: 0, x: a.0, y: a.1 }, Finger { id: 1, x: b.0, y: b.1 }]
    }

    #[test]
    fn a_tap_clicks_where_the_finger_is() {
        let (mut console, guest) = console(true, true);
        console.touch(Phase::Down, &finger(400.0, 200.0), MS(0), 2.0);
        console.touch(Phase::Up, &[], MS(80), 2.0);
        assert_eq!(guest.take(), ["at 200,100 0", "at 200,100 0", "at 200,100 1", "at 200,100 0"]);
        // A second tap a few pixels away is a double click where the first one was.
        console.touch(Phase::Down, &finger(410.0, 206.0), MS(200), 2.0);
        console.touch(Phase::Up, &[], MS(260), 2.0);
        let heard = guest.take();
        assert_eq!(heard[heard.len() - 2..], ["at 200,100 1", "at 200,100 0"], "{heard:?}");
    }

    #[test]
    fn a_moving_finger_drags_from_where_it_went_down() {
        let (mut console, guest) = console(true, true);
        console.touch(Phase::Down, &finger(100.0, 100.0), MS(0), 2.0);
        console.touch(Phase::Move, &finger(200.0, 100.0), MS(50), 2.0);
        console.touch(Phase::Move, &finger(300.0, 140.0), MS(90), 2.0);
        console.touch(Phase::Up, &[], MS(120), 2.0);
        let heard = guest.take();
        assert_eq!(heard, ["at 50,50 0", "at 50,50 0", "at 50,50 1", "at 100,50 1", "at 150,70 1", "at 150,70 0"]);
    }

    #[test]
    fn holding_still_is_the_right_button() {
        let (mut console, guest) = console(true, true);
        console.touch(Phase::Down, &finger(100.0, 100.0), MS(0), 2.0);
        assert!(!console.tick(MS(300)));
        assert!(console.tick(MS(520)));
        console.touch(Phase::Up, &[], MS(700), 2.0);
        let heard = guest.take();
        assert_eq!(heard[heard.len() - 2..], ["at 50,50 4", "at 50,50 0"], "and lifting the finger adds no click");
    }

    #[test]
    fn two_fingers_scroll_zoom_and_click_right() {
        let (mut console, guest) = console(true, true);
        console.touch(Phase::Down, &finger(300.0, 300.0), MS(0), 2.0);
        console.touch(Phase::Down, &two((300.0, 300.0), (400.0, 300.0)), MS(10), 2.0);
        console.touch(Phase::Up, &[], MS(90), 2.0);
        assert!(guest.take().ends_with(&["at 150,150 4".to_owned(), "at 150,150 0".to_owned()]));

        console.touch(Phase::Down, &two((300.0, 300.0), (400.0, 300.0)), MS(1000), 2.0);
        console.touch(Phase::Move, &two((300.0, 200.0), (400.0, 200.0)), MS(1050), 2.0);
        console.touch(Phase::Up, &[], MS(1100), 2.0);
        let heard = guest.take();
        assert_eq!(heard.iter().filter(|h| h.ends_with(" 16")).count(), 2, "fingers go up, the page too: {heard:?}");
        assert!(!heard.iter().any(|h| h.ends_with(" 4")), "and that was no click");

        console.touch(Phase::Down, &two((700.0, 600.0), (900.0, 600.0)), MS(2000), 2.0);
        console.touch(Phase::Move, &two((600.0, 600.0), (1000.0, 600.0)), MS(2050), 2.0);
        console.touch(Phase::Up, &[], MS(2100), 2.0);
        assert!((console.zoom - 2.0).abs() < 0.01, "{}", console.zoom);
        assert_eq!(console.zoom_label(), "200%");
        assert_eq!(console.to_guest((800.0, 600.0)), (400.0, 300.0), "what was between the fingers still is");
        console.next_zoom();
        assert_eq!(console.zoom_label(), "Fit");
        console.next_zoom();
        assert_eq!((console.zoom, console.zoom_label()), (0.5, "1:1".to_owned()));
    }

    #[test]
    fn a_pad_moves_the_pointer_and_taps_click() {
        // A guest that only has a mouse is always used like this.
        let (mut console, guest) = console(false, true);
        assert!(console.is_pad());
        console.touch(Phase::Down, &finger(500.0, 500.0), MS(0), 2.0);
        console.touch(Phase::Move, &finger(550.0, 500.0), MS(30), 2.0);
        console.touch(Phase::Up, &[], MS(60), 2.0);
        assert_eq!(guest.take(), ["by 40,0 0"]);
        console.touch(Phase::Down, &finger(900.0, 900.0), MS(1000), 2.0);
        console.touch(Phase::Up, &[], MS(1050), 2.0);
        assert_eq!(guest.take(), ["by 0,0 1", "by 0,0 0"], "wherever the finger is, the click is at the pointer");
        // Tapping and coming back at once holds the button while the finger moves.
        console.touch(Phase::Down, &finger(900.0, 900.0), MS(1150), 2.0);
        console.touch(Phase::Move, &finger(950.0, 900.0), MS(1200), 2.0);
        console.touch(Phase::Up, &[], MS(1250), 2.0);
        assert_eq!(guest.take(), ["by 0,0 1", "by 40,0 1", "by 0,0 0"]);
    }

    #[test]
    fn keys_reach_the_display_with_their_modifiers() {
        let (mut console, guest) = console(true, true);
        console.write('a');
        assert_eq!(guest.take(), ["key 0x1e 1", "key 0x1e 0"]);
        console.write('A');
        assert_eq!(guest.take(), ["key 0x2a 1", "key 0x1e 1", "key 0x1e 0", "key 0x2a 0"]);
        console.ctrl = true;
        console.press_named("f4");
        assert_eq!(guest.take(), ["key 0x1d 1", "key 0x3e 1", "key 0x3e 0", "key 0x1d 0"]);
        assert!(!console.ctrl, "a modifier is for one key");
        console.press_named("ctrl+alt+delete");
        assert_eq!(guest.take().len(), 6);
        console.write('é');
        assert!(guest.take().is_empty() && console.notice.take().unwrap().contains("US keyboard"));
        // A keyboard on the screen says '!' as the key of 1 with shift, and never sends the shift itself.
        let press = Press { down: true, code: 8, letter: Some('!'), shift: true, ..Default::default() };
        assert!(console.key(press));
        assert_eq!(guest.take(), ["key 0x2a 1", "key 0x02 1", "key 0x02 0", "key 0x2a 0"]);
        // A real keyboard is passed on key by key.
        assert!(console.key(Press { down: true, code: 59, scan: 42, ..Default::default() }));
        assert!(console.key(Press { down: false, code: 21, scan: 105, ..Default::default() }));
        assert_eq!(guest.take(), ["key 0x2a 1", "key 0x4be 0"]);
        assert!(!console.key(Press { down: true, code: 24, ..Default::default() }), "the volume is not for the guest");
    }

    #[test]
    fn keys_reach_the_terminal_as_text() {
        let (mut console, guest) = console(true, false);
        console.write('ß');
        assert_eq!(guest.take(), [format!("sent {:?}", "ß".as_bytes())]);
        console.ctrl = true;
        console.write('c');
        assert_eq!(guest.take(), ["sent [3]"]);
        console.alt = true;
        console.press_named("up");
        assert_eq!(guest.take(), ["sent [27, 27, 91, 65]"]);
        assert!(console.key(Press { down: true, code: 66, ..Default::default() }));
        assert!(console.key(Press { down: true, code: 31, letter: Some('c'), ctrl: true, ..Default::default() }));
        assert!(console.key(Press { down: true, code: 62, letter: Some(' '), ..Default::default() }));
        assert_eq!(guest.take(), ["sent [13]", "sent [3]", "sent [32]"]);
        console.touch(Phase::Down, &finger(10.0, 10.0), MS(0), 2.0);
        console.touch(Phase::Up, &[], MS(50), 2.0);
        assert!(console.wants_keyboard && guest.take().is_empty(), "a tap on a terminal is the wish to type");
    }

    #[test]
    fn earlier_lines_of_the_terminal_come_back() {
        let (mut console, guest) = console(true, false);
        let lines: String = (0..60).map(|n| format!("line {n}\r\n")).collect();
        guest.parser.lock().unwrap().process(lines.as_bytes());
        console.touch(Phase::Down, &finger(100.0, 100.0), MS(0), 2.0);
        console.touch(Phase::Move, &finger(100.0, 400.0), MS(50), 2.0);
        console.touch(Phase::Up, &[], MS(90), 2.0);
        assert!(console.back > 3, "{}", console.back);
        console.write('x');
        assert_eq!(console.back, 0, "typing shows where the cursor is again");
    }

    #[test]
    fn the_resolution_follows_the_space_once_it_is_settled() {
        let guest = Fake::new(true);
        let mut console = Console::new(guest.clone(), "Test", true, true);
        let mut fonts = crate::canvas::Fonts::default();
        let mut pixels = vec![0; 1600 * 1200];
        let mut canvas = Canvas::new(&mut pixels, 1600, 1600, 1200, &mut fonts);
        console.paint(&mut canvas, Rect::new(0, 0, 1600, 1200), 2.0, MS(0));
        console.tick(MS(100));
        assert!(guest.take().is_empty(), "not while the screen may still be turning");
        console.tick(MS(700));
        console.tick(MS(900));
        assert_eq!(guest.take(), ["size 848x640"]);
    }
}
