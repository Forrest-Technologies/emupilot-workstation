//! The spaces on a device, and what each of them looks like from inside.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// The device itself can be entered like a space, by this name.
pub const ANDROID: &str = "android";
/// The device again, but with the rights that `adb` has, or those of root. See `power`.
pub const POWERS: [&str; 2] = ["adb", "root"];
/// What the device can do besides running programs. See `phone`.
pub const PHONE: &str = "phone";
/// The program that leads from one space to another, as it is called in all of them.
pub const DOOR: &str = "on";

/// A folder of the device that a space sees as well.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub guest: String,
    pub host: PathBuf,
}

/// What is known about a space, besides its files. It is kept next to them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Space {
    /// The name of its folder, by which it is entered.
    #[serde(skip)]
    pub name: String,
    /// What it was made from.
    pub source: String,
    /// Who uses it when nobody says otherwise. Empty for root.
    pub user: String,
    /// What starts in a new terminal. Empty for the shell of the user.
    pub shell: Vec<String>,
    /// As `NAME=value`.
    pub env: Vec<String>,
    pub shares: Vec<Share>,
    /// The service that the image was made for. Empty when it only has a shell, which is there anyway.
    pub service: Vec<String>,
    /// The desktop that somebody chose for it. See [`crate::desktop::Kind`].
    pub desktop: String,
}

/// What all spaces have to know about the device, which only the app can find out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    /// Servers that know the addresses of names.
    pub dns: Vec<String>,
    /// Where it is, such as `Europe/Oslo`.
    pub zone: String,
    pub shares: Vec<Share>,
    pub env: Vec<String>,
}

/// The folder with all spaces.
#[derive(Clone, Debug)]
pub struct Shelf {
    pub dir: PathBuf,
}

pub fn check_name(name: &str) -> Result<()> {
    let good = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c);
    let starts = name.starts_with(|c: char| c.is_ascii_alphanumeric());
    if !starts || name.len() > 32 || !name.chars().all(good) {
        bail!("A name has up to 32 small letters, digits, dots and dashes, and begins with a letter or a digit.");
    }
    if [ANDROID, PHONE].contains(&name) || POWERS.contains(&name) {
        bail!("The device itself is called {name}.");
    }
    Ok(())
}

/// Replaces a file in one go, because others may be reading it.
fn write(path: &Path, content: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|old| old == content) {
        return Ok(());
    }
    let fresh = path.with_added_extension(format!("new-{}", std::process::id()));
    fs::write(&fresh, content)
        .and_then(|()| fs::rename(&fresh, path))
        .with_context(|| format!("{} cannot be written", path.display()))
}

impl Shelf {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn settings(&self, name: &str) -> PathBuf {
        self.dir.join(name).join("space.json")
    }

    pub fn root(&self, name: &str) -> PathBuf {
        self.dir.join(name).join("root")
    }

    /// What all spaces and the device have in common, as `/shared` in the spaces.
    pub fn shared(&self) -> PathBuf {
        self.dir.join(".shared")
    }

    pub fn get(&self, name: &str) -> Result<Space> {
        check_name(name)?;
        let missing = || match &self.list()[..] {
            [] => format!("There is no space '{name}'."),
            all => {
                let names: Vec<_> = all.iter().map(|s| &s.name[..]).collect();
                format!("There is no space '{name}'. There are: {}, {ANDROID}.", names.join(", "))
            }
        };
        let Ok(text) = fs::read(self.settings(name)) else { bail!(missing()) };
        let space: Space = serde_json::from_slice(&text).with_context(|| format!("{name} has damaged settings"))?;
        Ok(Space { name: name.into(), ..space })
    }

    /// All of them by name. One with damaged settings is listed without any, so that it can still be deleted.
    pub fn list(&self) -> Vec<Space> {
        let folders = fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let names = folders.filter_map(|f| f.file_name().into_string().ok());
        let names = names.filter(|name| check_name(name).is_ok() && self.settings(name).is_file());
        let read = |name: String| self.get(&name).unwrap_or_else(|_| Space { name, ..Space::default() });
        let mut all: Vec<Space> = names.map(read).collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    pub fn save(&self, space: &Space) -> Result<()> {
        check_name(&space.name)?;
        write(&self.settings(&space.name), &serde_json::to_vec_pretty(space)?)
    }

    /// A name no other space has: `debian`, `debian-2`.
    pub fn free_name(&self, wanted: &str) -> String {
        let stem: String = wanted.chars().take(28).collect();
        let mut names = std::iter::once(stem.clone()).chain((2..).map(|n| format!("{stem}-{n}")));
        names.find(|name| !self.dir.join(name).exists()).unwrap_or(stem)
    }

    pub fn rename(&self, name: &str, new: &str) -> Result<()> {
        check_name(new)?;
        self.get(name)?;
        if self.dir.join(new).exists() {
            bail!("There is already a space '{new}'.");
        }
        Ok(fs::rename(self.dir.join(name), self.dir.join(new))?)
    }

    pub fn device(&self) -> Device {
        let text = fs::read(self.dir.join(".device.json")).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    pub fn set_device(&self, device: &Device) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        write(&self.dir.join(".device.json"), &serde_json::to_vec_pretty(device)?)?;
        // Programs that already run look there again, for example after a change from one network to another.
        self.names(device).map(drop)
    }

    /// The file from which programs learn who knows the addresses of names.
    fn names(&self, device: &Device) -> Result<PathBuf> {
        let text = match &device.dns[..] {
            [] => fs::read_to_string("/etc/resolv.conf").ok().filter(|text| text.contains("nameserver")),
            all => Some(all.iter().map(|server| format!("nameserver {server}\n")).collect()),
        };
        let text = text.unwrap_or_else(|| "nameserver 1.1.1.1\nnameserver 8.8.8.8\n".into());
        let file = self.dir.join(".resolv.conf");
        write(&file, text.as_bytes())?;
        Ok(file)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use inside::Entry;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod inside {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, os::unix::ffi::OsStringExt, os::unix::fs::symlink, rc::Rc};

    use super::*;
    use crate::{
        desktop::SOCKETS,
        images::{self, Listener, Progress, Source},
        sys,
        tree::{self, Tree},
        unpack::{Unpacker, remove},
        users::User,
    };

    const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    /// What means something else in every space.
    const OWN: &[&str] = &[
        "PATH",
        "HOME",
        "SHELL",
        "USER",
        "LOGNAME",
        "MAIL",
        "PWD",
        "OLDPWD",
        "TMPDIR",
        "ENV",
        "BASH_ENV",
        "PS1",
        "SHLVL",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XAUTHORITY",
        "ICEAUTHORITY",
        "SESSION_MANAGER",
        "DBUS_SESSION_BUS_ADDRESS",
        "PYTHONHOME",
        "PYTHONPATH",
        "PERL5LIB",
        "GOPATH",
        "GOROOT",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "VIRTUAL_ENV",
    ];
    /// Devices that apps may use, on some devices at least. The last ones are those of graphics processors.
    const DEVICES: &[&str] = &[
        "null", "zero", "full", "random", "urandom", "tty", "ptmx", "pts", "net/tun", "fuse", "kvm", "snd", "dri",
        "ion", "dma_heap", "ashmem", "kgsl-3d0", "mali0", "dxg", "udmabuf",
    ];

    /// All that somebody needs who wants to be in a space.
    #[derive(Clone)]
    pub struct Entry {
        pub tree: Rc<Tree>,
        pub user: User,
        pub env: Vec<Vec<u8>>,
        /// The home of the user, in the space.
        pub folder: Vec<u8>,
        pub shell: Vec<Vec<u8>>,
        /// What every command begins with, when a program leads to where it runs.
        pub front: Vec<Vec<u8>>,
    }

    fn name_of(variable: &[u8]) -> &[u8] {
        variable.split(|b| *b == b'=').next().unwrap_or_default()
    }

    impl Entry {
        /// The environment of somebody who comes from another space and has one already.
        pub fn env_after(&self, before: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
            let own = |v: &Vec<u8>| OWN.iter().any(|o| o.as_bytes() == name_of(v));
            let mut env: Vec<_> = before.into_iter().filter(|v| !own(v)).collect();
            for variable in &self.env {
                if !env.iter().any(|v| name_of(v) == name_of(variable)) {
                    env.push(variable.clone());
                }
            }
            env
        }

        /// All of a command, or a shell when there is none.
        pub fn command(&self, words: &[Vec<u8>]) -> Vec<Vec<u8>> {
            let words = if words.is_empty() { &self.shell } else { words };
            self.front.iter().chain(words).cloned().collect()
        }
    }

    /// Later ones win over those before them.
    fn merged(all: impl IntoIterator<Item = String>) -> Vec<Vec<u8>> {
        let mut env: Vec<Vec<u8>> = Vec::new();
        for variable in all.into_iter().filter(|v| v.contains('=')) {
            let variable = variable.into_bytes();
            match env.iter_mut().find(|v| name_of(v) == name_of(&variable)) {
                Some(old) => *old = variable,
                None => env.push(variable),
            }
        }
        env
    }

    /// A user as `/etc/passwd` has it.
    struct Account {
        name: String,
        user: u32,
        group: u32,
        groups: Vec<u32>,
        home: String,
        shell: String,
    }

    fn read(tree: &Tree, guest: &str) -> String {
        let place = tree.find(guest.as_bytes(), true).ok();
        let text = place.and_then(|p| fs::read(OsStr::from_bytes(&p.host)).ok()).unwrap_or_default();
        String::from_utf8_lossy(&text).into_owned()
    }

    /// Finds a user by name or number, with a group behind a colon if it is another one than usual.
    fn account(tree: &Tree, wanted: &str) -> Result<Account> {
        let (name, group) = wanted.split_once(':').map_or((wanted, None), |(user, group)| (user, Some(group)));
        let name = if name.is_empty() { "root" } else { name };
        let text = read(tree, "/etc/passwd");
        let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split(':').collect()).collect();
        let line = lines.iter().find(|l| l.len() >= 7 && (l[0] == name || l[2] == name));
        let text = read(tree, "/etc/group");
        let all: Vec<Vec<&str>> =
            text.lines().map(|l| l.split(':').collect()).filter(|l: &Vec<_>| l.len() >= 4).collect();
        let mut account = match line {
            Some(l) => Account {
                name: l[0].into(),
                user: l[2].parse().unwrap_or(0),
                group: l[3].parse().unwrap_or(0),
                groups: Vec::new(),
                home: l[5].into(),
                shell: l[6].into(),
            },
            None => {
                let user = if name == "root" { Ok(0) } else { name.parse() };
                let user = user.ok().with_context(|| format!("There is no user '{name}'."))?;
                let home = if user == 0 { "/root" } else { "/" };
                let (home, shell) = (home.into(), String::new());
                Account { name: name.into(), user, group: user, groups: Vec::new(), home, shell }
            }
        };
        if let Some(group) = group {
            let line = all.iter().find(|l| l[0] == group);
            let number = line.map_or(group, |l| l[2]).parse().ok();
            account.group = number.with_context(|| format!("There is no group '{group}'."))?;
        }
        let member = |l: &&Vec<&str>| l[3].split(',').any(|m| m == account.name);
        let mut groups: Vec<u32> = all.iter().filter(member).filter_map(|l| l[2].parse().ok()).collect();
        groups.insert(0, account.group);
        groups.dedup();
        account.groups = groups;
        Ok(account)
    }

    /// What Android does not let apps read, as text that programs can live with.
    fn stand_ins() -> Vec<(&'static str, String)> {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) };
        let up = time.tv_sec;
        let started = std::time::UNIX_EPOCH.elapsed().map_or(0, |now| now.as_secs() as i64) - up;
        // Everything was idle all the time, in hundredths of a second.
        let cpu = |name: String, cores: i64| format!("{name} 0 0 0 {} 0 0 0 0 0 0\n", up * 100 * cores);
        let mut stat = cpu("cpu ".into(), cores as i64);
        stat.extend((0..cores).map(|n| cpu(format!("cpu{n}"), 1)));
        stat += &format!("intr 0\nctxt 0\nbtime {started}\nprocesses 1\nprocs_running 1\nprocs_blocked 0\n");
        let release = read_name(2).unwrap_or_else(|| "5.0.0".into());
        vec![
            ("stat", stat),
            ("loadavg", "0.00 0.00 0.00 1/100 1\n".into()),
            ("uptime", format!("{up}.00 {}.00\n", up * cores as i64)),
            ("version", format!("Linux version {release} (android) #1 SMP PREEMPT\n")),
            ("vmstat", "nr_free_pages 0\npgpgin 0\npgpgout 0\npswpin 0\npswpout 0\npgfault 0\npgmajfault 0\n".into()),
            ("filesystems", "nodev\tproc\nnodev\ttmpfs\n\text4\n\tf2fs\n".into()),
            ("sys/kernel/cap_last_cap", "40\n".into()),
            ("sys/kernel/overflowuid", "65534\n".into()),
            ("sys/kernel/overflowgid", "65534\n".into()),
            ("sys/fs/inotify/max_user_watches", "8192\n".into()),
        ]
    }

    /// One of the names that the kernel has for itself and for the device.
    fn read_name(index: usize) -> Option<String> {
        let mut names = [0u8; 6 * 65];
        (unsafe { libc::syscall(libc::SYS_uname, names.as_mut_ptr()) } == 0).then_some(())?;
        let name = &names[index * 65..][..65];
        Some(String::from_utf8_lossy(name.split(|b| *b == 0).next()?).into_owned())
    }

    impl Shelf {
        /// Makes a new space. Returns it once all of it is there.
        pub fn create(&self, name: &str, source: &str, listener: Listener) -> Result<Space> {
            check_name(name)?;
            let from = Source::parse(source)?;
            let target = self.dir.join(name);
            if target.exists() {
                bail!("There is already a space '{name}'.");
            }
            // It has a name that no space can have until it is complete.
            let work = self.dir.join(format!(".new-{name}"));
            remove(&work)?;
            fs::create_dir_all(&work)?;
            let make = || -> Result<Space> {
                let (layers, wishes) = images::fetch(&from, &work.join("layers"), listener)?;
                let size = |path: &PathBuf| path.metadata().map_or(0, |m| m.len());
                let total = layers.iter().map(size).sum();
                let mut unpacker = Unpacker::new(&work.join("root"))?;
                let mut before = 0;
                for layer in &layers {
                    let goes_on = |done| listener(Progress { what: "Unpacking", done: before + done, total });
                    unpacker.layer(layer, &goes_on)?;
                    before += size(layer);
                }
                unpacker.finish()?;
                remove(&work.join("layers"))?;
                let tree = Tree::new(&work.join("root"))?;
                if !["/bin/sh", "/system/bin/sh"].iter().any(|p| tree.find(p.as_bytes(), true).is_ok_and(|p| p.exists))
                {
                    bail!("There is no shell in it, so it cannot be used as a space.");
                }
                adapt(&tree)?;
                let space = Space {
                    name: name.into(),
                    source: source.trim().into(),
                    env: wishes.env,
                    service: if is_shell(&wishes.command) { Vec::new() } else { wishes.command },
                    ..Space::default()
                };
                fs::write(work.join("space.json"), serde_json::to_vec_pretty(&space)?)?;
                fs::rename(&work, &target)?;
                Ok(space)
            };
            make().inspect_err(|_| drop(remove(&work)))
        }

        /// Where a file is on the device that a space calls `path`, for somebody outside of it. The file does not have to
        /// be there, but its folder does. For [`ANDROID`] these are only files that all spaces see.
        pub fn place(&self, name: &str, path: &str) -> Result<PathBuf> {
            let place = self.view(name)?.find(path.as_bytes(), true).map_err(std::io::Error::from_raw_os_error);
            Ok(place.with_context(|| format!("{path} cannot be used in {name}"))?.path().into())
        }

        /// The files of a space for somebody outside of it.
        pub(crate) fn view(&self, name: &str) -> Result<Tree> {
            let (root, own) = if name == ANDROID {
                let empty = self.dir.join(".empty");
                fs::create_dir_all(&empty)?;
                (empty, Vec::new())
            } else {
                (self.root(name), self.get(name)?.shares)
            };
            self.make_shared()?;
            let mut tree = Tree::new(&root).with_context(|| format!("{name} has no files"))?;
            tree.bind(Path::new("/shared"), &self.shared())?;
            for share in self.device().shares.iter().chain(&own).filter(|share| share.host.exists()) {
                tree.bind(Path::new(&share.guest), &share.host)?;
            }
            Ok(tree)
        }

        /// The home folder of whoever usually is in a space.
        pub(crate) fn home(&self, name: &str) -> Result<String> {
            Ok(account(&self.view(name)?, &self.get(name)?.user)?.home)
        }

        pub fn delete(&self, name: &str) -> Result<()> {
            check_name(name)?;
            if !self.dir.join(name).exists() {
                bail!("There is no space '{name}'.");
            }
            // From one moment to the next, so that nothing is left of it that looks like a space.
            let gone = self.dir.join(format!(".old-{name}"));
            remove(&gone)?;
            fs::rename(self.dir.join(name), &gone)?;
            Ok(remove(&gone)?)
        }

        fn make_shared(&self) -> Result<()> {
            fs::create_dir_all(self.shared())?;
            Ok(sys::open_to_all(&self.shared())?)
        }

        /// The way into a space, or to the device itself. `door` is the program behind the word `on`.
        pub fn entry(&self, name: &str, user: Option<&str>, door: &Path) -> Result<Entry> {
            self.make_shared()?;
            match name {
                "" => {
                    let names: String =
                        self.list().iter().map(|s| format!("\n  {:<16} {}", s.name, s.source)).collect();
                    let [adb, root] = POWERS;
                    bail!(
                        "{DOOR} [-u USER] SPACE [COMMAND]\n\n  {ANDROID:<16} this device\n  {adb:<16} this device, with \
                         the rights of adb\n  {root:<16} this device, with all rights if it was opened up\n  {PHONE:<16} \
                         what this device can do besides: its screen, sensors, notifications, ...{names}"
                    )
                }
                ANDROID => self.device_entry(user, door),
                name if name == PHONE || POWERS.contains(&name) => {
                    let entry = self.device_entry(user, door)?;
                    let words: [&OsStr; 3] = [door.as_ref(), "--shelf".as_ref(), self.dir.as_ref()];
                    let rest: &[&str] = if name == PHONE { &[PHONE] } else { &["as", name] };
                    let words = words.into_iter().chain(rest.iter().map(OsStr::new));
                    let front = words.map(|w| w.as_bytes().to_vec()).collect();
                    Ok(Entry { shell: Vec::new(), front, ..entry })
                }
                name => self.space_entry(&self.get(name)?, user, door),
            }
        }

        fn device_entry(&self, user: Option<&str>, door: &Path) -> Result<Entry> {
            if user.is_some() {
                bail!("Nobody but the app itself can be used on {ANDROID}.");
            }
            // The way back has to be somewhere where programs are found.
            let tools = self.dir.join(".tools");
            fs::create_dir_all(&tools)?;
            let link = tools.join(DOOR);
            if fs::read_link(&link).ok().as_deref() != Some(door) {
                let _ = fs::remove_file(&link);
                symlink(door, &link)?;
            }
            let (user, group) = unsafe { (libc::getuid(), libc::getgid()) };
            let mut groups = vec![0; 256];
            let count = unsafe { libc::getgroups(groups.len() as i32, groups.as_mut_ptr()) };
            groups.truncate(count.max(0) as usize);
            let mut tree = Tree::new(Path::new("/"))?;
            tree.owner = (user, group);
            let var = |name: &str| std::env::var(name).ok();
            let path = var("PATH").unwrap_or_else(|| "/system/bin".into());
            let home = self.shared();
            let home = home.to_str().context("The folder of the app has a strange name.")?;
            let mine = [
                format!("PATH={}:{path}", tools.display()),
                format!("HOME={home}"),
                format!("TERM={}", var("TERM").unwrap_or_else(|| "xterm-256color".into())),
            ];
            let env = merged(std::env::vars().map(|(k, v)| format!("{k}={v}")).chain(self.device().env).chain(mine));
            let shell = ["/system/bin/sh", "/bin/sh"].into_iter().find(|s| Path::new(s).exists()).unwrap_or("sh");
            Ok(Entry {
                tree: Rc::new(tree),
                user: User::new(user, group, groups),
                env,
                folder: home.into(),
                shell: vec![shell.into()],
                front: Vec::new(),
            })
        }

        fn space_entry(&self, space: &Space, user: Option<&str>, door: &Path) -> Result<Entry> {
            let device = self.device();
            let mut tree =
                Tree::new(&self.root(&space.name)).with_context(|| format!("{} has no files", space.name))?;
            tree.name = space.name.clone().into_bytes();
            self.furnish(&mut tree, space, &device, door)?;
            let account = account(&tree, user.unwrap_or(&space.user))?;
            let runs = |path: &str| {
                let place = tree.find(path.as_bytes(), true).ok().filter(|p| p.exists);
                place.is_some_and(|p| sys::can(&p.c_host(), libc::X_OK))
            };
            let shell = [&account.shell[..], "/bin/bash", "/bin/ash", "/bin/sh", "/system/bin/sh"]
                .into_iter()
                .find(|s| !s.is_empty() && runs(s));
            let shell = shell.unwrap_or("/bin/sh");
            let default = [
                format!("PATH={PATH}"),
                "LANG=C.UTF-8".into(),
                "TERM=xterm-256color".into(),
                "COLORTERM=truecolor".into(),
                // Programs made with Electron do not start with it, because Android does not let apps make namespaces.
                "ELECTRON_DISABLE_SANDBOX=1".into(),
            ];
            let mine = [
                format!("HOME={}", account.home),
                format!("USER={}", account.name),
                format!("LOGNAME={}", account.name),
                format!("SHELL={shell}"),
            ];
            let zone = (!device.zone.is_empty()).then(|| format!("TZ={}", device.zone));
            let desktop = self.desktop_env(&space.name);
            let env = default.into_iter().chain(mine).chain(zone).chain(desktop).chain(device.env);
            let env = env.chain(space.env.iter().cloned());
            let mut env = merged(env);
            // Some images have their programs elsewhere, and the way out has to be found there as well.
            let path = env.iter_mut().find(|v| name_of(v) == b"PATH");
            if let Some(path) = path.filter(|p| !p[5..].split(|b| *b == b':').any(|f| f == b"/usr/local/bin")) {
                path.extend(b":/usr/local/bin");
            }
            let shell = if space.shell.is_empty() { vec![shell.into(), "-l".into()] } else { space.shell.clone() };
            Ok(Entry {
                user: User::new(account.user, account.group, account.groups),
                env,
                folder: account.home.into_bytes(),
                shell: shell.into_iter().map(String::into_bytes).collect(),
                front: Vec::new(),
                tree: Rc::new(tree),
            })
        }

        /// Puts everything into a space that does not come with an image.
        fn furnish(&self, tree: &mut Tree, space: &Space, device: &Device, door: &Path) -> Result<()> {
            use std::os::unix::fs::PermissionsExt;
            for folder in ["/tmp", "/dev/shm", "/run/lock", "/var/tmp"] {
                let place = tree.make_folder(folder.as_bytes())?;
                let path = Path::new(OsStr::from_bytes(&place.host));
                if path.metadata()?.permissions().mode() & 0o7777 != 0o1777 {
                    fs::set_permissions(path, fs::Permissions::from_mode(0o1777))?;
                }
            }
            let dev = tree.make_folder(b"/dev")?;
            let dev = PathBuf::from(OsStr::from_bytes(&dev.host));
            let links = [("fd", ""), ("stdin", "/0"), ("stdout", "/1"), ("stderr", "/2")];
            for (name, file) in links {
                if dev.join(name).symlink_metadata().is_err() {
                    symlink(format!("/proc/self/fd{file}"), dev.join(name))?;
                }
            }
            for name in DEVICES {
                let host = Path::new("/dev").join(name);
                if host.exists() && (host.is_dir() || sys::can(&sys::c(tree::bytes(&host)), libc::R_OK)) {
                    tree.show(&format!("/dev/{name}"), &host)?;
                }
            }
            for folder in ["/proc", "/sys"] {
                tree.show(folder, Path::new(folder))?;
            }
            for (name, text) in stand_ins() {
                let real = Path::new("/proc").join(name);
                if fs::File::open(&real).is_ok() {
                    continue;
                }
                let file = self.dir.join(".proc").join(name.replace('/', "-"));
                fs::create_dir_all(self.dir.join(".proc"))?;
                write(&file, text.as_bytes())?;
                sys::open_to_all(&file)?;
                // The folder is one of the kernel, which lists it already or never will.
                tree.bind(&real, &file)?;
            }
            // What the device protects itself with is nothing for programs that would try to set it up.
            let selinux = Path::new("/sys/fs/selinux");
            if selinux.exists() {
                fs::create_dir_all(self.dir.join(".empty"))?;
                tree.bind(selinux, &self.dir.join(".empty"))?;
            }

            let names = self.names(device)?;
            sys::open_to_all(&names)?;
            tree.show("/etc/resolv.conf", &names)?;
            let etc = tree.make_folder(b"/etc")?;
            let etc = Path::new(OsStr::from_bytes(&etc.host));
            let hosts = format!("127.0.0.1 localhost {0}\n::1 localhost ip6-localhost {0}\n", space.name);
            for (name, text) in [("hosts", hosts), ("hostname", format!("{}\n", space.name))] {
                if etc.join(name).symlink_metadata().is_err() {
                    fs::write(etc.join(name), text)?;
                    sys::open_to_all(&etc.join(name))?;
                }
            }

            // Small images know no time zones. A package that has all of them replaces this one.
            let path = format!("/usr/share/zoneinfo/{}", device.zone);
            if !device.zone.is_empty()
                && !tree.find(path.as_bytes(), true).is_ok_and(|place| place.exists)
                && let Some(zone) = ZONES.iter().find_map(|all| zone(&fs::read(all).ok()?, &device.zone))
                && let Some((above, name)) = path.rsplit_once('/')
            {
                let above = tree.make_folder(above.as_bytes())?;
                let file = above.path().join(name);
                fs::write(&file, zone)?;
                sys::open_to_all(&file)?;
            }

            tree.show(&format!("/usr/local/bin/{DOOR}"), door)?;
            tree.show("/shared", &self.shared())?;
            tree.show(SOCKETS, &self.make_displays()?)?;
            for share in device.shares.iter().chain(&space.shares) {
                // A card may have been taken out, which is no reason to stay outside.
                if share.host.exists() {
                    tree.show(&share.guest, &share.host)?;
                }
            }
            Ok(())
        }
    }

    /// Where Android keeps the time zones, all in one file.
    const ZONES: [&str; 2] = ["/apex/com.android.tzdata/etc/tz/tzdata", "/system/usr/share/zoneinfo/tzdata"];

    /// Finds one of them, in the form that everybody else has in a file of its own.
    fn zone(all: &[u8], name: &str) -> Option<Vec<u8>> {
        let number = |at: usize| Some(u32::from_be_bytes(all.get(at..at + 4)?.try_into().ok()?) as usize);
        // A version, and where the list and the zones begin. In the list are names, places and lengths.
        let (list, zones) = (number(12)?, number(16)?);
        let mut entries = all.get(list..zones)?.as_chunks::<52>().0.iter();
        let at = entries.position(|e| e[..40].split(|b| *b == 0).next() == Some(name.as_bytes()))? * 52 + list;
        let from = zones + number(at + 40)?;
        all.get(from..from + number(at + 44)?).map(<[u8]>::to_vec)
    }

    fn is_shell(command: &[String]) -> bool {
        const SHELLS: [&str; 6] = ["sh", "bash", "ash", "dash", "zsh", "fish"];
        matches!(command, [only] if SHELLS.contains(&only.rsplit('/').next().unwrap_or_default()))
    }

    /// Changes settings that would keep the programs of an image from working in a space.
    fn adapt(tree: &Tree) -> Result<()> {
        // It would only reach the files that a space has where the device has them, and refuses to go on without this
        // protection. Containers turn it off as well.
        let Some(place) = tree.find(b"/etc/pacman.conf", true).ok().filter(|place| place.exists) else { return Ok(()) };
        let path = Path::new(OsStr::from_bytes(&place.host));
        let old = fs::read_to_string(path)?;
        let is_sandbox = |line: &str| ["#DisableSandbox", "#DisableSandboxFilesystem"].contains(&line.trim());
        let new = old.lines().map(|line| if is_sandbox(line) { &line.trim()[1..] } else { line });
        let new = new.collect::<Vec<_>>().join("\n") + "\n";
        if new != old {
            fs::write(path, new)?;
        }
        Ok(())
    }

    /// A word of a command line as bytes.
    pub fn word(text: std::ffi::OsString) -> Vec<u8> {
        text.into_vec()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        struct Lab(Shelf);

        impl Lab {
            fn new(name: &str) -> Self {
                let dir = std::env::temp_dir().join(format!("emupilot-shelf-{name}-{}", uuid::Uuid::new_v4()));
                let root = dir.join("one/root");
                for folder in ["etc", "bin", "home/me"] {
                    fs::create_dir_all(root.join(folder)).unwrap();
                }
                fs::write(
                    root.join("etc/passwd"),
                    "root:x:0:0:root:/root:/bin/sh\nme:x:1000:1000::/home/me:/bin/fish\n",
                )
                .unwrap();
                fs::write(root.join("etc/group"), "root:x:0:\nwheel:x:10:me,you\nme:x:1000:\nwww:x:33:you\n").unwrap();
                symlink("/run/systemd/resolve/stub-resolv.conf", root.join("etc/resolv.conf")).unwrap();
                fs::write(dir.join("one/space.json"), r#"{"source": "debian", "env": ["PATH=/x", "A=b"]}"#).unwrap();
                Self(Shelf::new(dir))
            }

            fn entry(&self, user: Option<&str>) -> Result<Entry> {
                self.0.entry("one", user, Path::new("/bin/sh"))
            }
        }

        impl Drop for Lab {
            fn drop(&mut self) {
                let _ = remove(&self.0.dir);
            }
        }

        #[test]
        fn files_are_found_from_outside() {
            let lab = Lab::new("place");
            let shelf = &lab.0;
            let card = shelf.dir.join("card");
            fs::create_dir_all(card.join("Download")).unwrap();
            fs::create_dir_all(shelf.shared()).unwrap();
            let shares = vec![Share { guest: "/sdcard".into(), host: card.clone() }];
            shelf.set_device(&Device { shares, ..shelf.device() }).unwrap();
            let root = shelf.root("one").canonicalize().unwrap();
            for (link, to) in [("a", "/home/me"), ("b", "/shared/x"), ("c", "../../../..")] {
                symlink(to, root.join(link)).unwrap();
            }
            symlink("/etc/passwd", shelf.shared().join("sly")).unwrap();
            let shared = shelf.shared().canonicalize().unwrap();
            let is =
                |name: &str, path: &str, host: PathBuf| assert_eq!(shelf.place(name, path).unwrap(), host, "{path}");
            is("one", "/etc/passwd", root.join("etc/passwd"));
            is("one", "/a/new.iso", root.join("home/me/new.iso"));
            is("one", "/b", shared.join("x"));
            is("one", "/c/../../etc/passwd", root.join("etc/passwd"));
            is("one", "/shared/sly", root.join("etc/passwd"));
            is("one", "/sdcard/Download/x", card.canonicalize().unwrap().join("Download/x"));
            is(ANDROID, "/shared/y", shared.join("y"));
            assert!(shelf.place(ANDROID, "/etc/passwd").is_err() && shelf.place(ANDROID, "/shared/sly").is_err());
            assert!(shelf.place("one", "/nowhere/x").is_err() && shelf.place("two", "/etc/passwd").is_err());
        }

        #[test]
        fn a_time_zone_is_found_in_the_file_of_android() {
            let mut all = b"tzdata2026a\0".to_vec();
            let (list, zones) = (24u32, 24 + 2 * 52u32);
            [list, zones, 0].iter().for_each(|n| all.extend(n.to_be_bytes()));
            for (name, from, long) in [("Europe/Oslo", 0u32, 4u32), ("Asia/Tokyo", 4, 5)] {
                all.extend(name.bytes().chain(std::iter::repeat(0)).take(40));
                [from, long, 0].iter().for_each(|n| all.extend(n.to_be_bytes()));
            }
            all.extend(b"oslotokyo");
            assert_eq!(zone(&all, "Asia/Tokyo").unwrap(), b"tokyo");
            assert_eq!(zone(&all, "Europe/Oslo").unwrap(), b"oslo");
            assert!(zone(&all, "Europe").is_none() && zone(&all[..30], "Asia/Tokyo").is_none());
        }

        fn has(env: &[Vec<u8>], variable: &str) -> bool {
            env.iter().any(|v| v == variable.as_bytes())
        }

        #[test]
        fn users_are_those_of_the_space() {
            let lab = Lab::new("users");
            let me = lab.entry(Some("me")).unwrap();
            assert_eq!(me.user, User::new(1000, 1000, vec![1000, 10]));
            assert_eq!(me.folder, b"/home/me");
            assert_eq!(me.shell, [&b"/bin/sh"[..], b"-l"], "there is no fish in it");
            assert_eq!(lab.entry(None).unwrap().user, User::new(0, 0, vec![0]));
            assert_eq!(lab.entry(Some("33:wheel")).unwrap().user, User::new(33, 10, vec![10]));
            assert!(lab.entry(Some("nobody")).is_err() && lab.entry(Some("me:none")).is_err());
        }

        #[test]
        fn a_space_gets_what_no_image_brings() {
            let lab = Lab::new("furniture");
            let entry = lab.entry(None).unwrap();
            assert_eq!(entry.tree.find(b"/dev/null", true).unwrap().host, b"/dev/null");
            let place = entry.tree.find(b"/etc/resolv.conf", true).unwrap();
            assert!(place.host.ends_with(b"/.resolv.conf"), "the link of the image leads nowhere");
            assert_eq!(entry.tree.find(b"/usr/local/bin/on", true).unwrap().guest, b"/usr/local/bin/on");
            assert!(lab.0.root("one").join("etc/hosts").is_file());
            // Again, with everything in its place.
            lab.entry(None).unwrap();
        }

        #[test]
        fn variables_go_along_unless_they_are_about_the_space() {
            let lab = Lab::new("env");
            let entry = lab.entry(None).unwrap();
            assert!(
                has(&entry.env, "PATH=/x:/usr/local/bin") && has(&entry.env, "A=b") && has(&entry.env, "HOME=/root")
            );
            let texts = |all: &[&str]| all.iter().map(|v| v.as_bytes().to_vec()).collect::<Vec<_>>();
            let env = entry.env_after(texts(&["PATH=/y", "TERM=dumb", "MINE=1", "HOME=/home/you"]));
            assert!(
                has(&env, "PATH=/x:/usr/local/bin")
                    && has(&env, "TERM=dumb")
                    && has(&env, "MINE=1")
                    && has(&env, "HOME=/root")
            );
            assert_eq!(env.iter().filter(|v| name_of(v) == b"TERM").count(), 1);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use inside::word;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_can_be_typed_and_are_no_way_out() {
        for good in ["debian", "a", "kali-rolling", "ubuntu-24.04", "x_1"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", ".", "..", ".new-x", "-u", "Debian", "a/b", "a b", "android", "adb", "phone", &"x".repeat(33)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn settings_survive() {
        let shelf = Shelf::new(std::env::temp_dir().join(format!("emupilot-settings-{}", uuid::Uuid::new_v4())));
        let share = Share { guest: "/music".into(), host: "/sdcard/Music".into() };
        let space = Space { name: "one".into(), source: "alpine".into(), shares: vec![share], ..Space::default() };
        fs::create_dir_all(shelf.dir.join("one")).unwrap();
        fs::create_dir_all(shelf.dir.join("two")).unwrap();
        shelf.save(&space).unwrap();
        fs::write(shelf.dir.join("two/space.json"), "{").unwrap();
        assert_eq!(shelf.get("one").unwrap(), space);
        assert_eq!(shelf.list().iter().map(|s| &s.name[..]).collect::<Vec<_>>(), ["one", "two"]);
        shelf.rename("one", "three").unwrap();
        assert!(shelf.rename("three", "two").is_err() && shelf.get("one").is_err());
        assert_eq!(shelf.get("three").unwrap().source, "alpine");
        let device = Device { dns: vec!["9.9.9.9".into()], ..Device::default() };
        shelf.set_device(&device).unwrap();
        assert_eq!(shelf.device(), device);
        fs::remove_dir_all(shelf.dir).unwrap();
    }
}
