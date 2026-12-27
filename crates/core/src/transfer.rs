//! Copying files between this computer and a guest: when somebody asks for it, drops them on its screen, or pastes
//! what was copied on the other side.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use emupilot_tools_proto::copied::{CopiedFiles, gather};
use emupilot_tools_proto::{
    Answer, Ask, ClipboardKind, FILE_CHUNK, FileCall, FileEntry, FileError, HostMessage, disk, is_plain_name,
};
use uuid::Uuid;

use crate::remote::{Command, Reach, explain_file, join_guest, quoted};
use crate::vm::Vm;

/// Folders in folders. Links in a guest can lead in circles.
const MAX_DEPTH: usize = 100;
const PATIENCE: Duration = Duration::from_secs(30);

/// How far a copy is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Copied {
    pub files: u64,
    pub bytes: u64,
    pub total_files: u64,
    pub total_bytes: u64,
    /// The file it is working on.
    pub name: String,
}

impl Copied {
    pub fn percent(&self) -> f32 {
        // Empty files take time as well.
        let part = |done: u64, total: u64| if total == 0 { 1.0 } else { (done as f32 / total as f32).min(1.0) };
        let part =
            if self.total_bytes == 0 { part(self.files, self.total_files) } else { part(self.bytes, self.total_bytes) };
        part * 100.0
    }
}

/// Hears after every part how far a copy is, and ends it by returning an error.
pub type Watch<'a> = &'a dyn Fn(&Copied) -> Result<()>;

/// A file or folder that is to be copied. Folders come before what is in them.
struct Item<From, To> {
    from: From,
    to: To,
    folder: bool,
    size: u64,
    modified: i64,
}

fn begin<A, B>(items: &[Item<A, B>]) -> Copied {
    let files = items.iter().filter(|i| !i.folder);
    let (total_files, total_bytes) = files.fold((0, 0), |(n, bytes), i| (n + 1, bytes + i.size));
    Copied { total_files, total_bytes, ..Copied::default() }
}

impl Vm {
    /// Copies a file, or a folder with everything in it, from this computer into the guest. `to` is the complete new
    /// name. A file that could not be copied completely is not left behind.
    pub fn copy_into_guest(&self, system: bool, from: &Path, to: &str, watch: Watch) -> Result<Copied> {
        let mut items = Vec::new();
        // What was asked for counts, even if it is a link.
        let about = fs::metadata(from).with_context(|| format!("reading {}", from.display()))?;
        plan_into(from, to, &about, &mut items)?;
        let mut copied = begin(&items);
        self.carry_into(system, &items, &mut copied, watch)?;
        Ok(copied)
    }

    fn carry_into(
        &self,
        system: bool,
        items: &[Item<PathBuf, String>],
        copied: &mut Copied,
        watch: Watch,
    ) -> Result<()> {
        for item in items {
            let to = &item.to;
            if item.folder {
                watch(copied)?;
                self.guest_file(system, FileCall::MakeFolder { path: to.clone() }, &[])?
                    .map_err(|e| anyhow!("{}", explain_file(e, to)))?;
                continue;
            }
            copied.name = item.from.file_name().unwrap_or_default().to_string_lossy().into_owned();
            watch(copied)?;
            let file = File::open(&item.from).with_context(|| format!("opening {}", item.from.display()))?;
            let present = self.look_at_file(system, to).is_ok();
            let mut counted = Counted { file, copied, watch };
            if let Err(e) = self.write_guest_file(system, to, &mut counted, false) {
                // What is there was replaced already, but half of a new file helps nobody.
                if !present {
                    let _ = self.guest_file(system, FileCall::Remove { path: to.clone() }, &[]);
                }
                return Err(e);
            }
            self.keep_time(system, to, item.modified);
            copied.files += 1;
        }
        watch(copied)
    }

    /// Not worth failing for.
    fn keep_time(&self, system: bool, path: &str, modified: i64) {
        let call = FileCall::SetTimes { path: path.into(), created: None, modified: Some(modified) };
        let _ = self.guest_file(system, call, &[]);
    }

    /// The other way round. Files here are only replaced once all of the new one has arrived.
    pub fn copy_from_guest(&self, system: bool, from: &str, to: &Path, watch: Watch) -> Result<Copied> {
        self.copy_all_from_guest(system, &[(from.to_owned(), to.to_owned())], watch)
    }

    /// Several at once, each with its complete new name.
    pub fn copy_all_from_guest(&self, system: bool, pairs: &[(String, PathBuf)], watch: Watch) -> Result<Copied> {
        let mut items = Vec::new();
        for (from, to) in pairs {
            let entry = self.look_at_file(system, from)?;
            self.plan_from(system, from, to, &entry, 0, &mut items, watch)?;
        }
        let mut copied = begin(&items);
        for item in &items {
            watch(&copied)?;
            if item.folder {
                fs::create_dir_all(&item.to).with_context(|| format!("creating {}", item.to.display()))?;
                continue;
            }
            copied.name = item.to.file_name().unwrap_or_default().to_string_lossy().into_owned();
            self.fetch(system, item, &mut copied, watch)?;
            copied.files += 1;
        }
        watch(&copied)?;
        Ok(copied)
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_from(
        &self,
        system: bool,
        from: &str,
        to: &Path,
        entry: &FileEntry,
        depth: usize,
        items: &mut Vec<Item<String, PathBuf>>,
        watch: Watch,
    ) -> Result<()> {
        let (folder, size, modified) = (entry.folder, entry.size, entry.modified);
        items.push(Item { from: from.into(), to: to.into(), folder, size, modified });
        if !folder {
            return Ok(());
        }
        if depth >= MAX_DEPTH {
            bail!("The folders in '{from}' lead in circles.");
        }
        watch(&Copied::default())?;
        for item in self.list_guest_folder(system, from)? {
            if !is_plain_name(&item.name) {
                bail!("'{}' in the guest has a name that this computer cannot use.", item.name);
            }
            let (from, to) = (join_guest(from, &item.name), to.join(&item.name));
            self.plan_from(system, &from, &to, &item, depth + 1, items, watch)?;
        }
        Ok(())
    }

    fn fetch(&self, system: bool, item: &Item<String, PathBuf>, copied: &mut Copied, watch: Watch) -> Result<()> {
        let to = &item.to;
        let folder = to.parent().context("This is not the name of a file.")?;
        fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
        if to.is_dir() {
            bail!("'{}' is a folder, and cannot be replaced by a file.", to.display());
        }
        let part = Part(folder.join(format!(".{}.part", Uuid::new_v4().simple())));
        let mut file = File::create(&part.0).with_context(|| format!("creating {}", to.display()))?;
        let mut offset = 0;
        loop {
            let bytes = self.read_guest_file(system, &item.from, offset, FILE_CHUNK as u64)?;
            if bytes.is_empty() {
                break;
            }
            file.write_all(&bytes).with_context(|| format!("writing {}", to.display()))?;
            offset += bytes.len() as u64;
            copied.bytes += bytes.len() as u64;
            watch(copied)?;
        }
        drop(file);
        let _ = disk::set_times(&part.0, None, Some(item.modified));
        fs::rename(&part.0, to).with_context(|| format!("replacing {}", to.display()))
    }

    // ---- Drops ---------------------------------------------------------------------------------------

    /// Copies files and folders to the desktop of whoever works in the guest, next to what is there already.
    pub fn send_files(&self, paths: &[PathBuf]) -> Result<Copied> {
        self.reach()?;
        let _operation = self.begin("Copying files to the guest")?;
        let folder = self.guest_desktop()?;
        let mut taken: Vec<String> = self.list_guest_folder(false, &folder)?.into_iter().map(|e| e.name).collect();
        let mut pairs = Vec::new();
        for path in paths {
            let name = path.file_name().context("A whole drive cannot be copied this way.")?.to_string_lossy();
            let name = free_name(&name, &taken);
            taken.push(name.clone());
            pairs.push((path.clone(), name));
        }
        self.copy_into_folder(&folder, &pairs, &|copied| {
            self.report_progress(copied.percent());
            Ok(())
        })
    }

    /// Copies files and folders into a folder of the guest, each with its new name there. They belong to whoever the
    /// folder belongs to.
    pub fn copy_into_folder(&self, folder: &str, pairs: &[(PathBuf, String)], watch: Watch) -> Result<Copied> {
        let mut items = Vec::new();
        for (path, name) in pairs {
            let about = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
            plan_into(path, &join_guest(folder, name), &about, &mut items)?;
        }
        let as_root = self.reach()? == Reach::Agent;
        let present: Vec<String> = match as_root {
            true => self.list_guest_folder(false, folder)?.into_iter().map(|e| e.name).collect(),
            false => Vec::new(),
        };
        let mut copied = begin(&items);
        let result = self.carry_into(false, &items, &mut copied, watch);
        if as_root {
            // Also those that made it when others did not. A file that was replaced has its owner already.
            for (_, name) in pairs.iter().filter(|(path, name)| path.is_dir() || !present.contains(name)) {
                let (folder, path) = (quoted(folder), quoted(&join_guest(folder, name)));
                let line = format!("chown -R \"$(stat -c %u:%g {folder})\" {path}");
                let _ = self.output_of(&Command { line, ..Command::default() }, PATIENCE);
            }
        }
        result.map(|_| copied)
    }

    /// Where files for the user go.
    pub fn guest_desktop(&self) -> Result<String> {
        if self.reach()? == Reach::Agent {
            let command = Command { line: FIND_DESKTOP.into(), ..Command::default() };
            let (code, output, problem) = self.output_of(&command, PATIENCE)?;
            let folder = output.trim_end_matches('\n');
            if code != 0 || !folder.starts_with('/') {
                bail!("The guest has no folder for the files: {}", problem.trim());
            }
            return Ok(folder.to_owned());
        }
        if let Ok((Answer::Folder { path }, _)) = self.ask(false, Ask::Desktop, &[], PATIENCE) {
            return Ok(path);
        }
        // Older versions of EmuPilot Tools do not know. It is nearly always here.
        let usual = "~/Desktop";
        let entry = self.look_at_file(false, usual)?;
        // Says what `~` stands for.
        Ok(entry.name)
    }

    // ---- Clipboard -----------------------------------------------------------------------------------

    /// Tells the guest that these files were copied here. It can read them, and nothing else, until several other
    /// copies have followed.
    pub fn offer_files(&self, paths: &[PathBuf]) -> Result<()> {
        let mut files = gather(paths)?;
        // Where they are is none of the guest's business.
        let sources = files.iter_mut().map(|f| PathBuf::from(std::mem::take(&mut f.path))).collect();
        let offer = Uuid::new_v4().as_u128() as u64;
        let session = self.live()?;
        session.offers.add(offer, sources);
        let list = serde_json::to_vec(&CopiedFiles { offer, files })?;
        self.send_tools(&HostMessage::Clipboard { kind: ClipboardKind::Files }, &list)
    }
}

/// Prints the desktop, or the home folder without one: of whoever has a session on the screen, else the first account of a
/// person, else root. The images of some distributions bring an account that nobody can sign in to, like Alpine's.
const FIND_DESKTOP: &str = r#"
user=$(loginctl list-sessions --no-legend 2>/dev/null | awk '$2 >= 1000 && $2 < 60000 { print $3; exit }')
[ -n "$user" ] || user=$(awk -F: 'FNR == NR { if ($2 !~ /^[!*]/) opens[$1]; next }
    $3 >= 1000 && $3 < 60000 && $1 in opens { print $1; exit }' /etc/shadow /etc/passwd 2>/dev/null)
[ -n "$user" ] || user=$(awk -F: '$3 >= 1000 && $3 < 60000 { print $1; exit }' /etc/passwd)
[ -n "$user" ] || user=root
home=$(awk -F: -v user="$user" '$1 == user { print $6; exit }' /etc/passwd)
[ -d "$home" ] || home=/root
[ -d "$home" ] || { echo "There is no home folder." >&2; exit 1; }
desktop=$(sed -n 's/^XDG_DESKTOP_DIR="\(.*\)"$/\1/p' "$home/.config/user-dirs.dirs" 2>/dev/null | tail -n 1)
case $desktop in '$HOME'*) desktop=$home${desktop#'$HOME'};; esac
for folder in "$desktop" "$home/Desktop" "$home"; do
    [ -n "$folder" ] && [ -d "$folder" ] && break
done
printf '%s\n' "$folder"
"#;

fn plan_into(from: &Path, to: &str, about: &fs::Metadata, items: &mut Vec<Item<PathBuf, String>>) -> Result<()> {
    let folder = about.is_dir();
    let size = if folder { 0 } else { about.len() };
    items.push(Item { from: from.into(), to: to.into(), folder, size, modified: disk::seconds(about.modified()) });
    if folder {
        for item in fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
            let item = item?;
            let about = item.metadata()?;
            // Links could lead anywhere.
            if !about.is_symlink() {
                plan_into(&item.path(), &join_guest(to, &item.file_name().to_string_lossy()), &about, items)?;
            }
        }
    }
    Ok(())
}

/// `a.txt`, or `a (2).txt` when that is taken. Case does not matter in Windows.
pub fn free_name(name: &str, taken: &[String]) -> String {
    let is_free = |name: &str| !taken.iter().any(|t| t.to_lowercase() == name.to_lowercase());
    if is_free(name) {
        return name.to_owned();
    }
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){extension}")).find(|name| is_free(name)).unwrap_or_default()
}

/// Reports what is read from a file.
struct Counted<'a> {
    file: File,
    copied: &'a mut Copied,
    watch: Watch<'a>,
}

impl Read for Counted<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(bytes)?;
        self.copied.bytes += n as u64;
        (self.watch)(self.copied).map_err(io::Error::other)?;
        Ok(n)
    }
}

/// A file that is not complete. It goes unless it got its real name.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// What the user has copied here for one guest. A few are kept, because a slow paste may still read the last one when
/// the next is copied.
#[derive(Default)]
pub(crate) struct Offers(Mutex<VecDeque<(u64, Vec<PathBuf>)>>);

impl Offers {
    const KEPT: usize = 4;

    fn add(&self, offer: u64, files: Vec<PathBuf>) {
        let mut offers = self.0.lock().unwrap();
        offers.push_back((offer, files));
        if offers.len() > Self::KEPT {
            offers.pop_front();
        }
    }

    pub(crate) fn read(&self, offer: u64, file: u32, offset: u64, length: u32) -> Result<Vec<u8>, FileError> {
        let offers = self.0.lock().unwrap();
        let (_, files) = offers.iter().find(|(id, _)| *id == offer).ok_or(FileError::NotFound)?;
        let path = files.get(file as usize).ok_or(FileError::NotFound)?.clone();
        drop(offers);
        disk::read(&path, offset, length).map_err(disk::explain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guests_only_read_what_was_offered() {
        let file = std::env::temp_dir().join(format!("emupilot-offer-{}", std::process::id()));
        fs::write(&file, "0123456789").unwrap();
        let offers = Offers::default();
        offers.add(5, vec![file.clone()]);
        assert_eq!(offers.read(5, 0, 2, 3).unwrap(), b"234");
        assert_eq!(offers.read(5, 0, 50, 3).unwrap(), b"");
        assert_eq!(offers.read(5, 1, 0, 3), Err(FileError::NotFound));
        assert_eq!(offers.read(6, 0, 0, 3), Err(FileError::NotFound));
        // It is forgotten once enough has been copied after it.
        (10..14).for_each(|n| offers.add(n, Vec::new()));
        assert_eq!(offers.read(5, 0, 0, 3), Err(FileError::NotFound));
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn names_that_are_taken_get_a_number() {
        let taken = ["a.txt", "B", "a (2).txt", ".rc"].map(String::from);
        assert_eq!(free_name("new.txt", &taken), "new.txt");
        assert_eq!(free_name("A.txt", &taken), "A (3).txt");
        assert_eq!(free_name("b", &taken), "b (2)");
        assert_eq!(free_name(".rc", &taken), ".rc (2)");
    }

    #[test]
    fn progress_counts_bytes_or_files() {
        let copied = |files, bytes, total_files, total_bytes| Copied {
            files,
            bytes,
            total_files,
            total_bytes,
            name: String::new(),
        };
        assert_eq!(copied(0, 50, 2, 200).percent(), 25.0);
        assert_eq!(copied(1, 0, 4, 0).percent(), 25.0);
        // A file can grow while it is copied.
        assert_eq!(copied(0, 300, 2, 200).percent(), 100.0);
        assert_eq!(Copied::default().percent(), 100.0);
    }
}
