//! The screens of the app and what a touch or a key does on each. It decides and draws; whatever needs Android or
//! a running QEMU is handed out as a [`Command`] and comes back as a [`Report`].

use crate::{
    canvas::{Align, Canvas, Rect},
    console::{Console, Finger, Guest, Phase},
    inspect::{Finding, Probe},
    keys::Press,
    model::{self, Forward, Image, Iso, Library, Machine, boot},
    watch::{Question, Watch},
};
use desktops::settle;
use emupilot_core::{
    catalog::EasyInstall,
    cloud::{self, READY},
    model::{Adapter, Arch, DiskBus, NicModel},
    setup::Account,
};
use emupilot_space::desktop::{Kind, Program, Room};
use inspecting::Inspector;
use spaces::{Making, Of, Window};
use std::{path::PathBuf, sync::Arc, time::Duration};
use uuid::Uuid;

mod desktops;
mod inspecting;
mod spaces;
mod watching;

pub use desktops::Show;
pub use inspecting::{Inspect, Typed};
pub use spaces::{Act, Allowed, Rights, RightsWork, Way};
pub use watching::Oversee;

const BG: u32 = emupilot_workspace_ui::PAGE;
const PANEL: u32 = emupilot_workspace_ui::BAR;
const RAISED: u32 = 0x223046;
const LINE: u32 = 0x2b3a52;
const TEXT: u32 = emupilot_workspace_ui::TEXT;
const DIM: u32 = emupilot_workspace_ui::MUTED;
const MINT: u32 = emupilot_workspace_ui::ACCENT;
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
    /// Writes a copy of its disk that other computers can use.
    Export,
    Delete,
    /// Forgets where a suspended machine was.
    Discard,
}

/// Work on a machine that is running.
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiscTarget {
    New,
    Library,
    Machine(Uuid),
}

/// What the app cannot do itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Release,
    PickImage,
    Keyboard(bool),
    /// Starts a machine, with a screen of that size, or from a snapshot.
    Start {
        id: Uuid,
        size: (u32, u32),
        restore: Option<Uuid>,
    },
    /// Copies the shared disc into the library.
    Import {
        target: DiscTarget,
        name: String,
        x64: bool,
    },
    ImportAppliance,
    /// Makes a machine with a copy of the shared disk.
    ImportDisk {
        name: String,
        x64: bool,
    },
    /// The shared image is not wanted.
    Decline,
    Offline {
        id: Uuid,
        work: Offline,
    },
    Live(Uuid, Live),
    /// Looks into a machine that runs, or changes something in it.
    Inspect(Uuid, Probe),
    /// Makes a space from an image.
    Make {
        name: String,
        source: String,
    },
    /// Makes a machine with a system that its distribution has installed already. `guest` is one of
    /// [`emupilot_core::cloud::READY`].
    Prepare {
        name: String,
        guest: &'static str,
        user: String,
        password: String,
    },
    /// The one or the other is not wanted any more.
    StopMaking,
    /// Runs a command in a window of its own, or a shell if there are no words. The device has names like a space.
    Open {
        space: String,
        words: Vec<String>,
    },
    /// Shows the desktop of a space, which starts if it does not run.
    Desktop {
        space: String,
        kind: Kind,
        room: Room,
    },
    /// Finds out which programs of a space have windows.
    Programs(String),
    /// Starts one of them, on the desktop of the space if that runs.
    Program {
        space: String,
        program: Program,
        room: Room,
    },
    /// Ends the display with that number, and what is on it.
    ShutDown(u32),
    /// Ends all programs of a space.
    Stop(String),
    /// Does that too, and deletes the space.
    Delete(String),
    /// Puts a text on the clipboard.
    Copy(String),
    /// The same with one that Android should not show while it does so.
    CopySecret(String),
    /// Asks for what is there.
    Paste,
    /// Opens a link.
    Browse(String),
    /// Changes the rights of the app, or only finds out which there are.
    Rights(Option<RightsWork>),
    /// What the settings say about agents has changed.
    Agents,
}

/// How such work ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    Done(String),
    Failed(String),
    /// The copy.
    Duplicated(Uuid),
    /// The file that others can use.
    Exported(PathBuf),
    Deleted(Uuid),
    Imported(Iso, DiscTarget),
    /// How the work on something new goes on, and how much of it is done out of 1000.
    Making(String, u32),
    /// The space is there.
    Made(String),
    /// The machine is there.
    Prepared(Uuid),
    /// So is the one with the shared disk.
    Arrived(Uuid),
    /// Why not, or nothing if that was what somebody wanted.
    NotMade(String),
    /// Somebody else made a space.
    Added(String),
    /// The space was deleted.
    Gone(String),
    Rights(Rights, Allowed, String),
    /// The programs of a space that have windows.
    Programs(String, Vec<Program>),
    Inspected(Uuid, Box<Finding>),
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
    Machines,
    New,
    /// The systems that are installed already.
    Ready,
    Menu,
    Flavour,
    /// The space on the screen.
    Space,
    /// The window on the screen.
    Window,
    /// One more window.
    Another,
    /// Which desktop a space has.
    Desktop,
    /// The windows on the display on the screen.
    Panes,
    /// How much more room a display has than suits the screen.
    Room,
    More,
    GuestType,
    Controller,
    Graphics,
    Boot,
    Media,
    Adapter,
    Screen,
    Power,
    /// What agents may do without a question.
    Care,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Boot(u8, bool),
    Profile(&'static str),
    Controller(DiskBus),
    Graphics(Adapter),
    Media(Option<Uuid>),
    Adapter(NicModel),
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
    /// Who a ready-made system belongs to, and the password for that.
    ReadyUser(&'static str),
    ReadyPassword(&'static str, String),
    Image,
    SpaceName,
    SpaceUser,
    SpaceShell,
    SpaceDesktop,
    Run,
    Inspect(Typed),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Release,
    PickImage,
    /// Nothing, but what is below does not get the touch either.
    Nothing,
    Back,
    Close,
    Accept,
    Open(Uuid),
    Start(Uuid),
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
    DeleteDownload(PathBuf),
    Import(bool, DiscTarget),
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
    Space(Act),
    Show(Show),
    Agents(Oversee),
    Inspect(Inspect),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Screen {
    Library,
    Machine(Uuid),
    Snapshots(Uuid),
    Media,
    Space,
    Rights,
    Agents,
    /// What agents do.
    Activity,
    /// What is inside of a machine that runs.
    Inspect,
}

/// A label, what it means, and what it does.
type Choice = (String, String, Action);

enum Sheet {
    Choice {
        title: String,
        options: Vec<Choice>,
    },
    Confirm {
        title: String,
        text: String,
        yes: String,
        action: Action,
    },
    Text {
        title: String,
        hint: String,
        value: String,
        digits: bool,
        error: String,
        then: Then,
    },
    Message {
        title: String,
        text: String,
    },
    /// An agent wants to do something. Also since when that is on the screen.
    Question(Box<Question>, Duration),
}

#[derive(Clone, Copy, PartialEq)]
enum Region {
    None,
    List,
    Keys,
    Tabs,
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
    /// Since when it rests, or when what it rests on was last done again.
    since: Duration,
    repeats: bool,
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

    /// Use the desktop cards on a phone as well, with room to touch each row.
    fn workspace(&mut self, area: Rect, agents: bool) -> i32 {
        use emupilot_workspace_ui::{Action as Home, BRAND, HOME, TITLE};
        let pad = self.u(16.);
        let w = area.w - 2 * pad;
        let x = area.x + pad;
        let mut y = area.y + self.u(8.);
        self.c.text(BRAND, Rect::new(x, y, w, self.u(20.)), self.u(12.), MINT, Align::Left);
        y += self.u(20.);
        self.c.text(TITLE, Rect::new(x, y, w, self.u(42.)), self.u(30.), TEXT, Align::Left);
        y += self.u(50.);
        for item in HOME {
            let (action, detail) = match item {
                Home::Create => (Action::Pick(Pick::New), item.detail()),
                Home::Open => (Action::Pick(Pick::Machines), item.detail()),
                Home::Import => (Action::PickImage, "Use an OVA, virtual disk or ISO"),
                Home::Agent => (Action::Space(Act::ShowAgents), item.detail()),
            };
            let r = Rect::new(x, y, w, self.u(if w > self.u(400.) { 73. } else { 58. }));
            let (paper, ink) = item.colors();
            self.c.round(r, self.u(7.), if self.is_pressed(r) { RAISED } else { paper });
            let mid = r.y + r.h / 2;
            let left = x + self.u(43.);
            let text = Rect::new(left, mid - self.u(20.), w - self.u(64.), self.u(20.));
            self.c.text(item.title(), text, self.u(15.), ink, Align::Left);
            self.c.text(
                detail,
                Rect { y: mid, ..text },
                self.u(if w < self.u(360.) { 11. } else { 12.5 }),
                DIM,
                Align::Left,
            );
            self.c.text("›", Rect::new(r.right() - self.u(24.), y, self.u(18.), r.h), self.u(18.), DIM, Align::Center);
            if w > self.u(400.) && !item.shortcut().is_empty() {
                let badge = Rect::new(r.right() - self.u(94.), mid - self.u(11.), self.u(58.), self.u(22.));
                self.c.round(badge, self.u(4.), BG);
                self.c.text(item.shortcut(), badge, self.u(11.), DIM, Align::Center);
            }
            let block =
                |a: f32, b: f32, c: f32, d: f32| Rect::new(x + self.u(22. + a), mid + self.u(b), self.u(c), self.u(d));
            let icon = match item {
                Home::Create => vec![
                    (-10., -7., 17., 12., DIM),
                    (-8., -5., 13., 8., paper),
                    (-4., 5., 4., 3., DIM),
                    (1., 4., 10., 3., MINT),
                    (5., 1., 3., 10., MINT),
                ],
                Home::Open => {
                    vec![(-10., -7., 8., 4., 0xc79334), (-10., -5., 18., 12., 0xc79334), (-9., -2., 19., 9., 0xf6c252)]
                }
                Home::Import => vec![
                    (-8., 6., 16., 3., DIM),
                    (-8., 1., 3., 6., DIM),
                    (5., 1., 3., 6., DIM),
                    (-1.5, -9., 3., 12., MINT),
                    (-5., -2., 10., 2., MINT),
                    (-3., 0., 6., 2., MINT),
                ],
                Home::Agent => vec![
                    (-8., -5., 16., 12., TEXT),
                    (-1., -9., 2., 5., TEXT),
                    (-5., -2., 3., 3., PANEL),
                    (2., -2., 3., 3., PANEL),
                    (-4., 3., 8., 1., PANEL),
                    (-11., -2., 2., 5., TEXT),
                    (9., -2., 2., 5., TEXT),
                ],
            };
            let blocks: Vec<_> = icon.into_iter().map(|(a, b, c, d, color)| (block(a, b, c, d), color)).collect();
            for (r, color) in blocks {
                self.c.fill(r, color);
            }
            self.hit(r, action);
            y = r.bottom() + self.u(5.);
        }
        let strip = Rect::new(x, y, w, self.u(44.));
        let label = if agents { "Agent access enabled" } else { "Agent access disabled" };
        self.c.text(label, strip, self.u(12.), TEXT, Align::Left);
        if w >= self.u(260.) {
            self.c.text("Review permissions", strip, self.u(12.), MINT, Align::Right);
        }
        self.hit(strip, Action::Agents(Oversee::Show));
        strip.bottom()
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
        // A label that is a little too long gets smaller letters before it loses some.
        let inner = r.inset(self.u(4.0));
        let fitting = size * inner.w / self.c.fonts.width(label, size).max(1);
        self.c.text(label, inner, size.min(fitting).max(size * 4 / 5), ink, Align::Center);
        self.hit(r, action);
    }

    /// Buttons in stable slots above a guest. Narrow windows use more rows so every slot stays large enough to touch.
    fn toolbar(&mut self, area: Rect, slots: Vec<Option<(&str, Look, Action)>>) -> Rect {
        let inset = self.u(4.0);
        let row = self.u(46.0);
        let minimum = self.u(44.0).max(1);
        let columns = ((area.w - 2 * inset).max(1) / minimum).clamp(1, slots.len().max(1) as i32);
        let rows = (slots.len() as i32 + columns - 1) / columns;
        let bar = Rect::new(area.x, area.y, area.w, rows * row);
        self.c.fill(bar, PANEL);
        let inner = bar.inset(inset);
        for (i, slot) in slots.into_iter().enumerate() {
            let Some((label, look, action)) = slot else { continue };
            let line = Rect::new(inner.x, bar.y + i as i32 / columns * row, inner.w, row);
            self.button(line.column(i as i32 % columns, columns).inset(self.u(2.0)), label, look, action);
        }
        bar
    }

    /// A button with a sign that is drawn as large as a finger needs it.
    fn sign(&mut self, r: Rect, sign: &str, size: f32, action: Action) {
        self.button(r, "", Look::Flat, action);
        self.c.text(sign, r, self.u(size), TEXT, Align::Center);
    }

    /// A line of a list with a name on the left and what it is set to on the right.
    fn row(&mut self, r: Rect, label: &str, value: &str, action: Option<Action>) {
        let pad = self.u(16.0);
        if action.is_some() && self.is_pressed(r) {
            self.c.fill(r, RAISED);
        }
        self.c.fill(Rect::new(r.x + pad, r.bottom() - 1, r.w - 2 * pad, 1), LINE);
        // Two fifths of the line, or more if it needs that.
        let wide = (self.c.fonts.width(label, self.u(15.0)) + 1).clamp(r.w * 2 / 5 - pad, r.w * 3 / 5 - pad);
        let name = Rect::new(r.x + pad, r.y, wide, r.h);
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
        let line = self.u(56.0);
        let gaps = buttons.len().saturating_sub(1) as i32 * self.u(8.0);
        let button_width: i32 =
            buttons.iter().map(|(label, ..)| self.c.fonts.width(label, self.u(15.0)) + self.u(30.0)).sum::<i32>()
                + gaps;
        let left = self.u(if back { 52.0 } else { 16.0 });
        let stacked = !buttons.is_empty() && area.w < left + self.u(80.0) + button_width + self.u(12.0);
        let high = if stacked { line + self.u(48.0) } else { line };
        let bar = Rect::new(area.x, area.y, area.w, high);
        let mut text = Rect::new(bar.x + self.u(16.0), bar.y, bar.w - self.u(32.0), line);
        if back {
            let arrow = Rect::new(bar.x, bar.y, self.u(52.0), line);
            if self.is_pressed(arrow) {
                self.c.round(arrow.inset(self.u(6.0)), self.u(10.0), RAISED);
            }
            self.c.text("‹", arrow, self.u(30.0), TEXT, Align::Center);
            self.hit(arrow, Action::Back);
            text = Rect::new(arrow.right(), bar.y, bar.w - arrow.w - self.u(16.0), line);
        }
        if stacked {
            self.c.text(title, text, self.u(20.0), TEXT, Align::Left);
            let button_bar = Rect::new(bar.x + self.u(4.0), bar.y + line, bar.w - self.u(8.0), high - line);
            let count = buttons.len().max(1);
            for (i, (label, look, action)) in buttons.into_iter().rev().enumerate() {
                self.button(button_bar.column(i as i32, count as i32).inset(self.u(4.0)), label, look, action);
            }
            return Rect::new(area.x, bar.bottom(), area.w, (area.h - high).max(0));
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
        Rect::new(area.x, bar.bottom(), area.w, (area.h - high).max(0))
    }

    /// Something in the library: what it is, how it is, and a button for what one mostly does with it.
    fn card(
        &mut self,
        r: Rect,
        name: &str,
        line: &str,
        (state, color): (&str, u32),
        open: Action,
        (label, look, action): (&str, Look, Action),
    ) {
        if r.both(self.within).h <= 0 {
            return;
        }
        let pad = self.u(16.0);
        let pressed = self.is_pressed(r) && open != Action::Nothing;
        self.c.round(r, self.u(14.0), if pressed { RAISED } else { PANEL });
        self.hit(r, open);
        let button = Rect::new(r.right() - self.u(100.0), r.y + (r.h - self.u(44.0)) / 2, self.u(86.0), self.u(44.0));
        let lines = if state.is_empty() { 1 } else { 2 };
        let high = self.u(26.0) + lines * self.u(21.0);
        let title = Rect::new(r.x + pad, r.y + (r.h - high) / 2, button.x - r.x - pad - self.u(8.0), self.u(26.0));
        self.c.text(name, title, self.u(17.0), TEXT, Align::Left);
        let below = Rect::new(title.x, title.bottom(), title.w, self.u(21.0));
        self.c.text(line, below, self.u(12.5), DIM, Align::Left);
        let last = Rect::new(title.x, below.bottom(), title.w, self.u(21.0));
        self.c.text(state, last, self.u(12.5), color, Align::Left);
        self.button(button, label, look, action);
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
    pub release: Option<emupilot_core::update::Update>,
    pub library: Library,
    /// What agents do.
    pub watch: Arc<Watch>,
    /// How much of that was looked at, and when.
    overseen: (u64, Duration),
    /// The questions that wait until somebody looks for them.
    put_aside: Vec<u64>,
    /// The line about an agent is on the screen.
    shows_work: bool,
    /// What is open, and which of it is on the screen. Without one, that is `screen`.
    windows: Vec<Window>,
    front: Option<usize>,
    screen: Screen,
    /// The one that `Screen::Space` is about.
    space: String,
    making: Option<Making>,
    /// The spaces that have programs, with or without a window.
    pub running: Vec<String>,
    /// Those whose desktop runs.
    pub desktops: Vec<String>,
    pub rights: Rights,
    allowed: Allowed,
    /// How to get more of them.
    pub ways: Vec<Way>,
    /// Where agents can connect, or why they cannot. Empty until it is known.
    pub agents: Result<String, String>,
    /// Whether every app can read what is copied, as before Android 10.
    pub open_clipboard: bool,
    inspector: Option<Inspector>,
    sheet: Option<Sheet>,
    /// What everything waits for.
    busy: Option<String>,
    commands: Vec<Command>,
    hits: Vec<(Rect, Action)>,
    touch: Option<Touch>,
    list: Scroller,
    keys: Scroller,
    tabs: Scroller,
    options: Scroller,
    bars: bool,
    functions: bool,
    typing: bool,
    keyboard: bool,
    toast: Option<(String, Duration)>,
    /// The image that was shared with the app and waits for an answer.
    incoming: Option<(String, Image)>,
    /// The machine that somebody waits for.
    starting: Option<Uuid>,
    /// Something changed that has to be drawn.
    pub dirty: bool,
    now: Duration,
    window: (i32, i32, f32),
    /// How many processors a guest may have here.
    pub cores: u32,
}

impl App {
    pub fn new(library: Library) -> Self {
        let log = (!library.dir.as_os_str().is_empty()).then(|| library.dir.join("agents.log"));
        Self {
            release: None,
            watch: Watch::new(library.settings.care, log),
            overseen: (0, Duration::ZERO),
            put_aside: Vec::new(),
            shows_work: false,
            library,
            windows: Vec::new(),
            front: None,
            screen: Screen::Library,
            space: String::new(),
            making: None,
            running: Vec::new(),
            desktops: Vec::new(),
            rights: Rights::default(),
            allowed: Allowed::default(),
            ways: Vec::new(),
            agents: Ok(String::new()),
            open_clipboard: false,
            inspector: None,
            sheet: None,
            busy: None,
            commands: Vec::new(),
            hits: Vec::new(),
            touch: None,
            list: Scroller::default(),
            keys: Scroller::default(),
            tabs: Scroller::default(),
            options: Scroller::default(),
            bars: true,
            functions: false,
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

    /// Something went wrong that nobody asked for just now.
    pub fn trouble(&mut self, title: &str, text: &str) {
        self.message(title, text);
        self.sync_keyboard();
        self.dirty = true;
    }

    /// An image was shared with the app.
    pub fn incoming(&mut self, name: &str, image: Image) {
        self.incoming = Some((name.to_owned(), image));
        let detail = |x64: bool| {
            if x64 {
                "For 32-bit x86 and 64-bit PC systems, including AMD64 and x86_64."
            } else {
                "For images labeled ARM64 or aarch64, like this device."
            }
        };
        let title = match image {
            Image::Appliance => {
                self.sheet = Some(Sheet::Confirm {
                    title: "Import a machine".into(),
                    text: format!("Copy {name} and its disks into the library?"),
                    yes: "Import".into(),
                    action: Action::Import(false, DiscTarget::New),
                });
                self.dirty = true;
                return;
            }
            Image::Disc => format!("Add '{name}' as installation media"),
            Image::Disk => format!("Make a machine from the disk '{name}'"),
        };
        let mut options = vec![];
        if image == Image::Disc
            && let Some(m) = self.machine()
            && self.runs(m.id).is_none()
            && !m.frozen(&self.library.dir)
        {
            options.push((
                format!("Use in {}", m.name),
                format!("Attach as {} installation media and boot from it.", m.arch()),
                Action::Import(m.x64, DiscTarget::Machine(m.id)),
            ));
        }
        if image == Image::Disc && self.screen == Screen::Media {
            for (arch, x64) in [("ARM64", false), ("x86_64", true)] {
                options.push((
                    format!("Save ISO · {arch}"),
                    "Keep in Installation media without creating a machine.".into(),
                    Action::Import(x64, DiscTarget::Library),
                ));
            }
        }
        let prefix = if options.is_empty() { "" } else { "New machine · " };
        options.extend([
            (format!("{prefix}ARM64"), detail(false).into(), Action::Import(false, DiscTarget::New)),
            (format!("{prefix}x86_64 PC"), detail(true).into(), Action::Import(true, DiscTarget::New)),
            ("Do not add it".into(), String::new(), Action::Decline),
        ]);
        self.sheet = Some(Sheet::Choice { title, options });
        self.dirty = true;
    }

    /// All machines that run now, whoever started them. Each has a window for as long as it does.
    pub fn machines_run(&mut self, running: Vec<(Uuid, Arc<dyn Guest>)>) {
        let is_over = |w: &Window| matches!(w.of, Of::Machine(id) if !running.iter().any(|(other, _)| *other == id));
        while let Some(at) = self.windows.iter().position(is_over) {
            if self.front == Some(at) {
                (self.typing, self.sheet) = (false, None);
            }
            self.close_window(at);
        }
        for (id, guest) in running {
            let machine = self.library.machine(id);
            let (name, graphics, matches) = machine
                .map_or(("Machine".into(), true, true), |m| (m.name.clone(), m.boot != boot::KERNEL, m.width == 0));
            let Some(at) = self.runs(id) else {
                let mut console = Console::new(guest, &name, graphics, matches);
                settle(&mut console, &self.library.settings);
                let (of, is_alone) = (Of::Machine(id), false);
                let window = Window { console, of, is_alone, stays: true, ended: None, keys: !graphics };
                if self.starting == Some(id) {
                    (self.starting, self.busy, self.typing) = (None, None, false);
                    self.add_window(window);
                } else {
                    self.windows.push(window);
                    self.say(&format!("An agent started {name}. Its window is open."));
                }
                continue;
            };
            let window = &mut self.windows[at];
            if !std::ptr::addr_eq(Arc::as_ptr(&window.console.guest), Arc::as_ptr(&guest)) {
                // It was started anew, or returned to a snapshot.
                window.console = Console::new(guest, &name, graphics, matches);
                settle(&mut window.console, &self.library.settings);
                window.keys = !graphics;
                self.dirty = true;
            } else if window.console.name != name {
                window.console.name = name;
                self.dirty = true;
            }
        }
        self.sync_keyboard();
    }

    /// The keyboard of Android left without the app asking for that.
    pub fn keyboard_gone(&mut self) {
        if std::mem::take(&mut self.keyboard) {
            self.typing = false;
            self.dirty = true;
        }
    }

    pub fn report(&mut self, report: Report) {
        self.dirty = true;
        let goes_on = matches!(
            report,
            Report::Making(..)
                | Report::Made(_)
                | Report::Prepared(_)
                | Report::NotMade(_)
                | Report::Added(_)
                | Report::Inspected(..)
        );
        if !goes_on {
            self.busy = None;
        }
        match report {
            Report::Done(text) => {
                self.starting = None;
                if !text.is_empty() {
                    self.say(&text)
                }
            }
            Report::Inspected(id, finding) => self.inspected(id, *finding),
            Report::Programs(space, programs) => self.found_programs(&space, programs),
            Report::Failed(text) => {
                self.starting = None;
                self.forget_probes();
                self.message("That did not work", &text);
            }
            Report::Duplicated(id) => {
                self.show_machine(id);
                self.say("Copied. This is the copy.");
            }
            Report::Exported(file) => self.message("The copy is ready", &left_in_shared(&file)),
            Report::Deleted(id) => {
                self.library.machines.retain(|m| m.id != id);
                self.library.save();
                self.screen = Screen::Library;
                self.say("Deleted.");
            }
            Report::Prepared(id) => {
                self.making = None;
                let name = self.library.machine(id).map(|m| m.name.clone()).unwrap_or_default();
                if self.screen == Screen::Library && self.front.is_none() && self.sheet.is_none() {
                    self.show_machine(id);
                }
                self.say(&format!("{name} is ready to start."));
            }
            Report::Arrived(id) => {
                self.show_machine(id);
                self.say("Copied. If it does not start, try another way under Boot.");
            }
            Report::Imported(image, DiscTarget::Library) => {
                self.library.media.push(image);
                self.library.save();
                self.say("ISO added to installation media.");
            }
            Report::Imported(image, DiscTarget::Machine(id)) => {
                let (media, x64) = (image.id, image.x64);
                let stopped = self.runs(id).is_none();
                let message = if stopped
                    && let Some(m) = self.library.machines.iter_mut().find(|m| m.id == id)
                    && m.x64 == x64
                    && !m.frozen(&self.library.dir)
                {
                    m.detect_guest(&image, &self.library.dir, self.cores);
                    (m.media, m.disc, m.boot) = (Some(media), None, boot::MEDIA);
                    "ISO attached. The machine will boot from it."
                } else {
                    "ISO saved in Installation media. It could not be attached to that machine."
                };
                self.library.media.push(image);
                self.library.save();
                self.say(message);
            }
            Report::Imported(image, DiscTarget::New) => {
                let name = image.name.trim_end_matches(".iso").trim_end_matches(".ISO").to_owned();
                let mut machine = Machine::blank(&self.library.free_name(&name), image.x64);
                (machine.media, machine.boot) = (Some(image.id), boot::MEDIA);
                machine.detect_guest(&image, &self.library.dir, self.cores);
                let recognized = machine.guest().is_some();
                self.library.media.push(image);
                let id = self.library.add(machine);
                self.show_machine(id);
                self.say(if recognized {
                    "Copied. Check the detected system under Type."
                } else {
                    "System not recognized. Choose the operating system under Type."
                });
            }
            other => self.report_space(other),
        }
    }

    fn show_machine(&mut self, id: Uuid) {
        (self.screen, self.list.by) = (Screen::Machine(id), 0.0);
    }

    /// The machine whose settings or snapshots are on the screen.
    fn machine(&self) -> Option<&Machine> {
        let (Screen::Machine(id) | Screen::Snapshots(id)) = self.screen else { return None };
        self.library.machine(id)
    }

    /// The machine whose window is on the screen.
    fn machine_in_front(&self) -> Option<Uuid> {
        self.window().and_then(|w| if let Of::Machine(id) = w.of { Some(id) } else { None })
    }

    /// The resolution a machine starts with.
    fn size_for(&self, machine: &Machine) -> (u32, u32) {
        match machine.width {
            0 => model::matched(self.window.0, self.window.1, self.window.2),
            width => (width, machine.height),
        }
    }

    /// Changes the machine on the screen, unless it is suspended: then its hardware is part of what was saved.
    fn change(&mut self, change: impl FnOnce(&mut Machine)) {
        let Some(machine) = self.machine() else { return };
        let id = machine.id;
        if self.runs(id).is_some() {
            self.say("It is running. Shut it down before you change it.");
            return;
        }
        if machine.frozen(&self.library.dir) {
            self.say("It is suspended and keeps its hardware. Start it, or discard the saved state under More.");
            return;
        }
        if let Some(machine) = self.library.machines.iter_mut().find(|m| m.id == id) {
            change(machine);
            self.library.save();
        }
    }

    fn ask(&mut self, then: Then) {
        let machine = match then {
            Then::LiveSnapshot => self.machine_in_front().and_then(|id| self.library.machine(id)),
            _ => self.machine(),
        };
        let machine = machine.cloned();
        let named = |default: String| (default, false);
        if let Then::Inspect(what) = &then {
            let ((title, hint, value), error) = (self.ask_inspect(what), String::new());
            self.sheet = Some(Sheet::Text { title, hint, value, digits: false, error, then });
            return;
        }
        if let Some((title, hint, value)) = self.ask_space(&then) {
            let (title, hint, error) = (title.into(), hint.into(), String::new());
            self.sheet = Some(Sheet::Text { title, hint, value, digits: false, error, then });
            return;
        }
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
            (Then::ReadyUser(_), _) => (
                "Name of its user",
                "Small letters and digits. This is who you sign in as, and who may do everything with sudo.",
                named("me".into()),
            ),
            (Then::ReadyPassword(..), _) => {
                ("Password", "For signing in, on its screen and from elsewhere.", named(String::new()))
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
        let machine = self.machine().cloned();
        let id = machine.as_ref().map(|m| m.id);
        let offline = |app: &mut Self, work: Offline, wait: &str| {
            let Some(id) = id else { return };
            if app.runs(id).is_some() {
                app.say("It is running. Shut it down first.");
                return;
            }
            app.busy = Some(wait.to_owned());
            app.commands.push(Command::Offline { id, work });
        };
        match then {
            Then::Rename => {
                emupilot_machine::model::validate_name(text).map_err(|e| e.to_string())?;
                if let Some(machine) = self.library.machines.iter_mut().find(|m| Some(m.id) == id) {
                    machine.name = text.to_owned();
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
                let Some(m) = &machine else { return Ok(()) };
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
                let is_same = |f: &Forward| (f.host, f.udp) == (forward.host, forward.udp);
                if machine.is_some_and(|m| m.forwards.iter().any(is_same)) {
                    return Err(format!("Port {} of this device already leads somewhere.", forward.host));
                }
                self.change(|m| m.forwards.push(forward));
            }
            Then::Duplicate => {
                let name = name()?;
                emupilot_machine::model::validate_name(&name).map_err(|e| e.to_string())?;
                offline(self, Offline::Duplicate(name), "Copying the machine and its disk");
            }
            Then::Snapshot => offline(self, Offline::Snapshot(name()?), "Taking a snapshot"),
            Then::RenameSnapshot(id) => offline(self, Offline::RenameSnapshot(id, name()?), "Renaming"),
            Then::LiveSnapshot => {
                let name = name()?;
                self.live(Live::Snapshot(name));
            }
            Then::ReadyUser(guest) => {
                // Only the name is checked here. The password is asked for next.
                let account = Account { user: text.to_owned(), password: "-".into(), ..Account::default() };
                account.check(EasyInstall::Ubuntu).map_err(|e| e.to_string())?;
                self.ask(Then::ReadyPassword(guest, text.to_owned()));
            }
            Then::ReadyPassword(guest, user) => {
                let password = text.to_owned();
                let account = Account { user: user.clone(), password: password.clone(), ..Account::default() };
                account.check(EasyInstall::Ubuntu).map_err(|e| e.to_string())?;
                let Some(ready) = cloud::of(guest) else { return Ok(()) };
                // What comes after a comma only explains the name.
                let name = self.library.free_name(ready.name.split(',').next().unwrap_or_default());
                self.making = Some(Making::machine(&name));
                (self.screen, self.list.by) = (Screen::Library, 0.0);
                self.commands.push(Command::Prepare { name, guest, user, password });
            }
            Then::RenameMedia(id) => {
                let name = name()?;
                if let Some(image) = self.library.media.iter_mut().find(|m| m.id == id) {
                    image.name = name;
                }
                self.library.save();
            }
            Then::Inspect(what) => self.answer_inspect(what, text)?,
            other => self.answer_space(other, text)?,
        }
        Ok(())
    }

    fn pick(&mut self, pick: Pick) {
        self.options = Scroller::default();
        if pick == Pick::Ready && self.is_occupied() {
            return;
        }
        if let Some((title, options)) = self.pick_desktop(pick).or_else(|| self.pick_space(pick)) {
            self.sheet = Some(Sheet::Choice { title, options });
            return;
        }
        let machine = self.machine().cloned();
        // What is chosen now is marked with a tab, which the list draws as a dot.
        let mark = |on: bool, text: &str| if on { format!("\t{text}") } else { text.to_owned() };
        let (title, options): (&str, Vec<(String, String, Action)>) = match (pick, &machine) {
            (Pick::Machines, _) => {
                let mut choices: Vec<_> =
                    self.library.machines.iter().map(|m| (m.name.clone(), m.summary(), Action::Open(m.id))).collect();
                if choices.is_empty() {
                    choices.push(("Create a machine".into(), "No saved machines yet".into(), Action::Pick(Pick::New)));
                }
                ("Open a machine", choices)
            }
            (Pick::New, _) => {
                let mut options = vec![
                    (
                        "Linux space".to_owned(),
                        "Debian, Ubuntu, Arch and others, at full speed.".to_owned(),
                        Action::Pick(Pick::Flavour),
                    ),
                    (
                        "Ready-made Linux machine".to_owned(),
                        "Installed already. It is downloaded, and starts with your user.".to_owned(),
                        Action::Pick(Pick::Ready),
                    ),
                    (
                        "ARM64 machine".to_owned(),
                        "With the kind of processor this device has. Needs an ISO.".to_owned(),
                        Action::Create { x64: false, alpine: false },
                    ),
                    (
                        "x86_64 PC".to_owned(),
                        "For systems made for Intel and AMD. Slower. Needs an ISO.".to_owned(),
                        Action::Create { x64: true, alpine: false },
                    ),
                ];
                options.insert(
                    0,
                    ("Choose ISO…".into(), "Create a machine from a file on this device.".into(), Action::PickImage),
                );
                if !self.library.machines.iter().any(|m| m.id == model::ALPINE) {
                    options.push((
                        "Alpine Linux machine".to_owned(),
                        "The small system that comes with the app.".to_owned(),
                        Action::Create { x64: false, alpine: true },
                    ));
                }
                ("New", options)
            }
            (Pick::Ready, _) => {
                let option = |ready: &cloud::Ready| {
                    let kind = match ready.system().arch {
                        Arch::Aarch64 => "ARM64, like this device",
                        Arch::X86_64 => "x86_64, emulated and slower",
                    };
                    let detail = format!("{kind}. Downloads about {} MB.", ready.megabytes);
                    (ready.name.to_owned(), detail, Action::Ask(Then::ReadyUser(ready.guest)))
                };
                ("Which system?", READY.iter().map(option).collect())
            }
            (Pick::More, Some(m)) => {
                let mut options = vec![
                    ("Snapshots".to_owned(), "States to return to.".to_owned(), Action::ShowSnapshots),
                    (
                        "Duplicate".to_owned(),
                        "A second machine with a copy of the disk.".to_owned(),
                        Action::Ask(Then::Duplicate),
                    ),
                ];
                if m.exists(&self.library.dir) && !m.frozen(&self.library.dir) {
                    options.push((
                        "Take its disk elsewhere".to_owned(),
                        "Writes a copy that EmuPilot and QEMU on other computers can use.".to_owned(),
                        Action::Do(Offline::Export),
                    ));
                }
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
            (Pick::GuestType, Some(m)) => (
                "Operating system",
                m.profiles()
                    .map(|g| {
                        (
                            mark(m.profile.as_deref() == Some(g.id), g.name),
                            format!(
                                "{} · {} · {} CPUs · {} MB · {}",
                                if g.firmware == emupilot_core::model::Firmware::Bios { "BIOS" } else { "UEFI" },
                                g.disk_bus.label(),
                                g.cores.min(self.cores.max(1)),
                                g.memory_mib,
                                g.nic.label().split(" (").next().unwrap_or_default()
                            ),
                            Action::Set(Change::Profile(g.id)),
                        )
                    })
                    .collect(),
            ),
            (Pick::Boot, Some(m)) => {
                let mut ways: Vec<(u8, bool, &str)> = Vec::new();
                if !m.x64 && m.media.is_none() && m.disc.is_none() && m.guest().is_none_or(|g| g.id == "alpine-arm64") {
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
            (Pick::Media, Some(m)) => {
                let mut options = Vec::new();
                if let (None, Some(disc)) = (m.media, &m.disc) {
                    options.push((mark(true, &disc_name(disc)), "Put there by an agent.".to_owned(), Action::Close));
                }
                if !m.x64 {
                    options.push((
                        mark(
                            m.media.is_none() && m.disc.is_none() && m.boot != boot::DISK,
                            "Alpine Linux 3.25 (built in)",
                        ),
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
                options.insert(
                    0,
                    (
                        "Choose ISO…".to_owned(),
                        format!("Browse this device for an {} installation image.", m.arch()),
                        Action::PickImage,
                    ),
                );
                ("Installation media", options)
            }
            (Pick::Controller, Some(m)) => {
                let arch = if m.x64 { Arch::X86_64 } else { Arch::Aarch64 };
                let choices = DiskBus::choices(arch)
                    .iter()
                    .map(|&bus| {
                        (
                            mark(bus == m.disk_bus(), bus.label()),
                            "The installed system needs a driver for this controller.".into(),
                            Action::Set(Change::Controller(bus)),
                        )
                    })
                    .collect();
                ("First disk controller", choices)
            }
            (Pick::Graphics, Some(m)) => {
                let arch = if m.x64 { Arch::X86_64 } else { Arch::Aarch64 };
                let choices = Adapter::choices(arch)
                    .iter()
                    .map(|&adapter| {
                        (
                            mark(adapter == m.graphics, adapter.label()),
                            String::new(),
                            Action::Set(Change::Graphics(adapter)),
                        )
                    })
                    .collect();
                ("Display adapter", choices)
            }
            (Pick::Adapter, Some(m)) => {
                let arch = if m.x64 { Arch::X86_64 } else { Arch::Aarch64 };
                let options = NicModel::choices(arch).iter().map(|adapter| {
                    let label = mark(m.adapter == *adapter, adapter.label());
                    (label, String::new(), Action::Set(Change::Adapter(*adapter)))
                });
                ("Network adapter", options.collect())
            }
            (Pick::Screen, Some(m)) => {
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
                let Some(console) = self.console() else { return };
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
                if let Some(id) = self.machine_in_front() {
                    options.push((
                        "Inspector".to_owned(),
                        "Its processors, memory, programs and devices, while it runs.".to_owned(),
                        Action::Inspect(Inspect::Open(id)),
                    ));
                }
                options.push((
                    "Take a snapshot".to_owned(),
                    "A state to return to, memory included.".to_owned(),
                    Action::Ask(Then::LiveSnapshot),
                ));
                options.push((
                    "Suspend".to_owned(),
                    "Closes it where it is. The next start continues there.".to_owned(),
                    Action::Live(Live::Suspend),
                ));
                options.push((
                    "Shut down".to_owned(),
                    "Asks the guest to shut down, like its power button.".to_owned(),
                    Action::Live(Live::ShutDown),
                ));
                if Self::has_room(console) {
                    options.push((
                        "Room on the screen".to_owned(),
                        "More of it makes everything smaller.".to_owned(),
                        Action::Pick(Pick::Room),
                    ));
                }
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
    }

    /// Does what a button stands for.
    pub fn act(&mut self, action: Action) {
        self.dirty = true;
        match action {
            Action::Nothing => {}
            Action::Close => {
                self.put_aside();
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
            Action::Open(id) => {
                self.sheet = None;
                self.show_machine(id);
            }
            Action::Start(id) => {
                let Some(machine) = self.library.machine(id) else { return };
                if let Some(window) = self.runs(id) {
                    (self.front, self.sheet) = (Some(window), None);
                    self.sync_keyboard();
                    return;
                }
                if let Some(problem) = machine.problem(&self.library.media) {
                    self.message("It cannot start like this", &problem);
                    return;
                }
                let size = self.size_for(machine);
                self.busy = Some(format!("Starting {}", machine.name));
                self.starting = Some(id);
                self.commands.push(Command::Start { id, size, restore: None });
            }
            Action::Create { x64, alpine } => {
                self.sheet = None;
                let machine = if alpine { Machine::alpine() } else { Machine::blank(&self.library.free_name(""), x64) };
                let id = self.library.add(machine);
                self.show_machine(id);
            }
            Action::Release => self.commands.push(Command::Release),
            Action::PickImage => {
                self.sheet = None;
                self.commands.push(Command::PickImage);
            }
            Action::ShowMedia => {
                self.sheet = None;
                self.screen = Screen::Media;
                self.list.by = 0.0;
            }
            Action::ShowSnapshots => {
                self.sheet = None;
                if let Some(id) = self.machine().map(|m| m.id) {
                    (self.screen, self.list.by) = (Screen::Snapshots(id), 0.0);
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
                let cores = self.cores;
                let dir = self.library.dir.clone();
                let image = match change {
                    Change::Media(Some(id)) => self.library.media.iter().find(|i| i.id == id).cloned(),
                    _ => None,
                };
                self.change(|m| match change {
                    Change::Boot(way, bios) => (m.boot, m.bios) = (way, bios),
                    Change::Profile(id) => m.select_guest(id, cores, !m.exists(&dir)),
                    Change::Media(media) => {
                        if let Some(image) = &image {
                            m.detect_guest(image, &dir, cores);
                        }
                        (m.media, m.disc) = (media, None);
                        // The kernel of the app only starts its own image, and a new image is there to be started.
                        if media.is_some() && m.boot == boot::KERNEL || m.boot == boot::DISK {
                            m.boot = boot::MEDIA;
                        }
                    }
                    Change::Controller(bus) => m.controller = Some(bus),
                    Change::Graphics(adapter) => m.graphics = adapter,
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
                let Some(id) = self.machine().map(|m| m.id) else { return };
                if self.runs(id).is_some() {
                    self.say("It is running. Shut it down first.");
                    return;
                }
                self.busy = Some(
                    match work {
                        Offline::Delete => "Deleting",
                        Offline::DeleteSnapshot(_) => "Deleting the snapshot",
                        Offline::Discard => "Discarding the saved state",
                        Offline::Export => "Copying the disk",
                        _ => "Working",
                    }
                    .into(),
                );
                self.commands.push(Command::Offline { id, work });
            }
            Action::Restore(snapshot) => {
                self.sheet = None;
                let Some(machine) = self.machine() else { return };
                let (id, size) = (machine.id, self.size_for(machine));
                let wait = format!("Returning {} to the snapshot", machine.name);
                if self.runs(id).is_some() {
                    self.say("It is running. Shut it down first.");
                    return;
                }
                (self.busy, self.starting) = (Some(wait), Some(id));
                self.commands.push(Command::Start { id, size, restore: Some(snapshot) });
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
            Action::DeleteDownload(file) => {
                self.sheet = None;
                match self.library.delete_download(&file) {
                    Ok(()) => self.say("Deleted."),
                    Err(e) => self.message("It is still there", &format!("{e:#}")),
                }
            }
            Action::Import(x64, target) => {
                self.sheet = None;
                if let Some((name, image)) = self.incoming.take() {
                    self.busy = Some(format!("Copying {name} into the app"));
                    self.commands.push(match image {
                        Image::Disc => Command::Import { name, x64, target },
                        Image::Appliance => Command::ImportAppliance,
                        Image::Disk => Command::ImportDisk { name, x64 },
                    });
                }
            }
            Action::Decline => {
                self.sheet = None;
                self.incoming = None;
                self.commands.push(Command::Decline);
            }
            Action::Live(live) => {
                self.sheet = None;
                self.live(live);
            }
            Action::ToggleKeyboard => self.typing = !self.typing,
            Action::ToggleKeys => {
                self.sheet = None;
                if let Some(window) = self.front.and_then(|at| self.windows.get_mut(at)) {
                    window.keys = !window.keys;
                }
            }
            Action::ToggleBars => {
                self.sheet = None;
                self.bars = !self.bars;
            }
            Action::ToggleMode => {
                if let Some(console) = self.console_mut() {
                    console.release();
                    console.graphics = !console.graphics;
                }
            }
            Action::TogglePad => {
                if let Some(console) = self.console_mut() {
                    if !console.guest.is_absolute() {
                        self.say("This guest only has a mouse, which is moved like on a pad.");
                    } else {
                        console.trackpad = !console.trackpad;
                        let pad = console.trackpad;
                        let text = if pad {
                            "Pad: slide to move the pointer, tap to click, tap twice and slide to drag."
                        } else {
                            "Touch: tap where to click, slide to drag, hold for the right button."
                        };
                        self.say(text);
                    }
                }
            }
            Action::NextZoom => {
                if let Some(console) = self.console_mut() {
                    console.next_zoom();
                }
            }
            Action::Modifier(which) => {
                if let Some(console) = self.console_mut() {
                    let held = [&mut console.ctrl, &mut console.alt, &mut console.shift, &mut console.win];
                    if let Some(held) = held.into_iter().nth(which as usize) {
                        *held = !*held;
                    }
                }
            }
            Action::Key(name) => {
                self.sheet = None;
                if let Some(console) = self.console_mut() {
                    let mut letters = name.chars();
                    match (letters.next(), letters.next()) {
                        (Some(letter), None) => console.write(letter),
                        _ => console.press_named(&name),
                    }
                }
            }
            Action::Space(act) => self.act_space(act),
            Action::Show(show) => self.act_show(show),
            Action::Agents(what) => self.act_oversee(what),
            Action::Inspect(what) => self.act_inspect(what),
        }
        self.sync_keyboard();
    }

    /// Does something to the machine whose window is on the screen.
    fn live(&mut self, live: Live) {
        let Some(id) = self.machine_in_front() else { return };
        self.busy = match live {
            Live::Pause | Live::Resume => None,
            Live::Restart => Some("Restarting".into()),
            Live::ShutDown => Some("Asking the guest to shut down".into()),
            Live::Suspend => Some("Saving where it is".into()),
            Live::PowerOff => Some("Powering off".into()),
            Live::Snapshot(_) => Some("Taking a snapshot".into()),
        };
        self.commands.push(Command::Live(id, live));
    }

    pub(crate) fn handles_back(&self) -> bool {
        self.busy.is_some() || self.front.is_some() || self.sheet.is_some() || self.screen != Screen::Library
    }

    /// One step back. False at the library root.
    pub(crate) fn back(&mut self) -> bool {
        self.dirty = true;
        if self.busy.is_some() {
            return true;
        }
        if self.sheet.is_some() {
            self.act(Action::Close);
        } else if let Some(at) = self.front {
            // What is open goes on, and is found in the library again.
            if self.windows[at].ended.is_some() { self.close_window(at) } else { self.act_space(Act::Home) }
        } else if self.screen == Screen::Inspect {
            self.leave_page();
        } else {
            self.screen = match self.screen {
                Screen::Library => return false,
                Screen::Snapshots(id) => Screen::Machine(id),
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
            || (self.front.is_some() && self.typing && self.sheet.is_none() && self.busy.is_none());
        if wanted != self.keyboard {
            self.keyboard = wanted;
            self.commands.push(Command::Keyboard(wanted));
        }
    }

    /// What a keyboard on the screen wrote. That can be more than one letter, or one that no key stands for.
    pub fn typed(&mut self, text: &str) {
        for letter in text.chars() {
            let (code, letter) = if letter == '\n' { (66, None) } else { (0, Some(letter)) };
            let press = Press { code, letter, ..Press::default() };
            self.key(Press { down: true, ..press });
            self.key(press);
        }
    }

    /// A key of Android. False for one the app has no use for, so that Android does what it usually does.
    pub fn key(&mut self, press: Press) -> bool {
        const BACK: u32 = 4;
        if press.code == BACK {
            // Leaving happens when the key comes up, and both halves belong to whoever takes it.
            return if press.down { self.handles_back() } else { self.back() };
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
                (_, Some('v' | 'V')) if press.ctrl => self.commands.push(Command::Paste),
                (_, Some(letter)) if !*digits || letter.is_ascii_digit() || letter == ':' => {
                    if value.chars().count() < 200 {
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
        // The release chord also switches tabs while the guest owns the keyboard.
        if press.ctrl
            && !self.windows.is_empty()
            && ((press.alt && matches!(press.code, 21 | 22)) || (self.front.is_none() && press.code == 61))
        {
            if press.down {
                let len = self.windows.len() + 1;
                let current = self.front.map_or(0, |i| i + 1);
                let backwards = press.code == 21 || (press.code == 61 && press.shift);
                let next = (current + if backwards { len - 1 } else { 1 }) % len;
                let action = next.checked_sub(1).map_or(Act::Home, Act::Front);
                self.act(Action::Space(action));
            }
            return true;
        }
        // A physical keyboard uses the desktop shortcuts outside the guest. Workspace commands stay global, as they
        // are on desktop, so a machine page does not have to be closed before creating, opening or reaching the menu.
        if self.front.is_none() && !press.alt && !press.shift {
            let letter = crate::keys::letter(press.code, false);
            let action = match (press.ctrl, press.code, self.screen, letter) {
                (true, _, _, Some('n')) => Some(Action::Pick(Pick::New)),
                (true, _, _, Some('o')) => Some(Action::Pick(Pick::Machines)),
                (true, _, _, Some('p')) => Some(Action::Pick(Pick::Menu)),
                (false, 140, _, _) => Some(Action::Pick(Pick::Machines)),
                (true, _, Screen::Machine(id), Some('b')) => Some(Action::Start(id)),
                (true, _, Screen::Machine(_), Some('w')) => Some(Action::Back),
                (true, _, Screen::Machine(_), Some('m')) => Some(Action::ShowSnapshots),
                (true, _, Screen::Machine(id), Some('i')) if self.runs(id).is_some() => {
                    Some(Action::Inspect(Inspect::Open(id)))
                }
                _ => None,
            };
            if let Some(action) = action {
                if press.down {
                    self.act(action);
                }
                return true;
            }
        }
        if let (Some(at), 66 | 160, true) = (self.front, press.code, press.down)
            && matches!(self.windows[at].ended, Some((_, true)))
        {
            self.close_window(at);
            return true;
        }
        let Some(console) = self.console_mut() else { return false };
        let used = console.key(press);
        let notice = console.notice.take();
        let (copy, paste) = (std::mem::take(&mut console.wants_copy), std::mem::take(&mut console.wants_paste));
        if let Some(notice) = notice {
            self.say(&notice);
        }
        if copy {
            self.act(Action::Space(Act::Copy));
        }
        if paste {
            self.commands.push(Command::Paste);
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
            } else if inside(&self.tabs) {
                Region::Tabs
            } else if self.front.is_none() && inside(&self.list) {
                Region::List
            } else {
                Region::None
            };
            let guest = action.is_none() && region == Region::None && self.front.is_some() && self.busy.is_none();
            let start = (finger.x, finger.y);
            let (moved, repeats) = (false, false);
            self.touch = Some(Touch { start, last: start, action, region, moved, guest, since: now, repeats });
        }
        let Some(touch) = &mut self.touch else { return };
        if touch.guest {
            let over = fingers.is_empty() || phase == Phase::Cancel;
            if over {
                self.touch = None;
            }
            if let Some(console) = self.console_mut() {
                console.touch(phase, fingers, now, dp);
                let typing = std::mem::take(&mut console.wants_keyboard);
                let (letters, fits) = (console.letters, console.guest.fits());
                self.typing |= typing;
                // What suits one terminal suits the next.
                if over && fits && letters != self.library.settings.letters {
                    self.library.settings.letters = letters;
                    self.library.save();
                }
            }
            self.sync_keyboard();
            return;
        }
        match (phase, fingers) {
            (Phase::Cancel, _) => self.touch = None,
            (_, []) => {
                let touch = self.touch.take().unwrap();
                if let (false, false, Some(action)) = (touch.moved, touch.repeats, touch.action) {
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
                        Region::Tabs => self.tabs.drag(by.0),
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
        self.tend(now);
        self.oversee(now);
        self.follow(now);
        self.repeat(now);
        let front = self.front;
        self.windows.iter_mut().enumerate().for_each(|(i, window)| window.console.watch(front == Some(i)));
        let dp = self.window.2;
        if let Some(console) = self.console_mut() {
            let news = console.tick(now, dp) || console.has_news();
            let notice = console.notice.take();
            self.dirty |= news;
            if let Some(notice) = notice {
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
        let area = self.paint_work(&mut p, area);
        // An agent may have deleted the machine whose page is on the screen.
        if let Screen::Machine(id) | Screen::Snapshots(id) = self.screen
            && self.library.machine(id).is_none()
        {
            (self.screen, self.sheet) = (Screen::Library, None);
        }
        if self.front.is_some() {
            self.paint_console(&mut p, area);
        } else {
            // What was there to be moved in a window is not here.
            (self.tabs, self.keys) = Default::default();
            match self.screen {
                Screen::Library => self.paint_library(&mut p, area),
                Screen::Machine(id) => self.paint_machine(&mut p, area, id),
                Screen::Snapshots(id) => self.paint_snapshots(&mut p, area, id),
                Screen::Media => self.paint_media(&mut p, area),
                Screen::Space => self.paint_space(&mut p, area),
                Screen::Rights => self.paint_rights(&mut p, area),
                Screen::Agents => self.paint_agents(&mut p, area),
                Screen::Activity => self.paint_activity(&mut p, area),
                Screen::Inspect => self.paint_inspector(&mut p, area),
            }
        }
        if !self.library.failure.is_empty() {
            self.toast = Some((std::mem::take(&mut self.library.failure), now));
        }
        if self.sheet.is_some() {
            self.paint_sheet(&mut p, area);
        }
        if let Some((text, _)) = &self.toast {
            let size = p.u(13.0);
            let wide = (area.w - p.u(32.0)).min(p.u(520.0));
            let edge = p.u(14.0);
            let lines = p.c.fonts.wrap(text, size, wide - 2 * edge);
            let high = lines.len() as i32 * (size * 3 / 2) + 2 * edge;
            let pill = Rect::new(area.x + (area.w - wide) / 2, area.bottom() - high - p.u(76.0), wide, high);
            p.c.round(pill, p.u(12.0), RAISED);
            p.c.paragraph(text, pill.inset(edge), size, TEXT);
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
        let buttons =
            vec![("New", Look::Primary, Action::Pick(Pick::New)), ("Menu", Look::Plain, Action::Pick(Pick::Menu))];
        let place = p.header(area, "EmuPilot", false, buttons);
        let pad = p.u(16.0);
        let mut list = self.list;
        Self::scrolled(p, &mut list, place, |p, at| {
            let library = &self.library;
            let wide = at.w >= p.u(760.0);
            let side = if wide { (at.w / 3).min(p.u(340.0)) } else { 0 };
            let width = (at.w - side).min(p.u(emupilot_workspace_ui::WIDTH) + 2 * pad);
            let main = Rect::new(at.x + (at.w - side - width) / 2, at.y, width, at.h);
            let mut y = main.y;
            if let Some(new) = &self.release {
                let r = Rect::new(main.x + pad, y, main.w - 2 * pad, p.u(44.));
                p.button(r, &format!("Download EmuPilot {}", new.version), Look::Primary, Action::Release);
                y = r.bottom() + p.u(6.);
            }
            y = p.workspace(Rect::new(main.x, y, main.w, main.h), self.library.settings.agents);
            y = self.paint_spaces(p, main, y + p.u(6.0));
            let left_bottom = y;
            let at = if wide {
                y = at.y;
                let side = Rect::new(at.right() - side, y, side, at.h);
                p.c.fill(Rect::new(side.x, place.y, 1, place.h), LINE);
                side
            } else {
                main
            };
            let title = Rect::new(at.x + pad, y, at.w - 2 * pad, p.u(34.0));
            p.c.text("MACHINES", title, p.u(13.5), DIM, Align::Left);
            y = title.bottom();
            let (card, gap) = (p.u(96.0), p.u(10.0));
            for m in &library.machines {
                let r = Rect::new(at.x + pad, y, at.w - 2 * pad, card);
                if r.both(place).h > 0 {
                    let (runs, frozen) = (self.runs(m.id).is_some(), m.frozen(&library.dir));
                    let state = match (runs, frozen, m.exists(&library.dir), m.problem(&library.media)) {
                        (true, ..) => ("Powered on", MINT),
                        (_, true, ..) => ("Suspended: continues where it was", AMBER),
                        (.., Some(_)) => ("Needs a look before it can start", AMBER),
                        (_, _, true, _) => ("Powered off", DIM),
                        _ => ("New", MINT),
                    };
                    let label = if runs { "Show" } else { start_label(frozen) };
                    let start = (label, Look::Primary, Action::Start(m.id));
                    p.card(r, &m.name, &m.summary(), state, Action::Open(m.id), start);
                }
                y += card + gap;
            }
            y = self.paint_making(p, at, y, true);
            let hint = if library.machines.is_empty() {
                "A machine is a whole computer of its own, for systems that a space cannot hold. New makes one."
            } else {
                "Use New → Choose ISO to install another system. You can also open a disk or ISO from Files."
            };
            let r = Rect::new(at.x + pad, y + p.u(6.0), at.w - 2 * pad, p.u(60.0));
            y += p.c.paragraph(hint, r, p.u(12.5), DIM) + p.u(20.0);
            y.max(left_bottom) - at.y
        });
        self.list = list;
    }

    fn paint_machine(&mut self, p: &mut Painter, area: Rect, id: Uuid) {
        let Some(m) = self.library.machine(id).cloned() else { return };
        let frozen = m.frozen(&self.library.dir);
        let start = if self.runs(m.id).is_some() { "Show" } else { start_label(frozen) };
        let buttons = vec![(start, Look::Primary, Action::Start(id)), ("More", Look::Plain, Action::Pick(Pick::More))];
        let place = p.header(area, &m.name, true, buttons);
        let pad = p.u(16.0);
        let exists = m.exists(&self.library.dir);
        let problem = m.problem(&self.library.media);
        let media = match (m.media, &m.disc) {
            (Some(id), _) => {
                self.library.media.iter().find(|i| i.id == id).map_or("Deleted".to_owned(), |i| i.name.clone())
            }
            (None, Some(disc)) => disc_name(disc),
            (None, None) if m.x64 || m.boot == boot::DISK => "None".to_owned(),
            (None, None) => "Alpine Linux (built in)".to_owned(),
        };
        let snapshots = self.library.snapshots(&m).len();
        let matched = model::matched(self.window.0, self.window.1, self.window.2);
        let runs = self.runs(id).is_some();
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
            if runs {
                p.row(next(line), "Inspector", "Look inside while it runs", Some(Action::Inspect(Inspect::Open(id))));
            }
            p.row(next(line), "Name", &m.name, Some(Action::Ask(Then::Rename)));
            let kind = if m.x64 { "x86_64 PC, emulated" } else { "ARM64, like this device" };
            let kind = m.guest().map_or(kind, |guest| guest.name);
            let choose = Some(Action::Pick(Pick::GuestType));
            p.row(next(line), "Type", kind, choose);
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
                // What it is good for is said where one chooses.
                let adapter = m.adapter.label().split(" (").next().unwrap_or_default();
                p.row(next(line), "Network adapter", adapter, Some(Action::Pick(Pick::Adapter)));
                for (i, forward) in m.forwards.iter().enumerate() {
                    let remove = Action::Confirm {
                        title: format!("Stop forwarding port {}?", forward.host),
                        text: String::new(),
                        yes: "Remove".into(),
                        action: Box::new(Action::Set(Change::Unforward(i))),
                    };
                    let kind = if forward.udp { " (UDP)" } else { "" };
                    let text = format!("{} here to {} in the guest{kind}", forward.host, forward.guest);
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
            p.row(next(line), "Disk controller", m.disk_bus().label(), Some(Action::Pick(Pick::Controller)));
            p.row(next(line), "Display adapter", m.graphics.label(), Some(Action::Pick(Pick::Graphics)));
            y + p.u(16.0) - at.y
        });
    }

    fn paint_snapshots(&mut self, p: &mut Painter, area: Rect, id: Uuid) {
        let Some(m) = self.library.machine(id) else { return };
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
        let rest = p.header(area, "Installation media", true, vec![("Choose ISO…", Look::Primary, Action::PickImage)]);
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
            for image in library.downloads() {
                let delete = Action::Confirm {
                    title: "Delete this download?".into(),
                    text: "Machines that were made with it keep working. It is downloaded again when it is needed."
                        .into(),
                    yes: "Delete".into(),
                    action: Box::new(Action::DeleteDownload(image.file)),
                };
                let size = image.size as f64 / (1u64 << 30) as f64;
                entry(p, &image.name, &format!("Downloaded  ·  {size:.1} GB"), Some(delete));
            }
            let text =
                "Choose an ISO here or share one from Files. EmuPilot keeps a copy and leaves the original unchanged.";
            let r = Rect::new(at.x + pad, y + p.u(16.0), at.w - 2 * pad, at.h);
            y += p.c.paragraph(text, r, p.u(13.0), DIM) + p.u(32.0);
            y - at.y
        });
    }

    fn paint_console(&mut self, p: &mut Painter, area: Rect) {
        let Some(at) = self.front else { return };
        let (mut top, mut bottom) = (area.y, area.bottom());
        if self.bars {
            let strip = Rect::new(area.x, top, area.w, p.u(40.0));
            if self.windows[at].console.choosing {
                self.paint_choosing(p, strip)
            } else {
                self.paint_tabs(p, strip)
            }
            top = strip.bottom();
        } else {
            self.tabs = Scroller::default();
        }
        let window = &mut self.windows[at];
        let (console, keys) = (&mut window.console, window.keys);
        if self.bars && matches!(window.of, Of::Machine(_)) {
            let pad = console.is_pad();
            let buttons: [(&str, Look, Action); 7] = [
                ("Power", Look::Flat, Action::Pick(Pick::Power)),
                ("Type", if self.typing { Look::On } else { Look::Flat }, Action::ToggleKeyboard),
                ("Keys", if keys { Look::On } else { Look::Flat }, Action::ToggleKeys),
                (if console.graphics { "Term" } else { "Screen" }, Look::Flat, Action::ToggleMode),
                (if pad { "Pad" } else { "Touch" }, Look::Flat, Action::TogglePad),
                (&console.zoom_label(), Look::Flat, Action::NextZoom),
                ("Hide", Look::Flat, Action::ToggleBars),
            ];
            let slots = buttons
                .into_iter()
                .map(|(label, look, action)| {
                    // What only the display has stays in its place, so that the others do not jump around.
                    if console.graphics || !matches!(action, Action::TogglePad | Action::NextZoom) {
                        Some((label, look, action))
                    } else {
                        None
                    }
                })
                .collect();
            let bar = p.toolbar(Rect::new(area.x, top, area.w, 0), slots);
            top = bar.bottom();
        } else if self.bars && window.of.display().is_some() {
            let bar = Self::paint_display_bar(p, console, Rect::new(area.x, top, area.w, 0), self.typing, keys);
            top = bar.bottom();
        }
        let held = [console.ctrl, console.alt, console.shift, console.win];
        // Two rows below a terminal, or one that moves where there is no room for two.
        let rows = !console.graphics && area.h > p.u(300.0);
        if keys && (rows || !console.graphics || self.bars) {
            let strip = p.u(if rows { 76.0 } else { 46.0 });
            bottom -= strip;
            let strip = Rect::new(area.x, bottom, area.w, strip);
            p.c.fill(strip, PANEL);
            if rows {
                self.keys = Scroller::default();
                Self::paint_keys(p, strip, self.functions, held);
            } else {
                Self::scrolled_keys(p, &mut self.keys, strip, console.graphics, held);
            }
        } else {
            self.keys = Scroller::default();
        }
        let guest = Rect::new(area.x, top, area.w, (bottom - top).max(1));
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
        let look = |action: &Action| match action {
            Action::Modifier(i) if held[*i as usize] => Look::On,
            _ => Look::Plain,
        };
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
            p.button(r, &label, look(&action), action);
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
            Sheet::Question(question, _) => Self::paint_question(p, &mut self.options, area, question),
            Sheet::Choice { title, options } => {
                let head = p.u(54.0);
                let (line, more, small) = (p.u(62.0), p.u(17.0), p.u(12.0));
                // What is said about a choice gets a second line where it needs one.
                let details: Vec<Vec<String>> = options
                    .iter()
                    .map(|(_, detail, _)| {
                        let mut lines = p.c.fonts.wrap(detail, small, inner);
                        if lines.len() > 2 {
                            let rest = lines.split_off(1).join(" ");
                            lines.push(rest);
                        }
                        lines
                    })
                    .collect();
                let extra: i32 = details.iter().map(|lines| (lines.len() as i32 - 1) * more).sum();
                let whole = options.len() as i32 * line + extra + p.u(10.0);
                let high = (head + whole).min(area.h - p.u(24.0));
                let panel = Rect::new(x, area.bottom() - high, wide, high);
                p.c.round(Rect::new(panel.x, panel.y, panel.w, panel.h + p.u(20.0)), p.u(18.0), PANEL);
                p.hits.push((panel, Action::Nothing));
                p.c.text(title, Rect::new(panel.x + pad, panel.y, inner, head), title_size, TEXT, Align::Left);
                let place = Rect::new(panel.x, panel.y + head, panel.w, panel.h - head);
                Self::scrolled(p, &mut self.options, place, |p, at| {
                    let mut top = at.y;
                    for ((label, detail, action), lines) in options.iter().zip(&details) {
                        let r = Rect::new(at.x, top, at.w, line + (lines.len() as i32 - 1) * more);
                        top = r.bottom();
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
                            p.c.round(Rect::new(r.right() - pad - dot, r.y + p.u(20.0) - dot / 2, dot, dot), dot, MINT);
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
                            for (n, text) in lines.iter().enumerate() {
                                let below = r.y + p.u(32.0) + n as i32 * more;
                                let place = Rect::new(r.x + pad, below, inner, p.u(20.0));
                                p.c.text(text, place, small, DIM, Align::Left);
                            }
                        }
                        p.hit(r, action.clone());
                    }
                    whole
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
            Sheet::Text { title, hint, value, error, then, .. } => {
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
                let paste = Rect::new(field.right() - p.u(74.0), field.y, p.u(74.0), field.h).inset(p.u(6.0));
                p.button(paste, "Paste", Look::Plain, Action::Space(Act::Paste));
                let mut typed = field.inset(p.u(12.0));
                typed.w -= p.u(66.0);
                // The end of a long text is what one types at, so that is what stays in view.
                let size = p.u(16.0);
                let mut shown: String = match then {
                    // The last letter stays, so that one sees what a key did.
                    Then::ReadyPassword(..) => {
                        let last = value.chars().last().map(String::from).unwrap_or_default();
                        "•".repeat(value.chars().count().saturating_sub(1)) + &last
                    }
                    _ => value.clone(),
                };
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

/// What a disc that is not in the library is called.
fn disc_name(disc: &std::path::Path) -> String {
    disc.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Where somebody finds a file that is in the folder which all spaces have in common.
fn left_in_shared(file: &std::path::Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    format!("{name}\n\nFile managers show it below EmuPilot, in Shared. In a space it is /shared/{name}.")
}

fn start_label(frozen: bool) -> &'static str {
    if frozen { "Resume" } else { "Power on" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        canvas::Fonts,
        console::tests::Fake,
        watch::{Answer, Care, Who, Wish},
    };
    use std::path::PathBuf;

    pub const MS: fn(u64) -> Duration = Duration::from_millis;

    /// A phone held upright, with a library in a folder of its own.
    pub struct Phone {
        pub app: App,
        dir: PathBuf,
        pub fonts: Fonts,
        pub size: (i32, i32),
        dp: f32,
        pub keyboard: i32,
        pub time: u64,
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Phone {
        pub fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("emupilot-android-app-{}", Uuid::new_v4()));
            let app = App::new(Library::open(&dir).unwrap());
            let mut phone =
                Self { app, dir, fonts: Fonts::default(), size: (1080, 2340), dp: 2.75, keyboard: 0, time: 0 };
            phone.draw();
            phone
        }

        pub fn draw(&mut self) -> Vec<u32> {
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
        pub fn tap(&mut self, action: Action) {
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

        pub fn write(&mut self, text: &str) {
            for letter in text.chars() {
                let press = Press { down: true, code: 0, letter: Some(letter), ..Default::default() };
                assert!(self.app.key(press));
            }
            self.draw();
        }

        pub fn key(&mut self, code: u32) -> bool {
            let down = self.app.key(Press { down: true, code, ..Default::default() });
            self.app.key(Press { down: false, code, ..Default::default() });
            self.draw();
            down
        }

        fn machine(&self) -> &Machine {
            self.app.machine().expect("a machine is on the screen")
        }

        /// Tells the app that this machine runs, as if somebody had started it.
        pub fn runs(&mut self, id: Uuid) -> Arc<Fake> {
            let guest = Fake::new(true);
            self.app.machines_run(vec![(id, guest.clone())]);
            self.app.report(Report::Done(String::new()));
            self.draw();
            guest
        }
    }

    #[test]
    fn workspace_shortcuts_reach_the_picker_and_library() {
        let mut phone = Phone::new();
        phone.tap(Action::PickImage);
        assert_eq!(phone.app.take_commands(), [Command::PickImage]);
        phone.app.incoming("sample.ova", Image::Appliance);
        phone.draw();
        phone.tap(Action::Accept);
        assert_eq!(phone.app.take_commands(), [Command::ImportAppliance]);
        phone.app.report(Report::Done(String::new()));
        phone.draw();
        phone.tap(Action::Pick(Pick::Machines));
        phone.tap(Action::Open(model::ALPINE));
        assert_eq!(phone.app.machine().unwrap().id, model::ALPINE);
        assert!(phone.app.sheet.is_none());
        assert!(phone.app.key(Press { down: true, ctrl: true, code: 41, ..Default::default() }));
        assert!(matches!(phone.app.screen, Screen::Snapshots(_)));
    }

    #[test]
    fn desktop_workspace_shortcuts_stay_global_at_phone_and_tablet_widths() {
        for size in [(480, 1200), (2560, 1600)] {
            let mut phone = Phone::new();
            phone.size = size;
            phone.draw();
            phone.tap(Action::Pick(Pick::Machines));
            phone.tap(Action::Open(model::ALPINE));

            assert!(phone.app.key(Press { down: true, ctrl: true, code: 42, ..Default::default() }));
            assert!(matches!(&phone.app.sheet, Some(Sheet::Choice { title, .. }) if title == "New"));
            assert!(phone.key(4));

            assert!(phone.app.key(Press { down: true, ctrl: true, code: 43, ..Default::default() }));
            assert!(matches!(&phone.app.sheet, Some(Sheet::Choice { title, .. }) if title == "Open a machine"));
            assert!(phone.key(4));

            assert!(phone.app.key(Press { down: true, ctrl: true, code: 44, ..Default::default() }));
            assert!(matches!(&phone.app.sheet, Some(Sheet::Choice { title, .. }) if title == "EmuPilot"));
            assert!(phone.key(4));

            assert!(phone.app.key(Press { down: true, code: 140, ..Default::default() }));
            assert!(matches!(&phone.app.sheet, Some(Sheet::Choice { title, .. }) if title == "Open a machine"));
        }
    }

    #[test]
    fn tablet_keeps_machines_beside_the_workspace() {
        let mut phone = Phone::new();
        phone.size = (2560, 1600);
        phone.draw();
        let open = phone.place_of(&Action::Pick(Pick::Machines));
        let machine = phone.place_of(&Action::Open(model::ALPINE));
        assert!(machine.x >= open.right() && machine.y < open.bottom());
        assert!(phone.app.key(Press { down: true, ctrl: true, code: 43, ..Default::default() }));
        phone.draw();
        phone.tap(Action::Open(model::ALPINE));
        assert!(phone.app.sheet.is_none());
    }

    #[test]
    fn narrow_windows_keep_header_and_guest_controls_touchable() {
        fn assert_separate(phone: &Phone, actions: &[Action]) {
            let targets: Vec<_> = actions.iter().map(|action| phone.place_of(action)).collect();
            for target in &targets {
                assert!(target.x >= 0 && target.right() <= phone.size.0, "target leaves the window: {target:?}");
                assert!(target.w >= (40.0 * phone.dp) as i32, "target is too narrow to touch: {target:?}");
                assert!(target.h >= (40.0 * phone.dp) as i32, "target is too short to touch: {target:?}");
            }
            for (i, target) in targets.iter().enumerate() {
                for other in &targets[i + 1..] {
                    let shared = target.both(*other);
                    assert!(shared.w == 0 || shared.h == 0, "touch targets overlap: {target:?} and {other:?}");
                }
            }
        }

        let mut phone = Phone::new();
        phone.size = (480, 1200);
        phone.draw();
        phone.tap(Action::Pick(Pick::Machines));
        phone.tap(Action::Open(model::ALPINE));
        assert_separate(&phone, &[Action::Back, Action::Pick(Pick::More), Action::Start(model::ALPINE)]);

        phone.app.library.machines[0].boot = boot::DISK;
        phone.app.starting = Some(model::ALPINE);
        phone.runs(model::ALPINE);
        assert_separate(
            &phone,
            &[
                Action::Pick(Pick::Power),
                Action::ToggleKeyboard,
                Action::ToggleKeys,
                Action::ToggleMode,
                Action::TogglePad,
                Action::NextZoom,
                Action::ToggleBars,
            ],
        );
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
        assert_eq!(phone.machine().forwards, [Forward { host: 2222, guest: 22, udp: false }]);
        phone.tap(Action::Pick(Pick::Screen));
        phone.tap(Action::Set(Change::Screen(1280, 720)));
        assert_eq!((phone.machine().width, phone.machine().height), (1280, 720));
        phone.tap(Action::Pick(Pick::Boot));
        phone.tap(Action::Set(Change::Boot(boot::MEDIA, true)));
        assert_eq!(phone.machine().boot_label(), "BIOS, installation media first");
        phone.tap(Action::Pick(Pick::Adapter));
        phone.tap(Action::Set(Change::Adapter(NicModel::Vmxnet3)));
        assert_eq!(phone.machine().adapter, NicModel::Vmxnet3);

        // Everything is kept for the next time the app opens.
        let kept = Library::open(&phone.dir).unwrap();
        assert_eq!(&kept.machines[1], phone.machine());

        // It has no media, and says so instead of starting.
        let id = phone.machine().id;
        phone.tap(Action::Start(id));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { text, .. }) if text.contains("x86_64 ISO")));
        phone.tap(Action::Close);

        phone.app.take_commands();
        phone.tap(Action::Pick(Pick::More));
        let delete = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Delete"));
        assert!(!phone.app.hits.iter().any(|(_, a)| *a == Action::Do(Offline::Export)), "it has no disk yet");
        phone.tap(delete.unwrap().1.clone());
        phone.tap(Action::Accept);
        assert_eq!(phone.app.take_commands(), [Command::Offline { id, work: Offline::Delete }]);
        phone.app.report(Report::Deleted(id));
        assert_eq!(phone.app.library.machines.len(), 1);
        assert_eq!(phone.app.screen, Screen::Library);
    }

    #[test]
    fn a_ready_made_system_gets_a_user() {
        let mut phone = Phone::new();
        phone.tap(Action::Pick(Pick::New));
        phone.tap(Action::Pick(Pick::Ready));
        phone.tap(Action::Ask(Then::ReadyUser("debian-arm64")));
        (0..2).for_each(|_| assert!(phone.key(67)));
        phone.write("root");
        phone.tap(Action::Accept);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Text { error, .. }) if error.contains("other than root")));
        phone.write("y");
        phone.tap(Action::Accept);
        phone.tap(Action::Accept);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Text { error, .. }) if error.contains("need a password")));
        phone.write("secret");
        phone.app.take_commands();
        phone.tap(Action::Accept);
        let asked = phone.app.take_commands();
        let Command::Prepare { name, guest, user, password } = &asked[0] else { panic!("{asked:?}") };
        assert_eq!((&name[..], *guest, &user[..], &password[..]), ("Debian 13", "debian-arm64", "rooty", "secret"));

        // It is made while one does something else, one at a time, and can be stopped.
        phone.app.report(Report::Making("Downloading, 34 of 430 MB".into(), 79));
        phone.draw();
        assert!(!phone.app.is_busy() && phone.app.is_making());
        phone.app.act(of(Act::Make("alpine".into(), "alpine".into())));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { title, .. }) if title == "One at a time"));
        phone.app.act(Action::Close);
        phone.app.act(Action::Pick(Pick::Ready));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { .. })));
        phone.app.act(Action::Close);
        phone.app.take_commands();
        phone.draw();
        phone.tap(of(Act::StopMaking));
        assert_eq!(phone.app.take_commands(), [Command::StopMaking]);
        let made = Machine::blank("Debian 13", false);
        phone.app.library.machines.push(made.clone());
        phone.app.report(Report::Prepared(made.id));
        phone.draw();
        assert!(!phone.app.is_making());
        assert_eq!(phone.machine(), &made, "it is what one sees next");
    }

    #[test]
    fn what_agents_do_with_machines_is_seen() {
        let mut phone = Phone::new();
        let made = Machine {
            disc: Some("/shared/other.iso".into()),
            boot: boot::MEDIA,
            ..Machine::blank("By an agent", false)
        };
        phone.app.library.machines.push(made.clone());
        phone.draw();
        phone.tap(Action::Open(model::ALPINE));
        // One that an agent starts has a window, but it does not take the place of what is on the screen.
        let first = phone.runs(made.id);
        assert!(phone.app.console().is_none() && phone.app.windows.len() == 1);
        assert!(phone.app.toast.as_ref().is_some_and(|(text, _)| text.contains("By an agent")));
        phone.key(4);
        phone.tap(Action::Start(made.id));
        let shows = |phone: &Phone, guest: &Arc<Fake>| {
            std::ptr::addr_eq(Arc::as_ptr(&phone.app.console().unwrap().guest), Arc::as_ptr(guest))
        };
        assert!(shows(&phone, &first));
        // After it was started anew, the same window shows the new one, whatever it is called by then.
        phone.app.library.machines[1].name = "Another name".into();
        let second = phone.runs(made.id);
        assert!(shows(&phone, &second) && phone.app.windows.len() == 1);
        assert_eq!(phone.app.console().unwrap().name, "Another name");
        phone.app.machines_run(Vec::new());
        assert!(phone.app.windows.is_empty() && phone.app.console().is_none());
        // What is in its drive can be exchanged like anything else.
        phone.draw();
        phone.tap(Action::Open(made.id));
        phone.tap(Action::Pick(Pick::Media));
        phone.tap(Action::Set(Change::Media(None)));
        assert_eq!(phone.machine().disc, None);
        // One that is deleted elsewhere leaves nothing of its page.
        phone.app.library.machines.retain(|m| m.id != made.id);
        phone.draw();
        assert_eq!(phone.app.screen, Screen::Library);
        assert!(phone.app.hits.iter().any(|(_, action)| *action == Action::Open(model::ALPINE)));
    }

    #[test]
    fn a_machine_with_a_disk_is_copied_and_deleted_by_the_engine() {
        let mut phone = Phone::new();
        std::fs::write(phone.dir.join("alpine.qcow2"), b"disk").unwrap();
        phone.tap(Action::Open(model::ALPINE));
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
        let grow = Command::Offline { id: machine.id, work: Offline::Grow(10) };
        assert!(phone.app.take_commands().contains(&grow));
        assert!(phone.app.is_busy());
        phone.app.report(Report::Done("The disk is larger now.".into()));
        phone.draw();
        assert!(!phone.app.is_busy());

        phone.tap(Action::Pick(Pick::More));
        phone.tap(Action::Ask(Then::Duplicate));
        phone.tap(Action::Accept);
        let asked = phone.app.take_commands();
        let work = Offline::Duplicate("Copy of Alpine Linux".into());
        assert!(asked.contains(&Command::Offline { id: machine.id, work }));
        let copy = Machine { id: Uuid::new_v4(), name: "Copy of Alpine Linux".into(), ..machine.clone() };
        phone.app.library.machines.push(copy.clone());
        phone.app.report(Report::Duplicated(copy.id));
        phone.draw();
        assert_eq!(phone.machine(), &copy, "the copy is what one sees next");

        phone.tap(Action::ShowSnapshots);
        phone.tap(Action::Ask(Then::Snapshot));
        phone.tap(Action::Accept);
        assert!(
            phone
                .app
                .take_commands()
                .contains(&Command::Offline { id: copy.id, work: Offline::Snapshot("Snapshot 1".into()) })
        );
        phone.app.report(Report::Failed("The disk is full.".into()));
        phone.draw();
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { text, .. }) if text == "The disk is full."));
    }

    #[test]
    fn a_long_list_moves_below_a_finger_without_pressing_anything() {
        let mut phone = Phone::new();
        phone.tap(Action::Open(model::ALPINE));
        phone.size = (2340, 1080);
        phone.draw();
        assert!(phone.app.list.most > 0.0, "sideways, the settings are longer than the screen");
        let before = phone.app.library.machines[0].clone();
        phone.drag((1200, 700), (1200, 300));
        assert!(phone.app.list.by > 300.0, "{}", phone.app.list.by);
        assert_eq!(phone.app.library.machines[0], before);
        assert_eq!(phone.app.screen, Screen::Machine(model::ALPINE));
        phone.drag((1200, 300), (1200, 2000));
        assert_eq!(phone.app.list.by, 0.0);
    }

    #[test]
    fn iso_picker_works_for_new_existing_and_library_media() {
        let mut phone = Phone::new();
        phone.tap(Action::Pick(Pick::New));
        phone.tap(Action::PickImage);
        assert_eq!(phone.app.take_commands(), [Command::PickImage]);
        assert!(phone.app.sheet.is_none());
        phone.tap(Action::Pick(Pick::New));
        phone.tap(Action::Create { x64: true, alpine: false });
        let id = phone.machine().id;
        let count = phone.app.library.machines.len();
        phone.tap(Action::Pick(Pick::Media));
        phone.tap(Action::PickImage);
        assert_eq!(phone.app.take_commands(), [Command::PickImage]);
        phone.app.incoming("setup.iso", Image::Disc);
        phone.draw();
        phone.tap(Action::Import(true, DiscTarget::Machine(id)));
        assert_eq!(
            phone.app.take_commands(),
            [Command::Import { name: "setup.iso".into(), x64: true, target: DiscTarget::Machine(id) }]
        );
        let image = Iso { id: Uuid::new_v4(), name: "setup.iso".into(), x64: true };
        phone.app.report(Report::Imported(image.clone(), DiscTarget::Machine(id)));
        assert_eq!((phone.machine().media, phone.machine().boot), (Some(image.id), boot::MEDIA));
        assert_eq!(phone.app.library.machines.len(), count);
        phone.app.act(Action::ShowMedia);
        phone.draw();
        phone.tap(Action::PickImage);
        assert_eq!(phone.app.take_commands(), [Command::PickImage]);
        phone.app.incoming("other.iso", Image::Disc);
        phone.draw();
        phone.tap(Action::Import(false, DiscTarget::Library));
        assert_eq!(
            phone.app.take_commands(),
            [Command::Import { name: "other.iso".into(), x64: false, target: DiscTarget::Library }]
        );
        phone.app.report(Report::Imported(
            Iso { id: Uuid::new_v4(), name: "other.iso".into(), x64: false },
            DiscTarget::Library,
        ));
        assert_eq!(phone.app.library.media.len(), 2);
        assert_eq!(phone.app.library.machines.len(), count);
    }

    #[test]
    fn system_back_closes_one_layer_and_leaves_the_library_to_android() {
        let mut phone = Phone::new();
        assert!(!phone.app.handles_back());
        phone.tap(Action::Open(model::ALPINE));
        phone.tap(Action::Pick(Pick::Boot));
        assert!(phone.app.handles_back() && phone.app.back());
        assert!(phone.app.sheet.is_none());
        assert_eq!(phone.machine().id, model::ALPINE);
        assert!(phone.app.handles_back() && phone.app.back());
        assert_eq!(phone.app.screen, Screen::Library);
        assert!(!phone.app.handles_back() && !phone.app.back());
    }

    #[test]
    fn unknown_media_can_use_generic_profiles_and_custom_hardware_on_both_architectures() {
        for (x64, id) in [(true, "other-x64"), (false, "other-arm64")] {
            let mut phone = Phone::new();
            let image = Iso { id: Uuid::new_v4(), name: "custom.iso".into(), x64 };
            phone.app.report(Report::Imported(image.clone(), DiscTarget::New));
            phone.draw();
            assert!(phone.machine().profile.is_none());
            phone.tap(Action::Pick(Pick::GuestType));
            for _ in 0..5 {
                if phone.app.options.by >= phone.app.options.most {
                    break;
                }
                phone.drag((500, 2000), (500, 350));
            }
            phone.tap(Action::Set(Change::Profile(id)));
            assert_eq!(phone.machine().media, Some(image.id));
            phone.drag((500, 2000), (500, 350));
            phone.tap(Action::Pick(Pick::Controller));
            phone.tap(Action::Set(Change::Controller(DiskBus::Scsi)));
            phone.tap(Action::Pick(Pick::Graphics));
            phone.tap(Action::Set(Change::Graphics(Adapter::Virtio)));
            let kept = Library::open(&phone.dir).unwrap();
            let config = kept.machine(phone.machine().id).unwrap().config(&phone.dir);
            assert_eq!(config.guest, id);
            assert_eq!(config.disks[0].bus, DiskBus::Scsi);
            assert_eq!(config.display.adapter, Adapter::Virtio);
        }
    }

    #[test]
    fn xp_media_selects_legacy_hardware_and_an_existing_pc_can_switch() {
        let mut phone = Phone::new();
        let image = Iso { id: Uuid::new_v4(), name: "en_windows_xp_professional_sp3_x86.iso".into(), x64: true };
        phone.app.report(Report::Imported(image, DiscTarget::New));
        phone.draw();
        assert!(phone.machine().profile.as_deref() == Some("windows-xp") && phone.machine().bios);
        phone.tap(Action::Pick(Pick::GuestType));
        phone.tap(Action::Set(Change::Profile("windows11-x64")));
        assert!(phone.machine().profile.as_deref() == Some("windows11-x64"));
        phone.tap(Action::Pick(Pick::GuestType));
        phone.tap(Action::Set(Change::Profile("windows-xp")));
        let kept = Library::open(&phone.dir).unwrap();
        assert!(kept.machine(phone.machine().id).unwrap().profile.as_deref() == Some("windows-xp"));
        phone.tap(Action::Pick(Pick::Boot));
        phone.tap(Action::Set(Change::Boot(boot::DISK, true)));
        assert!(
            phone.machine().profile.as_deref() == Some("windows-xp") && phone.machine().image(&phone.dir).is_none()
        );
    }

    #[test]
    fn a_shared_image_becomes_a_machine() {
        let mut phone = Phone::new();
        phone.app.incoming("debian-13-amd64-netinst.iso", Image::Disc);
        phone.draw();
        phone.tap(Action::Import(true, DiscTarget::New));
        assert_eq!(
            phone.app.take_commands(),
            [Command::Import { name: "debian-13-amd64-netinst.iso".into(), x64: true, target: DiscTarget::New }]
        );
        let image = Iso { id: Uuid::new_v4(), name: "debian-13-amd64-netinst.iso".into(), x64: true };
        std::fs::write(phone.dir.join(image.file()), b"image").unwrap();
        phone.app.report(Report::Imported(image.clone(), DiscTarget::New));
        phone.draw();
        let machine = phone.machine().clone();
        assert_eq!(
            (machine.name.as_str(), machine.media, machine.boot),
            ("debian-13-amd64-netinst", Some(image.id), boot::MEDIA)
        );
        assert_eq!(machine.profile.as_deref(), Some("debian-x64"));
        assert!(machine.x64 && machine.problem(&phone.app.library.media).is_none());

        // The image is listed, and cannot be deleted from under the machine.
        assert!(phone.key(4));
        phone.tap(Action::Pick(Pick::Menu));
        phone.tap(Action::ShowMedia);
        phone.tap(Action::MediaMenu(image.id));
        let delete = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { .. })).unwrap().1.clone();
        phone.tap(delete);
        phone.tap(Action::Accept);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { text, .. }) if text.contains("debian-13")));

        // One that is declined is given back.
        phone.tap(Action::Close);
        phone.app.incoming("other.iso", Image::Disc);
        phone.draw();
        phone.tap(Action::Decline);
        assert_eq!(phone.app.take_commands(), [Command::Decline]);
        // The disk of a machine from elsewhere becomes one here.
        phone.app.incoming("old.vmdk", Image::Disk);
        phone.draw();
        phone.tap(Action::Import(true, DiscTarget::New));
        assert_eq!(phone.app.take_commands(), [Command::ImportDisk { name: "old.vmdk".into(), x64: true }]);
    }

    #[test]
    fn a_running_machine_gets_fingers_and_keys() {
        let mut phone = Phone::new();
        phone.app.library.machines[0].boot = boot::MEDIA;
        let id = model::ALPINE;
        phone.tap(Action::Start(id));
        let size = model::matched(1080, 2340, 2.75);
        assert_eq!(phone.app.take_commands(), [Command::Start { id, size, restore: None }], "with a size that fits");
        assert!(phone.app.is_busy());

        let guest = phone.runs(id);
        assert!(!phone.app.is_busy() && phone.app.console().unwrap().graphics);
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
        let shown = phone.app.console().unwrap().area();
        assert!(shown.bottom() <= 2340 - 900 && shown.h > 600, "nothing of it is behind the keyboard: {shown:?}");

        phone.tap(Action::ToggleMode);
        phone.write("é");
        assert_eq!(guest.take(), [r#"sent "é""#]);

        assert!(phone.app.handles_back());
        // Back leaves a running machine alone. Its settings stay as they are, and starting it shows it again.
        assert!(phone.key(4));
        assert!(phone.app.console().is_none() && phone.app.windows.len() == 1);
        assert_eq!(phone.app.take_commands(), [Command::Keyboard(false)]);
        phone.keyboard = 0;
        phone.draw();
        phone.tap(Action::Open(id));
        phone.tap(Action::Step(Field::Processors, 1));
        assert_eq!(phone.machine().cpus, 2);
        phone.tap(Action::Start(id));
        assert!(phone.app.console().is_some());
        phone.tap(Action::Pick(Pick::Power));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Choice { .. })));
        phone.app.take_commands();
        let off = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Power off"));
        phone.tap(off.unwrap().1.clone());
        phone.tap(Action::Accept);
        assert_eq!(phone.app.take_commands(), [Command::Live(id, Live::PowerOff)]);
        phone.app.machines_run(Vec::new());
        phone.app.report(Report::Done(String::new()));
        phone.draw();
        assert!(phone.app.console().is_none() && !phone.app.is_busy());
        assert!(phone.key(4) && !phone.key(4), "at the list of machines, back leaves the app");
    }

    /// A space as if it was made earlier.
    pub fn space(phone: &mut Phone, name: &str) {
        let source = format!("{name}:latest");
        std::fs::create_dir_all(phone.app.library.shelf.root(name)).unwrap();
        let space = emupilot_space::space::Space { name: name.into(), source, ..Default::default() };
        phone.app.library.shelf.save(&space).unwrap();
        phone.app.library.look();
        phone.draw();
    }

    fn of(act: Act) -> Action {
        Action::Space(act)
    }

    #[test]
    fn a_space_is_made_used_and_deleted() {
        let mut phone = Phone::new();
        phone.tap(Action::Pick(Pick::New));
        phone.tap(Action::Pick(Pick::Flavour));
        phone.tap(of(Act::Make("alpine:latest".into(), "alpine".into())));
        let make = Command::Make { name: "alpine".into(), source: "alpine:latest".into() };
        assert_eq!(phone.app.take_commands(), [make]);
        // Meanwhile everything else goes on, and it can be cancelled.
        phone.app.report(Report::Making("Downloading".into(), 500));
        phone.draw();
        assert!(!phone.app.is_busy());
        phone.tap(of(Act::StopMaking));
        assert_eq!(phone.app.take_commands(), [Command::StopMaking]);
        phone.app.report(Report::NotMade(String::new()));
        assert!(phone.app.sheet.is_none() && phone.app.making.is_none(), "that is no error");

        // Any other image does as well, if its name makes sense.
        phone.app.act(Action::Ask(Then::Image));
        phone.write("not an image");
        phone.key(66);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Text { error, .. }) if !error.is_empty()));
        phone.app.act(Action::Close);
        phone.app.act(Action::Ask(Then::Image));
        phone.app.pasted("ghcr.io/void-linux/void-musl:latest\n");
        phone.key(66);
        let commands = phone.app.take_commands();
        assert!(
            commands.iter().any(|c| matches!(c, Command::Make { name, .. } if name == "void-musl")),
            "{commands:?}"
        );
        space(&mut phone, "void-musl");
        phone.app.report(Report::Made("void-musl".into()));
        phone.draw();

        phone.tap(of(Act::Open("void-musl".into())));
        let open = Command::Open { space: "void-musl".into(), words: Vec::new() };
        assert_eq!(phone.app.take_commands(), [open]);
        let guest = Fake::plain();
        phone.app.opened("void-musl", guest.clone(), false);
        phone.draw();
        assert_eq!(phone.app.take_commands(), [Command::Keyboard(true)], "one wants to type at once");
        // A window of an agent does not get between somebody and what they type.
        phone.app.joined("void-musl", Fake::plain());
        phone.draw();
        assert_eq!((phone.app.windows.len(), phone.app.front), (2, Some(0)));
        phone.app.close_window(1);
        assert!(guest.take()[0].starts_with("fit "));
        phone.write("ls");
        phone.tap(Action::Key("/".into()));
        phone.tap(Action::Modifier(0));
        phone.tap(Action::Key("up".into()));
        phone.tap(of(Act::Functions));
        phone.tap(Action::Key("f9".into()));
        let typed = guest.take().concat();
        assert_eq!(typed, r#"sent "l"sent "s"sent "/"sent "\u{1b}[1;5A"sent "\u{1b}[20~""#);

        // Its settings are kept, and its name is not changed below running programs.
        phone.tap(of(Act::Home));
        phone.tap(of(Act::Show("void-musl".into())));
        phone.tap(Action::Ask(Then::SpaceName));
        phone.write("2");
        phone.tap(Action::Accept);
        assert!(matches!(&phone.app.sheet, Some(Sheet::Text { error, .. }) if error.contains("running")));
        phone.tap(Action::Close);
        phone.tap(Action::Ask(Then::SpaceUser));
        phone.write("me");
        phone.tap(Action::Accept);
        assert_eq!(phone.app.library.shelf.get("void-musl").unwrap().user, "me");

        // The shell ends, and its window goes with it.
        *guest.result.lock().unwrap() = Some(0);
        phone.app.tick(MS(phone.time + 1000));
        phone.app.tick(MS(phone.time + 1200));
        assert!(phone.app.windows.is_empty());
        phone.draw();
        phone.tap(Action::Ask(Then::SpaceName));
        phone.write("2");
        phone.tap(Action::Accept);
        phone.app.take_commands();
        phone.tap(Action::Pick(Pick::Space));
        let delete = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Delete"));
        phone.tap(delete.unwrap().1.clone());
        phone.tap(Action::Accept);
        assert_eq!(phone.app.take_commands(), [Command::Delete("void-musl2".into())]);
        assert!(phone.app.is_busy());
        phone.app.opened("void-musl2", Fake::plain(), true);
        phone.app.report(Report::Gone("void-musl2".into()));
        assert!(phone.app.windows.is_empty(), "nothing is left of it");
        assert_eq!(phone.app.screen, Screen::Library);
        space(&mut phone, "from-an-agent");
        phone.app.report(Report::Added("from-an-agent".into()));
        assert!(phone.app.library.space("from-an-agent").is_some());
    }

    #[test]
    fn several_windows_are_open_side_by_side() {
        let mut phone = Phone::new();
        space(&mut phone, "debian");
        space(&mut phone, "arch");
        let (first, second, command) = (Fake::plain(), Fake::plain(), Fake::plain());
        phone.app.opened("debian", first.clone(), false);
        phone.draw();
        phone.tap(Action::Pick(Pick::Another));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Choice { options, .. }) if options[0].0 == "debian"));
        phone.tap(of(Act::Another("arch".into())));
        phone.app.opened("arch", second.clone(), false);
        phone.draw();
        phone.app.opened("debian", command.clone(), true);
        phone.draw();
        phone.tap(of(Act::Front(0)));
        let cycle = |code| Press { down: true, ctrl: true, alt: true, code, ..Default::default() };
        assert!(phone.app.key(cycle(22)));
        assert_eq!(phone.app.front, Some(1));
        assert!(phone.app.key(cycle(21)));
        assert_eq!(phone.app.front, Some(0));
        first.take();
        second.take();
        command.take();
        phone.write("a");
        assert_eq!((first.take().len(), second.take().len()), (1, 0));

        // Holding a key repeats it, and lets go of it when the finger does.
        let r = phone.place_of(&Action::Key("up".into()));
        let finger = [Finger { id: 0, x: (r.x + r.w / 2) as f32, y: (r.y + r.h / 2) as f32 }];
        phone.app.touch(Phase::Down, &finger, MS(100_000));
        for ms in (0..700).step_by(20) {
            phone.app.tick(MS(100_000 + ms));
        }
        phone.app.touch(Phase::Up, &[], MS(100_700));
        assert_eq!(first.take().len(), 6 - 1);

        // The output of a command stays until somebody has read it, however it ended.
        *command.result.lock().unwrap() = Some(0);
        *second.result.lock().unwrap() = Some(2);
        phone.app.tick(MS(200_000));
        phone.app.tick(MS(200_200));
        assert_eq!(phone.app.windows.len(), 3);
        assert!(second.terminal.text().contains("ended with 2") && command.terminal.text().contains("Done."));
        phone.time = 200_200;
        phone.draw();
        phone.tap(of(Act::Front(1)));
        phone.key(66);
        assert_eq!((phone.app.windows.len(), phone.app.front), (2, None));

        // What a program copies, and what a finger chose, end up on the clipboard.
        phone.tap(of(Act::Open("debian".into())));
        phone.app.take_commands();
        command.terminal.feed(b"\x1b]52;c;aGVsbG8=\x07");
        phone.app.tick(MS(200_400));
        assert_eq!(phone.app.take_commands(), [Command::Copy("hello".into())]);
        command.terminal.feed(b"\x1b[2J\x1b[H\r\nhttps://example.org/a?b=1 x");
        phone.draw();
        let console = phone.app.console_mut().unwrap();
        console.guest.terminal().choose(crate::terminal::Spot { row: 1, column: 4 });
        console.choosing = true;
        phone.draw();
        phone.tap(of(Act::Browse("https://example.org/a?b=1".into())));
        phone.tap(of(Act::Copy));
        let expected =
            [Command::Browse("https://example.org/a?b=1".into()), Command::Copy("https://example.org/a?b=1".into())];
        assert_eq!(phone.app.take_commands(), expected);
        assert!(!phone.app.console().unwrap().choosing);
    }

    #[test]
    fn more_rights_and_agents_are_a_choice() {
        let mut phone = Phone::new();
        let command = "adb shell sh /sdcard/power.sh".to_owned();
        let way = |command: &str, secret| Way {
            title: "With a computer".into(),
            detail: String::new(),
            command: command.into(),
            secret,
        };
        phone.app.ways = vec![way("rish -c '1234:secret'", true)];
        phone.tap(Action::Pick(Pick::Menu));
        phone.tap(of(Act::ShowRights));
        assert_eq!(phone.app.take_commands(), [Command::Rights(None)]);
        phone.tap(of(Act::CopySecret("rish -c '1234:secret'".into())));
        assert_eq!(phone.app.take_commands(), [Command::CopySecret("rish -c '1234:secret'".into())]);
        phone.app.ways = vec![way(&command, false)];
        phone.draw();
        phone.tap(of(Act::CopyText(command)));
        phone.tap(of(Act::Pair));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { .. })), "adb has to be installed somewhere");
        phone.tap(Action::Close);
        space(&mut phone, "alpine");
        phone.app.take_commands();
        phone.tap(of(Act::Pair));
        let asked = phone.app.take_commands();
        let [Command::Open { space, words }] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!((space.as_str(), words.last().unwrap().as_str()), ("alpine", "sh /sdcard/power.sh"));
        phone.app.report(Report::Rights(Rights::Adb, Allowed::default(), String::new()));
        phone.draw();
        phone.tap(of(Act::Rights(RightsWork::Background)));
        assert_eq!(phone.app.take_commands(), [Command::Rights(Some(RightsWork::Background))]);
        phone.app.report(Report::Done("Allowed.".into()));
        assert!(phone.key(4));

        phone.tap(Action::Pick(Pick::Menu));
        phone.tap(of(Act::ShowAgents));
        phone.tap(of(Act::Agents(true)));
        assert_eq!(phone.app.take_commands(), [Command::Agents]);
        phone.app.agents = Ok("http://127.0.0.1:8765/mcp".into());
        phone.draw();
        phone.tap(of(Act::CopyText("http://127.0.0.1:8765/mcp".into())));
        // Letting the network in is asked about first.
        let network = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Allow"));
        phone.tap(network.unwrap().1.clone());
        assert!(!phone.app.library.settings.network);
        phone.tap(Action::Accept);
        assert!(phone.app.library.settings.network);
        let settings = phone.app.library.settings.clone();
        assert_eq!(Library::open(&phone.dir).unwrap().settings, settings);
        phone.app.agents = Ok("http://127.0.0.1:8765/mcp".into());
        phone.app.take_commands();
        // Where every app can read what is copied, somebody is asked first.
        phone.app.open_clipboard = true;
        phone.draw();
        let token = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Copy"));
        phone.tap(token.unwrap().1.clone());
        assert_eq!(phone.app.take_commands(), []);
        phone.tap(Action::Accept);
        assert_eq!(phone.app.take_commands(), [Command::CopySecret(settings.token.clone())]);
        // Whoever has the port hears the token, so a new one goes with another port.
        phone.app.agents = Err("Another app uses the port.".into());
        phone.draw();
        phone.tap(of(Act::Agents(true)));
        assert!(phone.app.library.settings.agents);
        assert_eq!(phone.app.take_commands(), [Command::Agents]);
        phone.app.agents = Err("Another app uses the port.".into());
        phone.app.act(of(Act::Token));
        assert_eq!(
            (phone.app.library.settings.port, phone.app.take_commands()),
            (settings.port + 1, vec![Command::Agents])
        );
        phone.app.act(of(Act::Token));
        assert_eq!(phone.app.library.settings.port, settings.port + 1, "it is free as far as anybody knows");
    }

    /// Lets an agent begin to run a command in a space.
    fn wants(phone: &Phone, id: u64, command: &str) -> Option<Result<(), &'static str>> {
        let who = Who { name: "Claude Code".into(), outside: true, by_hand: false };
        let input = serde_json::json!({ "space": "debian", "command": command });
        phone.app.watch.begins(id, who, "Run a command in a space", &input, Arc::default());
        phone.app.watch.decide(id, &wish(command))
    }

    fn wish(command: &str) -> Wish {
        Wish {
            kind: "run_in_space debian".into(),
            label: "Run a command in a space (debian)".into(),
            detail: format!("{command}\nspace: debian"),
            stakes: emupilot_mcp::Stakes::Acts,
        }
    }

    #[test]
    fn an_agent_is_watched_asked_about_and_stopped() {
        let mut phone = Phone::new();
        let later = |phone: &mut Phone| {
            phone.time += 1000;
            phone.app.tick(MS(phone.time));
            phone.draw();
        };
        let answer = |phone: &Phone, answer: Answer| {
            Action::Agents(Oversee::Answer(phone.app.watch.question().unwrap().id, answer))
        };
        assert_eq!(wants(&phone, 1, "apt install nodejs"), None);
        phone.app.tick(MS(phone.time + 10));
        phone.draw();
        assert!(matches!(&phone.app.sheet, Some(Sheet::Question(q, _)) if q.wish.detail.starts_with("apt install")));
        // A finger that was on its way when the question came does not answer it.
        phone.tap(answer(&phone, Answer::Once));
        assert!(phone.app.sheet.is_some() && phone.app.watch.question().is_some());
        later(&mut phone);
        phone.tap(answer(&phone, Answer::Once));
        assert!(phone.app.sheet.is_none());
        assert_eq!(phone.app.watch.decide(1, &wish("apt install nodejs")), Some(Ok(())));

        // The next one is put aside and found again in the list.
        assert_eq!(wants(&phone, 2, "rm -r build"), None);
        later(&mut phone);
        assert!(phone.key(4));
        later(&mut phone);
        assert!(phone.app.sheet.is_none(), "it does not come back by itself");
        phone.tap(Action::Agents(Oversee::Show));
        let id = phone.app.watch.question().unwrap().id;
        phone.tap(Action::Agents(Oversee::Look(id)));
        later(&mut phone);
        phone.tap(answer(&phone, Answer::Kind));
        assert_eq!(wants(&phone, 3, "rm -r dist"), Some(Ok(())));
        phone.draw();
        let forget =
            phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Ask again"));
        phone.tap(forget.unwrap().1.clone());
        phone.tap(Action::Accept);
        assert!(phone.app.watch.grants().is_empty());

        // A step can be ended, and all of them kept from doing more.
        phone.tap(Action::Agents(Oversee::Stop(3)));
        phone.tap(Action::Agents(Oversee::Step(1)));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { text, .. }) if text.contains("apt install nodejs")));
        phone.tap(Action::Close);
        phone.key(4);
        phone.tap(Action::Agents(Oversee::Take(true)));
        assert!(wants(&phone, 4, "ls").unwrap().is_err());
        phone.draw();
        phone.tap(Action::Agents(Oversee::Take(false)));
        assert!(!phone.app.watch.is_taken());

        // What was answered elsewhere leaves the screen, and a setting answers for good.
        assert_eq!(wants(&phone, 5, "make"), None);
        later(&mut phone);
        assert!(phone.app.sheet.is_some());
        phone.app.watch.answer(phone.app.watch.question().unwrap().id, Answer::No);
        later(&mut phone);
        assert!(phone.app.sheet.is_none());
        phone.app.act(of(Act::ShowAgents));
        phone.draw();
        phone.tap(Action::Pick(Pick::Care));
        phone.tap(Action::Agents(Oversee::Care(Care::Free)));
        assert_eq!(wants(&phone, 6, "make"), Some(Ok(())));
        assert_eq!(Library::open(&phone.dir).unwrap().settings.care, Care::Free);
    }

    /// Writes what the app looks like to the folder `EMUPILOT_ANDROID_PICTURES`, for people to look at. Nothing is
    /// written, or read, if that is not set.
    pub fn save(phone: &mut Phone, name: &str) {
        let Ok(folder) = std::env::var("EMUPILOT_ANDROID_PICTURES") else { return };
        if !phone.fonts.has_text() {
            let read = |paths: &[&str]| paths.iter().find_map(|p| std::fs::read(p).ok());
            let ui = read(&["C:/Windows/Fonts/segoeui.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]);
            let mono = read(&["C:/Windows/Fonts/consola.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"]);
            phone.fonts = Fonts::new(ui, mono, None);
        }
        std::fs::create_dir_all(&folder).unwrap();
        let pixels = phone.draw();
        let (w, h) = phone.size;
        let file = std::fs::File::create(std::path::Path::new(&folder).join(format!("{name}.png"))).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
        encoder.write_header().unwrap().write_image_data(&bytes).unwrap();
    }

    #[test]
    fn pictures() {
        if std::env::var_os("EMUPILOT_ANDROID_PICTURES").is_none() {
            return;
        }
        let mut phone = Phone::new();
        phone.app.library.machines.push(Machine::blank("Debian 13", false));
        let mut pc = Machine::blank("Windows 11 on a PC", true);
        (pc.boot, pc.ram, pc.cpus, pc.gib) = (boot::MEDIA, 4096, 4, 64);
        pc.forwards.push(Forward { host: 3390, guest: 3389, udp: false });
        let windows = pc.id;
        phone.app.library.machines.push(pc);
        let debian = phone.app.library.machines[1].id;
        std::fs::write(phone.dir.join("alpine.qcow2"), b"disk").unwrap();
        save(&mut phone, "1-library");
        phone.size = (2560, 1600);
        save(&mut phone, "1-tablet");
        phone.size = (1080, 2340);
        phone.draw();
        phone.tap(Action::Pick(Pick::New));
        save(&mut phone, "2-new");
        phone.tap(Action::Close);
        phone.tap(Action::Pick(Pick::Machines));
        phone.tap(Action::Open(windows));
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
        phone.tap(Action::Pick(Pick::Menu));
        phone.tap(Action::ShowMedia);
        save(&mut phone, "8-media");
        phone.key(4);
        phone.tap(Action::Pick(Pick::Machines));
        phone.tap(Action::Open(debian));
        phone.tap(Action::Start(debian));
        save(&mut phone, "9-starting");
        let guest = Fake::new(true);
        let text = "Welcome to Alpine Linux 3.25\r\nKernel 6.18.2-0-lts on aarch64 (/dev/ttyAMA0)\r\n\r\nlocalhost login: \
                    root\r\n\x1b[1;32mlocalhost\x1b[0m:\x1b[1;34m~\x1b[0m# uname -a\r\nLinux localhost 6.18.2-0-lts \
                    #1-Alpine SMP PREEMPT_DYNAMIC aarch64 Linux\r\n\x1b[1;32mlocalhost\x1b[0m:\x1b[1;34m~\x1b[0m# ";
        guest.terminal.feed(text.as_bytes());
        phone.app.machines_run(vec![(debian, guest)]);
        phone.keyboard = 880;
        save(&mut phone, "10-terminal");
        phone.keyboard = 0;
        phone.tap(Action::ToggleMode);
        save(&mut phone, "11-display");
        phone.tap(Action::Pick(Pick::Power));
        save(&mut phone, "12-power");
        phone.app.act(Action::Close);
        phone.size = (2340, 1080);
        save(&mut phone, "13-sideways");
        phone.tap(Action::ToggleBars);
        save(&mut phone, "14-sideways-all-of-it");

        phone.size = (1080, 2340);
        phone.app.act(Action::ToggleBars);
        phone.app.act(of(Act::Home));
        phone.app.act(Action::Pick(Pick::Ready));
        save(&mut phone, "15-ready-made");
        phone.app.act(Action::Ask(Then::ReadyUser("ubuntu-arm64")));
        phone.draw();
        phone.tap(Action::Accept);
        phone.write("a secret");
        phone.keyboard = 880;
        save(&mut phone, "16-password");
        phone.keyboard = 0;
        phone.tap(Action::Accept);
        phone.app.report(Report::Making("Downloading: 340 of 930 MB".into(), 365));
        save(&mut phone, "17-preparing");
        phone.app.report(Report::NotMade(String::new()));
        phone.app.library.machines.truncate(1);
        save(&mut phone, "20-first");
        for name in ["debian", "arch", "alpine"] {
            space(&mut phone, name);
        }
        phone.app.act(of(Act::Make("fedora:latest".into(), "fedora".into())));
        phone.app.report(Report::Making("Downloading, 34 of 71 MB".into(), 480));
        phone.app.running = vec!["alpine".into()];
        save(&mut phone, "21-library");
        phone.app.report(Report::NotMade(String::new()));
        phone.tap(Action::Pick(Pick::New));
        phone.tap(Action::Pick(Pick::Flavour));
        save(&mut phone, "22-flavours");
        phone.tap(Action::Close);
        phone.app.act(Action::Ask(Then::Image));
        phone.app.pasted("ghcr.io/void-linux/void-musl");
        phone.keyboard = 880;
        save(&mut phone, "23-image");
        phone.keyboard = 0;
        phone.tap(Action::Close);
        phone.tap(of(Act::Show("debian".into())));
        save(&mut phone, "24-space");
        phone.key(4);
        let shell = Fake::plain();
        phone.app.opened("debian", shell.clone(), false);
        phone.app.opened("arch", Fake::plain(), false);
        phone.app.act(of(Act::Front(1)));
        phone.keyboard = 880;
        phone.draw();
        let text = "\x1b[1;32mroot@debian\x1b[0m:\x1b[1;34m~\x1b[0m# on arch pacman -Q | on alpine wc -l\r\n128\r\n\
                    \x1b[1;32mroot@debian\x1b[0m:\x1b[1;34m~\x1b[0m# on adb getprop ro.product.model\r\nPixel 10\r\n\
                    \x1b(0lqqqqqqwqqqqqk\r\nx\x1b(B cpu  \x1b(0x\x1b(B 12 % \x1b(0x\r\ntqqqqqqnqqqqqu\r\nx\x1b(B mem  \
                    \x1b(0x\x1b(B 48 % \x1b(0x\r\nmqqqqqqvqqqqqj\x1b(B\r\n\x1b[32m▁▂▃▄▅▆▇█\x1b[33m░▒▓\x1b[0m ⣀⣤⣶⣿ \
                    https://example.org/a\r\n\x1b[1;32mroot@debian\x1b[0m:\x1b[1;34m~\x1b[0m# ";
        shell.terminal.feed(text.as_bytes());
        save(&mut phone, "25-windows");
        let console = phone.app.console_mut().unwrap();
        let row = (0..30).find(|row| console.guest.terminal().line(*row).contains("https")).unwrap();
        console.guest.terminal().choose(crate::terminal::Spot { row, column: 24 });
        console.choosing = true;
        save(&mut phone, "26-choosing");
        phone.app.act(of(Act::ChooseNothing));
        phone.app.act(of(Act::Functions));
        phone.keyboard = 0;
        phone.app.act(Action::Pick(Pick::Another));
        save(&mut phone, "27-another");
        phone.app.act(Action::Close);
        phone.app.act(of(Act::ShowRights));
        let way = |title: &str, detail: &str, command: &str| Way {
            title: title.into(),
            detail: detail.into(),
            command: command.into(),
            secret: false,
        };
        phone.app.ways = vec![
            way(
                "With a computer",
                "Turn on USB debugging in the Developer options, connect the device, and run this there.",
                "adb shell sh /sdcard/Android/data/com.forresttechnologies.emupilot.preview/files/power.sh",
            ),
            way("With Shizuku", "In a terminal that has rish.", "rish -c 'sh /sdcard/Android/data/…/files/power.sh'"),
        ];
        save(&mut phone, "28-rights");
        phone.app.report(Report::Rights(Rights::Adb, Allowed::default(), String::new()));
        save(&mut phone, "29-rights-of-adb");
        phone.app.act(of(Act::ShowAgents));
        phone.app.act(of(Act::Agents(true)));
        phone.app.agents = Ok("http://127.0.0.1:8765/mcp".into());
        save(&mut phone, "30-agents");
        let wait = |phone: &mut Phone| {
            phone.time += 2000;
            phone.app.tick(MS(phone.time));
        };
        phone.app.act(of(Act::Home));
        wants(&phone, 1, "ls -la /root");
        phone.app.watch.answer(phone.app.watch.question().unwrap().id, Answer::Once);
        phone.app.watch.ended(1, None);
        let command =
            "curl -fsSL https://deb.nodesource.com/setup_24.x -o setup.sh\nsh setup.sh\napt-get install -y nodejs";
        wants(&phone, 2, command);
        wait(&mut phone);
        save(&mut phone, "31-question");
        let id = phone.app.watch.question().unwrap().id;
        phone.app.watch.answer(id, Answer::Kind);
        phone.app.watch.decide(2, &wish(command));
        wants(&phone, 3, "npm test");
        phone.app.watch.ended(3, Some("The input of run_in_space is not right."));
        wants(&phone, 4, "npm run build");
        wait(&mut phone);
        save(&mut phone, "32-at-work");
        phone.app.act(Action::Agents(Oversee::Show));
        let who = Who { name: "Codex".into(), outside: false, by_hand: false };
        phone.app.watch.begins(5, who, "Find the place", &serde_json::json!({}), Arc::default());
        let place = Wish { kind: "phone_location".into(), label: "Find the place".into(), ..wish("") };
        phone.app.watch.decide(5, &Wish { detail: String::new(), ..place });
        wait(&mut phone);
        save(&mut phone, "33-short-question");
        phone.app.act(Action::Close);
        phone.app.toast = None;
        save(&mut phone, "34-activity");
        phone.app.act(Action::Agents(Oversee::Take(true)));
        phone.app.toast = None;
        save(&mut phone, "35-taken");
    }
}
