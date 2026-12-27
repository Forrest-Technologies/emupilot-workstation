//! Displays of spaces in the app: desktops, and single programs that have windows.

use crate::{
    console::{Guest, Pane},
    shell::Shell,
    terminal::Terminal,
    windows::{Manager, Windows},
};
use anyhow::{Context, Result};
use emupilot_machine::{
    display::{Area, CursorShape, Display},
    keys::Key,
};
use emupilot_space::{
    desktop::{Kind, Room, command},
    pty::Start,
    space::Shelf,
};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use uuid::Uuid;

const TICK: Duration = Duration::from_millis(250);
/// How long a program without a desktop may take for its first window after it said that it is done, because many only
/// start another one. The same for the next window after the last one was closed.
const FIRST_WINDOW: Duration = Duration::from_secs(30);
const NEXT_WINDOW: Duration = Duration::from_secs(2);

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// What somebody wants to see.
pub struct Wanted<'a> {
    pub helper: &'a Path,
    pub shelf: &'a Shelf,
    pub space: &'a str,
    pub kind: Kind,
    /// What its window is called.
    pub name: &'a str,
    pub room: Room,
}

/// The picture of a display, and the windows on it.
pub struct View {
    pub display: Display,
    pub windows: Windows,
}

/// A display with everything on it. It goes on when nobody looks, until it is ended here or by its programs.
pub struct Desktop {
    pub id: Uuid,
    pub number: u32,
    pub space: String,
    pub name: String,
    /// There is only one program, which has no desktop.
    pub is_alone: bool,
    /// What the space runs for it, with a terminal in which one sees how it is installed, or why it does not start.
    shell: Shell,
    view: Mutex<Option<Arc<View>>>,
    panes: Mutex<Vec<Pane>>,
    is_watched: AtomicBool,
    is_over: AtomicBool,
    /// Which text from the clipboard of the device its programs know of.
    clip: AtomicI64,
}

impl Desktop {
    /// `used` are the numbers of displays that may not answer yet.
    pub fn start(wanted: Wanted, used: &[u32]) -> Result<Arc<Self>> {
        let Wanted { helper, shelf, space, kind, name, room } = wanted;
        let user = shelf.get(space)?.user;
        let number = shelf.reserve(space, used)?;
        let words = command(number, room, space, &user, &kind);
        // Only root may install something. The script gives its programs to the user.
        let start = Start { helper, shelf: &shelf.dir, space, user: Some("root"), folder: None, words: &words };
        let desktop = Arc::new(Self {
            id: Uuid::new_v4(),
            number,
            space: space.to_owned(),
            name: name.to_owned(),
            is_alone: matches!(kind, Kind::Alone(_)),
            shell: Shell::start(start)?,
            view: Mutex::default(),
            panes: Mutex::default(),
            is_watched: AtomicBool::new(true),
            is_over: AtomicBool::new(false),
            clip: AtomicI64::new(0),
        });
        let (cared, shelf) = (desktop.clone(), shelf.clone());
        std::thread::Builder::new().name("desktop".into()).spawn(move || {
            cared.care(&shelf, room.dots);
            *lock(&cared.view) = None;
            shelf.forget(number);
            cared.is_over.store(true, Ordering::SeqCst);
        })?;
        Ok(desktop)
    }

    /// What there is to see, once there is something.
    pub fn view(&self) -> Option<Arc<View>> {
        lock(&self.view).clone().filter(|view| !view.display.is_closed())
    }

    /// The name of its number is free again.
    pub fn is_over(&self) -> bool {
        self.is_over.load(Ordering::SeqCst)
    }

    pub fn stop(&self) {
        self.shell.stop();
    }

    /// Ends it like somebody who closes a window, so that its programs hear of it.
    pub fn hang_up(&self) {
        self.shell.hang_up();
    }

    /// Lets its programs know that there is a text on the clipboard of the device. `stamp` tells one from another.
    pub fn offer(&self, stamp: i64) {
        if let Some(view) = self.view()
            && self.clip.swap(stamp, Ordering::Relaxed) != stamp
        {
            view.display.offer();
        }
    }

    /// The text of that stamp came from here.
    pub fn knows(&self, stamp: i64) {
        self.clip.store(stamp, Ordering::Relaxed);
    }

    /// What one of its programs copied since the last call.
    pub fn take_copied(&self) -> Option<String> {
        self.with(|display| display.take_copied())
    }

    /// Whether one of its programs wants to paste what the device has on its clipboard.
    pub fn take_question(&self) -> bool {
        self.with(|display| display.take_question())
    }

    pub fn provide(&self, text: &str) {
        if let Some(view) = self.view() {
            view.display.provide(text);
        }
    }

    /// Waits for the server, prepares it, and looks after it until everything is over.
    fn care(&self, shelf: &Shelf, dots: u32) {
        let count = Arc::new(AtomicUsize::new(0));
        while self.shell.runs() {
            if shelf.picture(self.number).exists()
                && let Ok(view) = self.prepare(shelf, dots, &count)
            {
                *lock(&self.view) = Some(Arc::new(view));
                break;
            }
            sleep(TICK / 3);
        }
        let busy = shelf.note(self.number, "busy");
        let (mut had_some, mut empty_since) = (false, Instant::now());
        let mut area = [0; 4];
        while self.shell.runs() {
            if self.shell.result().is_some() {
                // What a desktop leaves behind has nothing to be on any more.
                self.shell.hang_up();
                sleep(NEXT_WINDOW);
                self.shell.stop();
            }
            if self.is_alone {
                if count.load(Ordering::Relaxed) > 0 {
                    (had_some, empty_since) = (true, Instant::now());
                }
                let patience = if had_some { NEXT_WINDOW } else { FIRST_WINDOW };
                if empty_since.elapsed() > patience {
                    let _ = fs::remove_file(&busy);
                } else if !busy.exists() {
                    let _ = fs::write(&busy, "");
                }
            }
            if self.is_watched.load(Ordering::Relaxed)
                && let Some(view) = self.view()
                && let Ok(panes) = view.windows.all()
            {
                *lock(&self.panes) = panes;
                if let Ok(Some(now)) = view.windows.area() {
                    if now[2] > area[2] || now[3] > area[3] {
                        let _ = view.windows.stretch(now);
                    }
                    area = now;
                }
            }
            sleep(TICK);
        }
    }

    /// Connects with the server. Its programs start after this, and find everything as it stays.
    fn prepare(&self, shelf: &Shelf, dots: u32, count: &Arc<AtomicUsize>) -> Result<View> {
        let socket = shelf.display(self.number);
        let windows = Windows::connect(&socket)?;
        windows.set_dots(dots)?;
        let display = Display::connect_desktop(&shelf.picture(self.number), |_| {})?;
        if self.is_alone {
            let (manager, count) = (Manager::new(&socket)?, count.clone());
            std::thread::Builder::new().name("windows".into()).spawn(move || manager.run(&count))?;
            fs::write(shelf.note(self.number, "busy"), "")?;
        }
        fs::write(shelf.note(self.number, "ready"), "").context("The space cannot be told")?;
        display.set_visible(self.is_watched.load(Ordering::Relaxed));
        Ok(View { display, windows })
    }

    /// Asks something of the server without waiting for it here.
    fn ask(&self, what: impl FnOnce(&Windows) -> Result<()> + Send + 'static) {
        if let Some(view) = self.view() {
            std::thread::spawn(move || what(&view.windows));
        }
    }

    fn with<T: Default>(&self, work: impl FnOnce(&Display) -> T) -> T {
        self.view().map_or_else(T::default, |view| work(&view.display))
    }
}

impl Guest for Desktop {
    fn terminal(&self) -> &Terminal {
        self.shell.terminal()
    }

    fn fits(&self) -> bool {
        true
    }

    fn fit(&self, rows: u16, columns: u16) {
        self.shell.fit(rows, columns);
    }

    fn result(&self) -> Option<i32> {
        self.shell.result()
    }

    fn has_display(&self) -> bool {
        self.view().is_some()
    }

    fn frame(&self) -> (Vec<u32>, usize, usize) {
        self.with(|display| {
            display.with_frame(|f| (f.read(&Area { x: 0, y: 0, w: f.width, h: f.height }), f.width, f.height))
        })
    }

    fn size(&self) -> (usize, usize) {
        self.with(|display| display.size())
    }

    fn updates(&self) -> u32 {
        self.with(|display| display.updates())
    }

    fn key(&self, key: Key, down: bool) {
        self.with(|display| display.key(key.scancode, key.extended, down));
    }

    fn takes_letters(&self) -> bool {
        true
    }

    fn letter(&self, letter: char, down: bool) {
        self.with(|display| display.letter(letter, down));
    }

    fn pointer(&self, x: usize, y: usize, buttons: u8) {
        self.with(|display| display.pointer(x, y, buttons));
    }

    fn resize(&self, width: usize, height: usize) {
        self.with(|display| {
            let (width, height) = display.fit(width, height);
            display.request_size(width, height, 0);
        });
    }

    fn watched(&self, by_somebody: bool) {
        self.is_watched.store(by_somebody, Ordering::Relaxed);
        self.with(|display| display.set_visible(by_somebody));
    }

    fn is_alone(&self) -> bool {
        self.is_alone
    }

    fn panes(&self) -> Vec<Pane> {
        lock(&self.panes).clone()
    }

    fn activate(&self, id: u32) {
        self.ask(move |windows| windows.activate(id));
    }

    fn close(&self, id: u32) {
        self.ask(move |windows| windows.close(id));
    }

    fn cursor(&self) -> Option<Arc<CursorShape>> {
        self.with(|display| display.cursor())
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;
    use crate::shell::Shells;
    use std::path::PathBuf;

    const ROOM: Room = Room { width: 640, height: 1000, dots: 120 };

    /// A folder with spaces, and the name of one with TigerVNC, IceWM and xterm. Nothing is installed for this.
    fn place() -> Option<(Shelf, String, PathBuf)> {
        let own = std::env::current_exe().ok()?;
        let helper =
            own.ancestors().skip(1).map(|folder| folder.join("emupilot-space")).find(|helper| helper.is_file());
        let (shelf, space) =
            (std::env::var_os("EMUPILOT_DESKTOP_SHELF")?, std::env::var("EMUPILOT_DESKTOP_SPACE").ok()?);
        Some((Shelf::new(shelf), space, helper?))
    }

    fn wait(what: &str, desktop: &Desktop, mut until: impl FnMut() -> bool) {
        for _ in 0..1000 {
            if until() {
                return;
            }
            sleep(Duration::from_millis(20));
        }
        panic!("It never happened: {what}\n{:?}\n{}", desktop.panes(), desktop.terminal().text());
    }

    /// Keeps what is on the display for somebody to look at.
    fn keep(desktop: &Desktop, name: &str) {
        let Some(folder) = std::env::var_os("EMUPILOT_ANDROID_PICTURES") else { return };
        let (pixels, width, height) = desktop.frame();
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        let file = fs::File::create(Path::new(&folder).join(name)).unwrap();
        let mut png = png::Encoder::new(file, width as u32, height as u32);
        png.set_color(png::ColorType::Rgb);
        png.write_header().unwrap().write_image_data(&bytes).unwrap();
    }

    #[test]
    fn programs_have_windows_that_fill_the_display() {
        let Some((shelf, space, helper)) = place() else {
            return eprintln!("EMUPILOT_DESKTOP_SHELF and EMUPILOT_DESKTOP_SPACE say where to test this.");
        };
        let typed = shelf.root(&space).join("tmp/typed");
        let _ = fs::remove_file(&typed);
        let mut shells = Shells::default();
        // The first one only starts another one, which its window belongs to.
        let words = ["sh", "-c", "xterm -u8 -e sh -c 'cat > /tmp/typed' &"].map(str::to_owned).to_vec();
        let kind = Kind::Alone(words);
        let wanted = Wanted { helper: &helper, shelf: &shelf, space: &space, kind, name: "xterm", room: ROOM };
        let desktop = shells.show(wanted).unwrap();
        wait("a window", &desktop, || desktop.panes().len() == 1);
        let pane = &desktop.panes()[0];
        assert_eq!((pane.place, &pane.program[..], pane.is_active), ([0, 0, 640, 1000], "XTerm", true));
        assert_eq!(desktop.size(), (640, 1000));
        desktop.resize(1001, 602);
        wait("another size", &desktop, || {
            desktop.size() == (1001, 602) && desktop.panes().iter().any(|pane| pane.place == [0, 0, 1001, 602])
        });
        let write = |text: &str| {
            for letter in text.chars() {
                desktop.letter(letter, true);
                desktop.letter(letter, false);
            }
        };
        write("Grüße, €5 @ Zoë: 日本 {x}\n");
        // A key by its place, with one that is held.
        for (scancode, down) in [(0x2A, true), (0x1E, true), (0x1E, false), (0x2A, false), (0x1E, true), (0x1E, false)]
        {
            desktop.key(Key { scancode, extended: false }, down);
        }
        write("\n");
        let is_there = || fs::read_to_string(&typed).is_ok_and(|text| text.ends_with("Aa\n"));
        wait("what was typed", &desktop, is_there);
        assert_eq!(fs::read_to_string(&typed).unwrap(), "Grüße, €5 @ Zoë: 日本 {x}\nAa\n");
        assert!(shelf.desktops().contains(&(desktop.number, space.clone())));
        assert_eq!(shells.names(), std::slice::from_ref(&space));
        keep(&desktop, "alone.png");
        // Closing the last window ends the program, and with it everything else.
        desktop.close(desktop.panes()[0].id);
        wait("the end", &desktop, || desktop.result() == Some(0));
        wait("nothing is left", &desktop, || shells.tidy().is_empty());
        assert!(!shelf.display(desktop.number).exists() && !shelf.note(desktop.number, "space").exists());
    }

    /// Installs what is missing, so it can take minutes. The picture is for somebody to look at.
    #[test]
    fn a_desktop_of_any_kind_starts() {
        let (Some((shelf, space, helper)), Ok(kind)) = (place(), std::env::var("EMUPILOT_DESKTOP_KIND")) else {
            return eprintln!("EMUPILOT_DESKTOP_KIND says which one to look at.");
        };
        let (mut shells, since) = (Shells::default(), Instant::now());
        let kind = match kind.strip_prefix("alone ") {
            Some(words) => Kind::Alone(words.split(' ').map(str::to_owned).collect()),
            None => Kind::parse(&kind).unwrap(),
        };
        let wanted = Wanted { helper: &helper, shelf: &shelf, space: &space, kind, name: "Desktop", room: ROOM };
        let desktop = shells.show(wanted).unwrap();
        let env = shelf.note(desktop.number, "env");
        while !(desktop.has_display() && env.exists()) {
            assert!(desktop.result().is_none(), "{}", desktop.terminal().text());
            sleep(TICK);
        }
        eprintln!("{space} has its desktop after {} s.", since.elapsed().as_secs());
        // It draws the rest when it likes.
        sleep(Duration::from_secs(15));
        keep(&desktop, &format!("{space}.png"));
        eprintln!(
            "{:#?}
{}",
            desktop.view().unwrap().windows.all().unwrap(),
            desktop.terminal().text()
        );
        desktop.hang_up();
        wait("the end", &desktop, || desktop.result().is_some());
        wait("nothing is left", &desktop, || shells.tidy().is_empty());
    }

    #[test]
    fn a_desktop_shows_programs_and_shares_the_clipboard() {
        let Some((shelf, space, helper)) = place() else { return };
        let mut shells = Shells::default();
        let kind = Kind::Small;
        let wanted = Wanted { helper: &helper, shelf: &shelf, space: &space, kind, name: "Desktop", room: ROOM };
        let desktop = shells.show(wanted).unwrap();
        wait("a picture", &desktop, || desktop.has_display() && desktop.updates() > 1);
        wait("its session", &desktop, || shelf.note(desktop.number, "env").exists());
        let mut run = |command: &str| {
            let words = ["sh", "-c", command].map(str::to_owned);
            let (user, folder) = (None, None);
            let start = Start { helper: &helper, shelf: &shelf.dir, space: &space, user, folder, words: &words };
            shells.work(start, command, 1000).unwrap()
        };
        // Both find the desktop without being told.
        let (one, two) = (run("xterm -T one -e cat"), run("xterm -T two -e cat"));
        let titles = || desktop.panes().iter().map(|pane| pane.title.clone()).collect::<Vec<_>>();
        wait("two windows", &desktop, || titles().len() == 2);
        assert_eq!(desktop.view().unwrap().windows.all().unwrap().len(), 2);
        let id = |title: &str| desktop.panes().iter().find(|pane| pane.title == title).unwrap().id;
        for title in ["one", "two", "one", "two"] {
            // Some managers get confused by somebody faster than people are.
            sleep(Duration::from_millis(300));
            desktop.activate(id(title));
            wait("it is in front", &desktop, || desktop.panes().iter().any(|p| p.is_active && p.title == title));
        }
        keep(&desktop, "desktop.png");
        // A keyboard comes and goes.
        run("xterm -T large -e cat");
        let height = || desktop.panes().iter().find(|pane| pane.title == "large").map_or(0, |pane| pane.place[3]);
        wait("a third window", &desktop, || height() > 0);
        desktop.view().unwrap().windows.maximize(id("large")).unwrap();
        wait("it is large", &desktop, || height() > 850);
        desktop.resize(640, 500);
        wait("it is smaller", &desktop, || height() < 480);
        desktop.resize(640, 1000);
        wait("it is large again", &desktop, || height() > 850);
        desktop.close(id("large"));
        wait("it is closed", &desktop, || titles().len() == 2);
        if shelf.has_program(&space, "xclip") {
            let copy = run("printf 'from here: ü' | xclip -selection clipboard; sleep 5");
            let mut copied = None;
            wait("what was copied", &desktop, || {
                copied = desktop.take_copied();
                copied.is_some()
            });
            assert_eq!(copied.as_deref(), Some("from here: ü"));
            desktop.offer(1);
            sleep(Duration::from_millis(300));
            let paste = run("xclip -selection clipboard -o");
            wait("the question", &desktop, || desktop.take_question());
            desktop.provide("to there:\n日本");
            wait("the answer", &desktop, || paste.result().is_some());
            assert_eq!(String::from_utf8(paste.take().0).unwrap(), "to there:\n日本");
            assert_eq!(desktop.take_copied(), None, "it does not come back");
            copy.stop();
        } else {
            eprintln!("Without xclip the clipboard is not tested.");
        }
        desktop.close(id("two"));
        wait("one is left", &desktop, || titles() == ["one"] && two.result().is_some());
        assert_eq!(shells.desktop_of(&space).unwrap().number, desktop.number);
        desktop.hang_up();
        wait("the end", &desktop, || desktop.result().is_some() && one.result().is_some());
        wait("nothing is left", &desktop, || shells.tidy().is_empty());
    }
}
