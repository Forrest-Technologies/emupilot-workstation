//! Shared folders: what a guest may do with folders of this computer.
//!
//! The guest is not trusted. It names a share and a path below it, and every part of that path is checked.
//! The place it leads to has to be inside the share even after links were followed. Nothing here creates
//! links, so a guest cannot prepare one.

use std::fs::{self, File, Metadata};
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, Weak};

use emupilot_tools_proto::disk::{
    Answer, MAX_ENTRIES, entry, explain, make_room, read, relocate, remove, set_times, space, write,
};
use emupilot_tools_proto::{FileCall, FileEntry, FileError, FileReply, HostMessage};

pub use emupilot_tools_proto::is_plain_name;

use crate::guest::Outbox;
use crate::model::SharedFolders;
use crate::vm::Vm;

/// Calls waiting for a thread. A guest that sends more has to wait itself.
const MAX_WAITING: usize = 64;
/// So that one slow drive does not hold up everything else.
const THREADS: usize = 4;

/// A place in a share that passed the checks.
struct Place {
    path: PathBuf,
    root: PathBuf,
    read_only: bool,
}

impl Place {
    fn is_root(&self) -> bool {
        self.path == self.root
    }

    /// The share itself stays where it is, whatever happens inside.
    fn changeable(self) -> Result<PathBuf, FileError> {
        if self.is_root() { Err(FileError::Denied) } else { self.writable() }
    }

    fn writable(self) -> Result<PathBuf, FileError> {
        if self.read_only { Err(FileError::Denied) } else { Ok(self.path) }
    }
}

fn find(shared: &SharedFolders, path: &str) -> Result<Place, FileError> {
    let mut parts = path.split('/');
    let share = parts.next().unwrap_or_default();
    let folder = shared.active().find(|f| f.name.eq_ignore_ascii_case(share)).ok_or(FileError::NotFound)?;
    let root = fs::canonicalize(&folder.path).map_err(explain)?;
    let mut path = root.clone();
    for part in parts {
        if !is_plain_name(part) {
            return Err(FileError::NotFound);
        }
        // What was found so far has to exist, and must not have led out of the share.
        path = fs::canonicalize(&path).map_err(explain)?;
        if !path.starts_with(&root) {
            return Err(FileError::Denied);
        }
        path.push(part);
    }
    let outside = |target: PathBuf| !target.starts_with(&root);
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) && fs::canonicalize(&path).is_ok_and(outside) {
        return Err(FileError::Denied);
    }
    Ok(Place { path, root, read_only: folder.read_only })
}

fn list(shared: &SharedFolders, path: &str) -> Result<Vec<FileEntry>, FileError> {
    if path.is_empty() {
        let look = |f: &crate::model::SharedFolder| {
            let m = fs::metadata(&f.path).ok().filter(Metadata::is_dir)?;
            Some(FileEntry { hidden: false, ..entry(f.name.clone(), &m, f.read_only) })
        };
        return Ok(shared.active().filter_map(look).collect());
    }
    let place = find(shared, path)?;
    let mut entries = Vec::new();
    for item in fs::read_dir(&place.path).map_err(explain)?.flatten().take(MAX_ENTRIES) {
        // A name the guest could not send back is better left out.
        let Some(name) = item.file_name().to_str().filter(|n| is_plain_name(n)).map(str::to_owned) else { continue };
        let Ok(mut metadata) = item.metadata() else { continue };
        if metadata.is_symlink() {
            let inside = fs::canonicalize(item.path()).is_ok_and(|t| t.starts_with(&place.root));
            let Some(target) = inside.then(|| fs::metadata(item.path()).ok()).flatten() else { continue };
            metadata = target;
        }
        entries.push(entry(name, &metadata, place.read_only));
    }
    Ok(entries)
}

/// Carries out one call.
pub fn answer(shared: &SharedFolders, call: &FileCall, payload: &[u8]) -> Answer {
    let done = |result: io::Result<()>| result.map(|_| (FileReply::Done, Vec::new())).map_err(explain);
    match call {
        FileCall::List { path } => {
            let entries = list(shared, path)?;
            Ok((FileReply::Entries, serde_json::to_vec(&entries).map_err(|_| FileError::Other)?))
        }
        FileCall::Look { path } => {
            let place = find(shared, path)?;
            let metadata = fs::metadata(&place.path).map_err(explain)?;
            let name = path.rsplit('/').next().unwrap_or_default().to_owned();
            Ok((FileReply::Entry { entry: entry(name, &metadata, place.read_only) }, Vec::new()))
        }
        FileCall::Read { path, offset, length } => {
            let bytes = read(&find(shared, path)?.path, *offset, *length).map_err(explain)?;
            Ok((FileReply::Data, bytes))
        }
        FileCall::Write { path, offset } => done(write(&find(shared, path)?.changeable()?, *offset, payload)),
        FileCall::Create { path } => {
            let path = find(shared, path)?.changeable()?;
            done(File::options().write(true).create(true).truncate(true).open(path).map(drop))
        }
        FileCall::MakeFolder { path } => done(fs::create_dir(find(shared, path)?.changeable()?)),
        FileCall::Remove { path } => done(remove(&find(shared, path)?.changeable()?)),
        FileCall::Move { from, to, replace } => {
            let (from, to) = (find(shared, from)?.changeable()?, find(shared, to)?.changeable()?);
            make_room(&from, &to, *replace)?;
            done(relocate(&from, &to))
        }
        FileCall::Copy { from, to, replace } => {
            let (from, to) = (find(shared, from)?.path, find(shared, to)?.changeable()?);
            make_room(&from, &to, *replace)?;
            done(if from.is_dir() { fs::create_dir(to) } else { fs::copy(from, to).map(drop) })
        }
        FileCall::SetTimes { path, created, modified } => {
            done(set_times(&find(shared, path)?.changeable()?, *created, *modified))
        }
        FileCall::Space { path } => {
            let path = if path.is_empty() {
                shared.active().map(|f| PathBuf::from(&f.path)).next().ok_or(FileError::NotFound)?
            } else {
                find(shared, path)?.path
            };
            Ok((space(&path)?, Vec::new()))
        }
        FileCall::Unknown => Err(FileError::Other),
    }
}

/// Part of a file that was copied here and is pasted in the guest.
pub struct Pasted {
    pub offer: u64,
    pub file: u32,
    pub offset: u64,
    pub length: u32,
}

enum Wanted {
    Shared(FileCall, Vec<u8>),
    Pasted(Pasted),
}

/// Answers the calls of one guest until its connection ends.
pub struct Desk {
    calls: SyncSender<(u64, Wanted)>,
}

impl Desk {
    pub fn open(vm: Weak<Vm>, outbox: Arc<Outbox>) -> Self {
        let (calls, waiting) = sync_channel(MAX_WAITING);
        let waiting = Arc::new(Mutex::new(waiting));
        for _ in 0..THREADS {
            let (vm, outbox, waiting) = (vm.clone(), outbox.clone(), waiting.clone());
            let work = move || serve(&vm, &outbox, &waiting);
            std::thread::Builder::new()
                .name("shared-folders".into())
                .spawn(work)
                .expect("the system refused to create a thread");
        }
        Self { calls }
    }

    pub fn take(&self, request: u64, call: FileCall, payload: Vec<u8>) {
        let _ = self.calls.send((request, Wanted::Shared(call, payload)));
    }

    pub fn paste(&self, request: u64, part: Pasted) {
        let _ = self.calls.send((request, Wanted::Pasted(part)));
    }
}

fn serve(vm: &Weak<Vm>, outbox: &Outbox, waiting: &Mutex<Receiver<(u64, Wanted)>>) {
    loop {
        let next = waiting.lock().unwrap().recv();
        let (Ok((request, wanted)), Some(vm)) = (next, vm.upgrade()) else { return };
        let options = vm.status().config.options;
        let (message, payload) = match wanted {
            Wanted::Shared(call, payload) => {
                let (result, payload) = match answer(&options.shared_folders, &call, &payload) {
                    Ok((reply, payload)) => (Ok(reply), payload),
                    Err(e) => (Err(e), Vec::new()),
                };
                (HostMessage::FilesResult { request, result }, payload)
            }
            Wanted::Pasted(Pasted { offer, file, offset, length }) => {
                let bytes = match vm.session().filter(|_| options.copy_paste) {
                    Some(session) => session.offers.read(offer, file, offset, length),
                    None => Err(FileError::Denied),
                };
                let (result, payload) = bytes.map_or_else(|e| (Err(e), Vec::new()), |bytes| (Ok(()), bytes));
                (HostMessage::ClipboardFile { request, result }, payload)
            }
        };
        // Behind clicks and window moves, like every other large thing.
        if outbox.send_bulk(&message, &payload).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SharedFolder;

    fn lab(name: &str) -> (PathBuf, SharedFolders) {
        let base = std::env::temp_dir().join(format!("emupilot-shares-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("open/sub")).unwrap();
        fs::create_dir_all(base.join("fixed")).unwrap();
        fs::write(base.join("secret.txt"), "secret").unwrap();
        fs::write(base.join("open/a.txt"), "0123456789").unwrap();
        fs::write(base.join("fixed/b.txt"), "fixed").unwrap();
        let folder = |name: &str, path: &str, read_only: bool, enabled: bool| SharedFolder {
            name: name.into(),
            path: base.join(path).to_string_lossy().into_owned(),
            read_only,
            enabled,
        };
        let folders = vec![
            folder("Open", "open", false, true),
            folder("Fixed", "fixed", true, true),
            folder("Off", "", false, false),
        ];
        (base, SharedFolders { enabled: true, map_drive: true, folders })
    }

    fn call(shared: &SharedFolders, call: FileCall) -> Answer {
        answer(shared, &call, b"")
    }

    fn names(shared: &SharedFolders, path: &str) -> Vec<String> {
        let (_, bytes) = call(shared, FileCall::List { path: path.into() }).unwrap();
        let mut names: Vec<_> =
            serde_json::from_slice::<Vec<FileEntry>>(&bytes).unwrap().into_iter().map(|e| e.name).collect();
        names.sort();
        names
    }

    #[test]
    fn files_can_be_read_written_and_moved() {
        let (base, shared) = lab("use");
        assert_eq!(names(&shared, ""), ["Fixed", "Open"]);
        assert_eq!(names(&shared, "open"), ["a.txt", "sub"]);
        let read = |path: &str, offset, length| {
            call(&shared, FileCall::Read { path: path.into(), offset, length }).map(|r| r.1)
        };
        assert_eq!(read("Open/a.txt", 2, 3).unwrap(), b"234");
        assert_eq!(read("Open/a.txt", 50, 3).unwrap(), b"");
        call(&shared, FileCall::Create { path: "Open/sub/new.txt".into() }).unwrap();
        answer(&shared, &FileCall::Write { path: "Open/sub/new.txt".into(), offset: 2 }, b"xy").unwrap();
        assert_eq!(read("Open/sub/new.txt", 0, 10).unwrap(), b"\0\0xy");
        let to = |to: &str, replace| FileCall::Move { from: "Open/sub/new.txt".into(), to: to.into(), replace };
        assert_eq!(call(&shared, to("Open/a.txt", false)).unwrap_err(), FileError::Exists);
        assert_eq!(call(&shared, to("Open/sub", true)).unwrap_err(), FileError::Exists);
        call(&shared, to("Open/sub/NEW.txt", false)).unwrap();
        let renamed = FileCall::Move { from: "Open/sub/NEW.txt".into(), to: "Open/a.txt".into(), replace: true };
        call(&shared, renamed).unwrap();
        assert_eq!(names(&shared, "Open/sub"), [""; 0]);
        let times = FileCall::SetTimes { path: "Open/a.txt".into(), created: None, modified: Some(1_000_000_000) };
        call(&shared, times).unwrap();
        let (FileReply::Entry { entry }, _) = call(&shared, FileCall::Look { path: "Open/a.txt".into() }).unwrap()
        else {
            panic!()
        };
        assert_eq!((entry.modified, entry.size, entry.folder), (1_000_000_000, 4, false));
        call(&shared, FileCall::Copy { from: "Fixed/b.txt".into(), to: "Open/b.txt".into(), replace: false }).unwrap();
        call(&shared, FileCall::MakeFolder { path: "Open/deep".into() }).unwrap();
        call(&shared, FileCall::Remove { path: "Open/deep".into() }).unwrap();
        assert_eq!(names(&shared, "Open"), ["a.txt", "b.txt", "sub"]);
        assert!(matches!(call(&shared, FileCall::Space { path: "Open".into() }), Ok((FileReply::Space { .. }, _))));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn nothing_outside_a_share_can_be_reached() {
        let (base, shared) = lab("limits");
        let look = |path: &str| call(&shared, FileCall::Look { path: path.into() }).err();
        for path in [
            "",
            "Off/secret.txt",
            "Nowhere/a.txt",
            "Open/../secret.txt",
            "Open/./a.txt",
            "Open//a.txt",
            "Open/sub\\..\\..\\secret.txt",
            "Open/C:/Windows",
            "Open/a.txt::$DATA",
            "Open/a.txt.",
            "Open/NUL",
            "Open/com1.txt",
            "Open/a.txt/..",
        ] {
            assert_eq!(look(path), Some(FileError::NotFound), "{path}");
        }
        // A link somebody made on this computer. Junctions need no special rights.
        let link = base.join("open").join("way-out");
        #[cfg(windows)]
        let made =
            std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&base).output().unwrap();
        #[cfg(windows)]
        assert!(made.status.success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&base, &link).unwrap();
        assert_eq!(names(&shared, "Open"), ["a.txt", "sub"]);
        for path in ["Open/way-out", "Open/way-out/secret.txt", "Open/way-out/open/a.txt"] {
            assert_eq!(look(path), Some(FileError::Denied), "{path}");
        }
        #[cfg(windows)]
        fs::remove_dir(link).unwrap();
        #[cfg(unix)]
        fs::remove_file(link).unwrap();

        for change in [
            FileCall::Create { path: "Fixed/new".into() },
            FileCall::Create { path: "Fixed/b.txt".into() },
            FileCall::Remove { path: "Fixed/b.txt".into() },
            FileCall::Remove { path: "Open".into() },
            FileCall::Move { from: "Fixed/b.txt".into(), to: "Open/b.txt".into(), replace: true },
            FileCall::Move { from: "Open".into(), to: "Open/x".into(), replace: true },
            FileCall::Copy { from: "Open/a.txt".into(), to: "Fixed/a.txt".into(), replace: true },
            FileCall::SetTimes { path: "Fixed/b.txt".into(), created: Some(0), modified: None },
            FileCall::Write { path: "Fixed/b.txt".into(), offset: 0 },
        ] {
            assert_eq!(answer(&shared, &change, b"x").err(), Some(FileError::Denied), "{change:?}");
        }
        assert_eq!(fs::read(base.join("fixed/b.txt")).unwrap(), b"fixed");
        let off = SharedFolders { enabled: false, ..shared.clone() };
        assert_eq!(names(&off, ""), [""; 0]);
        assert_eq!(call(&off, FileCall::Look { path: "Open/a.txt".into() }).unwrap_err(), FileError::NotFound);
        fs::remove_dir_all(base).unwrap();
    }
}
