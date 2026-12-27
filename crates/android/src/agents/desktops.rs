//! What agents do with programs of spaces that have windows: open desktops, start programs, and use mouse and keyboard.

use super::{
    House, Shown, lock,
    spaces::{forty_five, made, seconds, wait},
};
use crate::{
    console::{Guest, Pane},
    desktop::{Desktop, View, Wanted},
    shell::Job,
    watch::Wish,
};
use anyhow::{Context, Result, bail, ensure};
use emupilot_core::keys::{Key, chord};
use emupilot_machine::display::Display;
use emupilot_mcp::{
    Call, Effect, Reply, Stakes, Tool, image,
    seat::{self, BEAT, Held, Scale, Seat, Step, quoted},
    shortened,
};
use emupilot_space::{
    desktop::{Kind, Program, Room},
    space::Space,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How large a display is when the app does not know its screen yet.
const USUAL: Room = Room { width: 1280, height: 800, dots: 96 };
/// How long a program has for its window after the program itself was started.
const WINDOW: Duration = Duration::from_secs(20);
/// Buttons that stand for a wheel that goes to the sides.
const WHEEL_LEFT: u8 = 32;
const WHEEL_RIGHT: u8 = 64;

pub fn tools(house: &Arc<House>) -> Vec<Tool> {
    vec![
        made(
            house,
            (
                "space_desktop",
                "Arrange programs with windows",
                "Opens a desktop in a space, starts programs that have windows, and lists, activates and closes their \
                 windows. What shows them is installed by itself the first time, which takes a minute or two. The user \
                 sees the same picture in the app. A program that is started without a desktop gets a display of its \
                 own that it fills. See and use what is there with space_screen. Commands from run_in_space find the \
                 desktop of their space by themselves.",
            ),
            Effect::Changes,
            arrange,
        )
        .weighed(|input| match input["action"].as_str() {
            None | Some("list" | "programs") => Stakes::Looks,
            Some(_) => Stakes::Acts,
        }),
        made(
            house,
            (
                "space_screen",
                "See and use a desktop in a space",
                "Uses mouse and keyboard on a display from space_desktop, and then takes a picture of it. Without \
                 `actions` it only takes the picture. Give several actions at once when no picture is needed in \
                 between, such as a click into a field, the text, and the key enter. Coordinates are [x, y] in pixels \
                 of the last full picture; zoom shows details but does not change them. What a command in the space \
                 can do is faster and more certain done with run_in_space.",
            ),
            Effect::Changes,
            operate,
        )
        .weighed(|input| if seat::only_looks(input) { Stakes::Looks } else { Stakes::Acts })
        .adapting(seat::single_action),
    ]
}

// ---- Which there are -------------------------------------------------------------------------------------

impl House {
    /// The display an agent means. Without a number that is the desktop, or else the only program without one.
    fn display(&self, space: &str, number: Option<u32>) -> Result<Arc<Desktop>> {
        self.shelf.get(space)?;
        let shells = lock(self.shells);
        let of_space = |desktop: &&Arc<Desktop>| desktop.space == space && desktop.result().is_none();
        let all: Vec<_> = shells.desktops().iter().filter(of_space).collect();
        if let Some(number) = number {
            let found = all.iter().find(|desktop| desktop.number == number);
            return found.map(|desktop| (*desktop).clone()).with_context(|| {
                format!("There is no display {number} in {space}. space_desktop lists the ones there are.")
            });
        }
        match (shells.desktop_of(space), &all[..]) {
            (Some(desktop), _) => Ok(desktop),
            (None, [only]) => Ok((*only).clone()),
            (None, []) => bail!("Nothing with windows is open in {space}. Open or start something with space_desktop."),
            (None, _) => bail!("Several programs have a display of their own. Say which one with `display`."),
        }
    }

    fn room(&self, size: Option<[u32; 2]>) -> Room {
        let side = |side: u32| side.clamp(320, 3840) / 8 * 8;
        match size {
            Some([width, height]) => Room { width: side(width), height: side(height), dots: USUAL.dots },
            None => lock(self.shells).room.unwrap_or(USUAL),
        }
    }

    /// Makes a display, and shows it in the app without taking the screen from whoever looks at something else.
    fn make(&self, space: &str, kind: Kind, name: &str, room: Room) -> Result<Arc<Desktop>> {
        let (helper, shelf) = (&self.helper, &self.shelf);
        let desktop = lock(self.shells).show(Wanted { helper, shelf, space, kind, name, room })?;
        (self.show)(Shown::Display(desktop.clone()));
        Ok(desktop)
    }
}

/// The last lines of what was written while a display was installed and started.
fn log(desktop: &Desktop) -> String {
    let text = desktop.terminal().text();
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(15)..].join("\n")
}

fn line(pane: &Pane, scale: Scale) -> String {
    let mut line = format!("[{}] {}", pane.id, quoted(&pane.title, 200));
    if !pane.program.is_empty() {
        line += &format!(" of {}", pane.program);
    }
    let states = [(pane.is_active, "active"), (pane.is_hidden, "hidden")];
    let states: Vec<&str> = states.into_iter().filter(|(is, _)| *is).map(|(_, state)| state).collect();
    if !states.is_empty() {
        line += &format!(" {{{}}}", states.join(", "));
    }
    let place = scale.of_picture(pane.place);
    format!("{line} {},{} {}x{}", place[0], place[1], place[2], place[3])
}

/// The windows on a display, one on each line.
fn windows(view: &View) -> Result<Vec<String>> {
    let scale = Scale::of(&view.display)?;
    Ok(view.windows.all()?.iter().map(|pane| line(pane, scale)).collect())
}

fn describe(desktop: &Desktop) -> Value {
    let mut all = json!({ "display": desktop.number, "space": desktop.space, "name": desktop.name });
    match desktop.view() {
        Some(view) => {
            all["size"] = json!(Scale::of(&view.display).map(|scale| scale.shown).ok());
            all["windows"] = json!(windows(&view).unwrap_or_default());
        }
        None => all["state"] = "still being installed or started".into(),
    }
    all
}

// ---- Desktops and programs -------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Arrange {
    /// What to do. `list` tells which displays there are and which windows are on them, `programs` which programs
    /// could be started, `open` shows the desktop, `start` starts a program.
    #[serde(default)]
    action: Deed,
    /// Name of the space. Only list does without.
    space: Option<String>,
    /// Number of the display, when a space has several.
    display: Option<u32>,
    /// For open: `small` for a light one, `full` for Xfce, or the command that starts another one. What the user
    /// chose when left out.
    desktop: Option<String>,
    /// For start: the name of one from programs, or a command line.
    program: Option<String>,
    /// For activate and close: title or number of the window.
    #[serde(default, deserialize_with = "seat::text_or_number")]
    window: Option<String>,
    /// For open and start: [width, height] of a new display. What suits the screen of the device when left out.
    size: Option<[u32; 2]>,
    /// How long to wait until it is there, at most 600.
    #[serde(default = "forty_five")]
    wait_seconds: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Deed {
    #[default]
    List,
    Programs,
    Open,
    Start,
    Activate,
    Close,
    ShutDown,
}

fn arrange(house: &House, call: &Call, input: Arrange) -> Result<Reply> {
    if input.action == Deed::List {
        let all = lock(house.shells).desktops().to_vec();
        let is_meant = |d: &&Arc<Desktop>| input.space.as_ref().is_none_or(|space| d.space == *space);
        let all = all.iter().filter(|desktop| desktop.result().is_none()).filter(is_meant);
        return Reply::json(&all.map(|desktop| describe(desktop)).collect::<Vec<_>>());
    }
    let space = input.space.as_deref().context("`space` is missing.")?;
    let known = house.shelf.get(space)?;
    let limit = seconds(input.wait_seconds);
    match input.action {
        Deed::List => unreachable!("done above"),
        Deed::Programs => {
            let programs = house.shelf.programs(space)?;
            let describe = |p: &Program| json!({ "name": p.name, "about": p.about, "command": p.words.join(" "), "in_terminal": p.terminal });
            Reply::json(&programs.iter().map(describe).collect::<Vec<_>>())
        }
        Deed::Open => open(house, call, &known, &input, limit),
        Deed::Start => {
            let program = input.program.as_deref().map(str::trim).filter(|program| !program.is_empty());
            let program = program.context("`program` is missing. To open the desktop itself, use `open`.")?;
            start(house, call, space, program, &input, limit)
        }
        Deed::Activate | Deed::Close => {
            let desktop = house.display(space, input.display)?;
            let view = seen(&desktop)?;
            let pane = find(&view, input.window.as_deref().context("`window` is missing.")?)?;
            match input.action {
                Deed::Close => close(call, &view, &pane)?,
                _ => activate(call, &view, &pane)?,
            }
            Reply::json(&windows(&view)?)
        }
        Deed::ShutDown => {
            let desktop = house.display(space, input.display)?;
            desktop.hang_up();
            if wait(call, Duration::from_secs(10), || desktop.result())?.is_none() {
                desktop.stop();
            }
            Ok(Reply::text(format!("Display {} is gone.", desktop.number)))
        }
    }
}

/// The picture of a display that has one.
fn seen(desktop: &Desktop) -> Result<Arc<View>> {
    desktop.view().with_context(|| {
        format!(
            "Display {} is still being installed or started. `open` waits for that. It says:\n{}",
            desktop.number,
            log(desktop)
        )
    })
}

/// Waits until there is a picture. False when that takes longer, and an error when it never will.
fn ready(house: &House, call: &Call, desktop: &Desktop, limit: Duration) -> Result<bool> {
    let env = house.shelf.note(desktop.number, "env");
    let (mut told, mut last) = (Instant::now(), String::new());
    let there = wait(call, limit, || {
        if told.elapsed() > Duration::from_secs(2) {
            told = Instant::now();
            let now = log(desktop).lines().last().unwrap_or_default().trim().to_owned();
            if now != last {
                call.tell(&now);
                last = now;
            }
        }
        if desktop.result().is_some() {
            return Some(false);
        }
        // The programs of a desktop start after its picture.
        (desktop.view().is_some() && (desktop.is_alone || env.exists())).then_some(true)
    })?;
    match there {
        Some(false) => bail!("It did not start.\n{}", shortened(&log(desktop), 4000)),
        there => Ok(there.is_some()),
    }
}

/// What to say when it takes longer than somebody wants to wait.
fn unfinished(desktop: &Desktop) -> Reply {
    Reply::text(format!(
        "Display {} is still being installed or started. Call this again to go on waiting. It says:\n{}",
        desktop.number,
        shortened(&log(desktop), 4000)
    ))
}

/// Shows a display once there is something new on it.
fn show(house: &House, call: &Call, desktop: &Arc<Desktop>, view: Arc<View>) -> Result<Reply> {
    let seat = Place { house, call, desktop, view };
    let _watching = seat.view.display.watch();
    seat::settle(call, &seat.view.display)?;
    let lines = windows(&seat.view)?.join("\n");
    let reply = Reply::text(format!("Display {} in {}.\n{lines}", desktop.number, desktop.space).trim_end());
    seat::show(call, &seat, reply)
}

fn open(house: &House, call: &Call, space: &Space, input: &Arrange, limit: Duration) -> Result<Reply> {
    let there = lock(house.shells).desktop_of(&space.name);
    let is_new = there.is_none();
    let desktop = match there {
        Some(desktop) => desktop,
        None => {
            let chosen = input.desktop.as_deref().unwrap_or(&space.desktop);
            let kind = Kind::parse(chosen).unwrap_or(Kind::Small);
            house.make(&space.name, kind, &format!("{} desktop", space.name), house.room(input.size))?
        }
    };
    if !ready(house, call, &desktop, limit)? {
        return Ok(unfinished(&desktop));
    }
    let view = seen(&desktop)?;
    if is_new {
        // The programs of a desktop need a moment before anything is to be seen.
        let _watching = view.display.watch();
        let is_drawn = || !image::capture(&view.display, None, None).is_blank();
        wait(call, WINDOW, || (is_drawn() || desktop.result().is_some()).then_some(()))?;
    }
    show(house, call, &desktop, view)
}

fn start(house: &House, call: &Call, space: &str, wanted: &str, input: &Arrange, limit: Duration) -> Result<Reply> {
    let is_it = |p: &Program| p.id.eq_ignore_ascii_case(wanted) || p.name.eq_ignore_ascii_case(wanted);
    let known = house.shelf.programs(space)?.into_iter().find(is_it);
    ensure!(
        !known.as_ref().is_some_and(|program| program.terminal),
        "{wanted} runs in a terminal. Start it with run_in_space and `terminal`."
    );
    let (name, words) = match known {
        Some(program) => (program.name, program.words),
        None => {
            let name = wanted.split_whitespace().next().unwrap_or(wanted).rsplit('/').next().unwrap_or(wanted);
            (name.to_owned(), ["sh", "-c", wanted].map(str::to_owned).to_vec())
        }
    };
    let there = match input.display {
        Some(number) => Some(house.display(space, Some(number))?),
        None => lock(house.shells).desktop_of(space),
    };
    let Some(desktop) = there else {
        let desktop = house.make(space, Kind::Alone(words), &name, house.room(input.size))?;
        if !ready(house, call, &desktop, limit)? {
            return Ok(unfinished(&desktop));
        }
        let view = seen(&desktop)?;
        let found = wait(call, limit.max(WINDOW), || {
            let is_there = view.windows.all().is_ok_and(|all| !all.is_empty());
            (is_there || desktop.result().is_some()).then_some(())
        })?;
        if desktop.result().is_some() {
            bail!("It ended without a window.\n{}", shortened(&log(&desktop), 4000));
        }
        let reply = show(house, call, &desktop, view)?;
        return Ok(if found.is_some() { reply } else { reply.and_text("It has not opened a window yet.") });
    };
    let view = seen(&desktop)?;
    let before: Vec<u32> = view.windows.all()?.iter().map(|pane| pane.id).collect();
    let job = lock(house.shells).work(house.start(space, None, &words), wanted, 100_000)?;
    // Its window says how it goes. Nobody has to ask.
    job.forget();
    let found = wait(call, limit.min(WINDOW).max(Duration::from_secs(3)), || {
        let is_new = |pane: &Pane| !before.contains(&pane.id);
        let is_there = view.windows.all().is_ok_and(|all| all.iter().any(is_new));
        // One that only passes something on to another program is done at once, and its window comes later.
        let has_failed = job.result().is_some_and(|code| code != 0);
        (is_there || has_failed).then_some(is_there)
    })?;
    if found == Some(false) {
        bail!("It ended without a window.\n{}", said(&job));
    }
    let reply = show(house, call, &desktop, view)?;
    Ok(match found {
        Some(_) => reply,
        None => reply.and_text(format!("It has not opened a new window yet.\n{}", said(&job)).trim_end()),
    })
}

fn said(job: &Job) -> String {
    shortened(String::from_utf8_lossy(&job.take().0).trim(), 4000)
}

// ---- Windows ---------------------------------------------------------------------------------------------

fn find(view: &View, wanted: &str) -> Result<Pane> {
    let all = view.windows.all()?;
    let name = wanted.trim().to_lowercase();
    let by_number = all.iter().find(|pane| name.parse() == Ok(pane.id));
    let by_title = || all.iter().find(|pane| pane.title.to_lowercase() == name);
    let by_part = || all.iter().find(|pane| pane.title.to_lowercase().contains(&name));
    let by_program = || all.iter().find(|pane| pane.program.to_lowercase() == name);
    let found = by_number.or_else(by_title).or_else(by_part).or_else(by_program).filter(|_| !name.is_empty());
    found.cloned().with_context(|| {
        let titles: Vec<String> = all.iter().map(|pane| format!("[{}] '{}'", pane.id, pane.title)).collect();
        let titles = if titles.is_empty() { "none".into() } else { titles.join(", ") };
        format!("There is no window '{wanted}'. There are {titles}.")
    })
}

fn activate(call: &Call, view: &View, pane: &Pane) -> Result<()> {
    let is_active = || view.windows.all().is_ok_and(|all| all.iter().any(|now| now.id == pane.id && now.is_active));
    // Some managers miss one that comes right after another.
    for _ in 0..3 {
        view.windows.activate(pane.id)?;
        if wait(call, Duration::from_millis(700), || is_active().then_some(()))?.is_some() {
            return Ok(());
        }
    }
    bail!("The window did not come to the front. Look with space_screen.")
}

fn close(call: &Call, view: &View, pane: &Pane) -> Result<()> {
    view.windows.close(pane.id)?;
    let is_gone = || view.windows.all().map_or(true, |all| all.iter().all(|now| now.id != pane.id));
    let gone = wait(call, Duration::from_secs(4), || is_gone().then_some(()))?;
    gone.context("The window is still there. It may ask something first. Look with space_screen.")
}

// ---- Mouse and keyboard ----------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Use {
    /// Name of the space.
    space: String,
    /// Number of the display, when the space has several.
    display: Option<u32>,
    /// What to do, in this order.
    #[serde(default)]
    actions: Vec<Step>,
    /// Whether to end with a picture.
    #[serde(default = "yes")]
    screenshot: bool,
}

fn yes() -> bool {
    true
}

fn operate(house: &House, call: &Call, input: Use) -> Result<Reply> {
    let desktop = house.display(&input.space, input.display)?;
    let view = seen(&desktop)?;
    let seat = Place { house, call, desktop: &desktop, view };
    seat::operate(call, &seat, &input.actions, input.screenshot)
}

/// An agent at a display of a space.
struct Place<'a> {
    house: &'a House,
    call: &'a Call<'a>,
    desktop: &'a Arc<Desktop>,
    view: Arc<View>,
}

/// Keys that are held on a display.
struct Keys<'a> {
    display: &'a Display,
    keys: Vec<Key>,
}

impl Drop for Keys<'_> {
    fn drop(&mut self) {
        self.keys.iter().rev().for_each(|key| self.display.key(key.scancode, key.extended, false));
    }
}

impl Seat for Place<'_> {
    fn id(&self) -> Uuid {
        self.desktop.id
    }
    fn display(&self) -> &Display {
        &self.view.display
    }
    fn news(&self) -> Option<&'static str> {
        let is_over = self.desktop.result().is_some() || self.view.display.is_closed();
        is_over.then_some("This display is gone, with everything on it.")
    }
    fn notice(&self, what: &str) -> Result<()> {
        let (space, step) = (&self.desktop.space, self.call.caller.step);
        self.house.watch.says(step, space, what);
        // It was allowed as a whole. Whoever takes control meanwhile stops it here.
        let (kind, label) = (format!("space_screen {space}"), format!("Use the desktop of {space}"));
        let wish = Wish { kind, label, detail: what.to_owned(), stakes: Stakes::Acts };
        self.house.watch.permit(step, &wish).map_err(anyhow::Error::msg)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        for letter in text.replace("\r\n", "\n").chars() {
            self.view.display.letter(letter, true);
            self.view.display.letter(letter, false);
            sleep(Duration::from_millis(1));
        }
        Ok(())
    }
    fn press(&self, keys: &str) -> Result<()> {
        let _held = self.hold(keys)?;
        sleep(BEAT);
        Ok(())
    }
    fn hold<'a>(&'a self, keys: &str) -> Result<Box<dyn Held + 'a>> {
        let (keys, display) = (chord(keys)?, &self.view.display);
        keys.iter().for_each(|key| display.key(key.scancode, key.extended, true));
        Ok(Box::new(Keys { display, keys }))
    }
    fn scroll_sideways(&self, (x, y): (usize, usize), delta: i32) -> Result<bool> {
        let wheel = if delta < 0 { WHEEL_LEFT } else { WHEEL_RIGHT };
        self.view.display.pointer(x, y, wheel);
        self.view.display.pointer(x, y, 0);
        Ok(true)
    }
    fn front(&self) -> Option<String> {
        let active = self.view.windows.all().ok()?.into_iter().find(|pane| pane.is_active)?;
        Some(format!("Active window: {} [{}].", quoted(&active.title, 200), active.id))
    }
    fn letting_go(&self) -> Box<dyn Fn(usize, usize) + Send> {
        let desktop = Arc::downgrade(self.desktop);
        Box::new(move |x, y| {
            if let Some(desktop) = desktop.upgrade() {
                desktop.pointer(x, y, 0);
            }
        })
    }
}
