//! What both ends do with files on their own disks: the host for shared folders, the guest for whoever
//! controls it from outside.

use std::fs::{self, File, FileTimes, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{FILE_CHUNK, FileCall, FileEntry, FileError, FileReply};

pub const MAX_ENTRIES: usize = 100_000;

pub type Answer = Result<(FileReply, Vec<u8>), FileError>;

pub fn explain(error: io::Error) -> FileError {
    if error.raw_os_error().is_some_and(|code| platform::IN_USE.contains(&code)) {
        return FileError::InUse;
    }
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename => FileError::NotFound,
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => FileError::Denied,
        io::ErrorKind::AlreadyExists => FileError::Exists,
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded | io::ErrorKind::FileTooLarge => FileError::Full,
        _ => FileError::Other,
    }
}

pub fn seconds(time: io::Result<SystemTime>) -> i64 {
    match time.unwrap_or(UNIX_EPOCH).duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64),
    }
}

pub fn entry(name: String, m: &Metadata, read_only: bool) -> FileEntry {
    let (locked, hidden) = platform::marks(&name, m);
    FileEntry {
        name,
        folder: m.is_dir(),
        size: if m.is_dir() { 0 } else { m.len() },
        modified: seconds(m.modified()),
        created: seconds(m.created()),
        // On folders the attribute means something else.
        read_only: read_only || !m.is_dir() && locked,
        hidden,
    }
}

pub fn read(path: &Path, offset: u64, length: u32) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut bytes = vec![0; (length as usize).min(FILE_CHUNK)];
    let mut filled = 0;
    while filled < bytes.len() {
        match platform::read_at(&file, &mut bytes[filled..], offset + filled as u64)? {
            0 => break,
            n => filled += n,
        }
    }
    bytes.truncate(filled);
    Ok(bytes)
}

pub fn write(path: &Path, offset: u64, mut bytes: &[u8]) -> io::Result<()> {
    let file = File::options().write(true).open(path)?;
    let mut at = offset;
    while !bytes.is_empty() {
        let n = platform::write_at(&file, bytes, at)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        (bytes, at) = (&bytes[n..], at + n as u64);
    }
    Ok(())
}

pub fn remove(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    match (m.is_dir(), m.is_symlink()) {
        (true, false) => fs::remove_dir_all(path),
        // Only the link goes, and links to folders are removed like folders.
        (false, true) if fs::metadata(path).is_ok_and(|t| t.is_dir()) => fs::remove_dir(path),
        _ => fs::remove_file(path),
    }
}

/// Files replace files if the caller says so. Folders are never merged or replaced.
pub fn make_room(from: &Path, to: &Path, replace: bool) -> Result<(), FileError> {
    fs::symlink_metadata(from).map_err(explain)?;
    let Ok(target) = fs::symlink_metadata(to) else { return Ok(()) };
    let same = fs::canonicalize(from).ok().zip(fs::canonicalize(to).ok()).is_some_and(|(a, b)| a == b);
    if same || replace && target.is_file() && from.is_file() { Ok(()) } else { Err(FileError::Exists) }
}

pub fn relocate(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        // Shares can be on different drives.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices && from.is_file() => {
            fs::copy(from, to)?;
            fs::remove_file(from)
        }
        other => other,
    }
}

pub fn set_times(path: &Path, created: Option<i64>, modified: Option<i64>) -> io::Result<()> {
    // Windows counts from 1601 and refuses what lies before.
    let time = |s: i64| UNIX_EPOCH + Duration::from_secs(s.clamp(0, 1 << 36) as u64);
    let mut times = FileTimes::new();
    if let Some(s) = created {
        times = platform::created(times, time(s));
    }
    if let Some(s) = modified {
        times = times.set_modified(time(s));
    }
    platform::open_for_times(path)?.set_times(times)
}

pub fn space(path: &Path) -> Result<FileReply, FileError> {
    let (free, total) = platform::space(path).ok_or(FileError::Other)?;
    Ok(FileReply::Space { free, total })
}

/// Carries out a call on the paths as they are. `resolve` has the last word on what they mean.
pub fn answer(call: &FileCall, payload: &[u8], resolve: impl Fn(&str) -> PathBuf) -> Answer {
    let done = |result: io::Result<()>| result.map(|_| (FileReply::Done, Vec::new())).map_err(explain);
    match call {
        FileCall::List { path } => {
            let folder = fs::read_dir(resolve(path)).map_err(explain)?;
            let described = folder.flatten().take(MAX_ENTRIES).filter_map(|item| {
                // Links show what they lead to, and themselves when that is gone.
                let metadata = fs::metadata(item.path()).or_else(|_| item.metadata()).ok()?;
                Some(entry(item.file_name().to_string_lossy().into_owned(), &metadata, false))
            });
            let mut entries: Vec<_> = described.collect();
            entries.sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase()));
            Ok((FileReply::Entries, serde_json::to_vec(&entries).map_err(|_| FileError::Other)?))
        }
        FileCall::Look { path } => {
            let path = resolve(path);
            let metadata = fs::metadata(&path).map_err(explain)?;
            Ok((FileReply::Entry { entry: entry(path.to_string_lossy().into_owned(), &metadata, false) }, Vec::new()))
        }
        FileCall::Read { path, offset, length } => {
            Ok((FileReply::Data, read(&resolve(path), *offset, *length).map_err(explain)?))
        }
        FileCall::Write { path, offset } => done(write(&resolve(path), *offset, payload)),
        FileCall::Create { path } => {
            done(File::options().write(true).create(true).truncate(true).open(resolve(path)).map(drop))
        }
        FileCall::MakeFolder { path } => done(fs::create_dir_all(resolve(path))),
        FileCall::Remove { path } => done(remove(&resolve(path))),
        FileCall::Move { from, to, replace } => {
            let (from, to) = (resolve(from), resolve(to));
            make_room(&from, &to, *replace)?;
            done(relocate(&from, &to))
        }
        FileCall::Copy { from, to, replace } => {
            let (from, to) = (resolve(from), resolve(to));
            make_room(&from, &to, *replace)?;
            done(if from.is_dir() { fs::create_dir(to) } else { fs::copy(from, to).map(drop) })
        }
        FileCall::SetTimes { path, created, modified } => done(set_times(&resolve(path), *created, *modified)),
        FileCall::Space { path } => Ok((space(&resolve(path))?, Vec::new())),
        FileCall::Unknown => Err(FileError::Other),
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{FileExt, FileTimesExt, MetadataExt, OpenOptionsExt};

    use super::*;

    /// Somebody else has the file open, or has locked part of it.
    pub const IN_USE: [i32; 2] = [32, 33];
    const READ_ONLY: u32 = 1;
    const HIDDEN: u32 = 2;
    /// Opens folders as well.
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;

    /// Whether it is read-only and hidden.
    pub fn marks(_name: &str, m: &Metadata) -> (bool, bool) {
        (m.file_attributes() & READ_ONLY != 0, m.file_attributes() & HIDDEN != 0)
    }

    pub fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
        file.seek_read(bytes, offset)
    }

    pub fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<usize> {
        file.seek_write(bytes, offset)
    }

    pub fn created(times: FileTimes, time: SystemTime) -> FileTimes {
        times.set_created(time)
    }

    pub fn open_for_times(path: &Path) -> io::Result<File> {
        File::options().write(true).custom_flags(BACKUP_SEMANTICS).open(path)
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(folder: *const u16, free: *mut u64, total: *mut u64, all_free: *mut u64) -> i32;
    }

    pub fn space(path: &Path) -> Option<(u64, u64)> {
        let folder: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let (mut free, mut total) = (0, 0);
        // SAFETY: the name ends with a zero, and the numbers outlive the call.
        let known = unsafe { GetDiskFreeSpaceExW(folder.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
        (known != 0).then_some((free, total))
    }
}

#[cfg(unix)]
mod platform {
    use std::os::unix::fs::{FileExt, MetadataExt};

    use super::*;

    /// EBUSY and ETXTBSY.
    pub const IN_USE: [i32; 2] = [16, 26];

    /// Whether it is read-only and hidden.
    pub fn marks(name: &str, m: &Metadata) -> (bool, bool) {
        (m.mode() & 0o222 == 0, name.starts_with('.'))
    }

    pub fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
        file.read_at(bytes, offset)
    }

    pub fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<usize> {
        file.write_at(bytes, offset)
    }

    /// Nothing here lets anybody change when a file was made.
    pub fn created(times: FileTimes, _time: SystemTime) -> FileTimes {
        times
    }

    pub fn open_for_times(path: &Path) -> io::Result<File> {
        File::open(path)
    }

    pub fn space(path: &Path) -> Option<(u64, u64)> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut out = std::mem::MaybeUninit::uninit();
        // SAFETY: path is NUL-terminated and statvfs initializes out on success.
        let stats = unsafe {
            if libc::statvfs(path.as_ptr(), out.as_mut_ptr()) != 0 {
                return None;
            }
            out.assume_init()
        };
        let bytes = |blocks: libc::fsblkcnt_t| u64::try_from(u128::from(blocks) * u128::from(stats.f_frsize)).ok();
        Some((bytes(stats.f_bavail)?, bytes(stats.f_blocks)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_calls_on_full_paths() {
        let root = std::env::temp_dir().join(format!("ftp-disk-{}", std::process::id()));
        let at = |name: &str| root.join(name).to_string_lossy().into_owned();
        let ask = |call: FileCall, payload: &[u8]| answer(&call, payload, |p: &str| PathBuf::from(p));
        ask(FileCall::MakeFolder { path: at("a/b") }, &[]).unwrap();
        ask(FileCall::Create { path: at("a/two.txt") }, &[]).unwrap();
        ask(FileCall::Write { path: at("a/two.txt"), offset: 0 }, b"hello").unwrap();
        let read = FileCall::Read { path: at("a/two.txt"), offset: 1, length: 3 };
        assert_eq!(ask(read, &[]).unwrap(), (FileReply::Data, b"ell".to_vec()));
        let (_, list) = ask(FileCall::List { path: at("a") }, &[]).unwrap();
        let list: Vec<FileEntry> = serde_json::from_slice(&list).unwrap();
        assert_eq!(
            list.iter().map(|e| (e.name.as_str(), e.folder, e.size)).collect::<Vec<_>>(),
            [("b", true, 0), ("two.txt", false, 5)]
        );
        let rename = |replace| FileCall::Move { from: at("a/two.txt"), to: at("one.txt"), replace };
        ask(rename(false), &[]).unwrap();
        assert_eq!(ask(rename(false), &[]).unwrap_err(), FileError::NotFound);
        assert_eq!(ask(FileCall::Look { path: at("nothing") }, &[]).unwrap_err(), FileError::NotFound);
        ask(FileCall::Remove { path: root.to_string_lossy().into_owned() }, &[]).unwrap();
        assert!(!root.exists());
    }
}
