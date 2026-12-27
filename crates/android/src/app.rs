//! The screens of the app and what a touch or a key does on each. It decides and draws; whatever needs Android or
//! a running QEMU is handed out as a [`Command`] and comes back as a [`Report`].

use crate::{
    canvas::{Align, Canvas, Rect},
    console::{Console, Finger, Guest, Phase},
    keys::Press,
    model::{self, Adapter, Forward, Iso, Library, Machine, boot},
};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

const BG: u32 = 0x0c1018;
const PANEL: u32 = 0x161f2d;
const RAISED: u32 = 0x223046;
const LINE: u32 = 0x2b3a52;
const TEXT: u32 = 0xecf2fc;
const DIM: u32 = 0x9fb0c6;
const MINT: u32 = 0x68e6c0;
const RED: u32 = 0xff8f9f;
const AMBER: u32 = 0xffc58a;
const DISKS: [u64; 9] = [2, 4, 8, 16, 32, 64, 128, 256, 512];
const SCREENS: [(u32, u32); 8] =
    [(800, 600), (1024, 768), (1280, 720), (1280, 800), (1366, 768), (1600, 900), (1920, 1080), (1920, 1200)];
const TOAST: Duration = Duration::from_secs(4);

/// Where things can be drawn.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    /// Pixels for each unit of Android.
    pub dp: f32,
    /// What bars and cameras leave free.
    pub safe: Rect,
    /// How many pixels at the bottom of the window the keyboard covers.
    pub keyboard: i32,
}

/// Work on a machine that is not running.
#[derive(Clone, Debug, PartialEq)]
pub enum Offline {
    Snapshot(String),
    RenameSnapshot(Uuid, String),
    DeleteSnapshot(Uuid),
    /// The new size of the disk in GiB.
    Grow(u64),
    Duplicate(String),
    Delete,
    /// Forgets where a suspended machine was.
    Discard,
}

/// Work on the machine that is running.
#[derive(Clone, Debug, PartialEq)]
pub enum Live {
    Pause,
    Resume,
    Restart,
    ShutDown,
    Suspend,
    PowerOff,
    Snapshot(String),
}

/// What the app cannot do itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Keyboard(bool),
    Start {
        machine: Machine,
        restore: Option<Uuid>,
    },
    /// Copy the shared image into the library.
    Import {
        name: String,
        x64: bool,
    },
    /// The shared image is not wanted.
    Decline,
    Offline {
        machine: Machine,
        work: Offline,
    },
    Live(Live),
}

/// How such work ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    Done(String),
    Failed(String),
    Duplicated(Machine),
    Deleted(Uuid),
    Grown(Uuid, u64),
    Imported(Iso),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Processors,
    Memory,
    Disk,
}

/// A list to choose from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    New,
    More,
    Boot,
    Media,
    Adapter,
    Screen,
    Power,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Boot(u8, bool),
    Media(Option<Uuid>),
    Adapter(Adapter),
    Screen(u32, u32),
    Network(bool),
    Unforward(usize),
}

/// What a text that was typed is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    Rename,
    Memory,
    Disk,
    Forward,
    Duplicate,
    Snapshot,
    LiveSnapshot,
    RenameSnapshot(Uuid),
    RenameMedia(Uuid),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Nothing, but what is below does not get the touch either.
    Nothing,
    Back,
    Close,
    Accept,
    Open(usize),
    Start(usize),
    Create {
        x64: bool,
        alpine: bool,
    },
    ShowMedia,
    ShowSnapshots,
    Pick(Pick),
    Ask(Then),
    Step(Field, i32),
    Set(Change),
    /// Asks before it does the other one.
    Confirm {
        title: String,
        text: String,
        yes: String,
        action: Box<Action>,
    },
    Do(Offline),
    Restore(Uuid),
    SnapshotMenu(Uuid),
    MediaMenu(Uuid),
    DeleteMedia(Uuid),
    Import(bool),
    Decline,
    Live(Live),
    ToggleKeyboard,
    ToggleKeys,
    ToggleMode,
    TogglePad,
    ToggleBars,
    NextZoom,
    Modifier(u8),
    Key(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Screen {
    Library,
    Machine(usize),
    Snapshots(usize),
    Media,
}

enum Sheet {
    Choice { title: String, options: Vec<(String, String, Action)> },
    Confirm { title: String, text: String, yes: String, action: Action },
    Text { title: String, hint: String, value: String, digits: bool, error: String, then: Then },
    Message { title: String, text: String },
}

#[derive(Clone, Copy, PartialEq)]
enum Region {
    None,
    List,
    Keys,
    Sheet,
}

/// Something that is longer than its place and moves below a finger.
#[derive(Clone, Copy, Default)]
struct Scroller {
    place: Rect,
    by: f32,
    most: f32,
}

impl Scroller {
    fn drag(&mut self, by: f32) {
        self.by = (self.by - by).clamp(0.0, self.most.max(0.0));
    }
}

struct Touch {
    start: (f32, f32),
    last: (f32, f32),
    action: Option<Action>,
    region: Region,
    moved: bool,
    /// The guest gets it, not the app.
    guest: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Primary,
    Plain,
    On,
    Danger,
    Flat,
}

/// The canvas with what every screen needs to draw on it.
struct Painter<'a, 'b> {
    c: &'a mut Canvas<'b>,
    dp: f32,
    hits: Vec<(Rect, Action)>,
    /// Where a finger rests, so that what is below it can show that.
    finger: Option<(i32, i32)>,
    /// Touches outside of it do nothing.
    within: Rect,
}

impl Painter<'_, '_> {
    fn u(&self, units: f32) -> i32 {
        (units * self.dp).round() as i32
    }

    fn hit(&mut self, r: Rect, action: Action) {
        let r = r.both(self.within);
        if r.w > 0 && r.h > 0 {
            self.hits.push((r, action));
        }
    }

    fn is_pressed(&self, r: Rect) -> bool {
        let r = r.both(self.within);
        self.finger.is_some_and(|(x, y)| r.contains(x, y))
    }

    fn button(&mut self, r: Rect, label: &str, look: Look, action: Action) {
        let pressed = self.is_pressed(r);
        let (paper, ink) = match look {
            Look::Primary => (if pressed { 0x9af2d8 } else { MINT }, BG),
            Look::On => (if pressed { 0x9af2d8 } else { MINT }, BG),
            Look::Plain => (if pressed { LINE } else { RAISED }, TEXT),
            Look::Danger => (if pressed { LINE } else { RAISED }, RED),
            Look::Flat => (if pressed { RAISED } else { PANEL }, DIM),
        };
        self.c.round(r, self.u(10.0), paper);
        let size = self.u(if r.h < self.u(40.0) { 12.5 } else { 15.0 }).min(r.h * 2 / 3);
        self.c.text(label, r.inset(self.u(4.0)), size, ink, Align::Center);
        self.hit(r, action);
    }

    /// A line of a list with a name on the left and what it is set to on the right.
    fn row(&mut self, r: Rect, label: &str, value: &str, action: Option<Action>) {
        let pad = self.u(16.0);
        if action.is_some() && self.is_pressed(r) {
            self.c.fill(r, RAISED);
        }
        self.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
        let name = Rect::new(r.x + pad, r.y, r.w * 2 / 5 - pad, r.h);
        self.c.text(label, name, self.u(15.0), TEXT, Align::Left);
        let arrow = if action.is_some() { self.u(18.0) } else { 0 };
        let rest =
            Rect::new(name.right() + self.u(8.0), r.y, r.right() - name.right() - self.u(8.0) - pad - arrow, r.h);
        self.c.text(value, rest, self.u(14.5), if action.is_some() { MINT } else { DIM }, Align::Right);
        if let Some(action) = action {
            self.c.text("›", Rect::new(r.right() - pad - arrow, r.y, arrow, r.h), self.u(20.0), DIM, Align::Right);
            self.hit(r, action);
        }
    }

    /// A line with a number that goes down and up. A touch on the number types one.
    fn stepper(&mut self, r: Rect, label: &str, value: &str, less: Action, more: Action, edit: Option<Action>) {
        let pad = self.u(16.0);
        self.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
        let side = self.u(40.0).min(r.h - self.u(10.0));
        let plus = Rect::new(r.right() - pad - side, r.y + (r.h - side) / 2, side, side);
        let number = Rect::new(plus.x - self.u(96.0), r.y, self.u(96.0), r.h);
        let minus = Rect::new(number.x - side, plus.y, side, side);
        self.c.text(label, Rect::new(r.x + pad, r.y, minus.x - r.x - pad, r.h), self.u(15.0), TEXT, Align::Left);
        self.button(minus, "−", Look::Plain, less);
        self.button(plus, "+", Look::Plain, more);
        self.c.text(value, number, self.u(14.5), MINT, Align::Center);
        if let Some(edit) = edit {
            self.hit(number, edit);
        }
    }

    /// The bar at the top of a screen, with its buttons from the right. Says what is left below it.
    fn header(&mut self, area: Rect, title: &str, back: bool, buttons: Vec<(&str, Look, Action)>) -> Rect {
        let high = self.u(56.0);
        let bar = Rect::new(area.x, area.y, area.w, high);
        let mut text = Rect::new(bar.x + self.u(16.0), bar.y, bar.w - self.u(32.0), high);
        if back {
            let arrow = Rect::new(bar.x, bar.y, self.u(52.0), high);
            if self.is_pressed(arrow) {
                self.c.round(arrow.inset(self.u(6.0)), self.u(10.0), RAISED);
            }
            self.c.text("‹", arrow, self.u(30.0), TEXT, Align::Center);
            self.hit(arrow, Action::Back);
            text = Rect::new(arrow.right(), bar.y, bar.w - arrow.w - self.u(16.0), high);
        }
        let mut right = bar.right() - self.u(12.0);
        for (label, look, action) in buttons {
            let wide = self.c.fonts.width(label, self.u(15.0)) + self.u(30.0);
            let button = Rect::new(right - wide, bar.y + self.u(8.0), wide, high - self.u(16.0));
            self.button(button, label, look, action);
            right = button.x - self.u(8.0);
        }
        text.w = right - text.x;
        self.c.text(title, text, self.u(20.0), TEXT, Align::Left);
        Rect::new(area.x, bar.bottom(), area.w, area.h - high)
    }

    fn note(&mut self, r: Rect, text: &str, color: u32) -> i32 {
        let pad = self.u(12.0);
        let size = self.u(13.0);
        let high = self.c.fonts.wrap(text, size, r.w - 2 * pad).len() as i32 * size * 3 / 2 + 2 * pad;
        let panel = Rect::new(r.x, r.y, r.w, high);
        self.c.round(panel, self.u(10.0), PANEL);
        self.c.paragraph(text, panel.inset(pad), size, color);
        high
    }
}

pub struct App {
    pub library: Library,
    pub console: Option<Console>,
    screen: Screen,
    sheet: Option<Sheet>,
    /// What everything waits for.
    busy: Option<String>,
    commands: Vec<Command>,
    hits: Vec<(Rect, Action)>,
    touch: Option<Touch>,
    list: Scroller,
    keys: Scroller,
    options: Scroller,
    bars: bool,
    extra_keys: bool,
    typing: bool,
    keyboard: bool,
    toast: Option<(String, Duration)>,
    /// The image that was shared with the app and waits for an answer.
    incoming: Option<String>,
    starting: Option<usize>,
    /// Something changed that has to be drawn.
    pub dirty: bool,
    now: Duration,
    window: (i32, i32, f32),
    /// How many processors a guest may have here.
    pub cores: u32,
}

impl App {
    pub fn new(library: Library) -> Self {
        Self {
            library,
            console: None,
            screen: Screen::Library,
            sheet: None,
            busy: None,
            commands: Vec::new(),
            hits: Vec::new(),
            touch: None,
            list: Scroller::default(),
            keys: Scroller::default(),
            options: Scroller::default(),
            bars: true,
            extra_keys: false,
            typing: false,
            keyboard: false,
            toast: None,
            incoming: None,
            starting: None,
            dirty: true,
            now: Duration::ZERO,
            window: (1080, 1920, 2.5),
            cores: 8,
        }
    }

    /// What the app wants done, in the order it asked.
    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.commands)
    }

    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    pub fn say(&mut self, text: &str) {
        self.toast = Some((text.to_owned(), self.now));
        self.dirty = true;
    }

    fn message(&mut self, title: &str, text: &str) {
        self.sheet = Some(Sheet::Message { title: title.into(), text: text.into() });
        self.options = Scroller::default();
    }

    /// An image was shared with the app.
    pub fn incoming(&mut self, name: &str) {
        self.incoming = Some(name.to_owned());
        let detail = |x64: bool| {
            if x64 {
                "For images labeled AMD64, x64 or x86_64. Emulated, so it is slower."
            } else {
                "For images labeled ARM64 or aarch64, like this device."
            }
        };
        self.sheet = Some(Sheet::Choice {
            title: format!("Add '{name}' as installation media"),
            options: vec![
                ("ARM64".into(), detail(false).into(), Action::Import(false)),
                ("x86_64 PC".into(), detail(true).into(), Action::Import(true)),
                ("Do not add it".into(), String::new(), Action::Decline),
            ],
        });
        self.dirty = true;
    }

    /// The machine that was asked for runs.
    pub fn started(&mut self, guest: Arc<dyn Guest>) {
        self.busy = None;
        self.sheet = None;
        let machine = self.starting.take().and_then(|i| self.library.machines.get(i));
        let (name, graphics, matches) =
            machine.map_or(("Machine".into(), true, true), |m| (m.name.clone(), m.boot != boot::KERNEL, m.width == 0));
        self.console = Some(Console::new(guest, &name, graphics, matches));
        (self.bars, self.extra_keys, self.typing) = (true, !graphics, false);
        self.dirty = true;
    }

    /// The machine that ran no longer does. `why` is what went wrong, if something did.
    pub fn ended(&mut self, why: Option<String>) {
        self.console = None;
        self.busy = None;
        self.typing = false;
        self.sheet = None;
        if let Some(why) = why {
            self.message("The machine stopped", &why);
        }
        self.sync_keyboard();
        self.dirty = true;
    }

    /// The keyboard of Android left without the app asking for that.
    pub fn keyboard_gone(&mut self) {
        if std::mem::take(&mut self.keyboard) {
            self.typing = false;
            self.dirty = true;
        }
    }

    pub fn report(&mut self, report: Report) {
        self.busy = None;
        self.dirty = true;
        match report {
            Report::Done(text) => {
                if !text.is_empty() {
                    self.say(&text)
                }
            }
            Report::Failed(text) => {
                self.starting = None;
                self.message("That did not work", &text);
            }
            Report::Duplicated(machine) => {
                let at = self.library.add(machine);
                self.screen = Screen::Machine(at);
                self.list.by = 0.0;
                self.say("Copied. This is the copy.");
            }
            Report::Deleted(id) => {
                self.library.machines.retain(|m| m.id != id);
                self.library.save();
                self.screen = Screen::Library;
                self.say("Deleted.");
            }
            Report::Grown(id, gib) => {
                if let Some(m) = self.library.machines.iter_mut().find(|m| m.id == id) {
                    m.gib = gib;
                }
                self.library.save();
                self.say("The disk is larger now. The guest has to grow its partition to use the space.");
            }
            Report::Imported(image) => {
                let name = image.name.trim_end_matches(".iso").trim_end_matches(".ISO").to_owned();
                let mut machine = Machine::blank(&self.library.free_name(&name), image.x64);
                (machine.media, machine.boot) = (Some(image.id), boot::MEDIA);
                self.library.media.push(image);
                let at = self.library.add(machine);
                self.screen = Screen::Machine(at);
                self.list.by = 0.0;
                self.say("Copied. Here is a machine that starts from it.");
            }
        }
    }

    fn machine(&self) -> Option<(usize, &Machine)> {
        let (Screen::Machine(i) | Screen::Snapshots(i)) = self.screen else { return None };
        self.library.machines.get(i).map(|m| (i, m))
    }

    /// Changes the machine on the screen, unless it is suspended: then its hardware is part of what was saved.
    fn change(&mut self, change: impl FnOnce(&mut Machine)) {
        let Some((i, machine)) = self.machine() else { return };
        if machine.frozen(&self.library.dir) {
            self.say("It is suspended and keeps its hardware. Start it, or discard the saved state under More.");
            return;
        }
        change(&mut self.library.machines[i]);
        self.library.save();
    }

    fn ask(&mut self, then: Then) {
        let machine = self.machine().map(|(_, m)| m.clone());
        let named = |default: String| (default, false);
        let (title, hint, (value, digits)) = match (&then, &machine) {
            (Then::Rename, Some(m)) => ("Name", "What this machine is called.", named(m.name.clone())),
            (Then::Memory, Some(m)) => ("Memory in MB", "1024 MB are 1 GB.", (m.ram.to_string(), true)),
            (Then::Disk, Some(m)) if m.exists(&self.library.dir) => {
                ("New size of the disk in GB", "A disk can grow, not shrink.", (m.gib.to_string(), true))
            }
            (Then::Disk, Some(m)) => {
                ("Size of the disk in GB", "It only takes the space it uses.", (m.gib.to_string(), true))
            }
            (Then::Forward, Some(_)) => (
                "Forward a port",
                "A port of this device, a colon, and the port of the guest: 2222:22 reaches its SSH.",
                (String::new(), true),
            ),
            (Then::Duplicate, Some(m)) => {
                ("Name of the copy", "", named(self.library.free_name(&format!("Copy of {}", m.name))))
            }
            (Then::Snapshot | Then::LiveSnapshot, _) => {
                let count = machine.as_ref().map_or(0, |m| self.library.snapshots(m).len());
                ("Name of the snapshot", "", named(format!("Snapshot {}", count + 1)))
            }
            (Then::RenameSnapshot(id), Some(m)) => {
                let name = self.library.snapshots(m).into_iter().find(|s| s.id == *id).map(|s| s.name);
                ("Name of the snapshot", "", named(name.unwrap_or_default()))
            }
            (Then::RenameMedia(id), _) => {
                let name = self.library.media.iter().find(|m| m.id == *id).map(|m| m.name.clone());
                ("Name of the image", "", named(name.unwrap_or_default()))
            }
            _ => return,
        };
        self.sheet =
            Some(Sheet::Text { title: title.into(), hint: hint.into(), value, digits, error: String::new(), then });
    }

    /// What to do with a text that was typed. An error keeps the question open.
    fn answer(&mut self, then: Then, text: &str) -> Result<(), String> {
        let text = text.trim();
        let number = || text.parse::<u64>().map_err(|_| "Enter a number.".to_owned());
        let name = || if text.is_empty() { Err("Enter a name.".to_owned()) } else { Ok(text.to_owned()) };
        let machine = self.machine().map(|(i, m)| (i, m.clone()));
        let offline = |app: &mut Self, work: Offline, wait: &str| {
            if let Some((_, machine)) = &machine {
                app.busy = Some(wait.to_owned());
                app.commands.push(Command::Offline { machine: machine.clone(), work });
            }
        };
        match then {
            Then::Rename => {
                emupilot_machine::model::validate_name(text).map_err(|e| e.to_string())?;
                if let Some((i, _)) = machine {
                    self.library.machines[i].name = text.to_owned();
                    self.library.save();
                }
            }
            Then::Memory => {
                let mb = number()?;
                if !(128..=65536).contains(&mb) {
                    return Err("Use between 128 and 65536 MB.".into());
                }
                self.change(|m| m.ram = mb);
            }
            Then::Disk => {
                let gib = number()?;
                let Some((_, m)) = &machine else { return Ok(()) };
                if !(1..=2048).contains(&gib) {
                    return Err("Use between 1 and 2048 GB.".into());
                }
                if !m.exists(&self.library.dir) {
                    self.change(|m| m.gib = gib);
                } else if gib <= m.gib {
                    return Err(format!("It has {} GB already. Enter a larger size.", m.gib));
                } else {
                    offline(self, Offline::Grow(gib), "Growing the disk");
                }
            }
            Then::Forward => {
                let forward = Forward::parse(text).map_err(|e| e.to_string())?;
                if machine.is_some_and(|(_, m)| m.forwards.iter().any(|f| f.host == forward.host)) {
                    return Err(format!("Port {} of this device already leads somewhere.", forward.host));
                }
                self.change(|m| m.forwards.push(forward));
            }
            Then::Duplicate => {
                let name = name()?;
                emupilot_machine::model::validate_name(&name).map_err(|e| e.to_string())?;
                let Some((_, m)) = &machine else { return Ok(()) };
                if m.exists(&self.library.dir) {
                    offline(self, Offline::Duplicate(name), "Copying the machine and its disk");
                } else {
                    let copy =
                        Machine { id: Uuid::new_v4(), name, mac: emupilot_machine::model::random_mac(), ..m.clone() };
                    self.report(Report::Duplicated(copy));
                }
            }
            Then::Snapshot => offline(self, Offline::Snapshot(name()?), "Taking a snapshot"),
            Then::RenameSnapshot(id) => offline(self, Offline::RenameSnapshot(id, name()?), "Renaming"),
            Then::LiveSnapshot => {
                self.busy = Some("Taking a snapshot".into());
                self.commands.push(Command::Live(Live::Snapshot(name()?)));
            }
            Then::RenameMedia(id) => {
                let name = name()?;
                if let Some(image) = self.library.media.iter_mut().find(|m| m.id == id) {
                    image.name = name;
                }
                self.library.save();
            }
        }
        Ok(())
    }

    fn pick(&mut self, pick: Pick) {
        let machine = self.machine().map(|(i, m)| (i, m.clone()));
        // What is chosen now is marked with a tab, which the list draws as a dot.
        let mark = |on: bool, text: &str| if on { format!("\t{text}") } else { text.to_owned() };
        let (title, options): (&str, Vec<(String, String, Action)>) = match (pick, &machine) {
            (Pick::New, _) => {
                let mut options = vec![
                    (
                        "ARM64 machine".to_owned(),
                        "The same kind of processor as this device, so it is the fastest. For Linux on ARM.".to_owned(),
                        Action::Create { x64: false, alpine: false },
                    ),
                    (
                        "x86_64 PC".to_owned(),
                        "An emulated PC for systems made for Intel and AMD. Slower. Needs an ISO to install from."
                            .to_owned(),
                        Action::Create { x64: true, alpine: false },
                    ),
                ];
                if !self.library.machines.iter().any(|m| m.id == model::ALPINE) {
                    options.push((
                        "Alpine Linux".to_owned(),
                        "The small Linux that comes with the app and starts in seconds.".to_owned(),
                        Action::Create { x64: false, alpine: true },
                    ));
                }
                ("New machine", options)
            }
            (Pick::More, Some((_, m))) => {
                let mut options = vec![
                    ("Snapshots".to_owned(), "States to return to.".to_owned(), Action::ShowSnapshots),
                    (
                        "Duplicate".to_owned(),
                        "A second machine with a copy of the disk.".to_owned(),
                        Action::Ask(Then::Duplicate),
                    ),
                ];
                if m.frozen(&self.library.dir) {
                    options.push((
                        "Discard the saved state".to_owned(),
                        "It then starts fresh, as after pulling the plug.".to_owned(),
                        Action::Confirm {
                            title: "Discard the saved state?".into(),
                            text: "What was open in the guest and not saved is lost.".into(),
                            yes: "Discard".into(),
                            action: Box::new(Action::Do(Offline::Discard)),
                        },
                    ));
                }
                options.push((
                    "Delete".to_owned(),
                    "The machine, its disk and its snapshots.".to_owned(),
                    Action::Confirm {
                        title: format!("Delete '{}'?", m.name),
                        text: "Its disk and its snapshots are deleted too. This cannot be taken back.".into(),
                        yes: "Delete".into(),
                        action: Box::new(Action::Do(Offline::Delete)),
                    },
                ));
                ("More", options)
            }
            (Pick::Boot, Some((_, m))) => {
                let mut ways: Vec<(u8, bool, &str)> = Vec::new();
                if !m.x64 && m.media.is_none() {
                    ways.push((
                        boot::KERNEL,
                        false,
                        "Starts the Linux of the app directly. The fastest, with a terminal.",
                    ));
                }
                ways.push((boot::MEDIA, false, "UEFI firmware starts what is in the drive: to install a system."));
                ways.push((boot::DISK, false, "UEFI firmware starts the installed system. The drive is empty."));
                if m.x64 {
                    ways.push((boot::MEDIA, true, "Legacy BIOS, for systems from before UEFI. Starts the drive."));
                    ways.push((boot::DISK, true, "Legacy BIOS starts the installed system."));
                }
                let options = ways.into_iter().map(|(way, bios, detail)| {
                    let label = Machine { boot: way, bios, ..m.clone() }.boot_label();
                    (
                        mark(m.boot == way && m.bios == bios, label),
                        detail.to_owned(),
                        Action::Set(Change::Boot(way, bios)),
                    )
                });
                ("Boot", options.collect())
            }
            (Pick::Media, Some((_, m))) => {
                let mut options = Vec::new();
                if !m.x64 {
                    options.push((
                        mark(m.media.is_none(), "Alpine Linux 3.25 (built in)"),
                        "The live system of the app.".to_owned(),
                        Action::Set(Change::Media(None)),
                    ));
                }
                for image in self.library.media.iter().filter(|i| i.x64 == m.x64) {
                    let size = self.library.size_of(image) as f64 / (1u64 << 30) as f64;
                    options.push((
                        mark(m.media == Some(image.id), &image.name),
                        format!("{size:.1} GB"),
                        Action::Set(Change::Media(Some(image.id))),
                    ));
                }
                options.push((
                    "Add another".to_owned(),
                    format!("Share an {} ISO from Files or a browser to EmuPilot.", m.arch()),
                    Action::Close,
                ));
                ("Installation media", options)
            }
            (Pick::Adapter, Some((_, m))) => {
                let details = [
                    (Adapter::Virtio, "Every current Linux has its driver."),
                    (Adapter::E1000e, "Windows and most other systems know it without a driver."),
                ];
                let options = details.into_iter().map(|(adapter, detail)| {
                    (
                        mark(m.adapter == adapter, adapter.label()),
                        detail.to_owned(),
                        Action::Set(Change::Adapter(adapter)),
                    )
                });
                ("Network adapter", options.collect())
            }
            (Pick::Screen, Some((_, m))) => {
                let (w, h) = model::matched(self.window.0, self.window.1, self.window.2);
                let mut options = vec![(
                    mark(m.width == 0, "Match this screen"),
                    format!("{w} × {h} here. Guests that can change their resolution follow the space they get."),
                    Action::Set(Change::Screen(0, 0)),
                )];
                options.extend(SCREENS.iter().map(|(w, h)| {
                    (
                        mark((m.width, m.height) == (*w, *h), &format!("{w} × {h}")),
                        String::new(),
                        Action::Set(Change::Screen(*w, *h)),
                    )
                }));
                ("Screen of the guest", options)
            }
            (Pick::Power, _) => {
                let Some(console) = &self.console else { return };
                let confirm = |title: &str, text: &str, yes: &str, live: Live| Action::Confirm {
                    title: title.into(),
                    text: text.into(),
                    yes: yes.into(),
                    action: Box::new(Action::Live(live)),
                };
                let mut options = Vec::new();
                if console.guest.is_paused() {
                    options.push(("Continue".to_owned(), "It is paused.".to_owned(), Action::Live(Live::Resume)));
                } else {
                    options.push((
                        "Pause".to_owned(),
                        "Stops the guest where it is, without using the battery.".to_owned(),
                        Action::Live(Live::Pause),
                    ));
                }
                options.push((
                    "Take a snapshot".to_owned(),
                    "A state to return to, memory included.".to_owned(),
                    Action::Ask(Then::LiveSnapshot),
                ));
                options.push((
                    "Suspend".to_owned(),
                    "Saves where it is and closes it. The next start continues there.".to_owned(),
                    Action::Live(Live::Suspend),
                ));
                options.push((
                    "Shut down".to_owned(),
                    "Asks the guest to shut down, like its power button.".to_owned(),
                    Action::Live(Live::ShutDown),
                ));
                if console.graphics {
                    options.push((
                        "Send Ctrl+Alt+Del".to_owned(),
                        String::new(),
                        Action::Key("ctrl+alt+delete".into()),
                    ));
                }
                options.push((
                    "Restart".to_owned(),
                    "Like the reset button: at once, without asking the guest.".to_owned(),
                    confirm(
                        "Restart now?",
                        "The guest is not asked. What it has not saved is lost.",
                        "Restart",
                        Live::Restart,
                    ),
                ));
                options.push((
                    "Power off".to_owned(),
                    "Like pulling the plug.".to_owned(),
                    confirm(
                        "Power off now?",
                        "The guest is not asked. What it has not saved is lost.",
                        "Power off",
                        Live::PowerOff,
                    ),
                ));
                (console.name.as_str(), options)
            }
            _ => return,
        };
        self.sheet = Some(Sheet::Choice { title: title.to_owned(), options });
        self.options = Scroller::default();
    }

    /// Does what a button stands for.
    pub fn act(&mut self, action: Action) {
        self.dirty = true;
        match action {
            Action::Nothing => {}
            Action::Close => {
                self.sheet = None;
                if self.incoming.take().is_some() {
                    self.commands.push(Command::Decline);
                }
            }
            Action::Back => {
                self.back();
            }
            Action::Accept => match self.sheet.take() {
                Some(Sheet::Confirm { action, .. }) => self.act(action),
                Some(Sheet::Text { title, hint, value, digits, then, .. }) => {
                    if let Err(error) = self.answer(then.clone(), &value) {
                        self.sheet = Some(Sheet::Text { title, hint, value, digits, error, then });
                    }
                }
                _ => {}
            },
            Action::Open(i) => {
                self.screen = Screen::Machine(i);
                self.list.by = 0.0;
            }
            Action::Start(i) => {
                let Some(machine) = self.library.machines.get(i) else { return };
                if let Some(problem) = machine.problem(&self.library.media) {
                    self.message("It cannot start like this", &problem);
                    return;
                }
                let mut machine = machine.clone();
                if machine.width == 0 {
                    (machine.width, machine.height) = model::matched(self.window.0, self.window.1, self.window.2);
                }
                self.busy = Some(format!("Starting {}", machine.name));
                self.starting = Some(i);
                self.commands.push(Command::Start { machine, restore: None });
            }
            Action::Create { x64, alpine } => {
                self.sheet = None;
                let machine = if alpine { Machine::alpine() } else { Machine::blank(&self.library.free_name(""), x64) };
                let at = self.library.add(machine);
                self.screen = Screen::Machine(at);
                self.list.by = 0.0;
            }
            Action::ShowMedia => {
                self.screen = Screen::Media;
                self.list.by = 0.0;
            }
            Action::ShowSnapshots => {
                self.sheet = None;
                if let Some((i, _)) = self.machine() {
                    self.screen = Screen::Snapshots(i);
                    self.list.by = 0.0;
                }
            }
            Action::Pick(pick) => self.pick(pick),
            Action::Ask(then) => self.ask(then),
            Action::Step(field, by) => {
                let cores = self.cores.max(1);
                self.change(|m| match field {
                    Field::Processors => m.cpus = (m.cpus as i32 + by).clamp(1, cores as i32) as u32,
                    Field::Memory => m.ram = (m.ram as i64 / 256 * 256 + by as i64 * 256).clamp(256, 16384) as u64,
                    Field::Disk => {
                        let at = DISKS.iter().position(|d| *d >= m.gib).unwrap_or(DISKS.len() - 1) as i32;
                        m.gib = DISKS[(at + by).clamp(0, DISKS.len() as i32 - 1) as usize];
                    }
                });
            }
            Action::Set(change) => {
                self.sheet = None;
                self.change(|m| match change {
                    Change::Boot(way, bios) => (m.boot, m.bios) = (way, bios),
                    Change::Media(media) => {
                        m.media = media;
                        // The kernel of the app only starts its own image, and a new image is there to be started.
                        if media.is_some() && m.boot == boot::KERNEL {
                            m.boot = boot::MEDIA;
                        }
                    }
                    Change::Adapter(adapter) => m.adapter = adapter,
                    Change::Screen(w, h) => (m.width, m.height) = (w, h),
                    Change::Network(on) => m.network = on,
                    Change::Unforward(at) => {
                        if at < m.forwards.len() {
                            m.forwards.remove(at);
                        }
                    }
                });
            }
            Action::Confirm { title, text, yes, action } => {
                self.sheet = Some(Sheet::Confirm { title, text, yes, action: *action });
            }
            Action::Do(work) => {
                self.sheet = None;
                let Some((_, machine)) = self.machine() else { return };
                let machine = machine.clone();
                if work == Offline::Delete && !machine.exists(&self.library.dir) {
                    self.report(Report::Deleted(machine.id));
                    return;
                }
                self.busy = Some(
                    match work {
                        Offline::Delete => "Deleting",
                        Offline::DeleteSnapshot(_) => "Deleting the snapshot",
                        Offline::Discard => "Discarding the saved state",
                        _ => "Working",
                    }
                    .into(),
                );
                self.commands.push(Command::Offline { machine, work });
            }
            Action::Restore(id) => {
                self.sheet = None;
                let Some((i, machine)) = self.machine() else { return };
                let mut machine = machine.clone();
                if machine.width == 0 {
                    (machine.width, machine.height) = model::matched(self.window.0, self.window.1, self.window.2);
                }
                self.busy = Some(format!("Returning {} to the snapshot", machine.name));
                self.starting = Some(i);
                self.commands.push(Command::Start { machine, restore: Some(id) });
            }
            Action::SnapshotMenu(id) => {
                let restore = Action::Confirm {
                    title: "Return to this snapshot?".into(),
                    text: "The machine starts as it was then. What changed since is lost unless a snapshot has it."
                        .into(),
                    yes: "Return".into(),
                    action: Box::new(Action::Restore(id)),
                };
                let delete = Action::Confirm {
                    title: "Delete this snapshot?".into(),
                    text: "The machine stays as it is now. Only the way back to this state is removed.".into(),
                    yes: "Delete".into(),
                    action: Box::new(Action::Do(Offline::DeleteSnapshot(id))),
                };
                self.sheet = Some(Sheet::Choice {
                    title: "Snapshot".into(),
                    options: vec![
                        ("Return to it".into(), "Starts the machine as it was then.".into(), restore),
                        ("Rename".into(), String::new(), Action::Ask(Then::RenameSnapshot(id))),
                        ("Delete".into(), String::new(), delete),
                    ],
                });
            }
            Action::MediaMenu(id) => {
                let delete = Action::Confirm {
                    title: "Delete this image?".into(),
                    text: "Machines installed from it keep working. To install again it has to be shared again.".into(),
                    yes: "Delete".into(),
                    action: Box::new(Action::DeleteMedia(id)),
                };
                self.sheet = Some(Sheet::Choice {
                    title: "Installation media".into(),
                    options: vec![
                        ("Rename".into(), String::new(), Action::Ask(Then::RenameMedia(id))),
                        ("Delete".into(), "Frees its space on this device.".into(), delete),
                    ],
                });
            }
            Action::DeleteMedia(id) => {
                self.sheet = None;
                match self.library.delete_media(id) {
                    Ok(()) => self.say("Deleted."),
                    Err(e) => self.message("It is still needed", &format!("{e:#}")),
                }
            }
            Action::Import(x64) => {
                self.sheet = None;
                if let Some(name) = self.incoming.take() {
                    self.busy = Some(format!("Copying {name} into the app"));
                    self.commands.push(Command::Import { name, x64 });
                }
            }
            Action::Decline => {
                self.sheet = None;
                self.incoming = None;
                self.commands.push(Command::Decline);
            }
            Action::Live(live) => {
                self.sheet = None;
                self.busy = match live {
                    Live::Pause | Live::Resume => None,
                    Live::Restart => Some("Restarting".into()),
                    Live::ShutDown => Some("Asking the guest to shut down".into()),
                    Live::Suspend => Some("Saving where it is".into()),
                    Live::PowerOff => Some("Powering off".into()),
                    Live::Snapshot(_) => Some("Taking a snapshot".into()),
                };
                self.commands.push(Command::Live(live));
            }
            Action::ToggleKeyboard => self.typing = !self.typing,
            Action::ToggleKeys => self.extra_keys = !self.extra_keys,
            Action::ToggleBars => self.bars = !self.bars,
            Action::ToggleMode => {
                if let Some(console) = &mut self.console {
                    console.release();
                    console.graphics = !console.graphics;
                }
            }
            Action::TogglePad => {
                if let Some(console) = &mut self.console {
                    if !console.guest.is_absolute() {
                        self.say("This guest only has a mouse, which is moved like on a pad.");
                    } else {
                        console.trackpad = !console.trackpad;
                        let text = if console.trackpad {
                            "Pad: slide to move the pointer, tap to click, tap twice and slide to drag."
                        } else {
                            "Touch: tap where to click, slide to drag, hold for the right button."
                        };
                        self.say(text);
                    }
                }
            }
            Action::NextZoom => {
                if let Some(console) = &mut self.console {
                    console.next_zoom();
                }
            }
            Action::Modifier(which) => {
                if let Some(console) = &mut self.console {
                    let held = [&mut console.ctrl, &mut console.alt, &mut console.shift, &mut console.win];
                    if let Some(held) = held.into_iter().nth(which as usize) {
                        *held = !*held;
                    }
                }
            }
            Action::Key(name) => {
                self.sheet = None;
                if let Some(console) = &mut self.console {
                    console.press_named(&name);
                }
            }
        }
        self.sync_keyboard();
    }

    /// One step back. False when there is nowhere to go, which leaves the app.
    fn back(&mut self) -> bool {
        self.dirty = true;
        if self.busy.is_some() {
            return true;
        }
        if self.sheet.is_some() {
            self.act(Action::Close);
        } else if self.console.is_some() {
            self.pick(Pick::Power);
        } else {
            self.screen = match self.screen {
                Screen::Library => return false,
                Screen::Snapshots(i) => Screen::Machine(i),
                _ => Screen::Library,
            };
            self.list.by = 0.0;
        }
        self.sync_keyboard();
        true
    }

    /// Shows or hides the keyboard of Android when what is on the screen needs another answer than before.
    fn sync_keyboard(&mut self) {
        let wanted = matches!(self.sheet, Some(Sheet::Text { .. }))
            || (self.console.is_some() && self.typing && self.sheet.is_none() && self.busy.is_none());
        if wanted != self.keyboard {
            self.keyboard = wanted;
            self.commands.push(Command::Keyboard(wanted));
        }
    }

    /// A key of Android. False for one the app has no use for, so that Android does what it usually does.
    pub fn key(&mut self, press: Press) -> bool {
        const BACK: u32 = 4;
        if press.code == BACK {
            // Leaving happens when the key comes up, and both halves belong to whoever takes it.
            return if press.down {
                self.console.is_some() || self.sheet.is_some() || self.screen != Screen::Library
            } else {
                self.back()
            };
        }
        self.dirty = true;
        if self.busy.is_some() {
            return true;
        }
        if let Some(Sheet::Text { value, digits, error, .. }) = &mut self.sheet {
            if !press.down {
                return true;
            }
            match (press.code, press.letter.or_else(|| crate::keys::letter(press.code, press.shift))) {
                (66 | 160, _) => self.act(Action::Accept),
                (67, _) => {
                    value.pop();
                    error.clear();
                }
                (_, Some(letter)) if !*digits || letter.is_ascii_digit() || letter == ':' => {
                    if value.chars().count() < 80 {
                        value.push(letter);
                    }
                    error.clear();
                }
                _ => {}
            }
            return true;
        }
        if self.sheet.is_some() {
            return false;
        }
        let Some(console) = &mut self.console else { return false };
        let used = console.key(press);
        if let Some(notice) = console.notice.take() {
            self.say(&notice);
        }
        used
    }

    /// Fingers on the screen. `fingers` are those that are still there after the event.
    pub fn touch(&mut self, phase: Phase, fingers: &[Finger], now: Duration) {
        self.now = now;
        self.dirty = true;
        let dp = self.window.2;
        if self.touch.is_none() {
            let (Phase::Down, [finger]) = (phase, fingers) else { return };
            let at = (finger.x as i32, finger.y as i32);
            let action = self.hits.iter().rev().find(|(r, _)| r.contains(at.0, at.1)).map(|(_, a)| a.clone());
            let inside = |s: &Scroller| s.most > 0.0 && s.place.contains(at.0, at.1);
            let region = if self.sheet.is_some() {
                if inside(&self.options) { Region::Sheet } else { Region::None }
            } else if inside(&self.keys) {
                Region::Keys
            } else if inside(&self.list) {
                Region::List
            } else {
                Region::None
            };
            let guest = action.is_none() && region == Region::None && self.console.is_some() && self.busy.is_none();
            let start = (finger.x, finger.y);
            self.touch = Some(Touch { start, last: start, action, region, moved: false, guest });
        }
        let Some(touch) = &mut self.touch else { return };
        if touch.guest {
            if let Some(console) = &mut self.console {
                console.touch(phase, fingers, now, dp);
                if std::mem::take(&mut console.wants_keyboard) {
                    self.typing = true;
                }
            }
            if fingers.is_empty() || phase == Phase::Cancel {
                self.touch = None;
            }
            self.sync_keyboard();
            return;
        }
        match (phase, fingers) {
            (Phase::Cancel, _) => self.touch = None,
            (_, []) => {
                let touch = self.touch.take().unwrap();
                if let (false, Some(action)) = (touch.moved, touch.action) {
                    self.act(action);
                }
            }
            (_, [finger, ..]) => {
                let by = (finger.x - touch.last.0, finger.y - touch.last.1);
                touch.last = (finger.x, finger.y);
                let far = |a: f32, b: f32| (a - b).abs() > 9.0 * dp;
                touch.moved |= far(finger.x, touch.start.0) || far(finger.y, touch.start.1);
                if touch.moved {
                    match touch.region {
                        Region::List => self.list.drag(by.1),
                        Region::Sheet => self.options.drag(by.1),
                        Region::Keys => self.keys.drag(by.0),
                        Region::None => {}
                    }
                }
            }
        }
    }

    /// What has to happen without anyone touching anything. Says whether there is something to draw.
    pub fn tick(&mut self, now: Duration) -> bool {
        self.now = now;
        if self.toast.as_ref().is_some_and(|(_, since)| now.saturating_sub(*since) > TOAST) {
            self.toast = None;
            self.dirty = true;
        }
        if let Some(console) = &mut self.console {
            self.dirty |= console.tick(now) || console.has_news();
            if let Some(notice) = console.notice.take() {
                self.say(&notice);
            }
        }
        self.dirty
    }

    /// Draws everything.
    pub fn paint(&mut self, c: &mut Canvas, metrics: Metrics, now: Duration) {
        self.now = now;
        self.dirty = false;
        self.window = (c.w, c.h, metrics.dp);
        let all = c.all();
        c.fill(all, BG);
        let safe = metrics.safe.both(all);
        let bottom = safe.bottom().min(c.h - metrics.keyboard.clamp(0, c.h / 4 * 3));
        let area = Rect::new(safe.x, safe.y, safe.w, (bottom - safe.y).max(1));
        let finger = self.touch.as_ref().filter(|t| !t.moved && !t.guest).map(|t| (t.start.0 as i32, t.start.1 as i32));
        let mut p = Painter { c, dp: metrics.dp, hits: std::mem::take(&mut self.hits), finger, within: all };
        p.hits.clear();
        if self.console.is_some() {
            self.paint_console(&mut p, area);
        } else {
            match self.screen {
                Screen::Library => self.paint_library(&mut p, area),
                Screen::Machine(i) if i < self.library.machines.len() => self.paint_machine(&mut p, area, i),
                Screen::Snapshots(i) if i < self.library.machines.len() => self.paint_snapshots(&mut p, area, i),
                Screen::Media => self.paint_media(&mut p, area),
                _ => self.screen = Screen::Library,
            }
        }
        if !self.library.failure.is_empty() {
            let text = format!("Saving did not work: {}", std::mem::take(&mut self.library.failure));
            self.toast = Some((text, now));
        }
        if self.sheet.is_some() {
            self.paint_sheet(&mut p, area);
        }
        if let Some((text, _)) = &self.toast {
            let size = p.u(13.0);
            let wide = (area.w - p.u(32.0)).min(p.u(520.0));
            let lines = p.c.fonts.wrap(text, size, wide - p.u(28.0));
            let high = lines.len() as i32 * size * 3 / 2 + p.u(20.0);
            let pill = Rect::new(area.x + (area.w - wide) / 2, area.bottom() - high - p.u(76.0), wide, high);
            p.c.round(pill, p.u(12.0), RAISED);
            p.c.paragraph(text, pill.inset(p.u(10.0)).inset(p.u(4.0)), size, TEXT);
        }
        if let Some(text) = &self.busy {
            p.hits.clear();
            p.c.shade(all, BG, 215);
            let middle = Rect::new(area.x + p.u(24.0), area.y + area.h / 2 - p.u(40.0), area.w - p.u(48.0), p.u(40.0));
            p.c.text(text, middle, p.u(18.0), TEXT, Align::Center);
            let dots = Rect::new(middle.x, middle.bottom(), middle.w, p.u(30.0));
            // Three dots that take turns, so that one sees it has not stopped.
            let turn = (now.as_millis() / 400 % 3) as i32;
            for dot in 0..3 {
                let size = p.u(8.0);
                let at =
                    Rect::new(dots.x + dots.w / 2 + (dot - 1) * p.u(18.0) - size / 2, dots.y + p.u(8.0), size, size);
                p.c.round(at, size, if dot == turn { MINT } else { LINE });
            }
            p.hits.push((all, Action::Nothing));
        }
        self.hits = p.hits;
    }

    /// Lays out a list that may be longer than its place: `draw` is told where each part goes and says how high all
    /// of it is.
    fn scrolled(p: &mut Painter, scroller: &mut Scroller, place: Rect, draw: impl FnOnce(&mut Painter, Rect) -> i32) {
        scroller.place = place;
        let before = p.c.clip(place);
        let within = std::mem::replace(&mut p.within, place);
        let high = draw(p, Rect::new(place.x, place.y - scroller.by.round() as i32, place.w, place.h));
        p.within = within;
        p.c.clip(before);
        scroller.most = (high - place.h).max(0) as f32;
        scroller.by = scroller.by.clamp(0.0, scroller.most);
        if scroller.most > 0.0 {
            // A bar at the side says that there is more, and where one is.
            let long = (place.h as f32 * place.h as f32 / high as f32) as i32;
            let at = ((place.h - long) as f32 * scroller.by / scroller.most) as i32;
            p.c.round(Rect::new(place.right() - p.u(4.0), place.y + at, p.u(3.0), long), p.u(2.0), LINE);
        }
    }

    fn paint_library(&mut self, p: &mut Painter, area: Rect) {
        let buttons = vec![("New", Look::Primary, Action::Pick(Pick::New)), ("Media", Look::Plain, Action::ShowMedia)];
        let place = p.header(area, "EmuPilot", false, buttons);
        let pad = p.u(16.0);
        let library = &self.library;
        Self::scrolled(p, &mut self.list, place, |p, at| {
            let mut y = at.y + p.u(4.0);
            let (card, gap) = (p.u(96.0), p.u(10.0));
            for (i, m) in library.machines.iter().enumerate() {
                let r = Rect::new(at.x + pad, y, at.w - 2 * pad, card);
                if r.bottom() > place.y && r.y < place.bottom() {
                    let frozen = m.frozen(&library.dir);
                    p.c.round(r, p.u(14.0), if p.is_pressed(r) { RAISED } else { PANEL });
                    p.hit(r, Action::Open(i));
                    let start = Rect::new(r.right() - p.u(100.0), r.y + (card - p.u(44.0)) / 2, p.u(86.0), p.u(44.0));
                    let text = Rect::new(r.x + pad, r.y + p.u(12.0), start.x - r.x - pad - p.u(8.0), p.u(26.0));
                    p.c.text(&m.name, text, p.u(17.0), TEXT, Align::Left);
                    let line = Rect::new(text.x, text.bottom(), text.w, p.u(22.0));
                    p.c.text(&m.summary(), line, p.u(12.5), DIM, Align::Left);
                    let (state, color) = match (frozen, m.exists(&library.dir), m.problem(&library.media)) {
                        (true, ..) => ("Suspended: continues where it was", AMBER),
                        (_, _, Some(_)) => ("Needs a look before it can start", AMBER),
                        (_, true, _) => ("Off", DIM),
                        _ => ("New", MINT),
                    };
                    p.c.text(state, Rect::new(text.x, line.bottom(), text.w, p.u(22.0)), p.u(12.5), color, Align::Left);
                    p.button(start, if frozen { "Resume" } else { "Start" }, Look::Primary, Action::Start(i));
                }
                y += card + gap;
            }
            if library.machines.is_empty() {
                let text = "No machines yet. New makes one.";
                p.c.text(text, Rect::new(at.x, y + p.u(40.0), at.w, p.u(30.0)), p.u(15.0), DIM, Align::Center);
                y += p.u(110.0);
            }
            let hint = "To install another system, share its ISO from Files or a browser to EmuPilot.";
            let r = Rect::new(at.x + pad, y + p.u(6.0), at.w - 2 * pad, p.u(60.0));
            y += p.c.paragraph(hint, r, p.u(12.5), DIM) + p.u(20.0);
            y - at.y
        });
    }

    fn paint_machine(&mut self, p: &mut Painter, area: Rect, index: usize) {
        let m = self.library.machines[index].clone();
        let frozen = m.frozen(&self.library.dir);
        let start = if frozen { "Resume" } else { "Start" };
        let buttons =
            vec![(start, Look::Primary, Action::Start(index)), ("More", Look::Plain, Action::Pick(Pick::More))];
        let place = p.header(area, &m.name, true, buttons);
        let pad = p.u(16.0);
        let exists = m.exists(&self.library.dir);
        let problem = m.problem(&self.library.media);
        let media = match m.media {
            None if m.x64 => "None".to_owned(),
            None => "Alpine Linux (built in)".to_owned(),
            Some(id) => self.library.media.iter().find(|i| i.id == id).map_or("Deleted".to_owned(), |i| i.name.clone()),
        };
        let snapshots = self.library.snapshots(&m).len();
        let matched = model::matched(self.window.0, self.window.1, self.window.2);
        Self::scrolled(p, &mut self.list, place, |p, at| {
            let mut y = at.y;
            let line = p.u(58.0);
            let mut next = |high: i32| {
                let r = Rect::new(at.x, y, at.w, high);
                y += high;
                r
            };
            for (text, color) in [
                (problem.as_deref(), AMBER),
                (frozen.then_some("Suspended. It continues where it was, and keeps its hardware until then."), AMBER),
            ] {
                if let Some(text) = text {
                    let r = next(0);
                    let high = p.note(Rect::new(r.x + pad, r.y + p.u(4.0), r.w - 2 * pad, 0), text, color);
                    next(high + p.u(10.0));
                }
            }
            p.row(next(line), "Name", &m.name, Some(Action::Ask(Then::Rename)));
            let kind = if m.x64 { "x86_64 PC, emulated" } else { "ARM64, like this device" };
            p.row(next(line), "Type", kind, None);
            let cores = if m.cpus == 1 { "1 core".to_owned() } else { format!("{} cores", m.cpus) };
            p.stepper(
                next(line),
                "Processors",
                &cores,
                Action::Step(Field::Processors, -1),
                Action::Step(Field::Processors, 1),
                None,
            );
            p.stepper(
                next(line),
                "Memory",
                &format!("{} MB", m.ram),
                Action::Step(Field::Memory, -1),
                Action::Step(Field::Memory, 1),
                Some(Action::Ask(Then::Memory)),
            );
            if exists {
                p.row(next(line), "Disk", &format!("{} GB   Grow", m.gib), Some(Action::Ask(Then::Disk)));
            } else {
                p.stepper(
                    next(line),
                    "Disk",
                    &format!("{} GB", m.gib),
                    Action::Step(Field::Disk, -1),
                    Action::Step(Field::Disk, 1),
                    Some(Action::Ask(Then::Disk)),
                );
            }
            p.row(next(line), "Boot", m.boot_label(), Some(Action::Pick(Pick::Boot)));
            p.row(next(line), "Installation media", &media, Some(Action::Pick(Pick::Media)));
            let network = if m.network { "On, through this device" } else { "Off" };
            p.row(next(line), "Network", network, Some(Action::Set(Change::Network(!m.network))));
            if m.network {
                p.row(next(line), "Network adapter", m.adapter.label(), Some(Action::Pick(Pick::Adapter)));
                for (i, forward) in m.forwards.iter().enumerate() {
                    let remove = Action::Confirm {
                        title: format!("Stop forwarding port {}?", forward.host),
                        text: String::new(),
                        yes: "Remove".into(),
                        action: Box::new(Action::Set(Change::Unforward(i))),
                    };
                    let text = format!("{} here to {} in the guest", forward.host, forward.guest);
                    p.row(next(line), "Forwarded port", &text, Some(remove));
                }
                p.row(next(line), "Forward a port", "Add", Some(Action::Ask(Then::Forward)));
            }
            let screen = if m.width == 0 {
                format!("Match this screen ({} × {})", matched.0, matched.1)
            } else {
                format!("{} × {}", m.width, m.height)
            };
            p.row(next(line), "Screen", &screen, Some(Action::Pick(Pick::Screen)));
            let count = if snapshots == 0 { "None".to_owned() } else { snapshots.to_string() };
            p.row(next(line), "Snapshots", &count, Some(Action::ShowSnapshots));
            y + p.u(16.0) - at.y
        });
    }

    fn paint_snapshots(&mut self, p: &mut Painter, area: Rect, index: usize) {
        let m = &self.library.machines[index];
        let buttons = vec![("Take one", Look::Primary, Action::Ask(Then::Snapshot))];
        let place = p.header(area, &format!("Snapshots of {}", m.name), true, buttons);
        let pad = p.u(16.0);
        let all = self.library.snapshots(m);
        Self::scrolled(p, &mut self.list, place, |p, at| {
            let mut y = at.y;
            let line = p.u(64.0);
            for s in &all {
                let r = Rect::new(at.x, y, at.w, line);
                if p.is_pressed(r) {
                    p.c.fill(r.both(place), RAISED);
                }
                p.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
                let name = Rect::new(r.x + pad, r.y + p.u(8.0), r.w - 2 * pad, p.u(26.0));
                p.c.text(&s.name, name, p.u(15.5), TEXT, Align::Left);
                let t = s.created;
                let (month, kind) = (t.month() as u8, if s.memory.is_some() { "running" } else { "powered off" });
                let when = format!(
                    "{:04}-{month:02}-{:02} {:02}:{:02} UTC, taken while {kind}",
                    t.year(),
                    t.day(),
                    t.hour(),
                    t.minute()
                );
                p.c.text(&when, Rect::new(name.x, name.bottom(), name.w, p.u(20.0)), p.u(12.5), DIM, Align::Left);
                p.hit(r, Action::SnapshotMenu(s.id));
                y += line;
            }
            if all.is_empty() {
                let text = "A snapshot keeps the machine as it is now, so that it can return to it: before an update, or \
                            before trying something. Take one here while it is off, or from Power while it runs.";
                let r = Rect::new(at.x + pad, y + p.u(12.0), at.w - 2 * pad, at.h);
                y += p.c.paragraph(text, r, p.u(14.0), DIM) + p.u(24.0);
            }
            y - at.y
        });
    }

    fn paint_media(&mut self, p: &mut Painter, area: Rect) {
        let rest = p.header(area, "Installation media", true, Vec::new());
        let pad = p.u(16.0);
        let library = &self.library;
        Self::scrolled(p, &mut self.list, rest, |p, at| {
            let mut y = at.y;
            let line = p.u(64.0);
            let mut entry = |p: &mut Painter, name: &str, detail: &str, action: Option<Action>| {
                let r = Rect::new(at.x, y, at.w, line);
                if action.is_some() && p.is_pressed(r) {
                    p.c.fill(r.both(rest), RAISED);
                }
                p.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
                let title = Rect::new(r.x + pad, r.y + p.u(8.0), r.w - 2 * pad, p.u(26.0));
                p.c.text(name, title, p.u(15.5), TEXT, Align::Left);
                p.c.text(detail, Rect::new(title.x, title.bottom(), title.w, p.u(20.0)), p.u(12.5), DIM, Align::Left);
                if let Some(action) = action {
                    p.hit(r, action);
                }
                y += line;
            };
            entry(p, "Alpine Linux 3.25", "ARM64  ·  comes with the app", None);
            for image in &library.media {
                let users = library.users_of(image.id);
                let used = if users.is_empty() { "not in use".to_owned() } else { format!("in {}", users.join(", ")) };
                let size = library.size_of(image) as f64 / (1u64 << 30) as f64;
                let kind = if image.x64 { "x86_64" } else { "ARM64" };
                entry(
                    p,
                    &image.name,
                    &format!("{kind}  ·  {size:.1} GB  ·  {used}"),
                    Some(Action::MediaMenu(image.id)),
                );
            }
            let text = "To add an image, open Files or a browser, share the ISO, and choose EmuPilot. The app keeps its \
                        own copy, so the original can be deleted afterwards.";
            let r = Rect::new(at.x + pad, y + p.u(16.0), at.w - 2 * pad, at.h);
            y += p.c.paragraph(text, r, p.u(13.0), DIM) + p.u(32.0);
            y - at.y
        });
    }

    fn paint_console(&mut self, p: &mut Painter, area: Rect) {
        let Some(console) = &mut self.console else { return };
        let mut top = area.y;
        if self.bars {
            let bar = Rect::new(area.x, top, area.w, p.u(46.0));
            p.c.fill(bar, PANEL);
            let pad = console.is_pad();
            let buttons: [(&str, Look, Action); 7] = [
                ("Power", Look::Flat, Action::Pick(Pick::Power)),
                ("Type", if self.typing { Look::On } else { Look::Flat }, Action::ToggleKeyboard),
                ("Keys", if self.extra_keys { Look::On } else { Look::Flat }, Action::ToggleKeys),
                (if console.graphics { "Term" } else { "Screen" }, Look::Flat, Action::ToggleMode),
                (if pad { "Pad" } else { "Touch" }, Look::Flat, Action::TogglePad),
                (&console.zoom_label(), Look::Flat, Action::NextZoom),
                ("Hide", Look::Flat, Action::ToggleBars),
            ];
            let inner = bar.inset(p.u(4.0));
            for (i, (label, look, action)) in buttons.into_iter().enumerate() {
                // What only the display has stays in its place, so that the others do not jump around.
                if console.graphics || !matches!(action, Action::TogglePad | Action::NextZoom) {
                    p.button(inner.column(i as i32, 7).inset(p.u(2.0)), label, look, action);
                }
            }
            top = bar.bottom();
        }
        if self.extra_keys {
            let strip = Rect::new(area.x, top, area.w, p.u(46.0));
            p.c.fill(strip, PANEL);
            let graphics = console.graphics;
            let held = [console.ctrl, console.alt, console.shift, console.win];
            Self::scrolled_keys(p, &mut self.keys, strip, graphics, held);
            top = strip.bottom();
        } else {
            self.keys = Scroller::default();
        }
        let guest = Rect::new(area.x, top, area.w, (area.bottom() - top).max(1));
        console.paint(p.c, guest, p.dp, self.now);
        if !self.bars {
            let show = Rect::new(area.right() - p.u(64.0), guest.y + p.u(8.0), p.u(56.0), p.u(34.0));
            p.c.shade(show, PANEL, 200);
            p.button(show, "Bars", Look::Flat, Action::ToggleBars);
        }
    }

    /// The row of keys a keyboard on a screen does not have. It moves sideways below a finger.
    fn scrolled_keys(p: &mut Painter, scroller: &mut Scroller, strip: Rect, graphics: bool, held: [bool; 4]) {
        let mut keys: Vec<(String, Action)> =
            vec![("Esc".into(), Action::Key("esc".into())), ("Tab".into(), Action::Key("tab".into()))];
        for (i, name) in ["Ctrl", "Alt", "Shift", "Win"].into_iter().enumerate() {
            if graphics || i < 3 {
                keys.push((name.into(), Action::Modifier(i as u8)));
            }
        }
        for (label, name) in [
            ("←", "left"),
            ("↓", "down"),
            ("↑", "up"),
            ("→", "right"),
            ("Home", "home"),
            ("End", "end"),
            ("PgUp", "pageup"),
            ("PgDn", "pagedown"),
            ("Ins", "insert"),
            ("Del", "delete"),
        ] {
            keys.push((label.into(), Action::Key(name.into())));
        }
        keys.extend((1..=12).map(|n| (format!("F{n}"), Action::Key(format!("f{n}")))));
        if graphics {
            keys.push(("Ctrl+Alt+Del".into(), Action::Key("ctrl+alt+delete".into())));
        }
        scroller.place = strip;
        let before = p.c.clip(strip);
        let within = std::mem::replace(&mut p.within, strip);
        let mut x = strip.x + p.u(4.0) - scroller.by.round() as i32;
        for (label, action) in keys {
            let wide = (p.c.fonts.width(&label, p.u(13.0)) + p.u(22.0)).max(p.u(46.0));
            let r = Rect::new(x, strip.y + p.u(5.0), wide, strip.h - p.u(10.0));
            let on = matches!(action, Action::Modifier(i) if held[i as usize]);
            p.button(r, &label, if on { Look::On } else { Look::Plain }, action);
            x += wide + p.u(5.0);
        }
        p.within = within;
        p.c.clip(before);
        scroller.most = ((x + scroller.by.round() as i32) - strip.x - strip.w).max(0) as f32;
        scroller.by = scroller.by.clamp(0.0, scroller.most);
    }

    fn paint_sheet(&mut self, p: &mut Painter, area: Rect) {
        let all = p.c.all();
        p.c.shade(all, 0x05080c, 170);
        p.hits.clear();
        p.hits.push((all, Action::Close));
        let pad = p.u(18.0);
        let wide = area.w.min(p.u(560.0));
        let x = area.x + (area.w - wide) / 2;
        let inner = wide - 2 * pad;
        let Some(sheet) = &self.sheet else { return };
        let buttons = |p: &mut Painter, at: Rect, yes: &str, danger: bool| {
            let cancel = at.column(0, 2).inset(p.u(4.0));
            let accept = at.column(1, 2).inset(p.u(4.0));
            p.button(cancel, "Cancel", Look::Plain, Action::Close);
            p.button(accept, yes, if danger { Look::Danger } else { Look::Primary }, Action::Accept);
        };
        let title_size = p.u(17.0);
        match sheet {
            Sheet::Choice { title, options } => {
                let head = p.u(54.0);
                let line = p.u(62.0);
                let high = (head + options.len() as i32 * line + p.u(10.0)).min(area.h - p.u(24.0));
                let panel = Rect::new(x, area.bottom() - high, wide, high);
                p.c.round(Rect::new(panel.x, panel.y, panel.w, panel.h + p.u(20.0)), p.u(18.0), PANEL);
                p.hits.push((panel, Action::Nothing));
                p.c.text(title, Rect::new(panel.x + pad, panel.y, inner, head), title_size, TEXT, Align::Left);
                let place = Rect::new(panel.x, panel.y + head, panel.w, panel.h - head);
                Self::scrolled(p, &mut self.options, place, |p, at| {
                    for (i, (label, detail, action)) in options.iter().enumerate() {
                        let r = Rect::new(at.x, at.y + i as i32 * line, at.w, line);
                        if p.is_pressed(r) {
                            p.c.fill(r.both(place), RAISED);
                        }
                        let danger = matches!(action, Action::Confirm { .. }) || *action == Action::Decline;
                        let chosen = label.starts_with('\t');
                        let label = label.trim_start_matches('\t');
                        let color = if danger {
                            RED
                        } else if chosen {
                            MINT
                        } else {
                            TEXT
                        };
                        if chosen {
                            let dot = p.u(10.0);
                            p.c.round(Rect::new(r.right() - pad - dot, r.y + (line - dot) / 2, dot, dot), dot, MINT);
                        }
                        if detail.is_empty() {
                            p.c.text(label, Rect::new(r.x + pad, r.y, inner, line), p.u(15.5), color, Align::Left);
                        } else {
                            p.c.text(
                                label,
                                Rect::new(r.x + pad, r.y + p.u(8.0), inner, p.u(24.0)),
                                p.u(15.5),
                                color,
                                Align::Left,
                            );
                            p.c.text(
                                detail,
                                Rect::new(r.x + pad, r.y + p.u(32.0), inner, p.u(20.0)),
                                p.u(12.0),
                                DIM,
                                Align::Left,
                            );
                        }
                        p.hit(r, action.clone());
                    }
                    options.len() as i32 * line + p.u(10.0)
                });
            }
            Sheet::Confirm { title, text, yes, .. } => {
                let body = p.c.fonts.wrap(text, p.u(14.0), inner).len() as i32 * p.u(21.0);
                let body = if text.is_empty() { 0 } else { body + p.u(8.0) };
                let high = p.u(56.0) + body + p.u(72.0);
                let panel = Rect::new(x, area.y + (area.h - high) / 2, wide, high);
                p.c.round(panel, p.u(18.0), PANEL);
                p.hits.push((panel, Action::Nothing));
                p.c.text(title, Rect::new(panel.x + pad, panel.y, inner, p.u(56.0)), title_size, TEXT, Align::Left);
                p.c.paragraph(text, Rect::new(panel.x + pad, panel.y + p.u(52.0), inner, body), p.u(14.0), DIM);
                let danger = !matches!(yes.as_str(), "Return");
                buttons(p, Rect::new(panel.x + pad, panel.bottom() - p.u(66.0), inner, p.u(56.0)), yes, danger);
            }
            Sheet::Message { title, text } => {
                let body = p.c.fonts.wrap(text, p.u(14.0), inner).len() as i32 * p.u(21.0) + p.u(8.0);
                let high = (p.u(56.0) + body + p.u(72.0)).min(area.h - p.u(16.0));
                let panel = Rect::new(x, area.y + (area.h - high) / 2, wide, high);
                p.c.round(panel, p.u(18.0), PANEL);
                p.hits.push((panel, Action::Nothing));
                p.c.text(title, Rect::new(panel.x + pad, panel.y, inner, p.u(56.0)), title_size, TEXT, Align::Left);
                let text_at = Rect::new(panel.x + pad, panel.y + p.u(52.0), inner, high - p.u(52.0) - p.u(72.0));
                p.c.paragraph(text, text_at, p.u(14.0), DIM);
                let ok = Rect::new(panel.x + pad, panel.bottom() - p.u(62.0), inner, p.u(48.0));
                p.button(ok, "OK", Look::Primary, Action::Close);
            }
            Sheet::Text { title, hint, value, error, .. } => {
                // At the top, where no keyboard covers it, however high that is.
                let note = if error.is_empty() { hint } else { error };
                let lines = if note.is_empty() { 0 } else { p.c.fonts.wrap(note, p.u(12.5), inner).len() as i32 };
                let high = p.u(52.0) + p.u(52.0) + lines * p.u(19.0) + p.u(78.0);
                let panel = Rect::new(x, area.y + p.u(8.0), wide, high);
                p.c.round(panel, p.u(18.0), PANEL);
                p.hits.push((panel, Action::Nothing));
                p.c.text(title, Rect::new(panel.x + pad, panel.y, inner, p.u(52.0)), title_size, TEXT, Align::Left);
                let field = Rect::new(panel.x + pad, panel.y + p.u(50.0), inner, p.u(48.0));
                p.c.frame(field, p.u(10.0), p.u(2.0).max(1), MINT, BG);
                let typed = field.inset(p.u(12.0));
                // The end of a long text is what one types at, so that is what stays in view.
                let size = p.u(16.0);
                let mut shown: String = value.clone();
                while p.c.fonts.width(&shown, size) > typed.w - p.u(6.0) && !shown.is_empty() {
                    shown.remove(0);
                }
                p.c.text(&shown, typed, size, TEXT, Align::Left);
                let caret = typed.x + p.c.fonts.width(&shown, size) + p.u(2.0);
                p.c.fill(Rect::new(caret, typed.y + p.u(2.0), p.u(2.0).max(1), typed.h - p.u(4.0)), MINT);
                let note_at = Rect::new(panel.x + pad, field.bottom() + p.u(8.0), inner, lines * p.u(19.0));
                p.c.paragraph(note, note_at, p.u(12.5), if error.is_empty() { DIM } else { RED });
                buttons(p, Rect::new(panel.x + pad, panel.bottom() - p.u(66.0), inner, p.u(56.0)), "OK", false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{canvas::Fonts, console::tests::Fake};
    use std::path::PathBuf;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// A phone held upright, with a library in a folder of its own.
    struct Phone {
        app: App,
        dir: PathBuf,
        fonts: Fonts,
        size: (i32, i32),
        dp: f32,
        keyboard: i32,
        time: u64,
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Phone {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("emupilot-android-app-{}", Uuid::new_v4()));
            let app = App::new(Library::open(&dir).unwrap());
            let mut phone =
                Self { app, dir, fonts: Fonts::default(), size: (1080, 2340), dp: 2.75, keyboard: 0, time: 0 };
            phone.draw();
            phone
        }

        fn draw(&mut self) -> Vec<u32> {
            let (w, h) = self.size;
            let mut pixels = vec![0; (w * h) as usize];
            let mut canvas = Canvas::new(&mut pixels, w as usize, w, h, &mut self.fonts);
            let bars = (self.dp * 28.0) as i32;
            let metrics = Metrics { dp: self.dp, safe: Rect::new(0, bars, w, h - 2 * bars), keyboard: self.keyboard };
            self.app.paint(&mut canvas, metrics, MS(self.time));
            pixels
        }

        fn place_of(&self, action: &Action) -> Rect {
            let found = self.app.hits.iter().rev().find(|(_, a)| a == action);
            found.unwrap_or_else(|| panic!("{action:?} is not on the screen: {:?}", self.app.hits)).0
        }

        fn tap_at(&mut self, x: i32, y: i32) {
            self.time += 300;
            let finger = [Finger { id: 0, x: x as f32, y: y as f32 }];
            self.app.touch(Phase::Down, &finger, MS(self.time));
            self.app.touch(Phase::Up, &[], MS(self.time + 60));
            self.draw();
        }

        /// Touches the middle of what stands for an action, the way a finger would.
        fn tap(&mut self, action: Action) {
            let r = self.place_of(&action);
            self.tap_at(r.x + r.w / 2, r.y + r.h / 2);
        }

        fn drag(&mut self, from: (i32, i32), to: (i32, i32)) {
            self.time += 300;
            let finger = |at: (i32, i32)| [Finger { id: 0, x: at.0 as f32, y: at.1 as f32 }];
            self.app.touch(Phase::Down, &finger(from), MS(self.time));
            for step in 1..=4 {
                let at = (from.0 + (to.0 - from.0) * step / 4, from.1 + (to.1 - from.1) * step / 4);
                self.app.touch(Phase::Move, &finger(at), MS(self.time + step as u64 * 20));
            }
            self.app.touch(Phase::Up, &[], MS(self.time + 100));
            self.draw();
        }

        fn write(&mut self, text: &str) {
            for letter in text.chars() {
                let press = Press { down: true, code: 0, letter: Some(letter), ..Default::default() };
                assert!(self.app.key(press));
            }
            self.draw();
        }

        fn key(&mut self, code: u32) -> bool {
            let down = self.app.key(Press { down: true, code, ..Default::default() });
            self.app.key(Press { down: false, code, ..Default::default() });
            self.draw();
            down
        }

        fn machine(&self) -> &Machine {
            self.app.machine().expect("a machine is on the screen").1
        }
    }

    #[test]
    fn a_machine_is_made_changed_and_deleted() {
        let mut phone = Phone::new();
        phone.tap(Action::Pick(Pick::New));
        phone.tap(Action::Create { x64: true, alpine: false });
        assert_eq!(phone.app.library.machines.len(), 2);
        assert!(phone.machine().x64 && phone.machine().name == "Machine 1" && phone.machine().boot == boot::DISK);

        phone.tap(Action::Step(Field::Processors, 1));
        phone.tap(Action::Step(Field::Memory, -1));
        phone.tap(Action::Step(Field::Disk, 1));
        assert_eq!((phone.machine().cpus, phone.machine().ram, phone.machine().gib), (3, 1792, 32));

        // A name is typed with whatever keyboard there is.
        phone.tap(Action::Ask(Then::Rename));
        assert_eq!(phone.app.take_commands(), [Command::Keyboard(true)]);
        (0..9).for_each(|_| assert!(phone.key(67)));
        phone.write("Debian 13");
        assert!(phone.key(66));
        assert_eq!(phone.machine().name, "Debian 13");
        assert_eq!(phone.app.take_commands(), [Command::Keyboard(false)]);

        // What is wrong is said where it was typed, and nothing changes.
        phone.tap(Action::Ask(Then::Memory));
        phone.write("x");
        (0..4).for_each(|_| assert!(phone.key(67)));
        phone.write("99");
        phone.tap(Action::Accept);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Text { error, .. }) if error.contains("between")));
        phone.write("9");
        phone.tap(Action::Accept);
        assert!(phone.app.sheet.is_none() && phone.machine().ram == 999);

        phone.tap(Action::Set(Change::Network(false)));
        assert!(!phone.machine().network);
        phone.tap(Action::Set(Change::Network(true)));
        phone.tap(Action::Ask(Then::Forward));
        phone.write("2222:22");
        phone.tap(Action::Accept);
        assert_eq!(phone.machine().forwards, [Forward { host: 2222, guest: 22 }]);
        phone.tap(Action::Pick(Pick::Screen));
        phone.tap(Action::Set(Change::Screen(1280, 720)));
        assert_eq!((phone.machine().width, phone.machine().height), (1280, 720));
        phone.tap(Action::Pick(Pick::Boot));
        phone.tap(Action::Set(Change::Boot(boot::MEDIA, true)));
        assert_eq!(phone.machine().boot_label(), "BIOS, installation media first");

        // Everything is kept for the next time the app opens.
        let kept = Library::open(&phone.dir).unwrap();
        assert_eq!(&kept.machines[1], phone.machine());

        // It has no media, and says so instead of starting.
        phone.tap(Action::Start(1));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { text, .. }) if text.contains("x86_64 ISO")));
        phone.tap(Action::Close);

        // A machine that never ran has nothing on disk, and is gone at once.
        phone.app.take_commands();
        phone.tap(Action::Pick(Pick::More));
        let delete = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Delete"));
        phone.tap(delete.unwrap().1.clone());
        phone.tap(Action::Accept);
        assert!(phone.app.take_commands().is_empty());
        assert_eq!(phone.app.library.machines.len(), 1);
        assert_eq!(phone.app.screen, Screen::Library);
    }

    #[test]
    fn a_machine_with_a_disk_is_copied_and_deleted_by_the_engine() {
        let mut phone = Phone::new();
        std::fs::write(phone.dir.join("alpine.qcow2"), b"disk").unwrap();
        phone.tap(Action::Open(0));
        assert!(phone.app.hits.iter().any(|(_, a)| *a == Action::Ask(Then::Disk)), "a disk that exists can grow");
        assert!(!phone.app.hits.iter().any(|(_, a)| matches!(a, Action::Step(Field::Disk, _))));
        phone.tap(Action::Ask(Then::Disk));
        phone.key(67);
        phone.write("1");
        phone.tap(Action::Accept);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Text { error, .. }) if error.contains("larger")));
        phone.write("0");
        phone.tap(Action::Accept);
        let machine = phone.machine().clone();
        let grow = Command::Offline { machine: machine.clone(), work: Offline::Grow(10) };
        assert!(phone.app.take_commands().contains(&grow));
        assert!(phone.app.is_busy());
        phone.app.report(Report::Grown(machine.id, 10));
        phone.draw();
        assert_eq!(phone.machine().gib, 10);

        phone.tap(Action::Pick(Pick::More));
        phone.tap(Action::Ask(Then::Duplicate));
        phone.tap(Action::Accept);
        let asked = phone.app.take_commands();
        assert!(asked.contains(&Command::Offline {
            machine: phone.machine().clone(),
            work: Offline::Duplicate("Copy of Alpine Linux".into())
        }));
        let copy = Machine { id: Uuid::new_v4(), name: "Copy of Alpine Linux".into(), ..machine.clone() };
        phone.app.report(Report::Duplicated(copy.clone()));
        phone.draw();
        assert_eq!(phone.machine(), &copy, "the copy is what one sees next");

        phone.tap(Action::ShowSnapshots);
        phone.tap(Action::Ask(Then::Snapshot));
        phone.tap(Action::Accept);
        assert!(
            phone
                .app
                .take_commands()
                .contains(&Command::Offline { machine: copy.clone(), work: Offline::Snapshot("Snapshot 1".into()) })
        );
        phone.app.report(Report::Failed("The disk is full.".into()));
        phone.draw();
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { text, .. }) if text == "The disk is full."));
    }

    #[test]
    fn a_long_list_moves_below_a_finger_without_pressing_anything() {
        let mut phone = Phone::new();
        phone.tap(Action::Open(0));
        phone.size = (2340, 1080);
        phone.draw();
        assert!(phone.app.list.most > 0.0, "sideways, the settings are longer than the screen");
        let before = phone.app.library.machines[0].clone();
        phone.drag((1200, 700), (1200, 300));
        assert!(phone.app.list.by > 300.0, "{}", phone.app.list.by);
        assert_eq!(phone.app.library.machines[0], before);
        assert_eq!(phone.app.screen, Screen::Machine(0));
        phone.drag((1200, 300), (1200, 2000));
        assert_eq!(phone.app.list.by, 0.0);
    }

    #[test]
    fn a_shared_image_becomes_a_machine() {
        let mut phone = Phone::new();
        phone.app.incoming("debian-13-amd64-netinst.iso");
        phone.draw();
        phone.tap(Action::Import(true));
        assert_eq!(
            phone.app.take_commands(),
            [Command::Import { name: "debian-13-amd64-netinst.iso".into(), x64: true }]
        );
        let image = Iso { id: Uuid::new_v4(), name: "debian-13-amd64-netinst.iso".into(), x64: true };
        std::fs::write(phone.dir.join(image.file()), b"image").unwrap();
        phone.app.report(Report::Imported(image.clone()));
        phone.draw();
        let machine = phone.machine().clone();
        assert_eq!(
            (machine.name.as_str(), machine.media, machine.boot),
            ("debian-13-amd64-netinst", Some(image.id), boot::MEDIA)
        );
        assert!(machine.x64 && machine.problem(&phone.app.library.media).is_none());

        // The image is listed, and cannot be deleted from under the machine.
        assert!(phone.key(4));
        phone.tap(Action::ShowMedia);
        phone.tap(Action::MediaMenu(image.id));
        let delete = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { .. })).unwrap().1.clone();
        phone.tap(delete);
        phone.tap(Action::Accept);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { text, .. }) if text.contains("debian-13")));

        // One that is declined is given back.
        phone.tap(Action::Close);
        phone.app.incoming("other.iso");
        phone.draw();
        phone.tap(Action::Decline);
        assert_eq!(phone.app.take_commands(), [Command::Decline]);
    }

    #[test]
    fn a_running_machine_gets_fingers_and_keys() {
        let mut phone = Phone::new();
        phone.app.library.machines[0].boot = boot::MEDIA;
        phone.tap(Action::Start(0));
        let asked = phone.app.take_commands();
        let [Command::Start { machine, restore: None }] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!(
            (machine.width, machine.height),
            model::matched(1080, 2340, 2.75),
            "the guest gets a size that fits"
        );
        assert!(phone.app.is_busy());

        let guest = Fake::new(true);
        phone.app.started(guest.clone());
        phone.draw();
        assert!(phone.app.console.as_ref().unwrap().graphics);
        // A finger on the picture is for the guest, and one on a button is not.
        phone.tap_at(540, 1200);
        assert!(guest.take().iter().any(|h| h.ends_with(" 1")), "a click");
        phone.tap(Action::ToggleKeys);
        phone.tap(Action::Modifier(0));
        phone.tap(Action::Key("esc".into()));
        assert_eq!(guest.take(), ["key 0x1d 1", "key 0x01 1", "key 0x01 0", "key 0x1d 0"]);
        // The keys that do not fit are reached by moving the row.
        let keys = phone.app.keys.place;
        phone.drag((keys.x + keys.w - 20, keys.y + keys.h / 2), (keys.x + 20, keys.y + keys.h / 2));
        assert!(phone.app.keys.by > 0.0 && guest.take().is_empty());

        phone.tap(Action::ToggleKeyboard);
        assert_eq!(phone.app.take_commands(), [Command::Keyboard(true)]);
        phone.write("ls");
        assert_eq!(guest.take().len(), 4);

        // With the keyboard on the screen, the guest keeps all the room that is left.
        phone.keyboard = 900;
        phone.draw();
        let shown = phone.app.console.as_ref().unwrap().area();
        assert!(shown.bottom() <= 2340 - 900 && shown.h > 600, "nothing of it is behind the keyboard: {shown:?}");

        phone.tap(Action::ToggleMode);
        phone.write("é");
        assert_eq!(guest.take(), [format!("sent {:?}", "é".as_bytes())]);

        // Back does not close a running machine. It asks.
        assert!(phone.key(4));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Choice { .. })));
        assert_eq!(phone.app.take_commands(), [Command::Keyboard(false)]);
        let off = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Power off"));
        phone.tap(off.unwrap().1.clone());
        phone.tap(Action::Accept);
        assert_eq!(phone.app.take_commands(), [Command::Live(Live::PowerOff)]);
        phone.app.ended(None);
        phone.draw();
        assert!(phone.app.console.is_none() && !phone.app.is_busy());
        assert!(!phone.key(4), "at the list of machines, back leaves the app");
    }

    /// Writes what the app looks like to the folder `EMUPILOT_ANDROID_PICTURES`, for people to look at.
    #[test]
    fn pictures() {
        let Ok(folder) = std::env::var("EMUPILOT_ANDROID_PICTURES") else { return };
        let read = |paths: &[&str]| paths.iter().find_map(|p| std::fs::read(p).ok());
        let ui = read(&["C:/Windows/Fonts/segoeui.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]);
        let mono = read(&["C:/Windows/Fonts/consola.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"]);
        std::fs::create_dir_all(&folder).unwrap();
        let save = |phone: &mut Phone, name: &str| {
            let pixels = phone.draw();
            let (w, h) = phone.size;
            let file = std::fs::File::create(std::path::Path::new(&folder).join(format!("{name}.png"))).unwrap();
            let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
            encoder.set_color(png::ColorType::Rgba);
            let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
            encoder.write_header().unwrap().write_image_data(&bytes).unwrap();
        };
        let mut phone = Phone::new();
        phone.fonts = Fonts::new(ui, mono, None);
        phone.app.library.machines.push(Machine::blank("Debian 13", false));
        let mut pc = Machine::blank("Windows 11 on a PC", true);
        (pc.boot, pc.ram, pc.cpus, pc.gib) = (boot::MEDIA, 4096, 4, 64);
        pc.forwards.push(Forward { host: 3390, guest: 3389 });
        phone.app.library.machines.push(pc);
        std::fs::write(phone.dir.join("alpine.qcow2"), b"disk").unwrap();
        save(&mut phone, "1-library");
        phone.tap(Action::Pick(Pick::New));
        save(&mut phone, "2-new");
        phone.tap(Action::Close);
        phone.tap(Action::Open(2));
        save(&mut phone, "3-machine");
        phone.tap(Action::Pick(Pick::Boot));
        save(&mut phone, "4-boot");
        phone.tap(Action::Close);
        phone.tap(Action::Ask(Then::Rename));
        phone.keyboard = 880;
        save(&mut phone, "5-rename");
        phone.keyboard = 0;
        phone.tap(Action::Close);
        phone.tap(Action::Pick(Pick::More));
        save(&mut phone, "6-more");
        phone.tap(Action::ShowSnapshots);
        save(&mut phone, "7-snapshots");
        phone.key(4);
        phone.key(4);
        phone.tap(Action::ShowMedia);
        save(&mut phone, "8-media");
        phone.key(4);
        phone.tap(Action::Start(1));
        save(&mut phone, "9-starting");
        let guest = Fake::new(true);
        let text = "Welcome to Alpine Linux 3.25\r\nKernel 6.18.2-0-lts on aarch64 (/dev/ttyAMA0)\r\n\r\nlocalhost login: \
                    root\r\n\x1b[1;32mlocalhost\x1b[0m:\x1b[1;34m~\x1b[0m# uname -a\r\nLinux localhost 6.18.2-0-lts \
                    #1-Alpine SMP PREEMPT_DYNAMIC aarch64 Linux\r\n\x1b[1;32mlocalhost\x1b[0m:\x1b[1;34m~\x1b[0m# ";
        guest.parser.lock().unwrap().process(text.as_bytes());
        phone.app.started(guest);
        phone.keyboard = 880;
        save(&mut phone, "10-terminal");
        phone.keyboard = 0;
        phone.tap(Action::ToggleMode);
        save(&mut phone, "11-display");
        phone.key(4);
        save(&mut phone, "12-power");
        phone.tap(Action::Close);
        phone.size = (2340, 1080);
        save(&mut phone, "13-sideways");
        phone.tap(Action::ToggleBars);
        save(&mut phone, "14-sideways-all-of-it");
    }
}
