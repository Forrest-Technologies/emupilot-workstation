//! Where the paths of a space are on the device, and the other way round.
//!
//! A space has a root folder somewhere in the storage of the app, and sees folders of the device in places of its own.
//! Links have to be followed here and not by the kernel, because `/bin -> /usr/bin` means the `/usr/bin` of the space.

use std::{
    ffi::{CString, OsStr},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
};

use crate::sys::{self, Errno};

/// As many as the kernel follows.
const MOST_LINKS: usize = 40;

/// A file or folder of the device that a space sees somewhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mount {
    /// Without a slash at the end, so the root is empty.
    guest: Vec<u8>,
    host: Vec<u8>,
}

/// Who asks for a path. Parts of `/proc` are different for everyone.
pub struct Asker<'a> {
    pub process: i32,
    pub thread: i32,
    /// The path, in the space, of the program that a process runs.
    pub program: &'a dyn Fn(i32) -> Option<Vec<u8>>,
}

/// What a path leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Without links, `.` and `..`. The root is `/`.
    pub guest: Vec<u8>,
    pub host: Vec<u8>,
    pub exists: bool,
    /// The kernel finds the same place when it is given the path as it was written.
    pub plain: bool,
}

impl Place {
    pub fn c_host(&self) -> CString {
        sys::c(&self.host[..])
    }

    /// Where it is on the device.
    pub fn path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.host))
    }
}

#[derive(Clone, Debug)]
pub struct Tree {
    /// The root of the space comes first.
    mounts: Vec<Mount>,
    /// What the space calls the computer it runs on. Empty for the name that the device has.
    pub name: Vec<u8>,
    /// User and group of everything that belongs to the app and was not given to anybody.
    pub owner: (u32, u32),
}

fn trimmed(path: &[u8]) -> &[u8] {
    let end = path.iter().rposition(|b| *b != b'/').map_or(0, |at| at + 1);
    &path[..end]
}

fn parts(path: &[u8]) -> impl DoubleEndedIterator<Item = &[u8]> {
    path.split(|b| *b == b'/').filter(|p| !p.is_empty() && *p != b".")
}

fn shown(path: &[u8]) -> Vec<u8> {
    if path.is_empty() { b"/".to_vec() } else { path.to_vec() }
}

/// What is left of `path` below `folder`, which is itself without a slash at the end.
fn below<'a>(path: &'a [u8], folder: &[u8]) -> Option<&'a [u8]> {
    path.strip_prefix(folder).filter(|rest| rest.is_empty() || rest[0] == b'/')
}

fn number(text: &[u8]) -> Option<i32> {
    std::str::from_utf8(text).ok()?.parse().ok().filter(|n| *n > 0)
}

/// What a link in `/proc` leads to.
enum Magic {
    Link(Vec<u8>),
    /// An open file, which may have no path at all. Only the kernel can follow this link.
    File,
}

impl Tree {
    pub fn new(root: &Path) -> std::io::Result<Self> {
        let root = root.canonicalize()?;
        let root = Mount { guest: Vec::new(), host: trimmed(root.as_os_str().as_bytes()).to_vec() };
        Ok(Self { mounts: vec![root], name: Vec::new(), owner: (0, 0) })
    }

    /// The same files for somebody who sees nothing above `guest`, which is a path without links.
    pub fn from(&self, guest: &[u8]) -> Self {
        let guest = trimmed(guest);
        let root = Mount { guest: Vec::new(), host: trimmed(&self.host_at(self.mount(guest), guest)).to_vec() };
        let inner = self.mounts.iter().filter_map(|m| {
            let rest = below(&m.guest, guest).filter(|rest| !rest.is_empty())?;
            Some(Mount { guest: rest.to_vec(), host: m.host.clone() })
        });
        Self { mounts: [root].into_iter().chain(inner).collect(), ..self.clone() }
    }

    /// Shows `host` as `guest`. The space needs a folder or file there for the entry to be listed.
    pub fn bind(&mut self, guest: &Path, host: &Path) -> std::io::Result<()> {
        // What the device itself has links for, such as /sdcard, is bound as what the links lead to.
        let host = host.canonicalize()?;
        let guest = trimmed(guest.as_os_str().as_bytes()).to_vec();
        self.mounts.retain(|m| m.guest.is_empty() || m.guest != guest);
        self.mounts.push(Mount { guest, host: trimmed(host.as_os_str().as_bytes()).to_vec() });
        Ok(())
    }

    pub fn root(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.mounts[0].host))
    }

    fn mount(&self, guest: &[u8]) -> usize {
        let fits = |(_, m): &(usize, &Mount)| below(guest, &m.guest).is_some();
        self.mounts.iter().enumerate().filter(fits).max_by_key(|(_, m)| m.guest.len()).map_or(0, |(at, _)| at)
    }

    fn host_at(&self, mount: usize, guest: &[u8]) -> Vec<u8> {
        let mount = &self.mounts[mount];
        let host = [&mount.host[..], &guest[mount.guest.len()..]].concat();
        if host.is_empty() { b"/".to_vec() } else { host }
    }

    /// Something of the device is shown at exactly this path.
    pub fn is_mount(&self, guest: &[u8]) -> bool {
        let guest = trimmed(guest);
        self.mounts.iter().any(|m| m.guest == guest)
    }

    /// Where something of the space is on the device, for a path without links.
    pub fn host(&self, guest: &[u8]) -> Vec<u8> {
        let guest = trimmed(guest);
        self.host_at(self.mount(guest), guest)
    }

    /// Whether a file on the device is one of the files that the space itself consists of.
    pub fn has(&self, host: &[u8]) -> bool {
        below(host, &self.mounts[0].host).is_some()
    }

    /// The path in the space of a file on the device, if the space can see it.
    pub fn guest(&self, host: &[u8]) -> Option<Vec<u8>> {
        let host = trimmed(host);
        let found = self.mounts.iter().filter(|m| below(host, &m.host).is_some()).max_by_key(|m| m.host.len())?;
        let guest = [&found.guest[..], &host[found.host.len()..]].concat();
        // Something else may be shown there, which hides the file.
        let same = self.host_at(self.mount(&guest), &guest);
        (trimmed(&same) == host).then(|| shown(&guest))
    }

    fn magic(&self, asker: &Asker, guest: &[u8]) -> Option<Magic> {
        let mut rest = parts(guest.strip_prefix(b"/proc/")?);
        let (first, second) = (rest.next()?, rest.next());
        let link = |text: String| Some(Magic::Link(text.into_bytes()));
        match (first, second) {
            (b"self", None) => return link(asker.process.to_string()),
            (b"thread-self", None) => return link(format!("{}/task/{}", asker.process, asker.thread)),
            _ => {}
        }
        let process = number(first)?;
        let mut what = second?;
        let mut thread = process;
        if what == b"task" {
            thread = number(rest.next()?)?;
            what = rest.next()?;
        }
        match (what, rest.next(), rest.next()) {
            (b"root", None, _) => link("/".into()),
            (b"exe", None, _) => Some(Magic::Link((asker.program)(process)?)),
            (b"cwd", None, _) => {
                Some(Magic::Link(self.guest(&sys::readlink(&sys::c(format!("/proc/{thread}/cwd"))).ok()?)?))
            }
            (b"fd", Some(file), None) if file.iter().all(u8::is_ascii_digit) => Some(Magic::File),
            _ => None,
        }
    }

    /// What a link says, as the space should read it.
    pub fn link(&self, asker: &Asker, place: &Place) -> Result<Vec<u8>, Errno> {
        match self.magic(asker, &place.guest) {
            Some(Magic::Link(to)) => Ok(to),
            Some(Magic::File) => {
                let to = sys::readlink(&place.c_host())?;
                Ok(if to.starts_with(b"/") { self.guest(&to).unwrap_or(to) } else { to })
            }
            None => sys::readlink(&place.c_host()),
        }
    }

    /// Finds what `path` leads to, seen from the folder `base`. Without `follow`, a link at its end is itself meant.
    pub fn resolve(&self, asker: &Asker, base: &[u8], path: &[u8], follow: bool) -> Result<Place, Errno> {
        if path.is_empty() {
            return Err(libc::ENOENT);
        }
        let absolute = path[0] == b'/';
        // A slash at the end asks for a folder, also behind a link.
        let follow = follow || path.ends_with(b"/") || path.ends_with(b"/.");
        let mut guest = if absolute { Vec::new() } else { trimmed(base).to_vec() };
        let start = self.mount(&guest);
        let (mut plain, mut exists, mut links) = (!absolute, true, 0);
        let mut rest: Vec<Vec<u8>> = parts(path).rev().map(<[u8]>::to_vec).collect();
        while let Some(part) = rest.pop() {
            if !exists {
                return Err(libc::ENOENT);
            }
            if part == b".." {
                plain &= !guest.is_empty();
                guest.truncate(guest.iter().rposition(|b| *b == b'/').unwrap_or(0));
                plain &= self.mount(&guest) == start;
                continue;
            }
            guest.push(b'/');
            guest.extend(&part);
            let mount = self.mount(&guest);
            plain &= mount == start;
            let last = rest.is_empty();
            if last && !follow {
                // Whoever wants the link itself also wants to know whether it is there.
                let host = self.host_at(mount, &guest);
                exists = !matches!(sys::readlink(&sys::c(&host[..])), Err(libc::ENOENT));
                break;
            }
            let to = match self.magic(asker, &guest) {
                Some(Magic::Link(to)) => {
                    plain = false;
                    to
                }
                Some(Magic::File) if last => break,
                Some(Magic::File) => {
                    let to = sys::readlink(&sys::c(self.host_at(mount, &guest)))?;
                    plain = false;
                    match self.guest(&to) {
                        Some(to) if to.starts_with(b"/") => to,
                        _ => continue,
                    }
                }
                None => match sys::readlink(&sys::c(self.host_at(mount, &guest))) {
                    Ok(to) => to,
                    Err(libc::ENOENT) => {
                        exists = false;
                        continue;
                    }
                    Err(libc::ENOTDIR) => return Err(libc::ENOTDIR),
                    Err(libc::ENAMETOOLONG) => return Err(libc::ENAMETOOLONG),
                    // It is no link, or nobody may look. The kernel says the rest.
                    Err(_) => continue,
                },
            };
            links += 1;
            if links > MOST_LINKS {
                return Err(libc::ELOOP);
            }
            if to.starts_with(b"/") {
                guest.clear();
                plain = false;
            } else {
                guest.truncate(guest.iter().rposition(|b| *b == b'/').unwrap_or(0));
            }
            rest.extend(parts(&to).rev().map(<[u8]>::to_vec));
        }
        let mut host = self.host_at(self.mount(&guest), &guest);
        if path.ends_with(b"/") && !host.ends_with(b"/") {
            host.push(b'/');
        }
        Ok(Place { guest: shown(&guest), host, exists, plain })
    }

    /// Makes sure that there is a folder at `guest`, with all those above it, and says where it is.
    pub fn make_folder(&self, guest: &[u8]) -> std::io::Result<Place> {
        let mut place = Place { guest: b"/".to_vec(), host: self.host_at(0, b""), exists: true, plain: true };
        for part in parts(guest) {
            let path = [trimmed(&place.guest), b"/", part].concat();
            place = self.find(&path, true).map_err(std::io::Error::from_raw_os_error)?;
            if !place.exists {
                std::fs::create_dir(place.path())?;
                sys::open_to_all(place.path())?;
            }
        }
        Ok(place)
    }

    /// Shows `host` as `guest`, and makes sure that folders list it.
    pub fn show(&mut self, guest: &str, host: &Path) -> std::io::Result<()> {
        let (above, name) = guest.trim_end_matches('/').rsplit_once('/').ok_or(std::io::ErrorKind::InvalidInput)?;
        let above = self.make_folder(above.as_bytes())?;
        let place = Path::new(OsStr::from_bytes(&above.host)).join(name);
        if place.symlink_metadata().is_err() {
            if host.is_dir() {
                std::fs::create_dir(&place)?;
            } else {
                std::fs::write(&place, "")?;
            }
            sys::open_to_all(&place)?;
        }
        self.bind(&Path::new(OsStr::from_bytes(&above.guest)).join(name), host)
    }

    /// The same for a path from the root, asked by nobody in particular.
    pub fn find(&self, path: &[u8], follow: bool) -> Result<Place, Errno> {
        let me = std::process::id() as i32;
        self.resolve(&Asker { process: me, thread: me, program: &|_| None }, b"/", path, follow)
    }
}

/// A path of the device as bytes.
pub fn bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().to_owned().into_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, path::PathBuf};

    struct Lab {
        dir: PathBuf,
        tree: Tree,
    }

    impl Lab {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("emupilot-tree-{name}-{}", uuid::Uuid::new_v4()));
            for folder in ["root/usr/bin", "root/etc", "root/proc", "root/home/me", "root/sdcard", "card/music"] {
                fs::create_dir_all(dir.join(folder)).unwrap();
            }
            fs::write(dir.join("root/usr/bin/sh"), "").unwrap();
            fs::write(dir.join("card/list"), "").unwrap();
            symlink("/usr/bin", dir.join("root/bin")).unwrap();
            symlink("sh", dir.join("root/usr/bin/bash")).unwrap();
            symlink("../../../../../../etc", dir.join("root/home/me/up")).unwrap();
            symlink("loop", dir.join("root/loop")).unwrap();
            symlink("/nowhere/x", dir.join("root/broken")).unwrap();
            let mut tree = Tree::new(&dir.join("root")).unwrap();
            tree.bind(Path::new("/sdcard/"), &dir.join("card")).unwrap();
            Self { dir: dir.canonicalize().unwrap(), tree }
        }

        fn find(&self, base: &str, path: &str, follow: bool) -> Result<(String, String), Errno> {
            let asker = Asker { process: 7, thread: 8, program: &|p| (p == 7).then(|| b"/usr/bin/sh".to_vec()) };
            let place = self.tree.resolve(&asker, base.as_bytes(), path.as_bytes(), follow)?;
            let host = String::from_utf8(place.host).unwrap().replace(self.dir.to_str().unwrap(), "");
            Ok((String::from_utf8(place.guest).unwrap(), host))
        }

        fn plain(&self, base: &str, path: &str) -> bool {
            let asker = Asker { process: 7, thread: 8, program: &|_| None };
            self.tree.resolve(&asker, base.as_bytes(), path.as_bytes(), true).unwrap().plain
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn pair(guest: &str, host: &str) -> Result<(String, String), Errno> {
        Ok((guest.into(), host.into()))
    }

    #[test]
    fn links_stay_in_the_space() {
        let lab = Lab::new("links");
        assert_eq!(lab.find("/", "/bin/bash", true), pair("/usr/bin/sh", "/root/usr/bin/sh"));
        assert_eq!(lab.find("/", "/bin/bash", false), pair("/usr/bin/bash", "/root/usr/bin/bash"));
        assert_eq!(lab.find("/", "/bin", false), pair("/bin", "/root/bin"));
        assert_eq!(lab.find("/", "/bin/", false), pair("/usr/bin", "/root/usr/bin/"));
        assert_eq!(lab.find("/home/me", "up/passwd", true), pair("/etc/passwd", "/root/etc/passwd"));
        assert_eq!(lab.find("/", "/../../..", true), pair("/", "/root"));
        assert_eq!(lab.find("/etc", "../../../etc/./x", true), pair("/etc/x", "/root/etc/x"));
        assert_eq!(lab.find("/", "/loop", true), Err(libc::ELOOP));
        assert_eq!(lab.find("/", "/broken", true), Err(libc::ENOENT));
        assert_eq!(lab.find("/", "/none/x", true), Err(libc::ENOENT));
        assert_eq!(lab.find("/", "/usr/bin/sh/x", true), Err(libc::ENOTDIR));
        assert_eq!(lab.find("/", "", true), Err(libc::ENOENT));
    }

    #[test]
    fn folders_of_the_device_are_where_they_were_put() {
        let lab = Lab::new("binds");
        assert_eq!(lab.find("/", "/sdcard/list", true), pair("/sdcard/list", "/card/list"));
        assert_eq!(lab.find("/sdcard/music", "../..", true), pair("/", "/root"));
        assert_eq!(lab.find("/", "/sdcardx", true), pair("/sdcardx", "/root/sdcardx"));
        let host = |path: &str| bytes(&lab.dir.join(path));
        assert_eq!(lab.tree.guest(&host("card/music")).unwrap(), b"/sdcard/music");
        assert_eq!(lab.tree.guest(&host("root")).unwrap(), b"/");
        assert_eq!(lab.tree.guest(&host("root/sdcard/hidden")), None, "the card is in front of it");
        assert_eq!(lab.tree.guest(b"/elsewhere"), None);
        assert!(lab.tree.is_mount(b"/sdcard/") && lab.tree.is_mount(b"/") && !lab.tree.is_mount(b"/etc"));
    }

    #[test]
    fn a_folder_can_become_the_root() {
        let lab = Lab::new("chroot");
        let mut tree = lab.tree.clone();
        tree.bind(Path::new("/home/me/card"), &lab.dir.join("card")).unwrap();
        let tree = tree.from(b"/home");
        let host = |path: &str| bytes(&lab.dir.join(path));
        assert_eq!(tree.find(b"/me/../../../me", true).unwrap().host, host("root/home/me"));
        assert_eq!(tree.find(b"/me/card/list", true).unwrap().host, host("card/list"));
        assert_eq!(tree.find(b"/sdcard", true).unwrap().host, host("root/home/sdcard"));
        assert_eq!(tree.guest(&host("root/etc")), None);
    }

    #[test]
    fn the_kernel_does_what_it_can_do_alone() {
        let lab = Lab::new("plain");
        assert!(lab.plain("/usr/bin", "bash") && lab.plain("/usr", "bin/../bin/sh") && lab.plain("/sdcard", "list"));
        assert!(!lab.plain("/", "bin/sh"), "a link that begins at the root");
        assert!(!lab.plain("/", "../etc"), "above the root of the space is the device");
        assert!(!lab.plain("/", "sdcard/list") && !lab.plain("/sdcard", "../etc") && !lab.plain("/", "/etc"));
    }

    #[test]
    fn proc_is_about_whoever_asks() {
        let mut lab = Lab::new("proc");
        // Any folder will do for those that are not read.
        let proc = lab.dir.join("card");
        lab.tree.bind(Path::new("/proc"), &proc).unwrap();
        assert_eq!(lab.find("/", "/proc/self", true).unwrap().0, "/proc/7");
        assert_eq!(lab.find("/", "/proc/thread-self", true).unwrap_err(), libc::ENOENT, "there is no such process");
        assert_eq!(lab.find("/", "/proc/7/exe", true), Err(libc::ENOENT));
        fs::create_dir_all(proc.join("7/fd")).unwrap();
        assert_eq!(lab.find("/", "/proc/self/exe", true), pair("/usr/bin/sh", "/root/usr/bin/sh"));
        assert_eq!(lab.find("/", "/proc/self/root/etc", true), pair("/etc", "/root/etc"));
        assert_eq!(lab.find("/", "/proc/self/fd/3", true), pair("/proc/7/fd/3", "/card/7/fd/3"));
        let asker = Asker { process: 7, thread: 7, program: &|_| Some(b"/usr/bin/sh".to_vec()) };
        let place = lab.tree.resolve(&asker, b"/", b"/proc/self/exe", false).unwrap();
        assert_eq!(lab.tree.link(&asker, &place).unwrap(), b"/usr/bin/sh");
    }
}
