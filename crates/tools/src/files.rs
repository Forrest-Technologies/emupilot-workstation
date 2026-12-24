//! Files the user dropped on the guest's screen. They end up on the desktop.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use emupilot_tools_proto::{GuestMessage, HostMessage, safe_file_name};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::*;

const MAX_OPEN: usize = 16;

struct Transfer {
    file: File,
    path: PathBuf,
    left: u64,
}

#[derive(Default)]
pub struct Transfers {
    open: HashMap<u64, Transfer>,
    /// Set by tests.
    folder: Option<PathBuf>,
}

pub fn desktop() -> io::Result<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)?;
        let path = PathBuf::from(text.to_string().unwrap_or_default());
        CoTaskMemFree(Some(text.0 as *const _));
        Ok(path)
    }
}

/// Never replaces a file that is already there.
fn create_unique(folder: &Path, name: &str) -> io::Result<(File, PathBuf)> {
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    let mut n = 1;
    loop {
        let candidate = if n == 1 { name.to_owned() } else { format!("{stem} ({n}){extension}") };
        let path = folder.join(candidate);
        match File::create_new(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => return Err(e),
        }
    }
}

impl Transfers {
    pub fn concerned_with(message: &HostMessage) -> bool {
        use HostMessage::*;
        matches!(message, FileStart { .. } | FileData { .. } | FileEnd { .. } | FileCancel { .. })
    }

    /// Returns what the host should hear about it, if anything.
    pub fn handle(&mut self, message: &HostMessage, payload: &[u8]) -> Option<GuestMessage> {
        let (transfer, result, success) = match *message {
            HostMessage::FileStart { transfer, ref name, size } => {
                (transfer, self.start(transfer, name, size), Some(GuestMessage::FileAccepted { transfer }))
            }
            HostMessage::FileData { transfer } => (transfer, self.write(transfer, payload), None),
            HostMessage::FileEnd { transfer } => match self.open.remove(&transfer) {
                Some(done) if done.left == 0 => return Some(GuestMessage::FileDone { transfer }),
                Some(partial) => {
                    self.open.insert(transfer, partial);
                    (transfer, Err(io::Error::other("The file did not arrive completely.")), None)
                }
                None => return None,
            },
            HostMessage::FileCancel { transfer } => {
                self.discard(transfer);
                return None;
            }
            _ => return None,
        };
        match result {
            Ok(()) => success,
            Err(e) => {
                self.discard(transfer);
                Some(GuestMessage::FileFailed { transfer, reason: e.to_string() })
            }
        }
    }

    fn start(&mut self, transfer: u64, name: &str, size: u64) -> io::Result<()> {
        let name = safe_file_name(name).ok_or_else(|| io::Error::other("The file has no usable name."))?;
        if self.open.len() >= MAX_OPEN {
            return Err(io::Error::other("Too many files are being copied at once."));
        }
        let folder = self.folder.clone().map_or_else(desktop, Ok)?;
        let (file, path) = create_unique(&folder, &name)?;
        // Reserves the space, so a full disk shows right away.
        if let Err(e) = file.set_len(size) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        self.open.insert(transfer, Transfer { file, path, left: size });
        Ok(())
    }

    /// Data for a transfer that failed earlier is still on its way and gets ignored.
    fn write(&mut self, transfer: u64, bytes: &[u8]) -> io::Result<()> {
        let Some(open) = self.open.get_mut(&transfer) else { return Ok(()) };
        open.left = open
            .left
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("The file changed while it was copied."))?;
        open.file.write_all(bytes)
    }

    fn discard(&mut self, transfer: u64) {
        if let Some(Transfer { file, path, .. }) = self.open.remove(&transfer) {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for Transfers {
    fn drop(&mut self) {
        let open: Vec<u64> = self.open.keys().copied().collect();
        open.into_iter().for_each(|t| self.discard(t));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_complete_files_and_nothing_else() {
        let folder = std::env::temp_dir().join(format!("ftt-files-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut t = Transfers::default();
        t.folder = Some(folder.clone());
        let mut copy = |transfer: u64, name: &str, size: u64, parts: &[&[u8]]| {
            let start = t.handle(&HostMessage::FileStart { transfer, name: name.into(), size }, &[]).unwrap();
            for part in parts {
                if let Some(failure @ GuestMessage::FileFailed { .. }) =
                    t.handle(&HostMessage::FileData { transfer }, part)
                {
                    return (start, failure);
                }
            }
            (start, t.handle(&HostMessage::FileEnd { transfer }, &[]).unwrap_or(GuestMessage::Unknown))
        };
        assert_eq!(copy(1, "a.txt", 5, &[b"hel", b"lo"]).1, GuestMessage::FileDone { transfer: 1 });
        assert_eq!(copy(2, r"..\a.txt", 3, &[b"two"]).1, GuestMessage::FileDone { transfer: 2 });
        assert_eq!(copy(3, "empty", 0, &[]).1, GuestMessage::FileDone { transfer: 3 });
        assert!(matches!(copy(4, "short", 9, &[b"x"]).1, GuestMessage::FileFailed { transfer: 4, .. }));
        assert!(matches!(copy(5, "long", 1, &[b"xyz"]).1, GuestMessage::FileFailed { transfer: 5, .. }));
        assert!(matches!(copy(6, "..", 1, &[]).0, GuestMessage::FileFailed { transfer: 6, .. }));
        assert!(!Transfers::concerned_with(&HostMessage::ListApps));
        t.handle(&HostMessage::FileStart { transfer: 7, name: "unfinished".into(), size: 4 }, &[]);
        drop(t);

        let mut names: Vec<_> =
            std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["a (2).txt", "a.txt", "empty"]);
        assert_eq!(std::fs::read(folder.join("a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(folder.join("a (2).txt")).unwrap(), b"two");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
