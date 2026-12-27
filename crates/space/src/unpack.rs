//! Turns the layers of an image into the folder of a space, without the rights that this usually takes.

use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs::{self, File, OpenOptions, Permissions},
    io::{ErrorKind, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use tar::EntryType;

use crate::{sys, tree::Tree};

/// Files that say that something of the layers below is gone.
const GONE: &[u8] = b".wh.";
const ALL_GONE: &[u8] = b".wh..wh..opq";
/// What an archive may say about a single file, such as a long path. All of it has to fit into memory.
const MOST_SAID: u64 = 4 << 20;

pub struct Unpacker {
    root: PathBuf,
    tree: Tree,
    /// Folders get their modes and times at the end, because some of them say that nobody may write to them.
    folders: BTreeMap<PathBuf, (u32, Option<u64>)>,
}

fn c(path: &Path) -> std::ffi::CString {
    sys::c(path.as_os_str().as_bytes())
}

/// The folders and the name of a path in an archive, without a way out of it.
fn parts(path: &[u8]) -> Result<Vec<&[u8]>> {
    let parts: Vec<_> = path.split(|b| *b == b'/').filter(|p| !p.is_empty() && *p != b".").collect();
    ensure!(!parts.contains(&&b".."[..]), "The archive has a path that leads out of it.");
    Ok(parts)
}

/// Removes a file, or a folder with all that is in it, also when its modes say otherwise.
pub fn remove(path: &Path) -> std::io::Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if !meta.is_dir() => fs::remove_file(path),
        Ok(meta) => {
            if meta.permissions().mode() & 0o700 != 0o700 {
                fs::set_permissions(path, Permissions::from_mode(0o700))?;
            }
            for entry in fs::read_dir(path)? {
                remove(&entry?.path())?;
            }
            fs::remove_dir(path)
        }
    }
}

impl Unpacker {
    pub fn new(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        sys::open_to_all(root)?;
        let root = root.canonicalize()?;
        Ok(Self { tree: Tree::new(&root)?, root, folders: BTreeMap::new() })
    }

    /// Makes sure that something can be put into a folder.
    fn open_up(&mut self, folder: &Path) -> Result<()> {
        let mode = folder.symlink_metadata()?.permissions().mode() & 0o7777;
        if mode & 0o700 != 0o700 {
            self.folders.entry(folder.into()).or_insert((mode, None));
            fs::set_permissions(folder, Permissions::from_mode(mode | 0o700))?;
        }
        Ok(())
    }

    /// Where the folder is that the parts lead to. Links in it are followed as the space would follow them.
    fn folder(&mut self, parts: &[&[u8]]) -> Result<PathBuf> {
        let mut path = self.root.clone();
        let mut guest = Vec::new();
        for part in parts {
            self.open_up(&path)?;
            guest.push(b'/');
            guest.extend(*part);
            let place = self.tree.find(&guest, true).map_err(std::io::Error::from_raw_os_error)?;
            path = PathBuf::from(OsStr::from_bytes(&place.host));
            if !place.exists {
                fs::create_dir(&path)?;
                sys::open_to_all(&path)?;
            }
            guest = place.guest;
        }
        self.open_up(&path)?;
        Ok(path)
    }

    /// Unpacks one layer over those that are there already. `goes_on` hears how many bytes of the archive are read.
    pub fn layer(&mut self, archive: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<()> {
        struct Counted<'a> {
            file: File,
            done: u64,
            goes_on: &'a dyn Fn(u64) -> bool,
        }
        impl Read for Counted<'_> {
            fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
                let n = self.file.read(to)?;
                self.done += n as u64;
                if (self.goes_on)(self.done) { Ok(n) } else { Err(std::io::Error::other("Cancelled.")) }
            }
        }
        /// Reads no more than it is allowed to at the moment.
        struct Limited<'a, R> {
            from: R,
            left: &'a Cell<u64>,
        }
        impl<R: Read> Read for Limited<'_, R> {
            fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
                let n = self.from.read(to)?;
                let left = self.left.get().checked_sub(n as u64);
                self.left.set(left.ok_or_else(|| std::io::Error::other("The archive says too much about a file."))?);
                Ok(n)
            }
        }
        let file = File::open(archive).with_context(|| format!("{} cannot be read", archive.display()))?;
        let left = Cell::new(MOST_SAID);
        let from = crate::images::unpacked(Counted { file, done: 0, goes_on })?;
        let mut archive = tar::Archive::new(Limited { from, left: &left });
        let mut fresh = HashSet::new();
        for entry in archive.entries()? {
            let mut entry = entry?;
            left.set(u64::MAX);
            let path = entry.path_bytes().into_owned();
            let shown = String::from_utf8_lossy(&path).into_owned();
            self.entry(&mut entry, &path, &mut fresh).with_context(|| format!("{shown} cannot be unpacked"))?;
            // After this, only what is said about the next one is left to read.
            std::io::copy(&mut entry, &mut std::io::sink())?;
            left.set(MOST_SAID);
        }
        Ok(())
    }

    fn entry<R: Read>(&mut self, entry: &mut tar::Entry<R>, path: &[u8], fresh: &mut HashSet<PathBuf>) -> Result<()> {
        let parts = parts(path)?;
        let kind = entry.header().entry_type();
        // A small archive can describe files that are larger than the device.
        sys::check_room(&self.root, entry.size())?;
        let mode = entry.header().mode()? & 0o7777;
        let time = entry.header().mtime()?;
        let owner = (entry.header().uid()? as u32, entry.header().gid()? as u32);
        let Some((name, above)) = parts.split_last() else {
            // The root itself.
            self.folders.insert(self.root.clone(), (mode | 0o700, Some(time)));
            return Ok(());
        };
        let above = self.folder(above)?;
        if *name == ALL_GONE {
            for old in fs::read_dir(&above)? {
                let old = old?.path();
                if !fresh.contains(&old) {
                    remove(&old)?;
                }
            }
            return Ok(());
        }
        if let Some(name) = name.strip_prefix(GONE) {
            ensure!(!name.is_empty() && name != b"." && name != b"..", "This is not the name of a file.");
            return Ok(remove(&above.join(OsStr::from_bytes(name)))?);
        }
        let target = above.join(OsStr::from_bytes(name));
        // Everything on the way there is part of this layer as well.
        let mut way = target.as_path();
        while way != self.root && fresh.insert(way.into()) {
            way = way.parent().context("A path has no beginning.")?;
        }
        let is_folder = target.symlink_metadata().is_ok_and(|m| m.is_dir());
        if kind == EntryType::Directory {
            if !is_folder {
                remove(&target)?;
                fs::create_dir(&target)?;
            }
            fs::set_permissions(&target, Permissions::from_mode(mode | 0o700))?;
            sys::set_owner(&c(&target), false, owner.0, owner.1);
            self.folders.insert(target, (mode, Some(time)));
            return Ok(());
        }
        if kind == EntryType::Link {
            let link = entry.link_name_bytes().context("A link leads nowhere.")?.into_owned();
            let link = self::parts(&link)?;
            let (name, above) = link.split_last().context("A link leads nowhere.")?;
            let old = self.folder(above)?.join(OsStr::from_bytes(name));
            if old == target {
                return Ok(());
            }
            remove(&target)?;
            if fs::hard_link(&old, &target).is_err() {
                // Apps on Android cannot give files a second name.
                sys::check_room(&self.root, old.symlink_metadata()?.len())?;
                sys::copy(&c(&old), &c(&target))?;
            }
            return Ok(());
        }
        remove(&target)?;
        match kind {
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
                let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&target)?;
                std::io::copy(entry, &mut file)?;
                file.set_permissions(Permissions::from_mode(mode))?;
                sys::set_owner(&c(&target), false, owner.0, owner.1);
                file.set_modified(UNIX_EPOCH + Duration::from_secs(time))?;
            }
            EntryType::Symlink => {
                let link = entry.link_name_bytes().context("A link leads nowhere.")?;
                symlink(OsStr::from_bytes(&link), &target)?;
            }
            // Devices of the image would not work here. The space gets those of the device.
            EntryType::Char | EntryType::Block | EntryType::Fifo => {}
            kind => bail!("It is of an unknown kind ({kind:?})."),
        }
        Ok(())
    }

    /// Gives the folders the modes they should have. Inner ones come first.
    pub fn finish(self) -> Result<()> {
        let root = self.root.canonicalize()?;
        for (path, (mode, time)) in self.folders.iter().rev() {
            // A later layer may have removed it, or made it or a folder above it something else, such as a link that
            // leads out of the space.
            let real = root.join(path.strip_prefix(&self.root)?);
            if !path.is_dir() || !path.canonicalize().is_ok_and(|found| found == real) {
                continue;
            }
            let folder = File::open(path)?;
            if let Some(time) = time {
                folder.set_modified(UNIX_EPOCH + Duration::from_secs(*time))?;
            }
            folder.set_permissions(Permissions::from_mode(*mode))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    struct Lab(PathBuf);

    impl Lab {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("emupilot-unpack-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn unpack(&self, layers: &[Vec<u8>]) -> Result<()> {
            let mut unpacker = Unpacker::new(&self.root())?;
            for layer in layers {
                fs::write(self.0.join("layer"), layer)?;
                unpacker.layer(&self.0.join("layer"), &|_| true)?;
            }
            unpacker.finish()
        }

        fn root(&self) -> PathBuf {
            self.0.join("root")
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.root().join(path)).unwrap()
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = remove(&self.0);
        }
    }

    enum Item<'a> {
        Folder(u32),
        File(&'a str, u32),
        Symlink(&'a str),
        Link(&'a str),
        Device,
    }
    use Item::*;

    fn layer(items: &[(&str, Item)]) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for (path, item) in items {
            let mut header = tar::Header::new_gnu();
            let (kind, mode, link, content) = match item {
                Folder(mode) => (EntryType::Directory, *mode, "", ""),
                File(content, mode) => (EntryType::Regular, *mode, "", *content),
                Symlink(to) => (EntryType::Symlink, 0o777, *to, ""),
                Link(to) => (EntryType::Link, 0o644, *to, ""),
                Device => (EntryType::Char, 0o666, "", ""),
            };
            header.set_entry_type(kind);
            header.set_mode(mode);
            header.set_mtime(1_000_000);
            header.set_uid(if path.contains("mail") { 8 } else { 0 });
            header.set_gid(0);
            header.set_size(content.len() as u64);
            // The library itself refuses some of what an archive can say.
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            header.as_mut_bytes()[157..157 + link.len()].copy_from_slice(link.as_bytes());
            header.set_cksum();
            archive.append(&header, content.as_bytes()).unwrap();
        }
        archive.into_inner().unwrap()
    }

    #[test]
    fn layers_come_on_top_of_each_other() {
        let lab = Lab::new();
        let first = layer(&[
            ("./", Folder(0o755)),
            ("usr/bin/", Folder(0o555)),
            ("bin", Symlink("usr/bin")),
            ("usr/bin/sh", File("shell", 0o4755)),
            ("etc/old/a", File("a", 0o644)),
            ("etc/old/b", File("b", 0o644)),
            ("var/mail/", Folder(0o775)),
            ("dev/null", Device),
            ("gone", File("x", 0o000)),
        ]);
        let second = layer(&[
            ("bin/ash", Link("usr/bin/sh")),
            ("usr/bin/sh", File("newer", 0o755)),
            ("etc/old/c", File("c", 0o644)),
            ("etc/old/.wh..wh..opq", File("", 0)),
            (".wh.gone", File("", 0)),
        ]);
        lab.unpack(&[first, second]).unwrap();
        assert_eq!((&lab.read("usr/bin/sh")[..], &lab.read("usr/bin/ash")[..]), ("newer", "shell"));
        let bin = lab.root().join("usr/bin").metadata().unwrap();
        assert_eq!((bin.mode() & 0o7777, bin.mtime()), (0o555, 1_000_000));
        assert_eq!(lab.root().join("usr/bin/ash").metadata().unwrap().mode() & 0o7777, 0o4755);
        let old: Vec<_> = fs::read_dir(lab.root().join("etc/old")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(old, ["c"], "a layer can empty a folder, but not of what it brings itself");
        assert_eq!(sys::owner(&c(&lab.root().join("var/mail")), false), Some((8, 0)));
        assert!(!lab.root().join("gone").exists() && !lab.root().join("dev/null").exists());
    }

    #[test]
    fn archives_cannot_leave_their_folder() {
        let lab = Lab::new();
        fs::create_dir(lab.0.join("outside")).unwrap();
        let outside = lab.0.join("outside").to_str().unwrap().to_string();
        assert!(lab.unpack(&[layer(&[("../outside/x", File("x", 0o644))])]).is_err());
        // Such a link is about a folder in the space, and that is where the file goes.
        lab.unpack(&[layer(&[("way", Symlink(&outside)), ("way/x", File("x", 0o644))])]).unwrap_or_default();
        lab.unpack(&[layer(&[("up", Symlink("../../outside")), ("up/x", File("x", 0o644))])]).unwrap_or_default();
        assert!(lab.unpack(&[layer(&[("h", Link("../outside"))])]).is_err());
        assert_eq!(fs::read_dir(lab.0.join("outside")).unwrap().count(), 0);
        // The modes of folders come at the end, when what was a folder can have become a link to somewhere else.
        let before = lab.0.join("outside").metadata().unwrap();
        let turned = [("a/", Folder(0o755)), ("a/outside/", Folder(0o000)), ("a", Symlink("../"))];
        lab.unpack(&[layer(&turned)]).unwrap();
        assert!(lab.root().join("a/outside").is_dir(), "for the kernel, this is outside");
        let after = lab.0.join("outside").metadata().unwrap();
        assert_eq!((after.mode(), after.mtime()), (before.mode(), before.mtime()));
    }

    #[test]
    fn archives_cannot_fill_the_memory() {
        let lab = Lab::new();
        let long = |length: usize| {
            let mut archive = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(EntryType::GNULongName);
            header.set_size(length as u64);
            header.set_cksum();
            archive.append(&header, &vec![b'x'; length][..]).unwrap();
            let rest = layer(&[("short", File(&"content".repeat(1 << 20), 0o644))]);
            [&archive.into_inner().unwrap()[..length.next_multiple_of(512) + 512], &rest].concat()
        };
        lab.unpack(&[long(100)]).unwrap();
        assert_eq!(lab.read(&"x".repeat(100)).len(), 7 << 20, "files may be as large as they like");
        let error = lab.unpack(&[long(5 << 20)]).unwrap_err();
        assert!(format!("{error:#}").contains("too much"), "{error:#}");
    }
}
