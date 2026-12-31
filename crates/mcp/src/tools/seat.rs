//! Something with a screen, a mouse and a keyboard, and the hands of an agent on it. That can be a virtual machine, and
//! also a desktop of an application that embeds this.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::display::{Area, Display, button};
use emupilot_tools_proto::Rect;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use uuid::Uuid;

use super::state::Desk;
use super::{Call, Reply, shortened};
use crate::image;

/// Between the parts of a click, so that programs that look only now and then notice them.
pub const BEAT: Duration = Duration::from_millis(40);
const MOST_ACTIONS: usize = 50;
/// How a mouse that only knows movements goes somewhere. Guests make fast movements longer than they are.
const STRIDE: i32 = 4;
const STRIDE_TIME: Duration = Duration::from_millis(8);

/// Something that is held until it is dropped, such as keys.
pub trait Held {}

impl<T> Held for T {}

/// A screen that agents see and use.
pub trait Seat {
    /// Tells it apart from others.
    fn id(&self) -> Uuid;

    fn display(&self) -> &Display;

    /// What has become of it, if it is not the same any more.
    fn news(&self) -> Option<&'static str>;

    /// An agent is about to do that. Fails while the user wants to be alone with it.
    fn notice(&self, what: &str) -> Result<()>;

    /// Whether it has a mouse at least, when it does not know places.
    fn has_mouse(&self) -> bool {
        true
    }

    fn type_text(&self, text: &str) -> Result<()>;

    /// Presses keys together for a moment, such as `ctrl+s`.
    fn press(&self, keys: &str) -> Result<()>;

    /// The same until what this gives is dropped.
    fn hold<'a>(&'a self, keys: &str) -> Result<Box<dyn Held + 'a>>;

    /// Turns a wheel that goes to the sides by one notch. False where there is none.
    fn scroll_sideways(&self, _at: (usize, usize), _delta: i32) -> Result<bool> {
        Ok(false)
    }

    /// What a picture does not say, such as which window has the keys.
    fn front(&self) -> Option<String> {
        None
    }

    /// What to know about a screen on which there is nothing.
    fn why_blank(&self) -> &'static str {
        ""
    }

    /// Lets go of all buttons, at some place, for an agent that has left.
    fn letting_go(&self) -> Box<dyn Fn(usize, usize) + Send>;
}

// ---- Pictures ------------------------------------------------------------------------------------------

/// How the pixels of a guest and those of its pictures relate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    pub guest: (usize, usize),
    pub shown: (usize, usize),
}

impl Scale {
    pub fn new(width: usize, height: usize) -> Self {
        Self { guest: (width, height), shown: image::fit(width, height) }
    }

    pub fn of(display: &Display) -> Result<Self> {
        let (width, height) = display.size();
        ensure!(width > 0 && height > 0, "There is no picture yet.");
        Ok(Self::new(width, height))
    }

    /// The pixel of the guest in the middle of one in the picture.
    pub fn to_guest(self, [x, y]: [u32; 2]) -> Result<(usize, usize)> {
        let (x, y, (w, h)) = (x as usize, y as usize, self.shown);
        ensure!(x < w && y < h, "{x}, {y} is outside of the picture, which has {w} x {h} pixels.");
        Ok(((2 * x + 1) * self.guest.0 / (2 * w), (2 * y + 1) * self.guest.1 / (2 * h)))
    }

    pub fn to_picture(self, rect: Rect) -> Rect {
        let x = |v: i32| (v as i64 * self.shown.0 as i64 / self.guest.0.max(1) as i64) as i32;
        let y = |v: i32| (v as i64 * self.shown.1 as i64 / self.guest.1.max(1) as i64) as i32;
        Rect { x: x(rect.x), y: y(rect.y), w: x(rect.w), h: y(rect.h) }
    }

    /// The same for [left, top, width, height].
    pub fn of_picture(self, [x, y, w, h]: [i32; 4]) -> [i32; 4] {
        let Rect { x, y, w, h } = self.to_picture(Rect { x, y, w, h });
        [x, y, w, h]
    }
}

/// The whole screen as the agent gets it, and what there is to say about it.
pub fn picture(call: &Call, seat: &dyn Seat) -> Result<(image::Snapshot, String)> {
    let display = seat.display();
    Scale::of(display)?;
    let desk = call.server.state.desk(call.caller.connection, seat);
    let mut desk = desk.lock().unwrap_or_else(PoisonError::into_inner);
    let image::Snapshot { picture: whole, _bytes } = image::capture(display, None, desk.pointer)?;
    desk.seen = Some((whole.width, whole.height));
    drop(desk);
    let scale = Scale::new(whole.width, whole.height);
    let mut text = format!("{} x {} pixels.", scale.shown.0, scale.shown.1);
    if whole.is_blank() {
        text += &format!(" There is nothing on the screen.{}", seat.why_blank());
    }
    Ok((image::Snapshot { picture: whole.shrunk_to(scale.shown.0, scale.shown.1), _bytes }, text))
}

/// Adds the screen, and in words what a picture does not say.
pub fn show(call: &Call, seat: &dyn Seat, reply: Reply) -> Result<Reply> {
    if let Some(news) = seat.news() {
        return Ok(reply.and_text(news));
    }
    let (picture, mut text) = picture(call, seat)?;
    if let Some(front) = seat.front() {
        text += &format!(" {front}");
    }
    let png = picture.picture.png()?;
    reply.and_text(text).and_image(call, "image/png", &png)
}

/// A text of a guest, with quotes and on one line.
pub fn quoted(text: &str, limit: usize) -> String {
    let text = match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    };
    Value::from(text).to_string()
}

/// Waits until the guest has drawn what it wants to draw about what was just done.
pub fn settle(call: &Call, display: &Display) -> Result<()> {
    call.pause(Duration::from_millis(150))?;
    let (start, mut quiet, mut seen) = (Instant::now(), Instant::now(), display.updates());
    while start.elapsed() < Duration::from_secs(2) && quiet.elapsed() < Duration::from_millis(250) {
        call.pause(Duration::from_millis(25))?;
        let now = display.updates();
        if now != seen {
            (seen, quiet) = (now, Instant::now());
        }
    }
    Ok(())
}

/// Models write the number of a window with and without quotes.
pub fn text_or_number<'de, D: Deserializer<'de>>(source: D) -> std::result::Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(source)? {
        Value::Null => None,
        Value::String(text) => Some(text),
        Value::Number(number) => Some(number.to_string()),
        other => return Err(serde::de::Error::custom(format!("{other} is not a title or number"))),
    })
}

// ---- Mouse and keyboard --------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    action: Action,
    /// [x, y] for the mouse. Clicks and scroll without it happen where the pointer is. For cursor_position, where
    /// the picture shows the pointer if that is not where it was meant to be.
    coordinate: Option<[u32; 2]>,
    /// [x, y] where left_click_drag begins.
    start_coordinate: Option<[u32; 2]>,
    /// For type, the text. For key and hold_key, the keys, such as `ctrl+s`, `win+r` or `page_down`, and for key also
    /// several one after another: `down down enter`. For the mouse, keys to hold meanwhile, such as `shift`.
    text: Option<String>,
    /// For scroll.
    scroll_direction: Option<Direction>,
    /// For scroll: notches of the wheel. 3 when left out.
    scroll_amount: Option<u32>,
    /// For wait and hold_key: seconds.
    #[serde(alias = "seconds")]
    duration: Option<f64>,
    /// For zoom: [left, top, right, bottom].
    region: Option<[u32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    LeftClick,
    RightClick,
    MiddleClick,
    DoubleClick,
    TripleClick,
    MouseMove,
    LeftClickDrag,
    LeftMouseDown,
    LeftMouseUp,
    Scroll,
    Type,
    Key,
    HoldKey,
    Wait,
    Screenshot,
    Zoom,
    CursorPosition,
}

impl Action {
    fn looks(self) -> bool {
        matches!(self, Self::Wait | Self::Screenshot | Self::Zoom | Self::CursorPosition)
    }

    fn name(self) -> String {
        let mut name = String::new();
        for c in format!("{self:?}").chars() {
            if c.is_uppercase() && !name.is_empty() {
                name.push('_');
            }
            name.extend(c.to_lowercase());
        }
        name
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// Also takes one action without the list around it, as models know it from other tools of this kind.
pub fn single_action(input: &mut Value) {
    let Some(all) = input.as_object_mut() else { return };
    if all.contains_key("action") && !all.contains_key("actions") {
        let mut step = std::mem::take(all);
        for key in ["vm", "space", "display", "screenshot"] {
            if let Some(value) = step.remove(key) {
                all.insert(key.into(), value);
            }
        }
        all.insert("actions".into(), json!([step]));
    }
}

/// Whether what a tool with such actions was given only looks.
pub fn only_looks(input: &Value) -> bool {
    let actions = input["actions"].as_array().into_iter().flatten().map(|step| &step["action"]);
    let single = Some(&input["action"]).filter(|action| !action.is_null());
    actions.chain(single).all(|action| Action::deserialize(action).is_ok_and(Action::looks))
}

/// Whether any of them does something. Fails when there are too many.
pub fn acts(actions: &[Step]) -> Result<bool> {
    ensure!(actions.len() <= MOST_ACTIONS, "At most {MOST_ACTIONS} actions at once.");
    Ok(actions.iter().any(|s| !s.action.looks()))
}

pub(super) fn locked(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does all of that in this order, and shows what came of it if that is wanted.
pub fn operate(call: &Call, seat: &dyn Seat, actions: &[Step], screenshot: bool) -> Result<Reply> {
    let acts = acts(actions)?;
    let _watching = seat.display().watch();
    let hands = call.server.state.hands(seat.id());
    let _hands = acts.then(|| locked(&hands));
    let desk = call.server.state.desk(call.caller.connection, seat);
    let hand = Hand { call, seat, desk: &desk };

    let mut reply = Reply::default();
    let count = actions.len();
    for (i, step) in actions.iter().enumerate() {
        if i > 0 && !actions[i - 1].action.looks() {
            // Programs need a moment to do what they were told.
            call.pause(Duration::from_millis(100))?;
        }
        match hand.perform(step, reply) {
            Ok(more) => reply = more,
            Err((before, problem)) => {
                call.is_wanted()?;
                let mut text = format!("{problem:#}");
                if count > 1 {
                    let name = step.action.name();
                    text = format!(
                        "Action {} of {count} ({name}) failed, and those after it were not done. {text}",
                        i + 1
                    );
                }
                if actions[..i].iter().any(|step| !step.action.looks()) {
                    text.push_str(" Do not repeat completed actions.");
                }
                let failed = before.and_text(text).with_failure();
                if screenshot
                    && !matches!(step.action, Action::Screenshot | Action::Zoom)
                    && let Ok(extra) = show(call, seat, Reply::default())
                {
                    return Ok(failed.and(extra));
                }
                return Ok(failed);
            }
        }
    }
    if acts {
        settle(call, seat.display())?;
    }
    let has_picture = matches!(actions.last(), Some(s) if matches!(s.action, Action::Screenshot | Action::Zoom));
    match screenshot && !has_picture {
        true if acts => Ok(reply.after_action(show(call, seat, Reply::default()))),
        true => show(call, seat, reply),
        false if reply.is_empty() => Ok(reply.and_text("Done.")),
        false => Ok(reply),
    }
}

/// An agent at the mouse and the keyboard.
pub(super) struct Hand<'a> {
    pub call: &'a Call<'a>,
    pub seat: &'a dyn Seat,
    pub desk: &'a Mutex<Desk>,
}

impl Hand<'_> {
    /// Gives back what there was to say before, also when it fails.
    fn perform(&self, step: &Step, reply: Reply) -> std::result::Result<Reply, (Reply, anyhow::Error)> {
        let text = match self.try_step(step) {
            Err(e) => return Err((reply, e)),
            Ok(Outcome::Done) => return Ok(reply),
            Ok(Outcome::Say(text)) => return Ok(reply.and_text(text)),
            Ok(Outcome::Show(text, png)) => {
                return match Reply::text(text).and_image(self.call, "image/png", &png) {
                    Ok(image) => Ok(reply.and(image)),
                    Err(e) => Err((reply, e)),
                };
            }
            Ok(Outcome::Screen) => Reply::default(),
        };
        match show(self.call, self.seat, text) {
            Ok(picture) => Ok(reply.and(picture)),
            Err(e) => Err((reply, e)),
        }
    }

    fn try_step(&self, step: &Step) -> Result<Outcome> {
        let display = self.seat.display();
        let text = || step.text.as_deref().filter(|t| !t.is_empty()).context("`text` is missing.");
        let keys = step.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let held = || keys.map(|k| self.seat.hold(k)).transpose();
        let limited = |most: f64| Duration::from_secs_f64(step.duration.unwrap_or(1.0).clamp(0.0, most));
        if let Some(news) = self.seat.news() {
            bail!("{news}");
        }
        match step.action {
            Action::LeftClick => self.click(step, button::LEFT, 1)?,
            Action::DoubleClick => self.click(step, button::LEFT, 2)?,
            Action::TripleClick => self.click(step, button::LEFT, 3)?,
            Action::RightClick => self.click(step, button::RIGHT, 1)?,
            Action::MiddleClick => self.click(step, button::MIDDLE, 1)?,
            Action::MouseMove => {
                let to = self.spot(step.coordinate, true)?;
                self.notice(&format!("Moving the pointer to {}, {}", to.0, to.1))?;
                let buttons = self.desk().buttons;
                if buttons == 0 { self.place(to, 0) } else { self.glide(to, buttons)? }
            }
            Action::LeftClickDrag => {
                let from = self.spot(step.start_coordinate, false)?;
                let to = self.spot(step.coordinate, true)?;
                self.notice(&format!("Dragging from {}, {} to {}, {}", from.0, from.1, to.0, to.1))?;
                let _held = held()?;
                self.drag(from, to)?;
            }
            Action::LeftMouseDown | Action::LeftMouseUp => {
                let down = step.action == Action::LeftMouseDown;
                let at = self.spot(step.coordinate, false)?;
                self.notice(&format!("{} a button at {}, {}", if down { "Holding" } else { "Releasing" }, at.0, at.1))?;
                let buttons = self.desk().buttons;
                self.place(at, buttons);
                self.call.pause(BEAT)?;
                self.place(at, if down { buttons | button::LEFT } else { buttons & !button::LEFT });
            }
            Action::Scroll => {
                let direction = step.scroll_direction.context("`scroll_direction` is missing.")?;
                let at = self.spot(step.coordinate, false)?;
                self.notice(&format!("Scrolling at {}, {}", at.0, at.1))?;
                let _held = held()?;
                self.scroll(at, direction, step.scroll_amount.unwrap_or(3).min(100))?;
            }
            Action::Type => {
                let text = text()?;
                self.notice(&format!("Typing {} characters", text.chars().count()))?;
                let letters: Vec<char> = text.chars().collect();
                for part in letters.chunks(300) {
                    self.call.is_wanted()?;
                    self.seat.type_text(&part.iter().collect::<String>())?;
                }
            }
            Action::Key => {
                let text = text()?;
                self.notice(&format!("Pressing {}", shortened(text.trim(), 60)))?;
                for chord in chords(text) {
                    self.call.is_wanted()?;
                    self.seat.press(chord)?;
                }
            }
            Action::HoldKey => {
                let text = text()?;
                self.notice(&format!("Holding {}", shortened(text.trim(), 60)))?;
                let _held = self.seat.hold(text)?;
                self.call.pause(limited(60.0))?;
            }
            Action::Wait => self.call.pause(limited(120.0))?,
            Action::Screenshot => return Ok(Outcome::Screen),
            Action::Zoom => return self.zoom(step.region.context("`region` is missing.")?),
            Action::CursorPosition => {
                let scale = Scale::of(display)?;
                if let Some(at) = step.coordinate {
                    self.correct(scale.to_guest(at)?)?;
                }
                let known = display.cursor_spot().flatten().or(self.desk().pointer.map(|(x, y)| (x as i32, y as i32)));
                return Ok(Outcome::Say(match known {
                    Some((x, y)) => {
                        let at = scale.to_picture(Rect { x, y, w: 0, h: 0 });
                        format!("The pointer is at {}, {}.", at.x, at.y)
                    }
                    None => "Where the pointer is, is not known.".into(),
                }));
            }
        }
        Ok(Outcome::Done)
    }

    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notice(&self, what: &str) -> Result<()> {
        self.seat.notice(what)
    }

    /// The pixel of the guest an agent means, or where its pointer is.
    fn spot(&self, coordinate: Option<[u32; 2]>, needed: bool) -> Result<(usize, usize)> {
        let scale = Scale::of(self.seat.display())?;
        let desk = self.desk();
        if !self.seat.display().is_absolute() && !self.seat.has_mouse() {
            bail!("The guest does not know its mouse yet, which it learns while it starts. Use the keyboard.");
        }
        match coordinate {
            Some(at) => {
                if desk.seen.is_some_and(|seen| seen != scale.guest) {
                    bail!("The resolution of the screen has changed. Choose the place again.");
                }
                scale.to_guest(at)
            }
            None if needed => bail!("`coordinate` is missing."),
            None => desk.pointer.context("Say where, with `coordinate`."),
        }
    }

    /// Puts the pointer somewhere, with these buttons held.
    fn place(&self, (x, y): (usize, usize), buttons: u8) {
        let mut desk = self.desk();
        let (from, held) = (desk.pointer, desk.buttons);
        let pull = desk.pull.unwrap_or((1.0, 1.0));
        (desk.pointer, desk.buttons) = (Some((x, y)), buttons);
        drop(desk);
        let display = self.seat.display();
        if display.is_absolute() {
            return display.pointer(x, y, buttons);
        }
        if from != Some((x, y)) {
            let count =
                |at: (usize, usize)| ((at.0 as f64 * pull.0).round() as i32, (at.1 as f64 * pull.1).round() as i32);
            // The corner is the only place that can be reached for sure. Nothing is dragged there.
            let from = from.filter(|_| held != 0).map_or_else(|| self.corner(), count);
            for (dx, dy) in strides(from, count((x, y))) {
                display.pointer_relative(dx, dy, held);
                std::thread::sleep(STRIDE_TIME);
            }
        }
        display.pointer_relative(0, 0, buttons);
    }

    fn corner(&self) -> (i32, i32) {
        const FAR: i32 = 120;
        let (w, h) = self.seat.display().size();
        for _ in 0..(4 * w.max(h) as i32 / FAR).max(1) {
            self.seat.display().pointer_relative(-FAR, -FAR, 0);
            std::thread::sleep(STRIDE_TIME);
        }
        std::thread::sleep(BEAT);
        (0, 0)
    }

    /// Learns from the place where the pointer has really come to.
    fn correct(&self, at: (usize, usize)) -> Result<()> {
        ensure!(
            !self.seat.display().is_absolute(),
            "This guest knows places, so the pointer is where it was put. Leave `coordinate` out."
        );
        let mut desk = self.desk();
        let meant = desk.pointer.context("Move the pointer somewhere first.")?;
        let pull = desk.pull.unwrap_or((1.0, 1.0));
        desk.pull = Some((better_pull(pull.0, meant.0, at.0), better_pull(pull.1, meant.1, at.1)));
        desk.pointer = Some(at);
        Ok(())
    }

    fn press(&self, at: (usize, usize), buttons: u8) {
        let display = self.seat.display();
        match display.is_absolute() {
            true => display.pointer(at.0, at.1, buttons),
            false => display.pointer_relative(0, 0, buttons),
        }
    }

    fn click(&self, step: &Step, button: u8, times: u32) -> Result<()> {
        let at = self.spot(step.coordinate, false)?;
        self.notice(&format!("Clicking at {}, {}", at.0, at.1))?;
        let keys = step.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let _held = keys.map(|k| self.seat.hold(k)).transpose()?;
        self.click_at(at, button, times)
    }

    pub fn click_at(&self, at: (usize, usize), button: u8, times: u32) -> Result<()> {
        // Something else that is held stays held.
        let others = self.desk().buttons & !button;
        self.place(at, others);
        for _ in 0..times {
            std::thread::sleep(BEAT);
            self.place(at, others | button);
            std::thread::sleep(BEAT);
            self.place(at, others);
        }
        Ok(())
    }

    fn drag(&self, from: (usize, usize), to: (usize, usize)) -> Result<()> {
        self.place(from, 0);
        std::thread::sleep(BEAT);
        self.place(from, button::LEFT);
        std::thread::sleep(BEAT * 2);
        let result = self.glide(to, button::LEFT);
        std::thread::sleep(BEAT * 2);
        self.place(to, 0);
        result
    }

    /// Moves in steps, because programs only take it for dragging when there is a way in between.
    fn glide(&self, to: (usize, usize), buttons: u8) -> Result<()> {
        const STEPS: i64 = 12;
        let from = self.desk().pointer.unwrap_or(to);
        for i in 1..=STEPS {
            self.call.is_wanted()?;
            let between = |a: usize, b: usize| (a as i64 + (b as i64 - a as i64) * i / STEPS) as usize;
            self.place((between(from.0, to.0), between(from.1, to.1)), buttons);
            std::thread::sleep(Duration::from_millis(16));
        }
        Ok(())
    }

    fn scroll(&self, at: (usize, usize), direction: Direction, notches: u32) -> Result<()> {
        let buttons = self.desk().buttons;
        self.place(at, buttons);
        std::thread::sleep(BEAT);
        let (wheel, sideways) = match direction {
            Direction::Up => (button::WHEEL_UP, 0),
            Direction::Down => (button::WHEEL_DOWN, 0),
            Direction::Left => (button::WHEEL_UP, -120),
            Direction::Right => (button::WHEEL_DOWN, 120),
        };
        let mut _shift = None;
        if sideways != 0 && notches > 0 {
            if self.seat.scroll_sideways(at, sideways)? {
                for _ in 1..notches {
                    std::thread::sleep(Duration::from_millis(16));
                    self.seat.scroll_sideways(at, sideways)?;
                }
                return Ok(());
            }
            // Most programs take it for the same.
            _shift = Some(self.seat.hold("shift")?);
        }
        for _ in 0..notches {
            self.call.is_wanted()?;
            self.press(at, buttons | wheel);
            self.press(at, buttons);
            std::thread::sleep(Duration::from_millis(16));
        }
        Ok(())
    }

    fn zoom(&self, [left, top, right, bottom]: [u32; 4]) -> Result<Outcome> {
        ensure!(left < right && top < bottom, "A region is [left, top, right, bottom].");
        let display = self.seat.display();
        let scale = Scale::of(display)?;
        let edge = |v: u32, shown: usize, guest: usize| (v as usize).min(shown) * guest / shown;
        let (x, y) = (edge(left, scale.shown.0, scale.guest.0), edge(top, scale.shown.1, scale.guest.1));
        let (x2, y2) = (edge(right, scale.shown.0, scale.guest.0), edge(bottom, scale.shown.1, scale.guest.1));
        ensure!(x < x2 && y < y2, "The region is outside of the picture.");
        let area = Area { x, y, w: x2 - x, h: y2 - y };
        let pointer = self.desk().pointer;
        let image::Snapshot { picture: part, _bytes } = image::capture(display, Some(area), pointer)?;
        let (w, h) = image::fit(part.width, part.height);
        let times = (1024 / w.max(h)).clamp(1, 4);
        let text = format!("The part from {left}, {top} to {right}, {bottom}, enlarged.");
        Ok(Outcome::Show(text, part.shrunk_to(w, h).enlarged(times).png()?))
    }
}

/// The movements from one place to another.
fn strides(from: (i32, i32), to: (i32, i32)) -> impl Iterator<Item = (i32, i32)> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let steps = (dx.abs().max(dy.abs()) + STRIDE - 1) / STRIDE;
    let at = move |i: i32| (dx * i / steps, dy * i / steps);
    (1..=steps).map(move |i| (at(i).0 - at(i - 1).0, at(i).1 - at(i - 1).1))
}

/// What brings the pointer to where it was meant to be, after it has only come to `real`. Places at the edge say
/// little, because the pointer stops there.
fn better_pull(pull: f64, meant: usize, real: usize) -> f64 {
    match meant < 16 || real < 4 {
        true => pull,
        false => (pull * meant as f64 / real as f64).clamp(0.05, 20.0),
    }
}

enum Outcome {
    Done,
    Say(String),
    Show(String, Vec<u8>),
    /// The whole screen is wanted.
    Screen,
}

/// The combinations in a text. `page down` is one key, and `down down` are two.
fn chords(text: &str) -> Vec<&str> {
    if emupilot_core::keys::chord(text).is_ok() { vec![text.trim()] } else { text.split_whitespace().collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_in_pictures_are_places_in_the_guest() {
        let scale = Scale::new(2560, 1600);
        assert!(scale.shown.0 < 1500);
        for at in [[0, 0], [700, 400], [scale.shown.0 as u32 - 1, scale.shown.1 as u32 - 1]] {
            let (x, y) = scale.to_guest(at).unwrap();
            assert!(x < 2560 && y < 1600);
            let back = scale.to_picture(Rect { x: x as i32, y: y as i32, w: 0, h: 0 });
            assert_eq!([back.x as u32, back.y as u32], at);
        }
        assert!(scale.to_guest([scale.shown.0 as u32, 0]).is_err());
        assert_eq!(Scale::new(800, 600).to_guest([799, 5]).unwrap(), (799, 5));
    }

    #[test]
    fn a_mouse_that_only_moves_arrives() {
        for (from, to) in [((0, 0), (601, 33)), ((10, 300), (2, 7)), ((5, 5), (5, 5)), ((0, 0), (1, 0))] {
            let all: Vec<_> = strides(from, to).collect();
            assert!(all.iter().all(|(dx, dy)| dx.abs() <= STRIDE && dy.abs() <= STRIDE));
            let end = all.iter().fold(from, |at, by| (at.0 + by.0, at.1 + by.1));
            assert_eq!(end, to);
        }
        // Twice as fast as expected, so half of the way is enough.
        assert_eq!(better_pull(1.0, 100, 200), 0.5);
        assert_eq!(better_pull(0.5, 100, 100), 0.5);
        assert_eq!(better_pull(1.0, 100, 0), 1.0);
    }

    #[test]
    fn one_action_does_not_need_a_list() {
        let mut input = json!({ "vm": "a", "action": "left_click", "coordinate": [1, 2] });
        single_action(&mut input);
        assert_eq!(input, json!({ "vm": "a", "actions": [{ "action": "left_click", "coordinate": [1, 2] }] }));
        assert_eq!(Step::deserialize(&input["actions"][0]).unwrap().action, Action::LeftClick);
        let mut nothing = json!({});
        single_action(&mut nothing);
        assert_eq!(nothing, json!({}));
        assert_eq!(Action::LeftClickDrag.name(), "left_click_drag");
    }

    #[test]
    fn keys_come_alone_or_in_a_row() {
        assert_eq!(chords(" ctrl+s "), ["ctrl+s"]);
        assert_eq!(chords("page down"), ["page down"]);
        assert_eq!(chords("down down enter"), ["down", "down", "enter"]);
    }

    #[test]
    fn looking_is_told_from_acting_before_anything_is_done() {
        assert!(only_looks(&json!({})) && only_looks(&json!({ "action": "zoom" })));
        assert!(only_looks(&json!({ "actions": [{ "action": "wait" }, { "action": "screenshot" }] })));
        assert!(!only_looks(&json!({ "action": "left_click" })) && !only_looks(&json!({ "action": "dance" })));
        assert!(!only_looks(&json!({ "actions": [{ "action": "wait" }, { "action": "type", "text": "a" }] })));
    }
}
