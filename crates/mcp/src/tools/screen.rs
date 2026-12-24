//! The screen of a guest: pictures of it, mouse and keyboard, and the controls in its windows.

use std::fmt::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::base64;
use emupilot_core::display::{Area, Display, button};
use emupilot_core::model::Arch;
use emupilot_core::vm::{Power, Session, Vm};
use emupilot_tools_proto::copied::CopiedFiles;
use emupilot_tools_proto::{
    Answer, Ask, ClipboardKind, Element, ElementAction, GuestWindow, HostMessage, MAX_PAYLOAD, Rect, TASKBAR,
    WindowAction,
};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::state::Desk;
use super::{Call, Effect, Reply, Tool, shortened, size, tool, yes};
use crate::image::{self, Picture};

/// Between the parts of a click, so that programs that look only now and then notice them.
const BEAT: Duration = Duration::from_millis(40);
const MOST_ACTIONS: usize = 50;
/// Of files in the clipboard.
const MOST_COPIED: usize = 200;
/// How a mouse that only knows movements goes somewhere. Guests make fast movements longer than they are.
const STRIDE: i32 = 4;
const STRIDE_TIME: Duration = Duration::from_millis(8);
const PATIENCE: Duration = Duration::from_secs(20);
/// Share of the pixels that may differ while nothing happens: a cursor that blinks, a clock.
const STILL: usize = 5000;

pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "computer",
            "See and use the screen",
            "Uses mouse and keyboard, and then takes a picture of the screen. Without `actions` it only takes the \
             picture. Works with every guest, also while it boots and in the firmware setup.\n\
             Give several actions at once when no picture is needed in between, such as a click into a field, the \
             text, and the key enter. Coordinates are [x, y] in pixels of the last full picture; zoom shows details \
             but does not change them. Text for type goes to whatever has the focus, whatever the keyboard layout.\n\
             Old and small systems have a mouse that only knows movements. If the picture shows the pointer in \
             another place than wanted, say where it is with cursor_position and `coordinate`, and what follows is \
             right.",
            Effect::Changes,
            computer,
        )
        .adapting(single_action),
        tool(
            "read_screen",
            "Read the controls on the screen",
            "Lists the controls in a window of a Windows guest: buttons, fields with their contents, menus, lists, \
             text. Each line is [element] role \"name\" = \"value\" {states} x,y width x height, indented below what \
             it is part of. Use the elements with act_on, or their places with computer. Faster and more certain than \
             a picture. Needs EmuPilot Tools and somebody signed in.",
            Effect::Looks,
            read_screen,
        ),
        tool(
            "act_on",
            "Use a control on the screen",
            "Does something with an element from read_screen: clicks it, puts text into it, opens or closes it. Brings \
             it into view first. `look` reads its whole text. Answers what the element is like afterwards.",
            Effect::Changes,
            act_on,
        ),
        tool(
            "windows",
            "Work with windows",
            "Lists the open windows of a Windows guest from front to back, or activates, closes, minimizes, maximizes, \
             restores or moves one of them.",
            Effect::Changes,
            windows,
        ),
        tool(
            "wait_for",
            "Wait for something on the screen",
            "Waits until a text or window appears or is gone, until the screen changes or stops changing, or until \
             the virtual machine is off. Better than waiting for some time and looking again.",
            Effect::Looks,
            wait_for,
        ),
        tool(
            "clipboard",
            "Use the guest's clipboard",
            "Reads what was copied in a Windows guest: text, a picture, or which files. Or puts a text, a picture or \
             files of the guest there to be pasted. The clipboard of this computer stays as it is. Needs EmuPilot \
             Tools and somebody signed in.",
            Effect::Changes,
            clipboard,
        ),
    ]
}

// ---- Pictures ------------------------------------------------------------------------------------------

/// How the pixels of a guest and those of its pictures relate.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Scale {
    guest: (usize, usize),
    shown: (usize, usize),
}

impl Scale {
    fn new(width: usize, height: usize) -> Self {
        Self { guest: (width, height), shown: image::fit(width, height) }
    }

    fn of(display: &Display) -> Result<Self> {
        let (width, height) = display.size();
        ensure!(width > 0 && height > 0, "The virtual machine does not show anything yet.");
        Ok(Self::new(width, height))
    }

    /// The pixel of the guest in the middle of one in the picture.
    fn to_guest(self, [x, y]: [u32; 2]) -> Result<(usize, usize)> {
        let (x, y, (w, h)) = (x as usize, y as usize, self.shown);
        ensure!(x < w && y < h, "{x}, {y} is outside of the picture, which has {w} x {h} pixels.");
        Ok(((2 * x + 1) * self.guest.0 / (2 * w), (2 * y + 1) * self.guest.1 / (2 * h)))
    }

    fn to_picture(self, rect: Rect) -> Rect {
        let x = |v: i32| (v as i64 * self.shown.0 as i64 / self.guest.0.max(1) as i64) as i32;
        let y = |v: i32| (v as i64 * self.shown.1 as i64 / self.guest.1.max(1) as i64) as i32;
        Rect { x: x(rect.x), y: y(rect.y), w: x(rect.w), h: y(rect.h) }
    }
}

pub fn session_of(vm: &Vm) -> Result<Arc<Session>> {
    match vm.session() {
        Some(session) => Ok(session),
        None if vm.power() == Power::Restarting => bail!("The virtual machine is restarting. Try again in a moment."),
        None => bail!("The virtual machine is not powered on. Start it with set_power."),
    }
}

/// The whole screen as the agent gets it.
pub fn picture(call: &Call, vm: &Arc<Vm>, session: &Session) -> Result<(Picture, String)> {
    let display = &session.display;
    Scale::of(display)?;
    let desk = call.server.state.desk(call.caller.connection, vm);
    let mut desk = desk.lock().unwrap_or_else(PoisonError::into_inner);
    let whole = image::capture(display, None, desk.pointer);
    desk.seen = Some((whole.width, whole.height));
    drop(desk);
    let scale = Scale::new(whole.width, whole.height);
    let mut text = format!("{} x {} pixels.", scale.shown.0, scale.shown.1);
    if whole.is_blank() {
        text += match vm.power() {
            Power::Paused => " There is nothing on the screen.",
            _ => " There is nothing on the screen. It may be asleep: press shift, or wait if the guest is starting.",
        };
    }
    Ok((whole.shrunk_to(scale.shown.0, scale.shown.1), text))
}

/// Adds the screen, and in words what a picture does not say.
fn show(call: &Call, vm: &Arc<Vm>, session: &Arc<Session>, reply: Reply) -> Result<Reply> {
    if let Some(news) = news(vm, session) {
        return Ok(reply.and_text(news));
    }
    let (picture, mut text) = picture(call, vm, session)?;
    if let Some(window) = active_window(vm) {
        text += &format!(" {window}");
    }
    Ok(reply.and_text(text).and_image("image/png", &picture.png()?))
}

/// What became of a session that has ended meanwhile.
fn news(vm: &Vm, session: &Arc<Session>) -> Option<&'static str> {
    match vm.session() {
        Some(now) if Arc::ptr_eq(&now, session) => None,
        Some(_) => Some("The virtual machine has restarted."),
        None if vm.power() == Power::Restarting => Some("The virtual machine is restarting."),
        None => Some("The virtual machine has powered off."),
    }
}

fn active_window(vm: &Vm) -> Option<String> {
    if !vm.status().guest.unity {
        return None;
    }
    let desktop = desktop(vm, Duration::from_secs(3)).ok()?;
    let active = desktop.windows.iter().find(|w| w.id == desktop.active)?;
    Some(format!("Active window: {} [{}].", quoted(&active.title, 200), active.id))
}

fn quoted(text: &str, limit: usize) -> String {
    let text = match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    };
    Value::from(text).to_string()
}

/// Waits until the guest has drawn what it wants to draw about what was just done.
fn settle(call: &Call, display: &Display) -> Result<()> {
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

// ---- Mouse and keyboard --------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Computer {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do, in this order.
    #[serde(default)]
    actions: Vec<Step>,
    /// Whether to end with a picture of the screen.
    #[serde(default = "yes")]
    screenshot: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Step {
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
fn single_action(input: &mut Value) {
    let Some(all) = input.as_object_mut() else { return };
    if all.contains_key("action") && !all.contains_key("actions") {
        let mut step = std::mem::take(all);
        for key in ["vm", "screenshot"] {
            if let Some(value) = step.remove(key) {
                all.insert(key.into(), value);
            }
        }
        all.insert("actions".into(), json!([step]));
    }
}

fn locked(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn computer(call: &Call, input: Computer) -> Result<Reply> {
    ensure!(input.actions.len() <= MOST_ACTIONS, "At most {MOST_ACTIONS} actions at once.");
    let acts = input.actions.iter().any(|s| !s.action.looks());
    let vm = if acts {
        call.enter(input.vm.as_deref())?
    } else {
        call.vm(input.vm.as_deref(), "Looking at the screen", false)?
    };
    let session = session_of(&vm)?;
    ensure!(!acts || vm.power() != Power::Paused, "The virtual machine is paused. Resume it with set_power.");
    let _watching = session.display.watch();
    let hands = call.server.state.hands(vm.id);
    let _hands = acts.then(|| locked(&hands));
    let desk = call.server.state.desk(call.caller.connection, &vm);
    let hand = Hand { call, vm: &vm, session: &session, desk: &desk };

    let mut reply = Reply::default();
    let count = input.actions.len();
    for (i, step) in input.actions.iter().enumerate() {
        if i > 0 && !input.actions[i - 1].action.looks() {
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
                let failed = before.and_text(text).with_failure();
                return if input.screenshot { show(call, &vm, &session, failed) } else { Ok(failed) };
            }
        }
    }
    if acts {
        settle(call, &session.display)?;
    }
    let has_picture = matches!(input.actions.last(), Some(s) if matches!(s.action, Action::Screenshot | Action::Zoom));
    match input.screenshot && !has_picture {
        true => show(call, &vm, &session, reply),
        false if reply.is_empty() => Ok(reply.and_text("Done.")),
        false => Ok(reply),
    }
}

struct Hand<'a> {
    call: &'a Call<'a>,
    vm: &'a Arc<Vm>,
    session: &'a Arc<Session>,
    desk: &'a Mutex<Desk>,
}

impl Hand<'_> {
    /// Gives back what there was to say before, also when it fails.
    fn perform(&self, step: &Step, reply: Reply) -> std::result::Result<Reply, (Reply, anyhow::Error)> {
        let text = match self.try_step(step) {
            Err(e) => return Err((reply, e)),
            Ok(Outcome::Done) => return Ok(reply),
            Ok(Outcome::Say(text)) => return Ok(reply.and_text(text)),
            Ok(Outcome::Show(text, png)) => return Ok(reply.and_text(text).and_image("image/png", &png)),
            Ok(Outcome::Screen) => Reply::default(),
        };
        match show(self.call, self.vm, self.session, text) {
            Ok(picture) => Ok(reply.and(picture)),
            Err(e) => Err((reply, e)),
        }
    }

    fn try_step(&self, step: &Step) -> Result<Outcome> {
        let display = &self.session.display;
        let text = || step.text.as_deref().filter(|t| !t.is_empty()).context("`text` is missing.");
        let keys = step.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let held = || keys.map(|k| self.vm.hold_keys(k)).transpose();
        let limited = |most: f64| Duration::from_secs_f64(step.duration.unwrap_or(1.0).clamp(0.0, most));
        if let Some(news) = news(self.vm, self.session) {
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
                    self.vm.type_text(&part.iter().collect::<String>())?;
                }
            }
            Action::Key => {
                let text = text()?;
                self.notice(&format!("Pressing {}", shortened(text.trim(), 60)))?;
                for chord in chords(text) {
                    self.call.is_wanted()?;
                    self.vm.press_keys(chord, BEAT)?;
                }
            }
            Action::HoldKey => {
                let text = text()?;
                self.notice(&format!("Holding {}", shortened(text.trim(), 60)))?;
                let _held = self.vm.hold_keys(text)?;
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
        self.call.host().notice(&self.call.caller, self.vm, what, true)
    }

    /// The pixel of the guest an agent means, or where its pointer is.
    fn spot(&self, coordinate: Option<[u32; 2]>, needed: bool) -> Result<(usize, usize)> {
        let scale = Scale::of(&self.session.display)?;
        let desk = self.desk();
        let status = self.vm.status();
        let has_mouse = status.game_mouse || status.config.arch == Arch::X86_64;
        if !has_mouse && !self.session.display.is_absolute() {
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
        let display = &self.session.display;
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
        let (w, h) = self.session.display.size();
        for _ in 0..(4 * w.max(h) as i32 / FAR).max(1) {
            self.session.display.pointer_relative(-FAR, -FAR, 0);
            std::thread::sleep(STRIDE_TIME);
        }
        std::thread::sleep(BEAT);
        (0, 0)
    }

    /// Learns from the place where the pointer has really come to.
    fn correct(&self, at: (usize, usize)) -> Result<()> {
        ensure!(
            !self.session.display.is_absolute(),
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
        match self.session.display.is_absolute() {
            true => self.session.display.pointer(at.0, at.1, buttons),
            false => self.session.display.pointer_relative(0, 0, buttons),
        }
    }

    fn click(&self, step: &Step, button: u8, times: u32) -> Result<()> {
        let at = self.spot(step.coordinate, false)?;
        self.notice(&format!("Clicking at {}, {}", at.0, at.1))?;
        let keys = step.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let _held = keys.map(|k| self.vm.hold_keys(k)).transpose()?;
        self.click_at(at, button, times)
    }

    fn click_at(&self, at: (usize, usize), button: u8, times: u32) -> Result<()> {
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
        if sideways != 0 {
            if self.vm.status().guest.unity {
                for _ in 0..notches {
                    self.vm.send_tools(&HostMessage::ScrollSideways { delta: sideways }, &[])?;
                    std::thread::sleep(Duration::from_millis(16));
                }
                return Ok(());
            }
            // Most programs take it for the same.
            _shift = Some(self.vm.hold_keys("shift")?);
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
        let display = &self.session.display;
        let scale = Scale::of(display)?;
        let edge = |v: u32, shown: usize, guest: usize| (v as usize).min(shown) * guest / shown;
        let (x, y) = (edge(left, scale.shown.0, scale.guest.0), edge(top, scale.shown.1, scale.guest.1));
        let (x2, y2) = (edge(right, scale.shown.0, scale.guest.0), edge(bottom, scale.shown.1, scale.guest.1));
        ensure!(x < x2 && y < y2, "The region is outside of the picture.");
        let area = Area { x, y, w: x2 - x, h: y2 - y };
        let pointer = self.desk().pointer;
        let part = image::capture(display, Some(area), pointer);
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

// ---- Controls ------------------------------------------------------------------------------------------

struct Desktop {
    active: u64,
    /// From front to back.
    windows: Vec<GuestWindow>,
}

fn desktop(vm: &Vm, timeout: Duration) -> Result<Desktop> {
    match vm.ask(false, Ask::Windows, &[], timeout)?.0 {
        Answer::Windows { active, windows, .. } => Ok(Desktop { active, windows }),
        _ => bail!("EmuPilot Tools gave an unexpected answer. Update it in the guest."),
    }
}

/// Fails with advice where the guest cannot say what is on its screen.
fn need_desktop(vm: &Vm) -> Result<()> {
    let status = vm.status();
    ensure!(status.power.is_live(), "The virtual machine is not powered on. Start it with set_power.");
    ensure!(
        status.guest.tools.is_some(),
        "EmuPilot Tools is not running in the guest, so only pictures show what is on its screen. Use computer."
    );
    ensure!(status.guest.unity, "Nobody is signed in to the guest. Sign in first, with computer.");
    Ok(())
}

/// The number of the window a name stands for. 0 is the active one.
fn window_of(vm: &Vm, name: Option<&str>) -> Result<u64> {
    let name = name.map(str::trim).unwrap_or_default();
    match name.to_lowercase().as_str() {
        "" | "active" => return Ok(0),
        "taskbar" | "desktop" => return Ok(TASKBAR),
        _ => {}
    }
    if let Ok(id) = name.parse() {
        return Ok(id);
    }
    let windows = desktop(vm, PATIENCE)?.windows;
    match find_window(&windows, name) {
        Some(window) => Ok(window.id),
        None => bail!("There is no window '{name}'. There are {}.", titles(&windows)),
    }
}

fn find_window<'a>(windows: &'a [GuestWindow], title: &str) -> Option<&'a GuestWindow> {
    let wanted = title.to_lowercase();
    let same = windows.iter().find(|w| w.title.to_lowercase() == wanted);
    same.or_else(|| windows.iter().find(|w| w.title.to_lowercase().contains(&wanted)))
}

fn titles(windows: &[GuestWindow]) -> String {
    let titles: Vec<_> =
        windows.iter().filter(|w| !w.title.is_empty()).map(|w| format!("'{}'", w.title)).take(20).collect();
    if titles.is_empty() { "none".into() } else { titles.join(", ") }
}

/// Models write the number of a window with and without quotes.
fn text_or_number<'de, D: Deserializer<'de>>(source: D) -> std::result::Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(source)? {
        Value::Null => None,
        Value::String(text) => Some(text),
        Value::Number(number) => Some(number.to_string()),
        other => return Err(serde::de::Error::custom(format!("{other} is not a title or number"))),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadScreen {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Which window: `active` (default, with its open menus), `taskbar` (with the desktop's icons), or the title or
    /// number of another one.
    #[serde(default, deserialize_with = "text_or_number")]
    window: Option<String>,
    /// Only controls with this text in their name, value or role.
    find: Option<String>,
    /// Also controls that are scrolled out of sight.
    #[serde(default)]
    all: bool,
    /// The most controls to read.
    #[serde(default = "three_hundred")]
    limit: u32,
}

fn three_hundred() -> u32 {
    300
}

struct Controls {
    window: u64,
    title: String,
    cut: bool,
    elements: Vec<Element>,
}

fn controls(vm: &Vm, window: u64, limit: u32, hidden: bool) -> Result<Controls> {
    let (answer, list) = vm.ask(false, Ask::Elements { window, limit, hidden }, &[], PATIENCE * 2)?;
    let Answer::Elements { window, title, cut } = answer else {
        bail!("EmuPilot Tools gave an unexpected answer. Update it in the guest.");
    };
    Ok(Controls {
        window,
        title,
        cut,
        elements: serde_json::from_slice(&list).context("The guest sent a damaged list.")?,
    })
}

fn read_screen(call: &Call, input: ReadScreen) -> Result<Reply> {
    let vm = call.vm(input.vm.as_deref(), "Reading the screen", false)?;
    need_desktop(&vm)?;
    let session = session_of(&vm)?;
    let wanted = window_of(&vm, input.window.as_deref())?;
    // What is looked for can be anywhere.
    let limit = if input.find.is_some() { 3000 } else { input.limit.clamp(1, 3000) };
    let found = controls(&vm, wanted, limit, input.all)?;
    let scale = Scale::of(&session.display)?;
    {
        let desk = call.server.state.desk(call.caller.connection, &vm);
        let mut desk = desk.lock().unwrap_or_else(PoisonError::into_inner);
        desk.seen = Some(scale.guest);
        if let Some(last) = found.elements.last() {
            desk.remember(last.id, if wanted == TASKBAR { 0 } else { found.window });
        }
    }
    let needle = input.find.as_deref().map(str::to_lowercase).filter(|n| !n.is_empty());
    let shown: Vec<_> = found.elements.iter().filter(|e| needle.as_deref().is_none_or(|n| mentions(e, n))).collect();
    let mut text = format!("Window {} [{}]\n", quoted(&found.title, 200), found.window);
    for element in shown.iter().take(input.limit as usize) {
        let indent = if needle.is_some() { 0 } else { element.depth.min(20) as usize };
        text += &format!("{}{}\n", " ".repeat(indent), line(element, scale, 300));
    }
    if shown.is_empty() {
        text += match needle {
            Some(_) => "No control here has that text.",
            None => "The program does not describe any controls. Look at a picture with computer instead.",
        };
    } else if found.cut || shown.len() > input.limit as usize {
        text += "There is more. Raise `limit`, or look for something with `find`.";
    }
    Ok(Reply::text(shortened(&text, 60_000)))
}

fn mentions(element: &Element, needle: &str) -> bool {
    [&element.name, &element.value, &element.role, &element.key].iter().any(|t| t.to_lowercase().contains(needle))
}

fn line(element: &Element, scale: Scale, limit: usize) -> String {
    let mut line = format!("[{}] {}", element.id, element.role);
    if !element.name.is_empty() {
        line += &format!(" {}", quoted(&element.name, limit));
    } else if !element.key.is_empty() {
        line += &format!(" #{}", element.key);
    }
    if !element.value.is_empty() && element.value != element.name {
        line += &format!(" = {}", quoted(&element.value, limit));
    }
    if !element.states.is_empty() {
        line += &format!(" {{{}}}", element.states.join(", "));
    }
    let r = scale.to_picture(element.rect);
    if r.w > 0 && r.h > 0 {
        line += &format!(" {},{} {}x{}", r.x, r.y, r.w, r.h);
    }
    line
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ActOn {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Number of the element from read_screen.
    element: u32,
    /// What to do with it.
    #[serde(default)]
    action: Deed,
    /// For set_value: the new value, which replaces the old one.
    value: Option<String>,
    /// Whether to answer with a picture of the screen as well.
    #[serde(default)]
    screenshot: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Deed {
    #[default]
    Click,
    DoubleClick,
    RightClick,
    SetValue,
    Focus,
    Expand,
    Collapse,
    Reveal,
    Look,
}

fn act_on(call: &Call, input: ActOn) -> Result<Reply> {
    let acts = input.action != Deed::Look;
    let vm = call.vm(input.vm.as_deref(), if acts { "Using a control" } else { "Reading a control" }, acts)?;
    need_desktop(&vm)?;
    let session = session_of(&vm)?;
    let _watching = session.display.watch();
    let act = |action| match vm.ask(false, Ask::Act { element: input.element, action }, &[], PATIENCE)?.0 {
        Answer::Element { element } => Ok(Some(element)),
        Answer::Done => Ok(None),
        _ => bail!("EmuPilot Tools gave an unexpected answer. Update it in the guest."),
    };
    if !acts {
        let element = act(ElementAction::Look)?.context("This element is gone. Read the screen again.")?;
        return Ok(Reply::text(line(&element, Scale::of(&session.display)?, usize::MAX)));
    }
    let hands = call.server.state.hands(vm.id);
    let _hands = locked(&hands);
    let desk = call.server.state.desk(call.caller.connection, &vm);
    match input.action {
        Deed::Click | Deed::DoubleClick | Deed::RightClick => {
            bring_forward(call, &vm, &desk, input.element)?;
            act(ElementAction::Reveal)?;
            let element = act(ElementAction::Look)?.context("This element is gone. Read the screen again.")?;
            ensure!(!element.states.iter().any(|s| s == "disabled"), "This element is disabled.");
            let hand = Hand { call, vm: &vm, session: &session, desk: &desk };
            let (button, times) = match input.action {
                Deed::DoubleClick => (button::LEFT, 2),
                Deed::RightClick => (button::RIGHT, 1),
                _ => (button::LEFT, 1),
            };
            match middle(&element, session.display.size()) {
                Some(at) => hand.click_at(at, button, times)?,
                None if input.action == Deed::Click => drop(act(ElementAction::Use)?),
                None => bail!("This element is out of sight, so the mouse does not reach it."),
            }
        }
        Deed::SetValue => {
            let value = input.value.context("`value` is missing.")?;
            act(ElementAction::SetValue { value })?;
        }
        Deed::Focus => drop(act(ElementAction::Focus)?),
        Deed::Expand => drop(act(ElementAction::Expand)?),
        Deed::Collapse => drop(act(ElementAction::Collapse)?),
        Deed::Reveal => drop(act(ElementAction::Reveal)?),
        Deed::Look => unreachable!("done above"),
    }
    settle(call, &session.display)?;
    if let Some(news) = news(&vm, &session) {
        return Ok(Reply::text(news));
    }
    let after = act(ElementAction::Look).ok().flatten();
    let mut text = match after {
        Some(element) => line(&element, Scale::of(&session.display)?, 300),
        None => "The element is gone now.".into(),
    };
    if input.screenshot {
        return show(call, &vm, &session, Reply::text(text));
    }
    if let Some(window) = active_window(&vm) {
        text += &format!("\n{window}");
    }
    Ok(Reply::text(text))
}

/// Where to click on something, if it can be seen.
fn middle(element: &Element, (width, height): (usize, usize)) -> Option<(usize, usize)> {
    let r = element.rect;
    if element.states.iter().any(|s| s == "offscreen") {
        return None;
    }
    let part = |start: i32, length: i32, most: usize| {
        let (from, to) = (start.max(0), (start + length).min(most as i32));
        (from < to).then_some((from + (to - from) / 2) as usize)
    };
    Some((part(r.x, r.w, width)?, part(r.y, r.h, height)?))
}

/// Another window could cover the element.
fn bring_forward(call: &Call, vm: &Vm, desk: &Mutex<Desk>, element: u32) -> Result<()> {
    let window = desk.lock().unwrap_or_else(PoisonError::into_inner).window_of(element);
    let Some(id) = window.filter(|id| *id != 0) else { return Ok(()) };
    let now = desktop(vm, PATIENCE)?;
    if now.active == id || !now.windows.iter().any(|w| w.id == id) {
        return Ok(());
    }
    vm.send_tools(&HostMessage::WindowAction { id, action: WindowAction::Activate }, &[])?;
    call.until(Duration::from_secs(2), || Ok((desktop(vm, PATIENCE)?.active == id).then_some(())))?;
    Ok(())
}

// ---- Windows -------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Windows {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    #[serde(default)]
    action: WindowDeed,
    /// Title or number of the window. The active one when left out.
    #[serde(default, deserialize_with = "text_or_number")]
    window: Option<String>,
    /// For move: [x, y, width, height].
    place: Option<[i32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum WindowDeed {
    #[default]
    List,
    Activate,
    Close,
    Minimize,
    Maximize,
    Restore,
    Move,
}

fn windows(call: &Call, input: Windows) -> Result<Reply> {
    let acts = input.action != WindowDeed::List;
    let what = if acts { "Arranging windows" } else { "Looking at the windows" };
    let vm = call.vm(input.vm.as_deref(), what, acts)?;
    need_desktop(&vm)?;
    let session = session_of(&vm)?;
    let scale = Scale::of(&session.display)?;
    if acts {
        let mut id = window_of(&vm, input.window.as_deref())?;
        if id == 0 {
            id = desktop(&vm, PATIENCE)?.active;
        }
        let action = |action| HostMessage::WindowAction { id, action };
        let message = match input.action {
            WindowDeed::Activate => action(WindowAction::Activate),
            WindowDeed::Close => action(WindowAction::Close),
            WindowDeed::Minimize => action(WindowAction::Minimize),
            WindowDeed::Maximize => action(WindowAction::Maximize),
            WindowDeed::Restore => action(WindowAction::Restore),
            WindowDeed::Move => {
                let [x, y, w, h] = input.place.context("`place` is missing.")?;
                ensure!(w > 0 && h > 0, "A window needs a width and a height.");
                let back = Scale { guest: scale.shown, shown: scale.guest };
                HostMessage::MoveWindow { id, rect: back.to_picture(Rect { x, y, w, h }) }
            }
            WindowDeed::List => unreachable!("not among those that act"),
        };
        vm.send_tools(&message, &[])?;
        call.pause(Duration::from_millis(500))?;
    }
    let desktop = desktop(&vm, PATIENCE)?;
    let describe = |w: &GuestWindow| {
        let states = [
            (w.id == desktop.active).then_some("active"),
            w.minimized.then_some("minimized"),
            w.maximized.then_some("maximized"),
            w.popup.then_some("popup"),
        ];
        let states: Vec<_> = states.into_iter().flatten().collect();
        let mut line = format!("[{}] {}", w.id, quoted(&w.title, 200));
        if !w.app.is_empty() {
            line += &format!(" of {}", w.app);
        }
        if !states.is_empty() {
            line += &format!(" {{{}}}", states.join(", "));
        }
        let r = scale.to_picture(w.rect);
        if w.minimized { line } else { format!("{line} {},{} {}x{}", r.x, r.y, r.w, r.h) }
    };
    let lines: Vec<_> = desktop.windows.iter().map(describe).collect();
    Ok(Reply::text(if lines.is_empty() { "No window is open.".into() } else { lines.join("\n") }))
}

// ---- Waiting -------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WaitFor {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to wait for. The first four need EmuPilot Tools, the others work with every guest.
    event: Awaited,
    /// For text and text_gone: what a control in the active window has to say. For window and window_gone: part of the
    /// title.
    text: Option<String>,
    /// How long to wait at most.
    #[serde(default = "thirty")]
    timeout_seconds: u32,
    /// Whether to answer with a picture of the screen.
    #[serde(default)]
    screenshot: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Awaited {
    Text,
    TextGone,
    Window,
    WindowGone,
    ScreenChange,
    ScreenStill,
    PoweredOff,
}

fn thirty() -> u32 {
    30
}

fn wait_for(call: &Call, input: WaitFor) -> Result<Reply> {
    let vm = call.vm(input.vm.as_deref(), "Watching the screen", false)?;
    let patience = Duration::from_secs(input.timeout_seconds.min(3600) as u64);
    if input.event == Awaited::PoweredOff {
        let off = call.until(patience, || Ok((vm.power() == Power::Off).then_some(())))?;
        return Ok(Reply::text(if off.is_some() { "It is off." } else { "It is still not off." }));
    }
    let session = session_of(&vm)?;
    let display = &session.display;
    let _watching = display.watch();
    let start = Instant::now();
    let found = match input.event {
        Awaited::ScreenChange => {
            let before = look(display);
            call.until(patience, || Ok(differ(&before, &look(display)).then_some(())))?.is_some()
        }
        Awaited::ScreenStill => {
            let (mut last, mut since) = (look(display), Instant::now());
            call.until(patience, || {
                let now = look(display);
                if differ(&last, &now) {
                    (last, since) = (now, Instant::now());
                }
                Ok((since.elapsed() > Duration::from_secs(2)).then_some(()))
            })?
            .is_some()
        }
        Awaited::Text | Awaited::TextGone | Awaited::Window | Awaited::WindowGone => {
            need_desktop(&vm)?;
            let wanted = input.text.as_deref().map(str::trim).unwrap_or_default().to_lowercase();
            ensure!(!wanted.is_empty(), "`text` is missing.");
            let in_controls = matches!(input.event, Awaited::Text | Awaited::TextGone);
            let present = matches!(input.event, Awaited::Text | Awaited::Window);
            let mut last_problem = None;
            let done = call.until(patience, || {
                if let Some(news) = news(&vm, &session) {
                    bail!("{news}");
                }
                let is_there = match in_controls {
                    true => controls(&vm, 0, 3000, true).map(|c| {
                        c.title.to_lowercase().contains(&wanted) || c.elements.iter().any(|e| mentions(e, &wanted))
                    }),
                    false => desktop(&vm, PATIENCE).map(|d| find_window(&d.windows, &wanted).is_some()),
                };
                call.pause(Duration::from_millis(if in_controls { 500 } else { 100 }))?;
                // A window can go away while it is being read.
                match is_there {
                    Ok(is_there) => Ok((is_there == present).then_some(())),
                    Err(e) => {
                        last_problem = Some(e);
                        Ok(None)
                    }
                }
            })?;
            if let (None, Some(e)) = (&done, last_problem) {
                return Err(e);
            }
            done.is_some()
        }
        Awaited::PoweredOff => unreachable!("done above"),
    };
    let took = start.elapsed().as_secs_f32();
    let text = match found {
        true => format!("It happened after {took:.1} seconds."),
        false => format!("It did not happen within {took:.0} seconds."),
    };
    let reply = Reply::text(text);
    if input.screenshot { show(call, &vm, &session, reply) } else { Ok(reply) }
}

fn look(display: &Display) -> Picture {
    let (width, height, pixels) = display.with_frame(|frame| {
        let all = Area { x: 0, y: 0, w: frame.width, h: frame.height };
        (frame.width, frame.height, frame.read(&all))
    });
    Picture { width, height, pixels }
}

/// Whether more has changed than a blinking cursor or a clock.
fn differ(a: &Picture, b: &Picture) -> bool {
    if (a.width, a.height) != (b.width, b.height) {
        return true;
    }
    let changed = a.pixels.iter().zip(&b.pixels).filter(|(a, b)| (*a ^ *b) & 0xFF_FFFF != 0).count();
    changed > a.pixels.len() / STILL
}

// ---- Clipboard -----------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Clipboard {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Text to put there.
    text: Option<String>,
    /// Picture to put there, as Base64 of a PNG file.
    image: Option<String>,
    /// Picture to put there, as the full path of a PNG file on this computer.
    image_path: Option<String>,
    /// Files and folders of the guest to put there, by their full paths, ready to be pasted in the guest. Files of
    /// this computer have to be copied into the guest first, with copy_files.
    #[serde(default)]
    files: Vec<String>,
    /// For reading: full path of a file on this computer that gets the text, or the picture as PNG in full size.
    save_to: Option<String>,
}

fn clipboard(call: &Call, input: Clipboard) -> Result<Reply> {
    let given = [input.text.is_some(), input.image.is_some(), input.image_path.is_some(), !input.files.is_empty()];
    let given = given.into_iter().filter(|g| *g).count();
    ensure!(given <= 1, "Put one thing there: `text`, `image`, `image_path` or `files`.");
    ensure!(given == 0 || input.save_to.is_none(), "`save_to` only goes with reading.");
    let vm = call.vm(input.vm.as_deref(), "Using the clipboard", given > 0)?;
    need_desktop(&vm)?;
    if let Some(text) = input.text {
        put(&vm, ClipboardKind::Text, text.replace("\r\n", "\n").as_bytes())?;
        return Ok(Reply::text("The text is in the clipboard of the guest."));
    }
    let picture = match (input.image, input.image_path) {
        (Some(image), _) => Some(base64::decode(image.trim()).context("`image` is not Base64.")?),
        (None, Some(path)) => {
            let path = call.local(&path, false)?;
            let length = std::fs::metadata(&path).with_context(|| format!("reading {}", path.display()))?.len();
            ensure!(length <= MAX_PAYLOAD as u64, "This picture is too large.");
            Some(std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?)
        }
        (None, None) => None,
    };
    if let Some(png) = picture {
        let picture = Picture::from_png(&png).context("This is not a PNG file.")?;
        put(&vm, ClipboardKind::Image, &png)?;
        let (w, h) = (picture.width, picture.height);
        return Ok(Reply::text(format!("The picture of {w} x {h} pixels is in the clipboard of the guest.")));
    }
    if !input.files.is_empty() {
        let count = input.files.len();
        vm.ask(false, Ask::CopyFiles { paths: input.files }, &[], PATIENCE)?;
        let what = if count == 1 { "It is".into() } else { format!("{count} files and folders are") };
        return Ok(Reply::text(format!("{what} in the clipboard of the guest. Paste with ctrl+v in a folder.")));
    }
    let target = input.save_to.map(|path| call.local(&path, true)).transpose()?;
    let (kind, content) = read_clipboard(&vm, true)?;
    let save = |content: &[u8]| match &target {
        Some(path) => std::fs::write(path, content)
            .with_context(|| format!("writing {}", path.display()))
            .map(|_| format!(" Saved to {}.", path.display())),
        None => Ok(String::new()),
    };
    match kind {
        Some(ClipboardKind::Text) => {
            let text = String::from_utf8_lossy(&content);
            let saved = save(&content)?;
            let reply = Reply::text(shortened(&text, 60_000));
            Ok(if saved.is_empty() { reply } else { reply.and_text(format!("[{}]", saved.trim())) })
        }
        Some(ClipboardKind::Image) => {
            let picture = Picture::from_png(&content).context("The guest sent a damaged picture.")?;
            let (w, h) = image::fit(picture.width, picture.height);
            let text = format!("A picture of {} x {} pixels.{}", picture.width, picture.height, save(&content)?);
            Ok(Reply::text(text).and_image("image/png", &picture.shrunk_to(w, h).png()?))
        }
        Some(ClipboardKind::Files) => {
            ensure!(target.is_none(), "Files were copied, not a text or a picture. Fetch them with copy_files.");
            let list = CopiedFiles::parse(&content).context("The guest sent a damaged list of files.")?;
            Ok(Reply::text(copied_files(&list)))
        }
        None => Ok(Reply::text("There is no text, no picture and no file in the clipboard.")),
    }
}

/// Asks for it back, because another program can hold the clipboard, and the guest says nothing about that.
fn put(vm: &Vm, kind: ClipboardKind, content: &[u8]) -> Result<()> {
    vm.send_tools(&HostMessage::Clipboard { kind }, content)?;
    let (now, there) = read_clipboard(vm, false)?;
    // Windows only keeps text up to the first zero, and line endings change on the way.
    let without = |text: &[u8]| text.iter().copied().filter(|b| *b != b'\r').collect::<Vec<u8>>();
    let same = match kind {
        ClipboardKind::Text => without(&there) == without(content) || content.is_empty() || content.contains(&0),
        _ => true,
    };
    ensure!(same && (now == Some(kind) || content.is_empty()), "The guest did not take it. Try again in a moment.");
    Ok(())
}

fn read_clipboard(vm: &Vm, files: bool) -> Result<(Option<ClipboardKind>, Vec<u8>)> {
    match vm.ask(false, Ask::Clipboard { files }, &[], PATIENCE)? {
        (Answer::Clipboard { kind }, content) => Ok((kind, content)),
        _ => bail!("EmuPilot Tools gave an unexpected answer. Update it in the guest."),
    }
}

fn copied_files(list: &CopiedFiles) -> String {
    let mut text = String::from("These files were copied. Get them with copy_files, from_guest:");
    for (n, top) in list.top().enumerate() {
        if n == MOST_COPIED {
            let _ = write!(text, "\n[and {} more]", list.top().count() - n);
            break;
        }
        let path = if top.path.is_empty() { &top.name } else { &top.path };
        if !top.folder {
            let _ = write!(text, "\n{path}  {}", size(top.size));
            continue;
        }
        let inside = format!("{}/", top.name);
        let files = list.files.iter().filter(|f| !f.folder && f.name.starts_with(&inside));
        let (count, bytes) = files.fold((0, 0), |(n, bytes), f| (n + 1, bytes + f.size));
        let _ = write!(text, "\n{path}  folder with {count} files, {}", size(bytes));
    }
    text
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
        let input: Computer = serde_json::from_value(input).unwrap();
        assert_eq!((input.actions[0].action, input.screenshot), (Action::LeftClick, true));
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
    fn controls_take_one_line_each() {
        let mut element = Element {
            id: 7,
            role: "edit".into(),
            name: "File \"name\":".into(),
            value: "a\nb".into(),
            rect: Rect { x: 200, y: 100, w: 50, h: 20 },
            states: vec!["focused".into(), "read-only".into()],
            ..Element::default()
        };
        let scale = Scale { guest: (2000, 1000), shown: (1000, 500) };
        assert_eq!(
            line(&element, scale, 300),
            r#"[7] edit "File \"name\":" = "a\nb" {focused, read-only} 100,50 25x10"#
        );
        assert_eq!(middle(&element, (2000, 1000)), Some((225, 110)));
        assert_eq!(middle(&element, (220, 1000)), Some((210, 110)));
        assert_eq!(middle(&element, (150, 1000)), None);
        element.states.push("offscreen".into());
        assert_eq!(middle(&element, (2000, 1000)), None);
        assert!(mentions(&element, "name") && !mentions(&element, "xyz"));
    }

    #[test]
    fn small_changes_are_no_changes() {
        let plain = |changed: usize| {
            let mut pixels = vec![0; 200 * 100];
            pixels[..changed].fill(5);
            Picture { width: 200, height: 100, pixels }
        };
        assert!(!differ(&plain(0), &plain(4)));
        assert!(differ(&plain(0), &plain(100)));
        assert!(differ(&plain(0), &Picture { width: 1, height: 1, pixels: vec![0] }));
    }
}
