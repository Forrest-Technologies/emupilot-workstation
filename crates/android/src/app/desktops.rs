//! Desktops of spaces, and single programs that have windows: how they are chosen, opened, used and ended.

use super::{Act, Action, App, Choice, Command, Look, Painter, Pick, Then};
use crate::{
    canvas::Rect,
    console::{Console, Guest},
    model::{self, fitting},
};
use emupilot_space::desktop::{Kind, Program, Room};
use std::sync::Arc;

/// What can be done with them.
#[derive(Clone, Debug, PartialEq)]
pub enum Show {
    /// Shows the desktop of a space, or asks which one it should have.
    Desktop(String),
    /// Decides that for a space, and shows it.
    Choose(String, String),
    /// Finds out which programs of a space have windows.
    Programs(String),
    Program(String, Program),
    /// Brings a window on the display to the front.
    Pane(u32),
    ClosePane(u32),
    /// Ends the display on the screen, with everything on it.
    ShutDown,
    /// How much more a display gets than suits the screen.
    RoomFor(f32),
}

/// How much more, and what that means.
const ROOMS: [(f32, &str, &str); 3] = [
    (1.0, "As much as suits the screen", "Everything is easy to read and to touch."),
    (1.5, "Half as much again", "More fits on it, and everything is smaller."),
    (2.0, "Twice as much", "For programs that need a lot, or with a mouse."),
];

/// What a desktop is called on the page of its space.
pub(super) fn desktop_label(chosen: &str) -> &str {
    match Kind::parse(chosen) {
        None => "Choose one",
        Some(Kind::Small) => "Small",
        Some(Kind::Full) => "Full",
        Some(_) => chosen,
    }
}

impl App {
    /// How large a new display is, and how large the letters on it are.
    pub fn room(&self) -> Room {
        let (wide, high, dp) = self.window;
        // The bars above it take some of the window.
        let (width, height) = fitting(wide, high - (110.0 * dp) as i32, dp);
        // On a phone it has more dots than the size of the screen calls for, so letters need more of them too.
        let scale = width as f32 / (wide as f32 / dp).max(1.0);
        let more = self.library.settings.room_for;
        let side = |side: u32| (side as f32 * more) as u32 / 8 * 8;
        let dots = (96.0 * (scale * 0.7).clamp(1.0, 1.5)).round() as u32;
        Room { width: side(width), height: side(height), dots }
    }

    /// A display of a space is there to be looked at. `by_agent` leaves what is on the screen as it is.
    pub fn displayed(&mut self, space: &str, number: u32, name: &str, guest: Arc<dyn Guest>, by_agent: bool) {
        self.busy = None;
        let is_it = |console: &Console| std::ptr::addr_eq(Arc::as_ptr(&console.guest), Arc::as_ptr(&guest));
        if let Some(at) = self.windows.iter().position(|window| is_it(&window.console)) {
            if !by_agent {
                self.act_space(Act::Front(at));
            }
            return;
        }
        let window = self.window_of_display(space, number, name, guest);
        if by_agent {
            self.windows.push(window);
            self.say(&format!("An agent opened {name}."));
        } else {
            self.typing = false;
            self.add_window(window);
            self.sync_keyboard();
        }
    }

    /// The number of the display on the screen, if that is one of a space.
    pub fn front_display(&self) -> Option<u32> {
        self.window().and_then(|window| window.of.display()).map(|(_, number)| number)
    }

    pub(super) fn ask_desktop(&self) -> (&'static str, &'static str, String) {
        let chosen = self.library.space(&self.space).map(|space| space.desktop.clone()).unwrap_or_default();
        let own = matches!(Kind::parse(&chosen), Some(Kind::Own(_)));
        (
            "Your own desktop",
            "The command that starts it, such as startlxqt, openbox-session or i3. Install it in the space first. \
             What shows the picture is installed by itself.",
            if own { chosen } else { String::new() },
        )
    }

    pub(super) fn pick_desktop(&self, pick: Pick) -> Option<(String, Vec<Choice>)> {
        let option = |label: &str, detail: &str, show: Show| (label.to_owned(), detail.to_owned(), Action::Show(show));
        let sheet = |label: &str, detail: &str, pick: Pick| (label.to_owned(), detail.to_owned(), Action::Pick(pick));
        Some(match pick {
            Pick::Desktop => {
                let choose = |kind: &str| Show::Choose(self.space.clone(), kind.into());
                let options = vec![
                    option("Small", "A panel, a menu and windows for fingers. 400 MB.", choose("small")),
                    option("Full", "Xfce, as on a computer. 600 MB, and more memory.", choose("full")),
                    (
                        "Your own".to_owned(),
                        "Whatever a command of the space starts.".to_owned(),
                        Action::Ask(Then::SpaceDesktop),
                    ),
                ];
                ("Which desktop?".into(), options)
            }
            Pick::Room => {
                let now = self.console()?.room_for;
                let mark = |on: bool, text: &str| if on { format!("\t{text}") } else { text.to_owned() };
                let options = ROOMS.map(|(room_for, label, detail)| {
                    option(&mark(room_for == now, label), detail, Show::RoomFor(room_for))
                });
                ("Room for windows".into(), options.to_vec())
            }
            Pick::Panes => {
                let window = self.window()?;
                let (space, _) = window.of.display()?;
                let panes = window.console.guest.panes();
                let active = panes.iter().find(|pane| pane.is_active).map(|pane| pane.id);
                let title = |title: &str| if title.is_empty() { "Without a name".to_owned() } else { title.to_owned() };
                let mut options: Vec<Choice> = panes
                    .iter()
                    .map(|pane| {
                        let label = title(&pane.title);
                        let label = if pane.is_active { format!("\t{label}") } else { label };
                        let hidden = if pane.is_hidden { ", hidden" } else { "" };
                        option(&label, &format!("{}{hidden}", pane.program), Show::Pane(pane.id))
                    })
                    .collect();
                options.extend(
                    active.map(|id| {
                        option("Close the one in front", "Like its own button for that.", Show::ClosePane(id))
                    }),
                );
                options.push(option("Open a program", "One that is installed here.", Show::Programs(space.to_owned())));
                (if panes.is_empty() { "No windows are open" } else { "Windows" }.into(), options)
            }
            Pick::Window => {
                let window = self.window()?;
                let (space, _) = window.of.display()?;
                let (console, is_alone) = (&window.console, window.is_alone);
                let mut options = Vec::new();
                if console.graphics {
                    options.push(sheet("Windows", "Which there are, and which is in front.", Pick::Panes));
                    options.push(sheet("Room for windows", "More of it makes everything smaller.", Pick::Room));
                    options.push((
                        "Type what is copied".to_owned(),
                        "Pasting as programs do it works as well.".to_owned(),
                        Action::Space(Act::Paste),
                    ));
                } else {
                    options.push((
                        "Choose text".to_owned(),
                        "Or hold a finger on a word.".to_owned(),
                        Action::Space(Act::ChooseAll),
                    ));
                }
                options.push(option("Open a program", "One that is installed here.", Show::Programs(space.to_owned())));
                options.push(("Hide all bars".to_owned(), String::new(), Action::ToggleBars));
                let end = |title: &str, yes: &str| Action::Confirm {
                    title: title.into(),
                    text: "Its programs end at once. What they have not saved is lost.".into(),
                    yes: yes.into(),
                    action: Box::new(Action::Show(Show::ShutDown)),
                };
                if console.guest.result().is_some() {
                    options.push(("Close".to_owned(), String::new(), Action::Space(Act::CloseWindow)));
                } else if is_alone {
                    let active = console.guest.panes().into_iter().find(|pane| pane.is_active);
                    options
                        .extend(active.map(|pane| {
                            option("Close", "The program may ask what to save.", Show::ClosePane(pane.id))
                        }));
                    let title = format!("End {}?", console.name);
                    options.push(("End it now".to_owned(), "Without asking it.".to_owned(), end(&title, "End")));
                } else {
                    options.push((
                        "Close".to_owned(),
                        "The desktop goes on, and the page of the space shows it again.".to_owned(),
                        Action::Space(Act::CloseWindow),
                    ));
                    options.push((
                        "Shut it down".to_owned(),
                        "With everything that is open on it.".to_owned(),
                        end("Shut this desktop down?", "Shut down"),
                    ));
                }
                (console.name.clone(), options)
            }
            _ => return None,
        })
    }

    pub(super) fn act_show(&mut self, show: Show) {
        self.sheet = None;
        match show {
            Show::Desktop(name) => {
                self.space.clone_from(&name);
                let kind = self.library.space(&name).and_then(|space| Kind::parse(&space.desktop));
                // One that an agent opened is there already, whatever it is.
                let is_there = self.desktops.contains(&name);
                match kind.or(is_there.then_some(Kind::Small)) {
                    Some(kind) => {
                        let room = self.room();
                        self.commands.push(Command::Desktop { space: name, kind, room });
                    }
                    None => self.pick(Pick::Desktop),
                }
            }
            Show::Choose(name, desktop) => {
                let chosen = self.library.shelf.get(&name).and_then(|space| {
                    self.library.shelf.save(&emupilot_space::space::Space { desktop: desktop.clone(), ..space })
                });
                if let Err(e) = chosen {
                    return self.message("That did not work", &format!("{e:#}"));
                }
                self.library.look();
                self.act_show(Show::Desktop(name));
            }
            Show::Programs(name) => {
                self.busy = Some("Looking for programs".into());
                self.commands.push(Command::Programs(name));
            }
            Show::Program(space, program) => {
                let room = self.room();
                self.commands.push(Command::Program { space, program, room });
            }
            Show::Pane(id) => {
                if let Some(console) = self.console() {
                    console.guest.activate(id);
                }
            }
            Show::ClosePane(id) => {
                if let Some(console) = self.console() {
                    console.guest.close(id);
                }
            }
            Show::ShutDown => {
                let front = self.front_display();
                if let (Some(at), Some(number)) = (self.front, front) {
                    self.commands.push(Command::ShutDown(number));
                    self.close_window(at);
                }
            }
            Show::RoomFor(room_for) => {
                self.library.settings.room_for = room_for;
                self.library.save();
                self.windows.iter_mut().for_each(|window| window.console.give_room(room_for));
            }
        }
    }

    /// The programs of a space that have windows were found.
    pub(super) fn found_programs(&mut self, space: &str, programs: Vec<Program>) {
        if programs.is_empty() {
            let text = "No program with windows is installed here. On Debian, 'apt install firefox-esr' is one way to get \
                        one, for example. A desktop brings some of its own.";
            return self.message("None yet", text);
        }
        let options = programs.into_iter().map(|program| {
            let detail = if program.about.is_empty() { program.words.join(" ") } else { program.about.clone() };
            (program.name.clone(), detail, Action::Show(Show::Program(space.to_owned(), program)))
        });
        self.options = Default::default();
        self.sheet = Some(super::Sheet::Choice { title: format!("Programs in {space}"), options: options.collect() });
    }

    /// The buttons above a display. Gives their place, which may use several rows on a narrow screen.
    pub(super) fn paint_display_bar(p: &mut Painter, console: &Console, area: Rect, typing: bool, keys: bool) -> Rect {
        let on = |on: bool| if on { Look::On } else { Look::Flat };
        let buttons: [(&str, Look, Action); 7] = [
            ("Apps", Look::Flat, Action::Pick(Pick::Panes)),
            ("Type", on(typing), Action::ToggleKeyboard),
            ("Keys", on(keys), Action::ToggleKeys),
            (if console.graphics { "Log" } else { "Screen" }, Look::Flat, Action::ToggleMode),
            (if console.is_pad() { "Pad" } else { "Touch" }, Look::Flat, Action::TogglePad),
            (&console.zoom_label(), Look::Flat, Action::NextZoom),
            ("Hide", Look::Flat, Action::ToggleBars),
        ];
        let slots = buttons
            .into_iter()
            .map(|(label, look, action)| {
                let is_there = match action {
                    Action::TogglePad | Action::NextZoom => console.graphics,
                    // Until there is a picture, there is nothing to go to.
                    Action::ToggleMode => console.guest.has_display(),
                    _ => true,
                };
                if is_there { Some((label, look, action)) } else { None }
            })
            .collect();
        p.toolbar(area, slots)
    }

    /// Whether the picture follows the screen, for which more room can be chosen.
    pub(super) fn has_room(console: &Console) -> bool {
        console.graphics && console.matches
    }
}

/// The room that somebody chose for displays, or the usual one.
pub(super) fn settle(console: &mut Console, settings: &model::Settings) {
    if console.matches {
        console.room_for = settings.room_for;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{
            Report, Screen, Sheet,
            tests::{Phone, save, space},
        },
        console::{Pane, tests::Fake},
    };
    use std::{sync::atomic::Ordering, time::Duration};

    fn pane(id: u32, title: &str, is_active: bool) -> Pane {
        let (title, program) = (title.to_owned(), title.split(' ').next().unwrap_or_default().to_owned());
        Pane { id, title, program, place: [0; 4], is_active, is_hidden: false }
    }

    fn program(name: &str, terminal: bool) -> Program {
        let (id, words) = (name.to_lowercase(), vec![name.to_lowercase()]);
        Program { id, name: name.into(), about: format!("What {name} does"), words, terminal }
    }

    fn labels(phone: &Phone) -> Vec<String> {
        let Some(Sheet::Choice { options, .. }) = &phone.app.sheet else { return Vec::new() };
        options.iter().map(|(label, ..)| label.clone()).collect()
    }

    #[test]
    fn a_desktop_is_chosen_once_and_goes_on_without_its_window() {
        let mut phone = Phone::new();
        space(&mut phone, "debian");
        phone.tap(Action::Space(Act::Show("debian".into())));
        phone.draw();
        phone.tap(Action::Show(Show::Desktop("debian".into())));
        assert_eq!(labels(&phone), ["Small", "Full", "Your own"]);
        phone.tap(Action::Ask(Then::SpaceDesktop));
        phone.write("startlxqt");
        phone.tap(Action::Accept);
        let room = phone.app.room();
        assert_eq!((room.width, room.height % 8, room.dots), (640, 0, 110));
        let own = |text: &str| Kind::Own(text.into());
        let start = |kind: Kind| Command::Desktop { space: "debian".into(), kind, room };
        let commands = |phone: &mut Phone| {
            let all = phone.app.take_commands().into_iter();
            all.filter(|command| !matches!(command, Command::Keyboard(_))).collect::<Vec<_>>()
        };
        assert_eq!(commands(&mut phone), [start(own("startlxqt"))]);
        assert_eq!(phone.app.library.shelf.get("debian").unwrap().desktop, "startlxqt");
        phone.draw();
        phone.tap(Action::Show(Show::Desktop("debian".into())));
        assert_eq!(commands(&mut phone), [start(own("startlxqt"))], "nobody is asked again");

        // First there is a log, then a picture.
        let guest = Fake::desk(false);
        guest.terminal.feed(b"Installing what a desktop needs.\r\n");
        phone.app.displayed("debian", 1, "debian desktop", guest.clone(), false);
        phone.draw();
        assert!(!phone.app.console().unwrap().graphics);
        guest.shows.store(true, Ordering::Relaxed);
        phone.app.tick(Duration::from_secs(1));
        phone.draw();
        assert!(phone.app.console().unwrap().graphics);
        assert_eq!(phone.app.front_display(), Some(1));
        guest.take();

        *guest.panes.lock().unwrap() = vec![pane(7, "xterm", false), pane(9, "Editor of texts", true)];
        phone.tap(Action::Pick(Pick::Panes));
        assert_eq!(labels(&phone), ["xterm", "\tEditor of texts", "Close the one in front", "Open a program"]);
        phone.tap(Action::Show(Show::Pane(7)));
        phone.tap(Action::Pick(Pick::Panes));
        phone.tap(Action::Show(Show::ClosePane(9)));
        assert_eq!(guest.take(), ["activate 7", "close 9"]);

        phone.tap(Action::Pick(Pick::Window));
        phone.tap(Action::Pick(Pick::Room));
        phone.tap(Action::Show(Show::RoomFor(2.0)));
        phone.draw();
        phone.app.tick(Duration::from_secs(9));
        let asked = guest.take();
        assert!(asked.iter().any(|what| what.starts_with("size 1280x")), "{asked:?}");
        assert_eq!(phone.app.room().width, 1280);

        phone.tap(Action::Pick(Pick::Window));
        phone.tap(Action::Space(Act::CloseWindow));
        assert!(phone.app.windows.is_empty() && commands(&mut phone).is_empty(), "it goes on");
        phone.app.displayed("debian", 1, "debian desktop", guest.clone(), false);
        phone.app.displayed("debian", 1, "debian desktop", guest.clone(), false);
        assert_eq!(phone.app.windows.len(), 1);
        phone.draw();
        phone.tap(Action::Pick(Pick::Window));
        let end = phone.app.hits.iter().find(|(_, a)| matches!(a, Action::Confirm { yes, .. } if yes == "Shut down"));
        phone.tap(end.unwrap().1.clone());
        phone.tap(Action::Accept);
        assert_eq!(commands(&mut phone), [Command::ShutDown(1)]);
        assert!(phone.app.windows.is_empty() && phone.app.screen == Screen::Space);
    }

    #[test]
    fn a_program_gets_a_display_of_its_own() {
        let mut phone = Phone::new();
        space(&mut phone, "debian");
        phone.tap(Action::Space(Act::Show("debian".into())));
        phone.draw();
        phone.tap(Action::Show(Show::Programs("debian".into())));
        assert!(phone.app.is_busy());
        assert_eq!(phone.app.take_commands(), [Command::Programs("debian".into())]);
        phone.app.report(Report::Programs("debian".into(), Vec::new()));
        assert!(matches!(&phone.app.sheet, Some(Sheet::Message { .. })) && !phone.app.is_busy());
        let all = vec![program("Firefox", false), program("Htop", true)];
        phone.app.report(Report::Programs("debian".into(), all.clone()));
        assert_eq!(labels(&phone), ["Firefox", "Htop"]);
        phone.draw();
        phone.tap(Action::Show(Show::Program("debian".into(), all[0].clone())));
        let (space, program, room) = ("debian".to_owned(), all[0].clone(), phone.app.room());
        assert_eq!(phone.app.take_commands(), [Command::Program { space, program, room }]);

        let guest = Fake::desk(true);
        guest.shows.store(true, Ordering::Relaxed);
        *guest.panes.lock().unwrap() = vec![pane(3, "Firefox", true)];
        phone.app.displayed("debian", 2, "Firefox", guest.clone(), false);
        phone.draw();
        guest.take();
        phone.tap(Action::Pick(Pick::Window));
        phone.tap(Action::Show(Show::ClosePane(3)));
        assert_eq!(guest.take(), ["close 3"]);
        assert_eq!(phone.app.windows.len(), 1, "it may ask what to save");
        *guest.result.lock().unwrap() = Some(0);
        phone.app.tick(Duration::from_secs(20));
        phone.app.tick(Duration::from_secs(21));
        assert!(phone.app.windows.is_empty(), "it is over, and so is its window");

        // One that an agent opens does not take the place of what is on the screen.
        phone.app.displayed("debian", 2, "Gimp", Fake::desk(true), true);
        assert!(phone.app.front.is_none() && phone.app.windows.len() == 1);
    }

    #[test]
    fn pictures_of_desktops() {
        let mut phone = Phone::new();
        space(&mut phone, "debian");
        phone.app.act(Action::Space(Act::Show("debian".into())));
        save(&mut phone, "60-space");
        phone.app.act(Action::Pick(Pick::Desktop));
        save(&mut phone, "61-which-desktop");
        phone.app.act(Action::Close);
        let guest = Fake::desk(false);
        guest.shows.store(true, Ordering::Relaxed);
        *guest.panes.lock().unwrap() = vec![pane(7, "xterm", false), pane(9, "Editor of texts", true)];
        phone.app.displayed("debian", 1, "debian desktop", guest, false);
        save(&mut phone, "62-desktop");
        phone.app.act(Action::Pick(Pick::Panes));
        save(&mut phone, "63-windows");
        phone.app.act(Action::Pick(Pick::Window));
        save(&mut phone, "64-menu");
        phone.app.act(Action::Pick(Pick::Room));
        save(&mut phone, "65-room");
        phone.app.act(Action::Close);
        phone.app.report(Report::Programs("debian".into(), vec![program("Firefox", false), program("Htop", true)]));
        save(&mut phone, "66-programs");
    }
}
