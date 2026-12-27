//! The screen of a running guest, or its terminal, and what fingers and keys do to it.

use crate::{
    canvas::{Align, Canvas, Rect},
    keys::{self, Held, Press},
    model,
    terminal::{PAPER, Spot, Terminal, Way},
};
use emupilot_machine::{
    display::{CursorShape, button},
    keys::{Key, find},
};
use std::{sync::Arc, time::Duration};

/// What a console shows: a running machine, or programs of a space. The app has real ones; tests have one that
/// remembers.
pub trait Guest: Send + Sync {
    /// The serial line of a machine, or the terminal of the programs.
    fn terminal(&self) -> &Terminal;
    /// Whether the terminal can have any size. A serial line always has 24 rows of 80 characters.
    fn fits(&self) -> bool {
        false
    }
    fn fit(&self, _rows: u16, _columns: u16) {}
    fn is_paused(&self) -> bool {
        false
    }
    /// How the first program ended, once it has.
    fn result(&self) -> Option<i32> {
        None
    }

    /// Whether there is a picture as well. The rest is only asked of guests that have one.
    fn has_display(&self) -> bool {
        false
    }
    /// The picture as `0xRRGGBB`, its width and its height.
    fn frame(&self) -> (Vec<u32>, usize, usize) {
        (Vec::new(), 0, 0)
    }
    fn size(&self) -> (usize, usize) {
        (0, 0)
    }
    /// Grows whenever the picture changes.
    fn updates(&self) -> u32 {
        0
    }
    /// False for a guest that only has a mouse, which moves by distances.
    fn is_absolute(&self) -> bool {
        true
    }
    fn key(&self, _key: Key, _down: bool) {}
    fn pointer(&self, _x: usize, _y: usize, _buttons: u8) {}
    fn motion(&self, _dx: i32, _dy: i32, _buttons: u8) {}
    /// Asks the guest for another resolution. Ones that cannot change it ignore that.
    fn resize(&self, _width: usize, _height: usize) {}

    /// What the pointer looks like, if the guest says so.
    fn cursor(&self) -> Option<Arc<CursorShape>> {
        None
    }

    /// Whether it takes letters as they are, also those that no key has.
    fn takes_letters(&self) -> bool {
        false
    }
    fn letter(&self, _letter: char, _down: bool) {}
    /// Whether somebody looks at it. The picture of others does not have to be fresh.
    fn watched(&self, _by_somebody: bool) {}

    /// Whether it is one program with the display for itself.
    fn is_alone(&self) -> bool {
        false
    }
    /// The windows of its programs, if it tells which there are.
    fn panes(&self) -> Vec<Pane> {
        Vec::new()
    }
    fn activate(&self, _pane: u32) {}
    fn close(&self, _pane: u32) {}
}

/// A window of a program on the display of a guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pane {
    pub id: u32,
    pub title: String,
    /// What the program calls itself.
    pub program: String,
    /// Where it is on the display: left, top, width, height.
    pub place: [i32; 4],
    /// Keys go to it.
    pub is_active: bool,
    pub is_hidden: bool,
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
/// For how long a terminal keeps its size while the space for it changes, as when the keyboard slides in.
const SETTLE: Duration = Duration::from_millis(120);

pub struct Console {
    pub guest: Arc<dyn Guest>,
    pub name: String,
    /// The display, as opposed to the terminal.
    pub graphics: bool,
    /// Whether the guest had a display when this last looked. Those of spaces come and go.
    had_display: bool,
    /// Whether the guest knows that somebody looks at it, or does not.
    seen: Option<bool>,
    /// Keys of a real keyboard that are held, with the letters they stood for when they were pressed.
    sounding: Vec<(u32, char)>,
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
    /// The part of a line that a finger moved and that was not shown yet.
    part: f32,
    /// How fast the terminal goes on moving after a finger left it, in pixels for each millisecond.
    speed: (f32, Duration),
    /// Where the first character of the terminal was drawn, and how large each is.
    origin: (i32, i32),
    letter: (i32, i32),
    /// Some of the text is chosen, or will be once a finger moves.
    pub choosing: bool,
    /// Rows and columns that suit the space there is, since when, and those the terminal was given.
    room: ((u16, u16), Duration),
    given: (u16, u16),
    /// The resolution follows the space there is.
    pub matches: bool,
    /// How much more the guest gets than suits the space, which makes everything smaller.
    pub room_for: f32,
    wanted: ((u32, u32), Duration),
    asked: (u32, u32),
    /// Said once, below the picture, until it is taken.
    pub notice: Option<String>,
    /// A tap on the terminal asks for the keyboard.
    pub wants_keyboard: bool,
    /// Keys that mean the clipboard.
    pub wants_copy: bool,
    pub wants_paste: bool,
    drawn: (u32, u32, bool),
}

impl Console {
    pub fn new(guest: Arc<dyn Guest>, name: &str, graphics: bool, matches: bool) -> Self {
        Self {
            had_display: guest.has_display(),
            sounding: Vec::new(),
            seen: None,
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
            part: 0.0,
            speed: (0.0, Duration::ZERO),
            origin: (0, 0),
            letter: (1, 1),
            choosing: false,
            room: ((0, 0), Duration::ZERO),
            given: (0, 0),
            matches,
            room_for: 1.0,
            wanted: ((0, 0), Duration::ZERO),
            asked: (0, 0),
            notice: None,
            wants_keyboard: false,
            wants_copy: false,
            wants_paste: false,
            drawn: (u32::MAX, u32::MAX, false),
        }
    }

    /// Where the guest was drawn.
    pub fn area(&self) -> Rect {
        self.area
    }

    /// Whether the guest shows something that was not drawn yet.
    pub fn has_news(&self) -> bool {
        self.state() != self.drawn
    }

    fn state(&self) -> (u32, u32, bool) {
        (self.guest.updates(), self.guest.terminal().changes(), self.guest.is_paused())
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

    /// Lets the guest know whether somebody looks at it, which costs less when nobody does.
    pub fn watch(&mut self, seen: bool) {
        if self.seen != Some(seen) {
            self.seen = Some(seen);
            self.guest.watched(seen);
        }
    }

    /// Stops what fingers were doing, for when the app loses the screen.
    pub fn release(&mut self) {
        if self.held != 0 {
            self.held = 0;
            self.buttons(0);
        }
        self.sounding.drain(..).for_each(|(_, letter)| self.guest.letter(letter, false));
        self.gesture = Gesture::None;
        self.speed.0 = 0.0;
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
                self.speed = (0.0, now);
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
                if self.choosing && !self.graphics {
                    if moved {
                        self.guest.terminal().choose_to(self.spot(at));
                    }
                } else if moved && !used {
                    if !self.graphics {
                        self.drag_terminal(by, at, dp);
                        let time = now.saturating_sub(self.speed.1).as_secs_f32() * 1000.0;
                        // What a finger does in between is uneven, so the last movements count together.
                        self.speed = (self.speed.0 * 0.4 + by.1 / time.max(1.0) * 0.6, now);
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
                } else if now.saturating_sub(self.speed.1) > Duration::from_millis(60) {
                    // It stood still before it was lifted.
                    self.speed.0 = 0.0;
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
            let terminal = self.guest.terminal();
            if std::mem::take(&mut self.choosing) {
                terminal.choose_nothing();
            } else if terminal.mode().wants_clicks() {
                terminal.click(self.spot(at));
            } else {
                self.wants_keyboard = true;
            }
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
            self.drag_terminal(by, centre, dp);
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

    /// Moves the terminal below the finger, and goes back to earlier lines once its top is reached. A program that fills
    /// the screen gets it as turns of a wheel.
    fn drag_terminal(&mut self, by: (f32, f32), at: (f32, f32), dp: f32) {
        let (_, high) = self.cell(dp);
        let terminal = self.guest.terminal();
        let rows = |part: &mut f32| {
            *part += by.1;
            let rows = (*part / high as f32).trunc();
            *part -= rows * high as f32;
            rows as i32
        };
        let mode = terminal.mode();
        if mode.is_full_screen() || mode.wants_clicks() {
            let rows = rows(&mut self.part);
            let way = if rows > 0 { Way::Up } else { Way::Down };
            terminal.wheel(self.spot(at), way, rows.unsigned_abs() as usize);
            return;
        }
        self.follows = false;
        self.scroll.0 += by.0;
        if self.scroll.1 + by.1 > 0.0 || terminal.back() > 0 {
            terminal.scroll(rows(&mut self.part));
            self.scroll.1 = 0.0;
        } else {
            self.scroll.1 += by.1;
        }
    }

    /// The character of the terminal below a point of the screen.
    fn spot(&self, at: (f32, f32)) -> Spot {
        let (rows, columns) = self.guest.terminal().size();
        let place = |at: f32, from: i32, one: i32, count: usize| {
            (((at - from as f32) / one as f32).max(0.0) as usize).min(count.saturating_sub(1))
        };
        let row = place(at.1, self.origin.1, self.letter.1, rows);
        Spot { row, column: place(at.0, self.origin.0, self.letter.0, columns) }
    }

    /// Hands a text to the guest as if it was typed.
    pub fn paste(&mut self, text: &str) {
        if self.graphics {
            text.chars().for_each(|letter| self.write(letter));
        } else {
            self.follow();
            self.guest.terminal().paste(text);
        }
    }

    /// Shows the cursor of the terminal again.
    fn follow(&mut self) {
        self.guest.terminal().follow();
        (self.follows, self.speed.0) = (true, 0.0);
        if std::mem::take(&mut self.choosing) {
            self.guest.terminal().choose_nothing();
        }
    }

    /// What has to happen without a finger moving. Says whether something changed to draw.
    pub fn tick(&mut self, now: Duration, dp: f32) -> bool {
        let has_display = self.guest.has_display();
        if has_display != self.had_display {
            self.release();
            (self.had_display, self.graphics) = (has_display, has_display);
            if has_display {
                // Both have the pointer in the same place from now on.
                let (w, h) = self.guest.size();
                self.go((w as f32 / 2.0, h as f32 / 2.0));
            }
            return true;
        }
        if self.room.0 != self.given && now.saturating_sub(self.room.1) >= SETTLE {
            self.given = self.room.0;
            self.guest.fit(self.given.0, self.given.1);
        }
        if self.gesture == Gesture::None && self.speed.0 != 0.0 {
            let time = now.saturating_sub(self.speed.1).as_secs_f32() * 1000.0;
            let speed = self.speed.0 * 0.996f32.powf(time);
            self.speed = (if speed.abs() < 0.05 * dp { 0.0 } else { speed }, now);
            let middle = (self.area.x + self.area.w / 2, self.area.y + self.area.h / 2);
            self.drag_terminal((0.0, speed * time), (middle.0 as f32, middle.1 as f32), dp);
        }
        if let Gesture::One { start, last, since, moved: false, dragging: false, used: false } = self.gesture
            && !self.graphics
            && !self.choosing
            && now.saturating_sub(since) >= LONG_PRESS
        {
            self.guest.terminal().choose(self.spot(start));
            self.choosing = true;
            self.gesture = Gesture::One { start, last, since, moved: false, dragging: false, used: true };
            return true;
        }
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

    fn type_bytes(&mut self, bytes: Vec<u8>) {
        self.follow();
        self.guest.terminal().send(bytes);
        self.release_modifiers();
    }

    /// The modifiers that wait for a key, with those that are held on a real keyboard.
    fn held(&self, press: Press) -> Held {
        Held { shift: self.shift || press.shift, alt: self.alt || press.alt, ctrl: self.ctrl || press.ctrl }
    }

    /// Presses a key by its name, such as `esc`, `f5` or `ctrl+alt+delete`, with the modifiers that wait for one.
    pub fn press_named(&mut self, name: &str) {
        if !self.graphics {
            let own_arrows = self.guest.terminal().mode().has_own_arrows();
            if let Some(bytes) = keys::bytes_of(name, self.held(Press::default()), own_arrows) {
                self.type_bytes(bytes);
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
            self.type_bytes(keys::bytes_for(letter, self.ctrl, self.alt));
        } else if self.guest.takes_letters() {
            let letter = if self.shift { letter.to_uppercase().next().unwrap_or(letter) } else { letter };
            let held = self.modifiers(false);
            held.iter().for_each(|k| self.guest.key(*k, true));
            self.guest.letter(letter, true);
            self.guest.letter(letter, false);
            held.iter().rev().for_each(|k| self.guest.key(*k, false));
            self.release_modifiers();
        } else if let Some((key, shift)) = keys::stroke(letter) {
            self.strike(key, shift);
        } else {
            self.notice = Some(format!(
                "'{letter}' is not on a US keyboard, which is what the display types with. The terminal takes it."
            ));
        }
    }

    /// Presses what a real keyboard writes, so that the letter is the one that is printed on the key wherever it is from.
    /// Says whether that is what this key is for.
    fn sound(&mut self, press: Press) -> bool {
        let held = self.sounding.iter().position(|(code, _)| press.scan != 0 && *code == press.scan);
        if !press.down {
            let Some((_, letter)) = held.map(|at| self.sounding.remove(at)) else { return false };
            self.guest.letter(letter, false);
            return true;
        }
        if press.scan == 0 || press.ctrl || press.alt || self.ctrl || self.alt || self.win || self.shift {
            return false;
        }
        let Some(letter) = held.map(|at| self.sounding[at].1).or(press.letter) else { return false };
        if press.third {
            find("altr").into_iter().for_each(|key| self.guest.key(key, false));
        }
        self.guest.letter(letter, true);
        if held.is_none() {
            self.sounding.push((press.scan, letter));
        }
        true
    }

    /// Gives the guest more or less room than before.
    pub fn give_room(&mut self, room_for: f32) {
        self.room_for = room_for;
        // The next drawing finds out how much that is.
        self.area = Rect::default();
    }

    /// A key of Android. Says whether it was one for the guest.
    pub fn key(&mut self, press: Press) -> bool {
        let named = keys::name(press.code);
        let letter = press.letter.or_else(|| keys::letter(press.code, press.shift));
        if self.graphics && self.guest.takes_letters() && self.sound(press) {
            return true;
        }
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
            (_, Some('c' | 'C')) if press.ctrl && press.shift => self.wants_copy |= press.down,
            (_, Some('v' | 'V')) if press.ctrl && press.shift => self.wants_paste |= press.down,
            (Some(name), _) if press.down && name != "space" => {
                let own_arrows = self.guest.terminal().mode().has_own_arrows();
                if let Some(bytes) = keys::bytes_of(name, self.held(press), own_arrows) {
                    self.type_bytes(bytes);
                }
            }
            (_, Some(letter)) if press.down => {
                let held = self.held(press);
                self.type_bytes(keys::bytes_for(letter, held.ctrl, held.alt));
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
        if self.guest.fits() {
            return (12.5 * dp * self.letters).round().max(6.0) as i32;
        }
        // All eighty columns if they can still be read, and otherwise letters one can read and a view that moves.
        let columns = self.guest.terminal().size().1;
        let fits = self.area.w as f32 / columns as f32 / 0.6;
        (fits.clamp(11.0 * dp, 16.0 * dp) * self.letters).round().max(6.0) as i32
    }

    /// Draws the guest into `area`.
    pub fn paint(&mut self, c: &mut Canvas, area: Rect, dp: f32, now: Duration) {
        if area != self.area {
            self.area = area;
            let (wide, high) = model::fitting(area.w, area.h, dp);
            let more = |side: u32| ((side as f32 * self.room_for) as u32).min(3840) / 8 * 8;
            self.wanted = ((more(wide), more(high)), now);
        }
        self.drawn = self.state();
        let before = c.clip(area);
        if self.graphics {
            self.paint_display(c, dp);
        } else {
            self.paint_terminal(c, dp, now);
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
        if let Some(shape) = self.guest.cursor() {
            // One that is as small as it is there would be hard to see.
            let scale = scale.max(dp * 0.7);
            let side = |at: usize| (at as f32 * scale) as i32;
            let (left, top) = (x - side(shape.hot_x), y - side(shape.hot_y));
            for (i, pixel) in shape.pixels.iter().enumerate().filter(|(_, pixel)| **pixel >> 24 != 0) {
                let (column, row) = (i % shape.width, i / shape.width);
                let (a, b) = (side(column), side(row));
                let dot = Rect::new(left + a, top + b, side(column + 1) - a, side(row + 1) - b);
                // Its colours are darker already by what shows through.
                let whole = |shift: u32| (((pixel >> shift & 0xFF) * 255 / (pixel >> 24)).min(255)) << shift;
                c.shade(dot, whole(16) | whole(8) | whole(0), (pixel >> 24) as u8);
            }
            return;
        }
        let size = (13.0 * dp) as i32;
        for (grow, color) in [(dp.ceil() as i32, 0x101010), (0, 0xffffff)] {
            for row in -grow..size + grow {
                let wide = if row < size * 3 / 4 { row * 2 / 3 + 1 } else { (size - row) * 2 };
                c.fill(Rect::new(x - grow, y + row, wide.max(1) + 2 * grow, 1), color);
            }
        }
    }

    fn paint_terminal(&mut self, c: &mut Canvas, dp: f32, now: Duration) {
        let area = self.area;
        c.fill(area, PAPER);
        let (wide, high) = self.cell(dp);
        let size = self.letter_size(dp);
        let margin = (6.0 * dp) as i32;
        if self.guest.fits() {
            let count = |space: i32, one: i32, least: i32| ((space - 2 * margin) / one).clamp(least, 500) as u16;
            let room = (count(area.h, high, 2), count(area.w, wide, 8));
            if self.given == (0, 0) {
                self.given = room;
                self.guest.fit(room.0, room.1);
            }
            if self.room.0 != room {
                self.room = (room, now);
            }
        }
        let terminal = self.guest.terminal();
        let (rows, columns) = terminal.size();
        let (content_w, content_h) = (columns as i32 * wide + 2 * margin, rows as i32 * high + 2 * margin);
        let back = terminal.back();
        if self.follows && back == 0 {
            // The cursor stays in view: at the bottom if there are more rows than fit, and not behind the edge.
            let at = terminal.cursor();
            self.scroll.1 = (area.h - (at.row as i32 + 1) * high - 2 * margin).min(0) as f32;
            self.scroll.0 = (area.w - (at.column as i32 + 2) * wide - 2 * margin).min(0) as f32;
        }
        self.scroll.0 = self.scroll.0.clamp((area.w - content_w).min(0) as f32, 0.0);
        self.scroll.1 = self.scroll.1.clamp((area.h - content_h).min(0) as f32, 0.0);
        self.origin = (area.x + margin + self.scroll.0 as i32, area.y + margin + self.scroll.1 as i32);
        self.letter = (wide, high);
        let (left, top) = self.origin;
        terminal.draw(|cell| {
            let wide = if cell.wide { 2 * wide } else { wide };
            let at =
                Rect::new(left + cell.at.column as i32 * self.letter.0, top + cell.at.row as i32 * high, wide, high);
            if at.bottom() <= area.y || at.y >= area.bottom() {
                return;
            }
            if cell.paper != PAPER {
                c.fill(at, cell.paper);
            }
            if cell.sign != ' ' {
                c.cell(cell.sign, at, size, cell.ink);
            }
            let thin = (dp / 2.0).ceil() as i32;
            if cell.underline {
                c.fill(Rect::new(at.x, at.bottom() - 2 * thin, wide, thin), cell.ink);
            }
            if cell.strike {
                c.fill(Rect::new(at.x, at.y + high / 2, wide, thin), cell.ink);
            }
        });
        if back > 0 {
            let line = (24.0 * dp) as i32;
            let label = Rect::new(area.x, area.bottom() - line, area.w, line);
            c.shade(label, 0x1e2939, 230);
            let text = format!("{back} lines back. Type to return.");
            c.text(&text, label, (12.0 * dp) as i32, 0x68e6c0, Align::Center);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    /// A guest that remembers what it was told.
    pub struct Fake {
        pub size: (usize, usize),
        pub absolute: bool,
        /// It has nothing but a terminal, which fits into any space.
        pub plain: bool,
        /// It is a display of a space, which takes letters and tells about its windows.
        pub desk: bool,
        pub shows: AtomicBool,
        pub alone: bool,
        pub panes: Mutex<Vec<Pane>>,
        pub shape: Option<Arc<CursorShape>>,
        pub heard: Mutex<Vec<String>>,
        pub terminal: Arc<Terminal>,
        typed: Mutex<mpsc::Receiver<Vec<u8>>>,
        pub result: Mutex<Option<i32>>,
    }

    impl Fake {
        pub fn new(absolute: bool) -> Arc<Self> {
            Self::with(absolute, false)
        }

        /// The terminal of programs, without a display.
        pub fn plain() -> Arc<Self> {
            Self::with(true, true)
        }

        /// A display of a space that has no picture yet.
        pub fn desk(alone: bool) -> Arc<Self> {
            let pixels = [0xFF3366CC, 0x80663300, 0, 0xFFFFFFFF].into_iter().cycle().take(144).collect();
            let shape = Some(Arc::new(CursorShape { width: 12, height: 12, hot_x: 6, hot_y: 6, pixels }));
            let fake = Arc::into_inner(Self::with(true, false)).unwrap();
            Arc::new(Self { desk: true, shows: AtomicBool::new(false), alone, shape, ..fake })
        }

        fn with(absolute: bool, plain: bool) -> Arc<Self> {
            let (terminal, typed) = Terminal::new(24, 80);
            Arc::new(Self {
                size: (800, 600),
                absolute,
                plain,
                desk: false,
                shows: AtomicBool::new(!plain),
                alone: false,
                panes: Mutex::default(),
                shape: None,
                heard: Mutex::default(),
                terminal,
                typed: Mutex::new(typed),
                result: Mutex::default(),
            })
        }

        pub fn take(&self) -> Vec<String> {
            let mut all = std::mem::take(&mut *self.heard.lock().unwrap());
            let typed = self.typed.lock().unwrap();
            all.extend(typed.try_iter().map(|bytes| format!("sent {:?}", String::from_utf8_lossy(&bytes))));
            all
        }

        fn hear(&self, what: String) {
            self.heard.lock().unwrap().push(what);
        }
    }

    impl Guest for Fake {
        fn has_display(&self) -> bool {
            self.shows.load(Ordering::Relaxed)
        }
        fn takes_letters(&self) -> bool {
            self.desk
        }
        fn letter(&self, letter: char, down: bool) {
            self.hear(format!("letter {letter} {}", down as u8));
        }
        fn watched(&self, by_somebody: bool) {
            if self.desk {
                self.hear(format!("watched {by_somebody}"));
            }
        }
        fn is_alone(&self) -> bool {
            self.alone
        }
        fn panes(&self) -> Vec<Pane> {
            self.panes.lock().unwrap().clone()
        }
        fn activate(&self, pane: u32) {
            self.hear(format!("activate {pane}"));
        }
        fn close(&self, pane: u32) {
            self.hear(format!("close {pane}"));
        }
        fn cursor(&self) -> Option<Arc<CursorShape>> {
            self.shape.clone()
        }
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
        fn terminal(&self) -> &Terminal {
            &self.terminal
        }
        fn fits(&self) -> bool {
            self.plain || self.desk
        }
        fn fit(&self, rows: u16, columns: u16) {
            self.hear(format!("fit {rows}x{columns}"));
            self.terminal.resize(rows, columns);
        }
        fn result(&self) -> Option<i32> {
            *self.result.lock().unwrap()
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
        assert!(!console.tick(MS(300), 2.0));
        assert!(console.tick(MS(520), 2.0));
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
    fn letters_reach_a_desktop_as_they_are() {
        let guest = Fake::desk(false);
        let mut console = Console::new(guest.clone(), "Test", false, true);
        assert!(!console.tick(MS(0), 2.0));
        guest.shows.store(true, Ordering::Relaxed);
        assert!(console.tick(MS(10), 2.0) && console.graphics, "there is a picture now");
        assert_eq!(guest.take(), ["at 400,300 0"]);

        console.write('€');
        (console.ctrl, console.shift) = (true, true);
        console.write('c');
        let expected = ["letter € 1", "letter € 0", "key 0x1d 1", "key 0x2a 1", "letter C 1", "letter C 0"];
        assert_eq!(guest.take(), [&expected[..], &["key 0x2a 0", "key 0x1d 0"]].concat());

        // The key next to T writes a Z in Germany. It writes the same one until it is up, whatever else is pressed.
        let key = |down, letter, scan| Press { down, code: 53, scan, letter: Some(letter), ..Press::default() };
        for press in [key(true, 'z', 21), key(true, 'z', 21), key(true, 'ä', 40), key(false, 'Z', 21)] {
            assert!(console.key(press));
        }
        assert_eq!(guest.take(), ["letter z 1", "letter z 1", "letter ä 1", "letter z 0"]);
        // The right Alt key was for the letter, and is no Alt for the program.
        console.key(Press { third: true, ..key(true, '@', 16) });
        assert_eq!(guest.take(), ["key 0x38e 0", "letter @ 1"]);
        console.release();
        assert_eq!(guest.take(), ["letter ä 0", "letter @ 0"]);
        // With Ctrl it is the key that counts.
        console.key(Press { ctrl: true, ..key(true, 'q', 16) });
        console.key(Press { ctrl: true, ..key(false, 'q', 16) });
        assert_eq!(guest.take(), ["key 0x10 1", "key 0x10 0"]);

        guest.shows.store(false, Ordering::Relaxed);
        assert!(console.tick(MS(20), 2.0) && !console.graphics, "its log says why");
        console.watch(true);
        console.watch(true);
        console.watch(false);
        assert_eq!(guest.take(), ["watched true", "watched false"]);
    }

    #[test]
    fn keys_reach_the_terminal_as_text() {
        let (mut console, guest) = console(true, false);
        console.write('ß');
        assert_eq!(guest.take(), [r#"sent "ß""#]);
        console.ctrl = true;
        console.write('c');
        assert_eq!(guest.take(), [r#"sent "\u{3}""#]);
        console.alt = true;
        console.press_named("up");
        assert_eq!(guest.take(), [r#"sent "\u{1b}[1;3A""#]);
        assert!(console.key(Press { down: true, code: 66, ..Default::default() }));
        assert!(console.key(Press { down: true, code: 31, letter: Some('c'), ctrl: true, ..Default::default() }));
        assert!(console.key(Press { down: true, code: 62, letter: Some(' '), ..Default::default() }));
        assert_eq!(guest.take(), [r#"sent "\r""#, r#"sent "\u{3}""#, r#"sent " ""#]);
        // What a terminal on a desktop has for the clipboard, because Ctrl+C is taken.
        let copy = Press { down: true, code: 31, letter: Some('C'), ctrl: true, shift: true, ..Default::default() };
        assert!(console.key(copy) && console.wants_copy && guest.take().is_empty());
        console.touch(Phase::Down, &finger(10.0, 10.0), MS(0), 2.0);
        console.touch(Phase::Up, &[], MS(50), 2.0);
        assert!(console.wants_keyboard && guest.take().is_empty(), "a tap on a terminal is the wish to type");
    }

    #[test]
    fn earlier_lines_of_the_terminal_come_back() {
        let (mut console, guest) = console(true, false);
        let lines: String = (0..60).map(|n| format!("line {n}\r\n")).collect();
        guest.terminal.feed(lines.as_bytes());
        console.touch(Phase::Down, &finger(100.0, 100.0), MS(0), 2.0);
        console.touch(Phase::Move, &finger(100.0, 400.0), MS(50), 2.0);
        console.touch(Phase::Up, &[], MS(90), 2.0);
        let back = guest.terminal.back();
        assert!(back > 3, "{back}");
        // It was moving when it was let go, and goes on for a while.
        for frame in 1..100 {
            console.tick(MS(90 + frame * 16), 2.0);
        }
        assert!(guest.terminal.back() > back + 5 && console.speed.0 == 0.0, "{}", guest.terminal.back());
        console.write('x');
        assert_eq!(guest.terminal.back(), 0, "typing shows where the cursor is again");
        // Programs that fill the screen have no earlier lines, and scroll themselves.
        guest.take();
        guest.terminal.feed(b"\x1b[?1049h");
        console.touch(Phase::Down, &finger(100.0, 100.0), MS(3000), 2.0);
        console.touch(Phase::Move, &finger(100.0, 180.0), MS(3050), 2.0);
        console.touch(Phase::Up, &[], MS(3200), 2.0);
        assert!(guest.take().iter().all(|h| h == r#"sent "\u{1b}[A""#), "up, once for each line");
        assert_eq!(guest.terminal.back(), 0);
    }

    #[test]
    fn text_of_the_terminal_is_chosen_with_a_finger() {
        let (mut console, guest) = console(true, false);
        guest.terminal.feed(b"look at https://example.org/a now\r\nand more");
        let mut fonts = crate::canvas::Fonts::default();
        let mut pixels = vec![0; 1600 * 1200];
        let mut canvas = Canvas::new(&mut pixels, 1600, 1600, 1200, &mut fonts);
        console.paint(&mut canvas, Rect::new(0, 0, 1600, 1200), 2.0, MS(0));
        let at = |console: &Console, row: i32, column: i32| {
            let ((x, y), (wide, high)) = (console.origin, console.letter);
            finger((x + column * wide + wide / 2) as f32, (y + row * high + high / 2) as f32)
        };
        console.touch(Phase::Down, &at(&console, 0, 12), MS(0), 2.0);
        assert!(console.tick(MS(520), 2.0) && console.choosing);
        console.touch(Phase::Up, &[], MS(600), 2.0);
        assert_eq!(guest.terminal.chosen().as_deref(), Some("https://example.org/a"));
        // Another finger moves the end of it.
        console.touch(Phase::Down, &at(&console, 0, 20), MS(1000), 2.0);
        console.touch(Phase::Move, &at(&console, 1, 2), MS(1100), 2.0);
        console.touch(Phase::Up, &[], MS(1150), 2.0);
        assert_eq!(guest.terminal.chosen().as_deref(), Some("https://example.org/a now\nand"));
        console.touch(Phase::Down, &at(&console, 1, 2), MS(2000), 2.0);
        console.touch(Phase::Up, &[], MS(2050), 2.0);
        assert!(!console.choosing && guest.terminal.chosen().is_none() && !console.wants_keyboard);
    }

    #[test]
    fn a_terminal_fills_the_space_it_gets() {
        let guest = Fake::plain();
        let mut console = Console::new(guest.clone(), "Test", false, false);
        let mut fonts = crate::canvas::Fonts::default();
        let mut pixels = vec![0; 1600 * 1200];
        let mut canvas = Canvas::new(&mut pixels, 1600, 1600, 1200, &mut fonts);
        console.paint(&mut canvas, Rect::new(0, 0, 1600, 1200), 2.0, MS(0));
        assert_eq!(guest.take(), ["fit 35x105"]);
        // While the keyboard slides in, programs are left alone.
        for step in 1..=5 {
            console.paint(&mut canvas, Rect::new(0, 0, 1600, 1200 - step * 100), 2.0, MS(step as u64 * 16));
            console.tick(MS(step as u64 * 16), 2.0);
        }
        assert!(guest.take().is_empty());
        console.tick(MS(300), 2.0);
        assert_eq!(guest.take(), ["fit 20x105"]);
        // Two fingers make the letters larger, so that fewer fit.
        console.touch(Phase::Down, &two((300.0, 300.0), (400.0, 300.0)), MS(1000), 2.0);
        console.touch(Phase::Move, &two((250.0, 300.0), (450.0, 300.0)), MS(1050), 2.0);
        console.touch(Phase::Up, &[], MS(1100), 2.0);
        console.paint(&mut canvas, Rect::new(0, 0, 1600, 700), 2.0, MS(1100));
        console.tick(MS(1300), 2.0);
        assert_eq!((guest.take(), console.letters), (vec!["fit 10x52".to_owned()], 2.0));
    }

    #[test]
    fn the_resolution_follows_the_space_once_it_is_settled() {
        let guest = Fake::new(true);
        let mut console = Console::new(guest.clone(), "Test", true, true);
        let mut fonts = crate::canvas::Fonts::default();
        let mut pixels = vec![0; 1600 * 1200];
        let mut canvas = Canvas::new(&mut pixels, 1600, 1600, 1200, &mut fonts);
        console.paint(&mut canvas, Rect::new(0, 0, 1600, 1200), 2.0, MS(0));
        console.tick(MS(100), 2.0);
        assert!(guest.take().is_empty(), "not while the screen may still be turning");
        console.tick(MS(700), 2.0);
        console.tick(MS(900), 2.0);
        assert_eq!(guest.take(), ["size 848x640"]);
    }
}
