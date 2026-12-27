//! Spaces, the windows of what is open, the rights the app has, and the agents that may use all of it.

use super::{
    AMBER, Action, App, BG, Choice, Command, DIM, LINE, Look, MINT, Oversee, PANEL, Painter, Pick, RAISED, Report,
    Screen, Scroller, Show, TEXT, Then,
    desktops::{desktop_label, settle},
};
use crate::{
    canvas::{Align, Rect},
    console::{Console, Guest},
    model::FLAVOURS,
};
use emupilot_space::{
    images::Source,
    space::{ANDROID, POWERS, Space, check_name},
};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

/// What the programs of the app may do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Rights {
    /// What every app may.
    #[default]
    App,
    /// What a computer on a cable may.
    Adb,
    Root,
}

/// What was allowed for the app itself, whatever its programs may do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Allowed {
    /// It may go on when nobody looks at it.
    pub background: bool,
    /// The storage of the device.
    pub files: bool,
    /// Seeing and using the screen, with the accessibility service.
    pub screen: bool,
    /// It is an administrator of the device, and may lock it.
    pub admin: bool,
}

/// What to do about the rights.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RightsWork {
    /// Asks the device for those of root, which only one that was opened up gives.
    Root,
    /// Android ends programs of apps that nobody looks at. This tells it not to.
    Background,
    /// Lets spaces read and write everything in the storage of the device.
    Files,
    /// Lets agents see and use the screen without the rights of adb.
    Screen,
    Admin,
    Stop,
}

/// A way to more rights that somebody else has to go.
#[derive(Clone, Debug, PartialEq)]
pub struct Way {
    pub title: String,
    pub detail: String,
    pub command: String,
    /// Whoever sees the command could use the rights too.
    pub secret: bool,
}

/// What can be done with spaces and windows.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Makes a space of this name from an image.
    Make(String, String),
    StopMaking,
    /// Shows a window of a space, a new one if there is none.
    Open(String),
    /// Opens one more window.
    Another(String),
    Show(String),
    Service(String),
    Stop(String),
    Delete(String),
    Front(usize),
    Home,
    CloseWindow,
    Copy,
    ChooseAll,
    ChooseNothing,
    Paste,
    /// Opens the chosen link.
    Browse(String),
    /// The keys F1 to F12 in place of others.
    Functions,
    ShowRights,
    Rights(RightsWork),
    /// Gets the rights of adb without a computer, with the wireless debugging of Android.
    Pair,
    ShowAgents,
    Agents(bool),
    Network(bool),
    Token,
    CopyText(String),
    /// Something that nobody else should see.
    CopySecret(String),
}

/// Copies something secret, after a question if every app can read what is copied.
fn copy_secret(is_open: bool, text: String) -> Action {
    let copy = Action::Space(Act::CopySecret(text));
    if !is_open {
        return copy;
    }
    Action::Confirm {
        title: "Copy a secret?".into(),
        text:
            "In this version of Android, every app can read what is copied, and there is a secret in this. Only do it \
               if you trust all apps on this device, and copy something else afterwards."
                .into(),
        yes: "Copy".into(),
        action: Box::new(copy),
    }
}

/// What a window belongs to.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Of {
    Machine(Uuid),
    Space(String),
    /// A display of a space, by its number.
    Display(String, u32),
}

impl Of {
    pub fn space(&self) -> Option<&str> {
        match self {
            Self::Machine(_) => None,
            Self::Space(name) | Self::Display(name, _) => Some(name),
        }
    }

    pub fn display(&self) -> Option<(&str, u32)> {
        if let Self::Display(space, number) = self { Some((space, *number)) } else { None }
    }
}

/// Something that is open: programs of a space, or a machine that runs.
pub(super) struct Window {
    pub console: Console,
    pub of: Of,
    /// It is a display with a single program instead of a desktop.
    pub is_alone: bool,
    /// It was opened for one command, whose output is still wanted when it has ended.
    pub stays: bool,
    /// When its program was found to have ended, and whether that was said.
    pub ended: Option<(Duration, bool)>,
    /// The row of extra keys is there.
    pub keys: bool,
}

/// Something new that takes a while, which is a space or a machine.
pub(super) struct Making {
    name: String,
    is_machine: bool,
    text: String,
    /// How much of it is done, out of 1000.
    part: u32,
}

impl Making {
    fn space(name: &str) -> Self {
        Self { name: name.to_owned(), is_machine: false, text: "Looking for the image".into(), part: 0 }
    }

    pub fn machine(name: &str) -> Self {
        Self { is_machine: true, ..Self::space(name) }
    }
}

/// Gets adb into a space, connects it with the device it runs on, and starts the service with it.
const PAIR: &str = r#"
set -e
if ! command -v adb >/dev/null; then
  echo "Installing adb."
  if command -v apk >/dev/null; then apk add android-tools; else apt-get update && apt-get install -y adb; fi
fi
echo
echo "1. In the settings of Android, open Developer options, then Wireless debugging, and turn it on."
echo "   (No Developer options? Touch the build number under About phone seven times.)"
echo "2. Touch 'Pair device with pairing code'. Keep that window open, next to this one if you can."
echo
printf "The six digits: "; read -r code
printf "The number behind the colon in that window: "; read -r port
adb pair "127.0.0.1:$port" "$code"
echo
printf "Now the number behind the colon on the Wireless debugging page itself: "; read -r port
adb connect "127.0.0.1:$port"
adb -s "127.0.0.1:$port" shell "$1"
adb disconnect >/dev/null 2>&1 || true
echo
echo "Done. Wireless debugging can be turned off again."
"#;

/// The keys that a keyboard on a screen does not have, in two rows below a terminal.
const KEYS: [[(&str, &str); 8]; 2] = [
    [
        ("Esc", "esc"),
        ("Fn", ""),
        ("/", "/"),
        ("-", "-"),
        ("Home", "home"),
        ("↑", "up"),
        ("End", "end"),
        ("PgUp", "pageup"),
    ],
    [
        ("Tab", "tab"),
        ("Ctrl", ""),
        ("Alt", ""),
        ("|", "|"),
        ("←", "left"),
        ("↓", "down"),
        ("→", "right"),
        ("PgDn", "pagedown"),
    ],
];
const FUNCTIONS: [[(&str, &str); 8]; 2] = [
    [("F1", "f1"), ("Fn", ""), ("F2", "f2"), ("F3", "f3"), ("F4", "f4"), ("F5", "f5"), ("F6", "f6"), ("Ins", "insert")],
    [
        ("Shift", ""),
        ("Ctrl", ""),
        ("F7", "f7"),
        ("F8", "f8"),
        ("F9", "f9"),
        ("F10", "f10"),
        ("F11", "f11"),
        ("F12", "f12"),
    ],
];

impl App {
    /// Whether somebody looks at the rights, and so waits for them to change.
    pub fn shows_rights(&self) -> bool {
        matches!(self.screen, Screen::Rights) && self.front.is_none()
    }

    pub(super) fn window(&self) -> Option<&Window> {
        self.front.and_then(|at| self.windows.get(at))
    }

    pub fn is_making(&self) -> bool {
        self.making.is_some()
    }

    /// What is on the screen, if that is a window.
    pub fn console(&self) -> Option<&Console> {
        self.window().map(|w| &w.console)
    }

    pub(super) fn console_mut(&mut self) -> Option<&mut Console> {
        self.front.and_then(|at| self.windows.get_mut(at)).map(|w| &mut w.console)
    }

    /// Stops what fingers were doing, for when the app loses the screen.
    pub fn release(&mut self) {
        self.touch = None;
        for window in &mut self.windows {
            window.console.release();
            window.console.watch(false);
        }
    }

    /// The window of a machine, which it has while it runs.
    pub(super) fn runs(&self, machine: Uuid) -> Option<usize> {
        self.windows.iter().position(|w| w.of == Of::Machine(machine))
    }

    /// Whether windows or programs of a space are open.
    fn uses(&self, space: &str) -> bool {
        self.running.iter().any(|name| name == space) || self.windows_of(space).next().is_some()
    }

    fn windows_of<'a>(&'a self, space: &'a str) -> impl Iterator<Item = usize> + 'a {
        self.windows.iter().enumerate().filter(move |(_, w)| w.of.space() == Some(space)).map(|(i, _)| i)
    }

    pub(super) fn add_window(&mut self, window: Window) {
        self.windows.push(window);
        self.front = Some(self.windows.len() - 1);
        (self.sheet, self.bars, self.touch) = (None, true, None);
        self.dirty = true;
    }

    fn window_for(&self, space: &str, guest: Arc<dyn Guest>, stays: bool) -> Window {
        let mut console = Console::new(guest, space, false, false);
        console.letters = self.library.settings.letters;
        Window { console, of: Of::Space(space.to_owned()), is_alone: false, stays, ended: None, keys: true }
    }

    pub(super) fn window_of_display(&self, space: &str, number: u32, name: &str, guest: Arc<dyn Guest>) -> Window {
        let is_alone = guest.is_alone();
        let mut console = Console::new(guest.clone(), name, guest.has_display(), true);
        console.letters = self.library.settings.letters;
        settle(&mut console, &self.library.settings);
        let of = Of::Display(space.to_owned(), number);
        Window { console, of, is_alone, stays: false, ended: None, keys: false }
    }

    /// The programs that were asked for run. `stays` keeps the window when they end.
    pub fn opened(&mut self, space: &str, guest: Arc<dyn Guest>, stays: bool) {
        self.typing = true;
        self.add_window(self.window_for(space, guest, stays));
        self.sync_keyboard();
    }

    /// An agent runs something that can be watched. It does not take the place of what is on the screen.
    pub fn joined(&mut self, space: &str, guest: Arc<dyn Guest>) {
        self.windows.push(self.window_for(space, guest, true));
        self.say(&format!("An agent works in {space}. Its window is open."));
    }

    pub(super) fn close_window(&mut self, at: usize) {
        self.windows.remove(at);
        self.front = match self.front {
            Some(front) if front > at => Some(front - 1),
            Some(front) if front == at => None,
            front => front,
        };
        self.touch = None;
        self.dirty = true;
        self.sync_keyboard();
    }

    /// Looks after the programs in windows: those that ended, and what they want to have on the clipboard.
    pub(super) fn tend(&mut self, now: Duration) {
        let mut over = Vec::new();
        let mut copied = None;
        for (i, window) in self.windows.iter_mut().enumerate() {
            let terminal = window.console.guest.terminal();
            copied = terminal.take_copied().or(copied);
            let Some(code) = window.console.guest.result() else { continue };
            match window.ended {
                None => window.ended = Some((now, false)),
                // The last output may still be on its way.
                Some((since, false)) if now.saturating_sub(since) > Duration::from_millis(100) => {
                    window.ended = Some((since, true));
                    if code == 0 && !window.stays {
                        over.push(i);
                    } else {
                        let how = match code {
                            0 => "Done.".to_owned(),
                            // What a killed program has for a result.
                            137 => "It was stopped.".to_owned(),
                            code => format!("It ended with {code}."),
                        };
                        terminal.feed(format!("\r\n\x1b[0;2m{how} Enter closes this window.\x1b[0m").as_bytes());
                    }
                }
                _ => {}
            }
        }
        over.into_iter().rev().for_each(|at| self.close_window(at));
        if let Some(text) = copied {
            self.commands.push(Command::Copy(text));
        }
    }

    /// A text from the clipboard.
    pub fn pasted(&mut self, text: &str) {
        self.dirty = true;
        if let Some(super::Sheet::Text { value, error, .. }) = &mut self.sheet {
            value.extend(text.trim().chars().filter(|c| !c.is_control()));
            error.clear();
        } else if let Some(console) = self.console_mut() {
            console.paste(text);
        }
    }

    /// A finger rests on a key that repeats.
    pub(super) fn repeat(&mut self, now: Duration) {
        const FIRST: Duration = Duration::from_millis(400);
        const NEXT: Duration = Duration::from_millis(60);
        let Some(touch) = &mut self.touch else { return };
        let Some(Action::Key(name)) = &touch.action else { return };
        let wait = if touch.repeats { NEXT } else { FIRST };
        if !touch.moved && self.sheet.is_none() && now.saturating_sub(touch.since) >= wait {
            (touch.since, touch.repeats) = (now, true);
            let name = name.clone();
            self.act(Action::Key(name));
        }
    }

    pub(super) fn report_space(&mut self, report: Report) {
        match report {
            Report::Making(text, part) => {
                if let Some(making) = &mut self.making {
                    (making.text, making.part) = (text, part);
                }
            }
            Report::Made(name) => {
                self.making = None;
                self.library.look();
                self.say(&format!("{name} is ready."));
            }
            Report::NotMade(why) => {
                self.making = None;
                if !why.is_empty() {
                    self.message("It was not made", &why);
                }
            }
            Report::Added(name) => {
                self.library.look();
                self.say(&format!("An agent made the space {name}."));
            }
            Report::Gone(name) => {
                self.forget_windows(&name);
                self.library.look();
                if self.screen == Screen::Space && self.space == name {
                    self.screen = Screen::Library;
                }
                self.say("Deleted.");
            }
            Report::Rights(rights, allowed, said) => {
                (self.rights, self.allowed) = (rights, allowed);
                if !said.is_empty() {
                    self.say(&said);
                }
            }
            _ => {}
        }
    }

    pub(super) fn ask_space(&self, then: &Then) -> Option<(&'static str, &'static str, String)> {
        let space = self.library.space(&self.space);
        Some(match then {
            Then::Image => (
                "Image for the space",
                "Any container image for ARM64, such as debian:testing or ghcr.io/owner/name, or a link to a root file \
                 system as .tar.gz, .tar.xz or .tar.zst.",
                String::new(),
            ),
            Then::SpaceName => ("Name of the space", "Small letters, digits and dashes.", space?.name.clone()),
            Then::SpaceUser => {
                ("User", "Who new windows belong to. Empty for root, who may install packages.", space?.user.clone())
            }
            Then::SpaceShell => (
                "Starts with",
                "The command that every new window begins with. Empty for the shell of the user.",
                space?.shell.join(" "),
            ),
            Then::SpaceDesktop => self.ask_desktop(),
            Then::Run => ("Run a command", "It gets a window of its own.", String::new()),
            _ => return None,
        })
    }

    pub(super) fn answer_space(&mut self, then: Then, text: &str) -> Result<(), String> {
        let words = || vec!["/bin/sh".to_owned(), "-c".to_owned(), text.to_owned()];
        let settings = |app: &mut Self, change: &dyn Fn(&mut Space)| -> Result<(), String> {
            let mut space = app.library.shelf.get(&app.space).map_err(|e| format!("{e:#}"))?;
            change(&mut space);
            app.library.shelf.save(&space).map_err(|e| format!("{e:#}"))?;
            app.library.look();
            Ok(())
        };
        match then {
            Then::Image => {
                let name = Source::parse(text).map_err(|e| format!("{e:#}"))?.name();
                self.act_space(Act::Make(text.to_owned(), name));
            }
            Then::SpaceName => {
                check_name(text).map_err(|e| e.to_string())?;
                if self.uses(&self.space) {
                    return Err("Programs are running in it. Stop them first.".into());
                }
                if text != self.space {
                    self.library.shelf.rename(&self.space, text).map_err(|e| format!("{e:#}"))?;
                    self.space = text.to_owned();
                    self.library.look();
                }
            }
            Then::SpaceUser => settings(self, &|space| space.user = text.to_owned())?,
            Then::SpaceShell => {
                let words: Vec<String> = if text.is_empty() { Vec::new() } else { words() };
                settings(self, &|space| space.shell = words.clone())?;
            }
            Then::SpaceDesktop | Then::Run if text.is_empty() => return Err("Enter a command.".into()),
            Then::SpaceDesktop => self.act_show(Show::Choose(self.space.clone(), text.to_owned())),
            Then::Run => self.commands.push(Command::Open { space: self.space.clone(), words: words() }),
            _ => {}
        }
        Ok(())
    }

    pub(super) fn pick_space(&self, pick: Pick) -> Option<(String, Vec<Choice>)> {
        let option = |label: &str, detail: &str, act: Act| (label.to_owned(), detail.to_owned(), Action::Space(act));
        Some(match pick {
            Pick::Flavour => {
                let mut options: Vec<_> = FLAVOURS
                    .iter()
                    .map(|f| option(f.label, f.detail, Act::Make(f.source.into(), f.name.into())))
                    .collect();
                options.push((
                    "Another image".to_owned(),
                    "From any registry of container images, or a file system as a link.".to_owned(),
                    Action::Ask(Then::Image),
                ));
                ("Which Linux?".into(), options)
            }
            Pick::Menu => {
                let rights = match self.rights {
                    Rights::App => "Those of adb or root, for programs in every space.",
                    Rights::Adb => "Programs in spaces have those of adb.",
                    Rights::Root => "Programs in spaces have those of root.",
                };
                let agents = match (self.library.settings.agents, &self.agents) {
                    (false, _) => "Nobody may connect.",
                    (true, Ok(_)) => "They may connect.",
                    (true, Err(_)) => "They cannot connect.",
                };
                let media = ("Installation media".into(), "Images to install machines from.".into(), Action::ShowMedia);
                let did = match self.watch.work() {
                    Some(work) => format!("{} works now.", work.who),
                    None => "What they did, and what they may do without a question.".into(),
                };
                let options = vec![
                    option("More rights", rights, Act::ShowRights),
                    option("Agents (MCP)", agents, Act::ShowAgents),
                    ("Agents at work".into(), did, Action::Agents(Oversee::Show)),
                    media,
                ];
                ("EmuPilot".into(), options)
            }
            Pick::Care => self.pick_care(),
            Pick::Another => {
                let front = self.window().and_then(|w| w.of.space().map(str::to_owned));
                let mut names: Vec<(String, String)> =
                    self.library.spaces.iter().map(|s| (s.name.clone(), s.source.clone())).collect();
                names.push((ANDROID.into(), "This device, with the rights of the app.".into()));
                if self.rights != Rights::App {
                    names.push((POWERS[0].into(), "This device, with the rights of adb.".into()));
                }
                // One more of what one has before one's eyes is what most people want.
                names.sort_by_key(|(name, _)| Some(name) != front.as_ref());
                let mut options: Vec<Choice> = names
                    .into_iter()
                    .map(|(name, detail)| option(&name, &detail, Act::Another(name.clone())))
                    .collect();
                for space in self.library.spaces.iter().filter(|space| !space.desktop.is_empty()) {
                    let runs = if self.desktops.contains(&space.name) { "It runs." } else { "It starts." };
                    let show = Action::Show(Show::Desktop(space.name.clone()));
                    options.push((format!("{} desktop", space.name), runs.to_owned(), show));
                }
                ("New window".into(), options)
            }
            Pick::Window => {
                let window = self.window()?;
                let mut options = vec![
                    option("Paste", "", Act::Paste),
                    option("Choose text", "Or hold a finger on a word.", Act::ChooseAll),
                ];
                let keys = if window.keys { "Hide the extra keys" } else { "Show the extra keys" };
                options.push((keys.to_owned(), String::new(), Action::ToggleKeys));
                options.push(("Hide all bars".to_owned(), String::new(), Action::ToggleBars));
                options.push((
                    "Close".to_owned(),
                    "Programs in the background go on.".to_owned(),
                    Action::Confirm {
                        title: "Close this window?".into(),
                        text: "What runs in it ends, unless it was sent to the background.".into(),
                        yes: "Close".into(),
                        action: Box::new(Action::Space(Act::CloseWindow)),
                    },
                ));
                (window.console.name.clone(), options)
            }
            Pick::Space => {
                let space = self.library.space(&self.space)?;
                let name = space.name.clone();
                let mut options = vec![
                    option("New window", "", Act::Another(name.clone())),
                    ("Run a command".to_owned(), "In a window of its own.".to_owned(), Action::Ask(Then::Run)),
                    ("Another desktop".to_owned(), "Small, full, or your own.".to_owned(), Action::Pick(Pick::Desktop)),
                ];
                if self.uses(&name) {
                    options.push((
                        "Stop everything".to_owned(),
                        "Ends all its programs, also those in the background.".to_owned(),
                        Action::Confirm {
                            title: format!("Stop everything in {name}?"),
                            text: "Its programs end at once. What they have not saved is lost.".into(),
                            yes: "Stop".into(),
                            action: Box::new(Action::Space(Act::Stop(name.clone()))),
                        },
                    ));
                }
                options.push((
                    "Delete".to_owned(),
                    "The space with everything in it.".to_owned(),
                    Action::Confirm {
                        title: format!("Delete '{name}'?"),
                        text: "All its files are deleted too. This cannot be taken back. What is in /shared stays."
                            .into(),
                        yes: "Delete".into(),
                        action: Box::new(Action::Space(Act::Delete(name.clone()))),
                    },
                ));
                (name, options)
            }
            _ => return None,
        })
    }

    pub(super) fn act_space(&mut self, act: Act) {
        self.sheet = None;
        let show = |app: &mut Self, screen: Screen| (app.screen, app.front, app.list.by) = (screen, None, 0.0);
        match act {
            Act::Make(source, name) => {
                if self.is_occupied() {
                    return;
                }
                let name = self.library.shelf.free_name(&name);
                self.making = Some(Making::space(&name));
                show(self, Screen::Library);
                self.commands.push(Command::Make { name, source });
            }
            Act::StopMaking => self.commands.push(Command::StopMaking),
            Act::Open(name) => match self.windows.iter().rposition(|w| w.of == Of::Space(name.clone())) {
                Some(at) => self.front = Some(at),
                None => self.commands.push(Command::Open { space: name, words: Vec::new() }),
            },
            Act::Another(name) => self.commands.push(Command::Open { space: name, words: Vec::new() }),
            Act::Show(name) => {
                self.space = name;
                show(self, Screen::Space);
            }
            Act::Service(name) => {
                let words = self.library.space(&name).map(|s| s.service.clone()).unwrap_or_default();
                self.commands.push(Command::Open { space: name, words });
            }
            Act::Stop(name) => {
                self.forget_windows(&name);
                self.commands.push(Command::Stop(name));
            }
            Act::Delete(name) => {
                self.forget_windows(&name);
                self.busy = Some(format!("Deleting {name}"));
                self.commands.push(Command::Delete(name));
            }
            Act::Front(at) => {
                self.release();
                self.front = Some(at).filter(|at| *at < self.windows.len());
            }
            Act::Home => {
                self.release();
                show(self, Screen::Library);
            }
            Act::CloseWindow => {
                if let Some(at) = self.front {
                    self.close_window(at);
                }
            }
            Act::Copy => {
                if let Some(console) = self.console_mut() {
                    let text = console.guest.terminal().chosen();
                    console.guest.terminal().choose_nothing();
                    console.choosing = false;
                    if let Some(text) = text {
                        self.commands.push(Command::Copy(text));
                        self.say("Copied.");
                    }
                }
            }
            Act::ChooseAll => {
                if let Some(console) = self.console_mut() {
                    console.guest.terminal().choose_all();
                    console.choosing = true;
                }
            }
            Act::ChooseNothing => {
                if let Some(console) = self.console_mut() {
                    console.guest.terminal().choose_nothing();
                    console.choosing = false;
                }
            }
            Act::Paste => self.commands.push(Command::Paste),
            Act::Browse(link) => self.commands.push(Command::Browse(link)),
            Act::Functions => self.functions = !self.functions,
            Act::ShowRights => {
                show(self, Screen::Rights);
                // They may have been given or lost since somebody last looked.
                self.commands.push(Command::Rights(None));
            }
            Act::Rights(work) => {
                self.busy =
                    Some(if work == RightsWork::Root { "Asking for the rights of root" } else { "Working" }.into());
                self.commands.push(Command::Rights(Some(work)));
            }
            Act::Pair => {
                let knows = |s: &&Space| {
                    ["alpine", "debian", "ubuntu", "kali", "python"].iter().any(|known| s.source.contains(known))
                };
                let Some(space) = self.library.spaces.iter().find(knows) else {
                    self.message(
                        "It needs a space",
                        "adb is installed in a space for this. Make one with Alpine or Debian.",
                    );
                    return;
                };
                let Some(way) = self.ways.first() else { return };
                // What a computer would run, without the word adb in front.
                let command = way.command.trim_start_matches("adb shell ").to_owned();
                let words = ["/bin/sh", "-c", PAIR, "pair", &command].map(str::to_owned).to_vec();
                self.commands.push(Command::Open { space: space.name.clone(), words });
            }
            Act::ShowAgents => show(self, Screen::Agents),
            Act::Agents(on) => {
                self.library.settings.agents = on;
                self.agents_changed();
            }
            Act::Network(on) => {
                self.library.settings.network = on;
                self.agents_changed();
            }
            Act::Token => {
                self.library.settings.renew(self.agents.is_err());
                self.agents_changed();
                self.say("Agents need the new token from now on.");
            }
            Act::CopyText(text) => {
                self.commands.push(Command::Copy(text));
                self.say("Copied.");
            }
            Act::CopySecret(text) => {
                self.commands.push(Command::CopySecret(text));
                self.say("Copied.");
            }
        }
    }

    fn agents_changed(&mut self) {
        self.library.save();
        self.agents = Ok(String::new());
        self.commands.push(Command::Agents);
    }

    fn forget_windows(&mut self, space: &str) {
        while let Some(at) = self.windows.iter().position(|w| w.of.space() == Some(space)) {
            self.close_window(at);
        }
    }

    /// The device and the spaces, at the beginning of the library. Gives where the next card goes.
    pub(super) fn paint_spaces(&self, p: &mut Painter, at: Rect, mut y: i32) -> i32 {
        let pad = p.u(16.0);
        let (card, gap) = (p.u(84.0), p.u(10.0));
        let mut next = |p: &mut Painter, name: &str, line: &str, state: (&str, u32), acts: (Action, Action)| {
            let r = Rect::new(at.x + pad, y, at.w - 2 * pad, card);
            p.card(r, name, line, state, acts.0, ("Open", Look::Primary, acts.1));
            y += card + gap;
        };
        let state = |name: &str| match (self.windows_of(name).count(), self.running.iter().any(|n| n == name)) {
            (0, true) => ("Runs in the background".to_owned(), MINT),
            (0, false) => (String::new(), DIM),
            (1, _) => ("1 window".to_owned(), MINT),
            (n, _) => (format!("{n} windows"), MINT),
        };
        let (said, color) = state(ANDROID);
        let rights = match self.rights {
            Rights::App => "Rights of the app. Touch for more.",
            Rights::Adb => "The rights of adb, with 'on adb' in every space",
            Rights::Root => "The rights of root, with 'on root' in every space",
        };
        let acts = (Action::Space(Act::ShowRights), Action::Space(Act::Open(ANDROID.into())));
        next(p, "This device", rights, (&said, color), acts);
        for space in &self.library.spaces {
            let (said, color) = state(&space.name);
            let acts = (Act::Show(space.name.clone()), Act::Open(space.name.clone()));
            let acts = (Action::Space(acts.0), Action::Space(acts.1));
            next(p, &space.name, &space.source, (&said, color), acts);
        }
        let before = y;
        y = self.paint_making(p, at, y, false);
        if y == before && self.library.spaces.is_empty() {
            let text = "New makes a space: a whole Linux such as Debian, Ubuntu, Arch or Alpine that runs next to Android \
                        at full speed, without root. Spaces can call each other, and this device, with the word on.";
            let r = Rect::new(at.x + pad, y + p.u(2.0), at.w - 2 * pad, p.u(120.0));
            y += p.c.paragraph(text, r, p.u(13.0), DIM) + p.u(16.0);
        }
        y
    }

    /// Says that something else is being made, if it is.
    pub(super) fn is_occupied(&mut self) -> bool {
        let Some(making) = &self.making else { return false };
        let text = format!("{} is still being made.", making.name);
        self.message("One at a time", &text);
        true
    }

    /// How far a new space or machine is, below the others of its kind. Gives where the next card goes.
    pub(super) fn paint_making(&self, p: &mut Painter, at: Rect, y: i32, is_machine: bool) -> i32 {
        let Some(making) = self.making.as_ref().filter(|making| making.is_machine == is_machine) else { return y };
        let pad = p.u(16.0);
        let r = Rect::new(at.x + pad, y, at.w - 2 * pad, p.u(84.0));
        let stop = ("Cancel", Look::Plain, Action::Space(Act::StopMaking));
        p.card(r, &making.name, &making.text, ("", DIM), Action::Nothing, stop);
        let bar = Rect::new(r.x + pad, r.bottom() - p.u(16.0), r.w - 2 * pad, p.u(4.0));
        p.c.round(bar, bar.h / 2, LINE);
        p.c.round(Rect::new(bar.x, bar.y, bar.w * making.part.min(1000) as i32 / 1000, bar.h), bar.h / 2, MINT);
        r.bottom() + p.u(10.0)
    }

    pub(super) fn paint_space(&mut self, p: &mut Painter, area: Rect) {
        let Some(space) = self.library.space(&self.space).cloned() else {
            self.screen = Screen::Library;
            return;
        };
        let open = Action::Space(Act::Open(space.name.clone()));
        let buttons = vec![("Open", Look::Primary, open), ("More", Look::Plain, Action::Pick(Pick::Space))];
        let place = p.header(area, &space.name, true, buttons);
        let pad = p.u(16.0);
        let runs = self.uses(&space.name);
        let has_desktop = self.desktops.contains(&space.name);
        Self::scrolled(p, &mut self.list, place, |p, at| {
            let mut y = at.y;
            let line = p.u(58.0);
            let mut row = |p: &mut Painter, label: &str, value: &str, action: Option<Action>| {
                p.row(Rect::new(at.x, y, at.w, line), label, value, action);
                y += line;
            };
            row(p, "Name", &space.name, Some(Action::Ask(Then::SpaceName)));
            row(p, "Made from", &space.source, None);
            let user = if space.user.is_empty() { "root" } else { &space.user };
            row(p, "User", user, Some(Action::Ask(Then::SpaceUser)));
            let shell = match &space.shell[..] {
                [] => "The shell of the user".to_owned(),
                [_, _, command] => command.clone(),
                all => all.join(" "),
            };
            row(p, "Starts with", &shell, Some(Action::Ask(Then::SpaceShell)));
            let show = |show: fn(String) -> Show| Some(Action::Show(show(space.name.clone())));
            row(p, "Desktop", if has_desktop { "Running" } else { desktop_label(&space.desktop) }, show(Show::Desktop));
            row(p, "Apps", "Show", show(Show::Programs));
            if !space.service.is_empty() {
                let service = Action::Space(Act::Service(space.name.clone()));
                row(p, "Run its service", &space.service.join(" "), Some(service));
            }
            row(p, "Programs", if runs { "Running" } else { "None" }, None);
            let text = format!(
                "In any space, 'on {} COMMAND' runs a command of this one, in the same terminal and with the same pipes. \
                 The folder /shared is the same everywhere. Its programs have the rights of this app, so a space keeps \
                 things tidy, but it does not lock anybody in.",
                space.name
            );
            let r = Rect::new(at.x + pad, y + p.u(14.0), at.w - 2 * pad, p.u(400.0));
            y += p.c.paragraph(&text, r, p.u(13.0), DIM) + p.u(32.0);
            y - at.y
        });
    }

    pub(super) fn paint_rights(&mut self, p: &mut Painter, area: Rect) {
        let place = p.header(area, "More rights", true, Vec::new());
        let pad = p.u(16.0);
        let (rights, allowed, ways, is_open) = (self.rights, self.allowed, &self.ways, self.open_clipboard);
        Self::scrolled(p, &mut self.list, place, |p, at| {
            let inner = Rect::new(at.x + pad, at.y, at.w - 2 * pad, 0);
            let mut y = at.y + p.u(4.0);
            let text = match rights {
                Rights::App => {
                    "Programs in spaces have the rights of this app. With those of adb they can do what a computer on a \
                     cable can: install apps, change settings, see the screen and use it. In every space, 'on adb COMMAND' \
                     then runs a command of Android with them. They last until the device restarts."
                }
                Rights::Adb => {
                    "In every space, 'on adb COMMAND' runs a command of Android with the rights of adb. Agents can see and \
                     use the screen. This lasts until the device restarts."
                }
                Rights::Root => {
                    "In every space, 'on root COMMAND' runs a command of Android with all rights there are, and 'on adb' \
                     one with those of adb. Be careful with them."
                }
            };
            y += p.note(Rect::new(inner.x, y, inner.w, 0), text, if rights == Rights::App { TEXT } else { MINT });
            y += p.u(12.0);
            let line = p.u(58.0);
            let mut row = |p: &mut Painter, label: &str, value: &str, act: Option<Act>| {
                p.row(Rect::new(at.x, y, at.w, line), label, value, act.map(Action::Space));
                y += line;
            };
            if rights == Rights::App {
                row(p, "On this device alone", "Wireless debugging", Some(Act::Pair));
                row(p, "On a rooted device", "Ask for root", Some(Act::Rights(RightsWork::Root)));
            } else {
                row(p, "These rights", "Give up", Some(Act::Rights(RightsWork::Stop)));
            }
            for (label, given, work) in [
                ("Keep programs running", allowed.background, RightsWork::Background),
                ("All files of the device", allowed.files, RightsWork::Files),
                ("The screen, for agents", allowed.screen || rights != Rights::App, RightsWork::Screen),
                ("Administrator", allowed.admin, RightsWork::Admin),
            ] {
                let (value, act) = if given { ("Allowed", None) } else { ("Allow", Some(Act::Rights(work))) };
                row(p, label, value, act);
            }
            let text = "Android ends programs of apps when there are more than 32 of them, or when nobody looks at them \
                        for a while. The first of these lines turns that off, all of it only with the rights of adb. \
                        An administrator can lock the screen.";
            y += p.c.paragraph(text, Rect::new(inner.x, y + p.u(12.0), inner.w, p.u(200.0)), p.u(12.5), DIM);
            y += p.u(20.0);
            for way in ways.iter().filter(|_| rights == Rights::App) {
                y += p.u(14.0);
                let title = Rect::new(inner.x, y, inner.w - p.u(90.0), p.u(30.0));
                p.c.text(&way.title, title, p.u(15.5), TEXT, Align::Left);
                let copy = Rect::new(inner.right() - p.u(80.0), y - p.u(2.0), p.u(80.0), p.u(34.0));
                let command = way.command.clone();
                let act =
                    if way.secret { copy_secret(is_open, command) } else { Action::Space(Act::CopyText(command)) };
                p.button(copy, "Copy", Look::Plain, act);
                y += p.u(34.0);
                y += p.c.paragraph(&way.detail, Rect::new(inner.x, y, inner.w, p.u(200.0)), p.u(12.5), DIM);
                y += p.u(6.0);
                y += p.note(Rect::new(inner.x, y, inner.w, 0), &way.command, MINT);
            }
            y + p.u(28.0) - at.y
        });
    }

    pub(super) fn paint_agents(&mut self, p: &mut Painter, area: Rect) {
        let place = p.header(area, "Agents (MCP)", true, Vec::new());
        let pad = p.u(16.0);
        let (settings, agents, is_open) = (&self.library.settings, &self.agents, self.open_clipboard);
        let (care, choose) = self.care_row();
        Self::scrolled(p, &mut self.list, place, |p, at| {
            let mut y = at.y + p.u(4.0);
            let inner = Rect::new(at.x + pad, y, at.w - 2 * pad, 0);
            let (text, color) = match agents {
                Err(why) => (why.as_str(), AMBER),
                Ok(_) => (
                    "An agent that speaks the Model Context Protocol can use this device: run commands in every space, make \
                     new spaces, make machines and work with them, and see and use the screen, as far as the app has the \
                     rights for that. Whoever has the token can do all of it, so treat it like a password.",
                    TEXT,
                ),
            };
            y += p.note(Rect::new(inner.x, y, inner.w, 0), text, color) + p.u(10.0);
            let line = p.u(58.0);
            let mut row = |p: &mut Painter, label: &str, value: &str, action: Option<Action>| {
                p.row(Rect::new(at.x, y, at.w, line), label, value, action);
                y += line;
            };
            let on = settings.agents;
            // Stopped, or another app has the port: a touch tries again.
            let (value, turn) = match (on, agents) {
                (true, Err(_)) => ("Try again", true),
                (true, Ok(_)) => ("On", false),
                (false, _) => ("Off", true),
            };
            row(p, "Agents may connect", value, Some(Action::Space(Act::Agents(turn))));
            row(p, "To change something", care, Some(choose));
            row(p, "Agents at work", "Show", Some(Action::Agents(Oversee::Show)));
            let network = Action::Space(Act::Network(!settings.network));
            let network = if settings.network {
                network
            } else {
                Action::Confirm {
                    title: "Let other devices in?".into(),
                    text: "Everybody in the same network who has the token can then use this device. The connection is not \
                           encrypted, so only do this in a network you trust."
                        .into(),
                    yes: "Allow".into(),
                    action: Box::new(network),
                }
            };
            let from = if settings.network { "This device and the network" } else { "This device only" };
            row(p, "From", from, Some(network));
            if let (true, Ok(address)) = (on, agents) {
                if address.is_empty() {
                    row(p, "Address", "Starting", None);
                } else {
                    row(p, "Address", address, Some(Action::Space(Act::CopyText(address.clone()))));
                    row(p, "Token", "Copy", Some(copy_secret(is_open, settings.token.clone())));
                    let setup = format!(
                        "claude mcp add --transport http emupilot {address} --header \"Authorization: Bearer {}\"",
                        settings.token
                    );
                    row(p, "For Claude Code", "Copy", Some(copy_secret(is_open, setup)));
                }
            }
            let change = Action::Confirm {
                title: "Make a new token?".into(),
                text: "Agents that know the old one can no longer connect.".into(),
                yes: "New token".into(),
                action: Box::new(Action::Space(Act::Token)),
            };
            row(p, "New token", "Make", Some(change));
            let inside = "claude mcp add emupilot -- on phone mcp";
            row(p, "Claude Code in a space", "Copy", Some(Action::Space(Act::CopyText(inside.into()))));
            let text = "Agents that run in a space here need no token, because programs in spaces have the rights of the \
                        app anyway. `on phone mcp` is a server for them, and `on phone` alone lists the same tools for \
                        scripts. For those that want HTTP, EMUPILOT_MCP_URL and EMUPILOT_MCP_TOKEN are set in every space \
                        while agents may connect.";
            let r = Rect::new(inner.x, y + p.u(14.0), inner.w, p.u(200.0));
            y += p.c.paragraph(text, r, p.u(12.5), DIM) + p.u(30.0);
            y - at.y
        });
    }

    /// What is open, side by side, with the way back to the library in front.
    pub(super) fn paint_tabs(&mut self, p: &mut Painter, strip: Rect) {
        p.c.fill(strip, PANEL);
        let side = p.u(44.0);
        let is_space = self.window().is_some_and(|w| w.of.space().is_some());
        let home = Rect::new(strip.x, strip.y, side, strip.h);
        p.sign(home.inset(p.u(3.0)), "‹", 28.0, Action::Space(Act::Home));
        let mut right = strip.right();
        if is_space {
            right -= side;
            let menu = Rect::new(right, strip.y, side, strip.h);
            p.button(menu.inset(p.u(3.0)), "", Look::Flat, Action::Pick(Pick::Window));
            let dot = p.u(3.5);
            for n in -1..=1 {
                let (x, y) = (menu.x + (menu.w - dot) / 2, menu.y + (menu.h - dot) / 2 + n * p.u(7.0));
                p.c.round(Rect::new(x, y, dot, dot), dot, DIM);
            }
        }
        right -= side;
        p.sign(Rect::new(right, strip.y, side, strip.h).inset(p.u(3.0)), "+", 24.0, Action::Pick(Pick::Another));
        let place = Rect::new(home.right(), strip.y, right - home.right(), strip.h);
        self.tabs.place = place;
        let before = p.c.clip(place);
        let within = std::mem::replace(&mut p.within, place);
        let mut x = place.x - self.tabs.by.round() as i32;
        for (i, window) in self.windows.iter().enumerate() {
            let name = &window.console.name;
            let number = self.windows[..i].iter().filter(|w| w.console.name == *name).count() + 1;
            let label = if number > 1 { format!("{name} {number}") } else { name.clone() };
            let wide = (p.c.fonts.width(&label, p.u(13.5)) + p.u(26.0)).clamp(p.u(56.0), p.u(170.0));
            let r = Rect::new(x, place.y + p.u(4.0), wide, place.h - p.u(4.0));
            let front = self.front == Some(i);
            if front {
                p.c.round(Rect::new(r.x, r.y, r.w, r.h + p.u(10.0)), p.u(9.0), BG);
            } else if p.is_pressed(r) {
                p.c.round(r, p.u(9.0), RAISED);
            }
            p.c.text(&label, r.inset(p.u(6.0)), p.u(13.5), if front { TEXT } else { DIM }, Align::Center);
            p.hit(r, Action::Space(Act::Front(i)));
            x += wide + p.u(2.0);
        }
        p.within = within;
        p.c.clip(before);
        self.tabs.most = (x + self.tabs.by.round() as i32 - place.right()).max(0) as f32;
        self.tabs.by = self.tabs.by.clamp(0.0, self.tabs.most);
    }

    /// What can be done with the text that is chosen in the terminal.
    pub(super) fn paint_choosing(&mut self, p: &mut Painter, strip: Rect) {
        p.c.fill(strip, PANEL);
        self.tabs = Scroller::default();
        let chosen = self.console().and_then(|c| c.guest.terminal().chosen());
        let link =
            chosen.filter(|t| (t.starts_with("https://") || t.starts_with("http://")) && !t.contains(['\n', ' ']));
        let mut buttons = vec![("Copy", Look::Primary, Act::Copy)];
        buttons.extend(link.map(|link| ("Open", Look::Plain, Act::Browse(link))));
        buttons.extend([
            ("All", Look::Plain, Act::ChooseAll),
            ("Paste", Look::Plain, Act::Paste),
            ("Done", Look::Flat, Act::ChooseNothing),
        ]);
        let count = buttons.len() as i32;
        for (i, (label, look, act)) in buttons.into_iter().enumerate() {
            p.button(strip.inset(p.u(3.0)).column(i as i32, count).inset(p.u(2.0)), label, look, Action::Space(act));
        }
    }

    /// Two rows of keys below a terminal, near the thumbs.
    pub(super) fn paint_keys(p: &mut Painter, place: Rect, functions: bool, held: [bool; 4]) {
        p.c.fill(place, PANEL);
        let rows = if functions { &FUNCTIONS } else { &KEYS };
        for (r, row) in rows.iter().enumerate() {
            let high = place.h / 2;
            let line = Rect::new(place.x + p.u(2.0), place.y + r as i32 * high, place.w - p.u(4.0), high);
            for (i, (label, key)) in row.iter().enumerate() {
                let (on, action) = match *label {
                    "Fn" => (functions, Action::Space(Act::Functions)),
                    "Ctrl" => (held[0], Action::Modifier(0)),
                    "Alt" => (held[1], Action::Modifier(1)),
                    "Shift" => (held[2], Action::Modifier(2)),
                    _ => (false, Action::Key((*key).to_owned())),
                };
                let look = if on { Look::On } else { Look::Flat };
                p.button(line.column(i as i32, row.len() as i32).inset(p.u(1.5)), label, look, action);
            }
        }
    }
}
