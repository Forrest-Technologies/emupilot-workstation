//! Desktops of spaces: displays for programs that have windows, and which programs those are.
//!
//! A display is an X server that runs in a space. All spaces see the sockets of all displays, so a program of one can be
//! on the desktop of another. The app shows what is on them.

use std::path::PathBuf;

use crate::space::Shelf;

/// What a space runs for a desktop. Its arguments are described at its beginning.
pub const SCRIPT: &str = include_str!("desktop.sh");
/// Where programs look for displays.
pub const SOCKETS: &str = "/tmp/.X11-unix";

/// What somebody wants to see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A desktop that is installed within a minute.
    Small,
    /// One like that of a computer.
    Full,
    /// The one that a command starts.
    Own(String),
    /// Only this program, which gets the whole display.
    Alone(Vec<String>),
}

impl Kind {
    /// As the settings of a space have it. None as long as nobody has chosen.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.trim() {
            "" => return None,
            "small" => Self::Small,
            "full" => Self::Full,
            command => Self::Own(command.to_owned()),
        })
    }

    fn words(&self) -> Vec<String> {
        match self {
            Self::Small => vec!["small".into()],
            Self::Full => vec!["full".into()],
            Self::Own(command) => ["own", "/bin/sh", "-c", command].map(str::to_owned).to_vec(),
            Self::Alone(words) => std::iter::once("alone".to_owned()).chain(words.iter().cloned()).collect(),
        }
    }
}

/// How large a display is, and how many of its dots make an inch, by which programs choose the size of their letters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    pub width: u32,
    pub height: u32,
    pub dots: u32,
}

/// The command that shows this in a space, for root there. `user` is whose programs they are.
pub fn command(number: u32, room: Room, space: &str, user: &str, kind: &Kind) -> Vec<String> {
    let Room { width, height, dots } = room;
    let user = if user.is_empty() { "root" } else { user };
    let size = format!("{width}x{height}");
    let words = ["/bin/sh", "-c", SCRIPT, "desktop", &number.to_string(), &size, &dots.to_string(), space, user];
    words.into_iter().map(str::to_owned).chain(kind.words()).collect()
}

/// A program with windows, as the menus of desktops have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// The name of its file, without what kind that is.
    pub id: String,
    pub name: String,
    pub about: String,
    pub words: Vec<String>,
    /// It has no window of its own and needs a terminal.
    pub terminal: bool,
}

/// Reads a file that describes a program. None for what is not meant for menus. `exists` finds programs by name.
pub fn program(id: &str, text: &str, exists: impl Fn(&str) -> bool) -> Option<Program> {
    let lines = text.lines().map(str::trim).skip_while(|line| *line != "[Desktop Entry]").skip(1);
    let lines: Vec<(&str, &str)> =
        lines.take_while(|line| !line.starts_with('[')).filter_map(|line| line.split_once('=')).collect();
    let get = |name: &str| lines.iter().find(|(key, _)| key.trim_end() == name).map(|(_, value)| value.trim_start());
    let is = |name: &str| get(name) == Some("true");
    // What is only for one desktop is in the menu of that one.
    if get("Type") != Some("Application") || is("NoDisplay") || is("Hidden") || get("OnlyShowIn").is_some() {
        return None;
    }
    let name = plain(get("Name")?);
    let mut words = words(&plain(get("Exec")?), &name);
    let needed = get("TryExec").map_or_else(|| words.first().cloned(), |program| Some(plain(program)))?;
    // Browsers made from Chromium do not start without a sandbox of which Android lets apps make only a part. They tell
    // whoever uses them that it is missing.
    const CHROMIUM: [&str; 6] = ["chromium", "google-chrome", "brave", "microsoft-edge", "vivaldi", "opera"];
    let file = words.first().and_then(|word| word.rsplit('/').next()).unwrap_or_default();
    if CHROMIUM.iter().any(|browser| file.starts_with(browser)) {
        words.insert(1, "--no-sandbox".into());
    }
    exists(&needed).then(|| Program {
        id: id.to_owned(),
        about: plain(get("Comment").or(get("GenericName")).unwrap_or_default()),
        words,
        terminal: is("Terminal"),
        name,
    })
}

/// A value without the signs that stand for others.
fn plain(value: &str) -> String {
    let mut text = String::new();
    let mut letters = value.chars();
    while let Some(letter) = letters.next() {
        match letter {
            '\\' => match letters.next() {
                Some('s') => text.push(' '),
                Some('n') => text.push('\n'),
                Some('t') => text.push('\t'),
                Some('r') => text.push('\r'),
                Some('\\') => text.push('\\'),
                Some(other) => text.extend(['\\', other]),
                None => {}
            },
            other => text.push(other),
        }
    }
    text
}

/// The words of a command. What would stand for files is left out, because none is opened.
fn words(command: &str, name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut word, mut is_quoted) = (None::<String>, false);
    let mut letters = command.chars();
    while let Some(letter) = letters.next() {
        match letter {
            '"' => {
                is_quoted = !is_quoted;
                word.get_or_insert_default();
            }
            '\\' if is_quoted => word.get_or_insert_default().extend(letters.next()),
            ' ' if !is_quoted => words.extend(word.take()),
            '%' => match letters.next() {
                Some('%') => word.get_or_insert_default().push('%'),
                Some('c') => word.get_or_insert_default().push_str(name),
                _ => {}
            },
            other => word.get_or_insert_default().push(other),
        }
    }
    words.extend(word);
    words
}

impl Shelf {
    /// The folder with the sockets, as the device sees it. Besides them there are files that say what a display is for:
    /// the space it belongs to, the variables of its session, and whether the app has seen it.
    pub fn displays(&self) -> PathBuf {
        self.dir.join(".x11")
    }

    /// Where programs connect.
    pub fn display(&self, number: u32) -> PathBuf {
        self.displays().join(format!("X{number}"))
    }

    /// Where its picture comes from.
    pub fn picture(&self, number: u32) -> PathBuf {
        self.displays().join(format!("V{number}"))
    }

    pub fn note(&self, number: u32, what: &str) -> PathBuf {
        self.displays().join(format!("{number}.{what}"))
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod inside {
    use std::{collections::BTreeMap, fs, io, os::unix::fs::PermissionsExt, os::unix::net::UnixStream};

    use anyhow::{Context, Result};

    use super::*;
    use crate::tree::Tree;

    /// What a display leaves behind when it was ended from one moment to the next.
    const NOTES: [&str; 4] = ["space", "env", "ready", "busy"];
    const MENUS: [&str; 2] = ["/usr/local/share/applications", "/usr/share/applications"];
    const PROGRAMS: [&str; 4] = ["/usr/local/bin", "/usr/bin", "/bin", "/usr/games"];

    /// Whether somebody inside finds a program by that name, or at that path.
    fn has(tree: &Tree, program: &str) -> bool {
        let is_there =
            |path: &str| tree.find(path.as_bytes(), true).is_ok_and(|place| place.exists && place.path().is_file());
        match program.starts_with('/') {
            true => is_there(program),
            false => PROGRAMS.iter().any(|folder| is_there(&format!("{folder}/{program}"))),
        }
    }

    impl Shelf {
        pub(crate) fn make_displays(&self) -> io::Result<PathBuf> {
            let folder = self.displays();
            fs::create_dir_all(&folder)?;
            // Servers insist on this.
            if folder.metadata()?.permissions().mode() & 0o7777 != 0o1777 {
                fs::set_permissions(&folder, fs::Permissions::from_mode(0o1777))?;
            }
            Ok(folder)
        }

        /// The displays that answer, and the spaces they belong to.
        pub fn desktops(&self) -> Vec<(u32, String)> {
            let files = fs::read_dir(self.displays()).into_iter().flatten().flatten();
            let names = files.filter_map(|file| file.file_name().into_string().ok());
            let numbers = names.filter_map(|name| name.strip_suffix(".space")?.parse().ok());
            let mut all: Vec<(u32, String)> = numbers
                .filter(|number| UnixStream::connect(self.display(*number)).is_ok())
                .filter_map(|number| Some((number, fs::read_to_string(self.note(number, "space")).ok()?)))
                .collect();
            all.sort();
            all
        }

        /// Finds a number for a new display, besides those that will be used in a moment.
        pub fn reserve(&self, space: &str, used: &[u32]) -> Result<u32> {
            self.make_displays()?;
            let is_free = |number: &u32| !used.contains(number) && UnixStream::connect(self.display(*number)).is_err();
            let number = (1..100).find(is_free).context("There are too many desktops.")?;
            self.forget(number);
            fs::write(self.note(number, "space"), space)?;
            Ok(number)
        }

        /// Clears away what is left of a display that is over.
        pub fn forget(&self, number: u32) {
            for file in [self.display(number), self.picture(number)] {
                let _ = fs::remove_file(file);
            }
            for what in NOTES {
                let _ = fs::remove_file(self.note(number, what));
            }
        }

        /// What programs of a space need to find a desktop: their own one, or else that of another space.
        pub(crate) fn desktop_env(&self, space: &str) -> Vec<String> {
            let all = self.desktops();
            let Some((number, _)) = all.iter().find(|(_, name)| name == space).or(all.first()) else {
                return Vec::new();
            };
            // The rest of the session is only there for those of its own space.
            let own = all.iter().any(|(_, name)| name == space);
            let text = fs::read_to_string(self.note(*number, "env")).ok().filter(|_| own).unwrap_or_default();
            std::iter::once(format!("DISPLAY=:{number}")).chain(text.lines().map(str::to_owned)).collect()
        }

        pub fn has_program(&self, space: &str, program: &str) -> bool {
            self.view(space).is_ok_and(|tree| has(&tree, program))
        }

        /// The programs of a space that have windows, by name.
        pub fn programs(&self, space: &str) -> Result<Vec<Program>> {
            let tree = self.view(space)?;
            let home = format!("{}/.local/share/applications", self.home(space)?.trim_end_matches('/'));
            // What a user has takes the place of what is there for all.
            let mut found = BTreeMap::new();
            for menu in std::iter::once(home.as_str()).chain(MENUS) {
                let Ok(place) = tree.find(menu.as_bytes(), true) else { continue };
                for file in fs::read_dir(place.path()).into_iter().flatten().flatten() {
                    let Ok(name) = file.file_name().into_string() else { continue };
                    let Some(id) = name.strip_suffix(".desktop") else { continue };
                    let Ok(place) = tree.find(format!("{menu}/{name}").as_bytes(), true) else { continue };
                    let Ok(text) = fs::read(place.path()) else { continue };
                    let text = String::from_utf8_lossy(&text);
                    found.entry(id.to_owned()).or_insert_with(|| program(id, &text, |program| has(&tree, program)));
                }
            }
            let mut all: Vec<Program> = found.into_values().flatten().collect();
            all.sort_by_key(|program| program.name.to_lowercase());
            Ok(all)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_described_by_files() {
        let text = "# A comment\n[Desktop Entry]\nType=Application\nName=Text \\sEditor\nName[de]=Texteditor\n\
                    Comment=Write things\nExec=editor --name \"%c\" \"a \\\\\"b\\\\\" 100%%\" %F\nTerminal=false\n\
                    [Desktop Action new]\nExec=other\n";
        let found = program("org.editor", text, |program| program == "editor").unwrap();
        assert_eq!((&found.name[..], &found.about[..], found.terminal), ("Text  Editor", "Write things", false));
        assert_eq!(found.words, ["editor", "--name", "Text  Editor", "a \"b\" 100%"]);
        let browser = text.replace("Exec=editor", "Exec=/usr/bin/chromium");
        let words = program("chromium", &browser, |_| true).unwrap().words;
        assert_eq!(words[..3], ["/usr/bin/chromium", "--no-sandbox", "--name"]);
        assert_eq!(program("x", text, |_| false), None, "it is not installed");
        for more in ["NoDisplay=true", "Hidden=true", "OnlyShowIn=XFCE;"] {
            let hidden = text.replace("Terminal=false", more);
            assert_eq!(program("x", &hidden, |_| true), None, "{more}");
        }
        assert_eq!(program("x", &text.replace("Application", "Link"), |_| true), None);
        let tried = text.replace("Terminal=false", "Terminal=true\nTryExec=/opt/editor");
        assert!(program("x", &tried, |program| program == "/opt/editor").unwrap().terminal);
    }

    #[test]
    fn a_desktop_is_chosen_with_a_word_or_a_command() {
        assert_eq!(Kind::parse(" "), None);
        assert_eq!(Kind::parse("small"), Some(Kind::Small));
        let kind = Kind::parse("openbox --startup x").unwrap();
        let room = Room { width: 640, height: 1384, dots: 120 };
        let words = command(3, room, "debian", "", &kind);
        assert_eq!(
            words[3..],
            ["desktop", "3", "640x1384", "120", "debian", "root", "own", "/bin/sh", "-c", "openbox --startup x"]
        );
        let words = command(3, room, "debian", "me", &Kind::Alone(vec!["xterm".into(), "-e".into()]));
        assert_eq!(words[7..], ["debian", "me", "alone", "xterm", "-e"].map(str::to_owned));
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_display_belongs_to_a_space_and_others_find_it() {
        use std::{fs, os::unix::net::UnixListener};
        let shelf = Shelf::new(std::env::temp_dir().join(format!("emupilot-displays-{}", uuid::Uuid::new_v4())));
        for name in ["one", "two"] {
            let menu = shelf.root(name).join("usr/share/applications");
            fs::create_dir_all(&menu).unwrap();
            fs::create_dir_all(shelf.root(name).join("usr/bin")).unwrap();
            fs::write(shelf.dir.join(name).join("space.json"), "{}").unwrap();
            fs::write(menu.join("b.desktop"), "[Desktop Entry]\nType=Application\nName=Bee\nExec=bee").unwrap();
            fs::write(menu.join("a.desktop"), "[Desktop Entry]\nType=Application\nName=zebra\nExec=/opt/a").unwrap();
        }
        fs::write(shelf.root("one").join("usr/bin/bee"), "").unwrap();
        fs::create_dir_all(shelf.root("one").join("opt")).unwrap();
        fs::write(shelf.root("one").join("opt/a"), "").unwrap();
        // The user has another one by the same name.
        let own = shelf.root("one").join("root/.local/share/applications");
        fs::create_dir_all(&own).unwrap();
        let text = "[Desktop Entry]\nType=Application\nName=ape\nExec=bee --mine";
        fs::write(own.join("a.desktop"), text).unwrap();
        let names: Vec<String> = shelf.programs("one").unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["ape", "Bee"]);
        assert!(shelf.programs("two").unwrap().is_empty(), "nothing of it is installed");

        assert!(shelf.desktops().is_empty() && shelf.desktop_env("one").is_empty());
        assert_eq!(shelf.reserve("one", &[]).unwrap(), 1);
        assert_eq!(shelf.reserve("two", &[1]).unwrap(), 2);
        assert!(shelf.desktops().is_empty(), "nobody answers yet");
        let _second = UnixListener::bind(shelf.display(2)).unwrap();
        fs::write(shelf.note(2, "env"), "XDG_RUNTIME_DIR=/tmp/run-0\n").unwrap();
        assert_eq!(shelf.desktops(), [(2, "two".to_owned())]);
        assert_eq!(shelf.desktop_env("one"), ["DISPLAY=:2"], "that of another space is better than none");
        assert_eq!(shelf.desktop_env("two"), ["DISPLAY=:2", "XDG_RUNTIME_DIR=/tmp/run-0"]);
        let first = UnixListener::bind(shelf.display(1)).unwrap();
        assert_eq!(shelf.desktop_env("one"), ["DISPLAY=:1"]);
        assert_eq!(shelf.reserve("one", &[]).unwrap(), 3);
        // One that was killed leaves its socket behind. Processes that other tests start may still have it open.
        unsafe { libc::shutdown(std::os::fd::AsRawFd::as_raw_fd(&first), libc::SHUT_RDWR) };
        drop(first);
        assert_eq!(shelf.reserve("two", &[]).unwrap(), 1);
        assert!(!shelf.display(1).exists());
        fs::remove_dir_all(shelf.dir).unwrap();
    }
}
