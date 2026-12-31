//! The screen of a guest: pictures of it, mouse and keyboard, and the controls in its windows.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::base64;
use emupilot_core::display::{Display, button};
use emupilot_core::model::Arch;
use emupilot_core::vm::{Power, Session, Vm};
use emupilot_tools_proto::copied::CopiedFiles;
use emupilot_tools_proto::{
    Answer, Ask, ClipboardKind, Element, ElementAction, GuestWindow, HostMessage, MAX_PAYLOAD, Rect, TASKBAR,
    WindowAction,
};
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

use super::seat::{self, BEAT, Hand, Held, Scale, Seat, Step, locked, quoted, settle, show, single_action};
use super::state::Desk;
use super::{Call, Effect, Reply, Tool, shortened, size, tool, yes};
use crate::image::{self, Picture};

/// Of files in the clipboard.
const MOST_COPIED: usize = 200;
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

/// The screen of a virtual machine since it was started, for one use of a tool.
struct Machine<'a> {
    call: &'a Call<'a>,
    vm: &'a Arc<Vm>,
    session: &'a Arc<Session>,
}

impl Seat for Machine<'_> {
    fn id(&self) -> Uuid {
        self.vm.id
    }
    fn display(&self) -> &Display {
        &self.session.display
    }
    fn news(&self) -> Option<&'static str> {
        news(self.vm, self.session)
    }
    fn notice(&self, what: &str) -> Result<()> {
        self.call.host().notice(&self.call.caller, self.vm, what, true)
    }
    fn has_mouse(&self) -> bool {
        let status = self.vm.status();
        status.game_mouse || status.config.arch == Arch::X86_64
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.vm.type_text(text)
    }
    fn press(&self, keys: &str) -> Result<()> {
        self.vm.press_keys(keys, BEAT)
    }
    fn hold<'a>(&'a self, keys: &str) -> Result<Box<dyn Held + 'a>> {
        Ok(Box::new(self.vm.hold_keys(keys)?))
    }
    fn scroll_sideways(&self, _: (usize, usize), delta: i32) -> Result<bool> {
        let can = self.vm.status().guest.unity;
        if can {
            self.vm.send_tools(&HostMessage::ScrollSideways { delta }, &[])?;
        }
        Ok(can)
    }
    fn front(&self) -> Option<String> {
        active_window(self.vm)
    }
    fn why_blank(&self) -> &'static str {
        match self.vm.power() {
            Power::Paused => "",
            _ => " It may be asleep: press shift, or wait if the guest is starting.",
        }
    }
    fn letting_go(&self) -> Box<dyn Fn(usize, usize) + Send> {
        let vm = Arc::downgrade(self.vm);
        Box::new(move |x, y| {
            if let Some(session) = vm.upgrade().and_then(|vm| vm.session()) {
                session.display.pointer(x, y, 0);
            }
        })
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
pub fn picture(call: &Call, vm: &Arc<Vm>, session: &Arc<Session>) -> Result<(image::Snapshot, String)> {
    seat::picture(call, &Machine { call, vm, session })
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

fn computer(call: &Call, input: Computer) -> Result<Reply> {
    let acts = seat::acts(&input.actions)?;
    let vm = if acts {
        call.enter(input.vm.as_deref())?
    } else {
        call.vm(input.vm.as_deref(), "Looking at the screen", false)?
    };
    let session = session_of(&vm)?;
    ensure!(!acts || vm.power() != Power::Paused, "The virtual machine is paused. Resume it with set_power.");
    seat::operate(call, &Machine { call, vm: &vm, session: &session }, &input.actions, input.screenshot)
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadScreen {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Which window: `active` (default, with its open menus), `taskbar` (with the desktop's icons), or the title or
    /// number of another one.
    #[serde(default, deserialize_with = "seat::text_or_number")]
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
        let desk = call.server.state.desk(call.caller.connection, &Machine { call, vm: &vm, session: &session });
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
    let machine = Machine { call, vm: &vm, session: &session };
    let desk = call.server.state.desk(call.caller.connection, &machine);
    match input.action {
        Deed::Click | Deed::DoubleClick | Deed::RightClick => {
            bring_forward(call, &vm, &desk, input.element)?;
            act(ElementAction::Reveal)?;
            let element = act(ElementAction::Look)?.context("This element is gone. Read the screen again.")?;
            ensure!(!element.states.iter().any(|s| s == "disabled"), "This element is disabled.");
            let hand = Hand { call, seat: &machine, desk: &desk };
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
        return Ok(Reply::text(text).after_action(show(call, &machine, Reply::default())));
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
    #[serde(default, deserialize_with = "seat::text_or_number")]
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
        Awaited::ScreenChange | Awaited::ScreenStill => {
            let frames = shared_frames(display);
            let mut generation = display.updates();
            let mut last = frames.sample(generation, || image::snapshot(display, None))?;
            let mut since = Instant::now();
            call.until(patience, || {
                let current = display.updates();
                if current != generation {
                    generation = current;
                    let now = frames.sample(current, || image::snapshot(display, None))?;
                    if differ(&last.picture, &now.picture) {
                        if input.event == Awaited::ScreenChange {
                            return Ok(Some(()));
                        }
                        last = now;
                        since = Instant::now();
                    }
                }
                Ok((input.event == Awaited::ScreenStill && since.elapsed() > Duration::from_secs(2)).then_some(()))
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
    let machine = Machine { call, vm: &vm, session: &session };
    if input.screenshot { show(call, &machine, reply) } else { Ok(reply) }
}

/// A waiter owns the session for its entire lifetime. Never keep a frame alive
/// after the last waiter leaves, or reuse one across a display reconnect.
#[derive(Default)]
struct Samples(Mutex<Option<(u32, Arc<image::Snapshot>)>>);

impl Samples {
    fn sample(
        &self,
        generation: u32,
        capture: impl FnOnce() -> Result<image::Snapshot>,
    ) -> Result<Arc<image::Snapshot>> {
        let mut latest = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((seen, frame)) = &*latest
            && *seen == generation
        {
            return Ok(frame.clone());
        }
        // Release a cache-only copy before charging its replacement.
        // Waiters that still compare against it retain their own Arc.
        *latest = None;
        let frame = Arc::new(capture()?);
        *latest = Some((generation, frame.clone()));
        Ok(frame)
    }
}

fn shared_frames(display: &Display) -> Arc<Samples> {
    static WATCHED: LazyLock<Mutex<HashMap<usize, Weak<Samples>>>> = LazyLock::new(Mutex::default);
    let key = std::ptr::from_ref(display).addr();
    let mut watched = WATCHED.lock().unwrap_or_else(PoisonError::into_inner);
    watched.retain(|_, entry| entry.strong_count() != 0);
    if let Some(frames) = watched.get(&key).and_then(Weak::upgrade) {
        return frames;
    }
    let frames = Arc::new(Samples::default());
    watched.insert(key, Arc::downgrade(&frames));
    frames
}

/// Whether more has changed than a blinking cursor or a clock.
fn differ(a: &Picture, b: &Picture) -> bool {
    if (a.width, a.height) != (b.width, b.height) {
        return true;
    }
    a.pixels.iter().zip(&b.pixels).filter(|(a, b)| (*a ^ *b) & 0xFF_FFFF != 0).nth(a.pixels.len() / STILL).is_some()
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
        let shot = Picture::from_png(&png)?;
        let picture = shot.picture;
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
            let shot = Picture::from_png(&content)?;
            let picture = shot.picture;
            let (w, h) = image::fit(picture.width, picture.height);
            let text = format!("A picture of {} x {} pixels.{}", picture.width, picture.height, save(&content)?);
            Reply::text(text).and_image(call, "image/png", &picture.shrunk_to(w, h).png()?)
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
    fn six_screen_waiters_share_one_copy_and_release_old_frames() {
        let frames = Samples::default();
        let capture = || {
            Ok(image::Snapshot {
                picture: Picture { width: 1, height: 1, pixels: vec![0] },
                _bytes: Default::default(),
            })
        };
        let first = frames.sample(42, capture).unwrap();
        let prior = Arc::downgrade(&first);
        for _ in 1..6 {
            let next = frames.sample(42, || panic!("copied an unchanged display")).unwrap();
            assert!(Arc::ptr_eq(&first, &next));
        }
        drop(first);
        let latest = Arc::downgrade(&frames.sample(43, capture).unwrap());
        assert!(prior.upgrade().is_none());
        drop(frames);
        assert!(latest.upgrade().is_none());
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
