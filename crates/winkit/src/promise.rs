//! Files on the clipboard that are somewhere else, and are only fetched when somebody pastes them.
//!
//! Explorer and every other program that takes files from archives or remote desktops understands them. It gets a
//! list of names and sizes, and a stream for each file it wants. Those programs call into this process, so the
//! object behind the clipboard lives on a thread of its own that does nothing else.

use std::io;
use std::sync::mpsc::{Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// From 1601, where Windows starts to count, to 1970.
const EPOCH: i64 = 11_644_473_600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromisedFile {
    /// With `/` or `\` between folders. Folders come before what is in them.
    pub name: String,
    pub folder: bool,
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: i64,
}

/// Fetches part of the file at a place in the list, by offset and length. Fewer bytes than asked for are fine, and none
/// mean that the file has ended.
pub type Fetch = Arc<dyn Fn(usize, u64, usize) -> io::Result<Vec<u8>> + Send + Sync>;

struct Job {
    files: Vec<PromisedFile>,
    fetch: Fetch,
    done: SyncSender<Result<()>>,
}

/// Puts the files on the clipboard. They stay there until something else is copied or this process ends.
pub fn offer(files: Vec<PromisedFile>, fetch: Fetch) -> Result<()> {
    static KEEPER: OnceLock<(Mutex<Sender<Job>>, u32)> = OnceLock::new();
    let (jobs, thread) = KEEPER.get_or_init(|| {
        let (jobs, waiting) = channel::<Job>();
        let (ready, thread) = sync_channel(1);
        std::thread::spawn(move || unsafe {
            let ole = OleInitialize(None);
            let mut message = MSG::default();
            // Makes the queue, without which nobody could wake this thread.
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            let _ = ready.send(GetCurrentThreadId());
            loop {
                while let Ok(job) = waiting.try_recv() {
                    let result = ole.clone().and_then(|_| hold(job.files, job.fetch));
                    let _ = job.done.send(result);
                }
                if GetMessageW(&mut message, None, 0, 0).0 <= 0 {
                    break;
                }
                DispatchMessageW(&message);
            }
        });
        (Mutex::new(jobs), thread.recv().unwrap_or_default())
    });
    let (done, result) = sync_channel(1);
    let gone = || Error::from(E_UNEXPECTED);
    jobs.lock().unwrap().send(Job { files, fetch, done }).map_err(|_| gone())?;
    unsafe { PostThreadMessageW(*thread, WM_NULL, WPARAM(0), LPARAM(0))? };
    result.recv().map_err(|_| gone())?
}

fn hold(files: Vec<PromisedFile>, fetch: Fetch) -> Result<()> {
    let object: IDataObject = Promise { files, fetch, formats: Formats::register() }.into();
    let mut result = Ok(());
    // Another program may hold the clipboard for a moment.
    for _ in 0..20 {
        result = unsafe { OleSetClipboard(&object) };
        if result.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    result
}

#[derive(Clone, Copy)]
struct Formats {
    list: u16,
    contents: u16,
    effect: u16,
}

impl Formats {
    fn register() -> Self {
        let register = |name| unsafe { RegisterClipboardFormatW(name) as u16 };
        Self {
            list: register(CFSTR_FILEDESCRIPTORW),
            contents: register(CFSTR_FILECONTENTS),
            effect: register(CFSTR_PREFERREDDROPEFFECT),
        }
    }

    fn all(self) -> [FORMATETC; 3] {
        let format = |id, tymed: TYMED| FORMATETC {
            cfFormat: id,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: tymed.0 as u32,
        };
        [format(self.list, TYMED_HGLOBAL), format(self.contents, TYMED_ISTREAM), format(self.effect, TYMED_HGLOBAL)]
    }
}

#[implement(IDataObject)]
struct Promise {
    files: Vec<PromisedFile>,
    fetch: Fetch,
    formats: Formats,
}

impl Promise {
    fn check(&self, wanted: &FORMATETC) -> HRESULT {
        let known = self.formats.all().into_iter().find(|f| f.cfFormat == wanted.cfFormat);
        match known {
            None => DV_E_FORMATETC,
            Some(known) if known.tymed & wanted.tymed == 0 => DV_E_TYMED,
            Some(_) if wanted.dwAspect != DVASPECT_CONTENT.0 => DV_E_DVASPECT,
            Some(_) => S_OK,
        }
    }
}

/// A count and that many [`FILEDESCRIPTORW`].
fn describe(files: &[PromisedFile]) -> Vec<u8> {
    let mut bytes = (files.len() as u32).to_le_bytes().to_vec();
    for file in files {
        let mut about = FILEDESCRIPTORW {
            dwFlags: (FD_UNICODE.0 | FD_ATTRIBUTES.0 | FD_WRITESTIME.0 | FD_PROGRESSUI.0) as u32,
            dwFileAttributes: if file.folder { FILE_ATTRIBUTE_DIRECTORY.0 } else { FILE_ATTRIBUTE_NORMAL.0 },
            ..Default::default()
        };
        if !file.folder {
            about.dwFlags |= FD_FILESIZE.0 as u32;
            about.nFileSizeHigh = (file.size >> 32) as u32;
            about.nFileSizeLow = file.size as u32;
        }
        let ticks = file.modified.saturating_add(EPOCH).clamp(0, 1 << 38) as u64 * 10_000_000;
        about.ftLastWriteTime = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let mut name = [0u16; 260];
        // The last place stays zero.
        let units = file.name.replace('/', "\\");
        name[..259].iter_mut().zip(units.encode_utf16()).for_each(|(to, c)| *to = c);
        about.cFileName = name;
        // SAFETY: the structure consists of numbers without gaps, so all of its bytes can be read.
        let raw = unsafe { std::slice::from_raw_parts((&raw const about).cast::<u8>(), size_of::<FILEDESCRIPTORW>()) };
        bytes.extend_from_slice(raw);
    }
    bytes
}

fn memory(bytes: &[u8]) -> Result<STGMEDIUM> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let data = GlobalLock(memory) as *mut u8;
        if data.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        let _ = GlobalUnlock(memory);
        Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: memory }, ..Default::default() })
    }
}

impl IDataObject_Impl for Promise_Impl {
    fn GetData(&self, wanted: *const FORMATETC) -> Result<STGMEDIUM> {
        let wanted = unsafe { wanted.as_ref() }.ok_or(E_POINTER)?;
        self.check(wanted).ok()?;
        if wanted.cfFormat == self.formats.list {
            return memory(&describe(&self.files));
        }
        if wanted.cfFormat == self.formats.effect {
            return memory(&DROPEFFECT_COPY.0.to_le_bytes());
        }
        // Programs that want one file do not always say which.
        let index = usize::try_from(wanted.lindex).unwrap_or(0);
        let file = self.files.get(index).filter(|f| !f.folder).ok_or(DV_E_LINDEX)?;
        let contents = Contents { index, size: file.size, fetch: self.fetch.clone(), at: Mutex::new(0) };
        let stream: IStream = contents.into();
        Ok(STGMEDIUM {
            tymed: TYMED_ISTREAM.0 as u32,
            u: STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(stream)) },
            ..Default::default()
        })
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, wanted: *const FORMATETC) -> HRESULT {
        unsafe { wanted.as_ref() }.map_or(E_POINTER, |wanted| self.check(wanted))
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&self.formats.all()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// One file as a stream that can only be read.
#[implement(IStream)]
struct Contents {
    index: usize,
    size: u64,
    fetch: Fetch,
    at: Mutex<u64>,
}

impl Contents {
    /// Reads on from where the last read ended, and fills `out` unless the file ends before.
    fn fill(&self, out: &mut [u8]) -> Result<usize> {
        let mut at = self.at.lock().unwrap();
        let mut filled = 0;
        while filled < out.len() {
            let part = (self.fetch)(self.index, *at, out.len() - filled).map_err(|_| Error::from(STG_E_READFAULT))?;
            let n = part.len().min(out.len() - filled);
            if n == 0 {
                break;
            }
            out[filled..filled + n].copy_from_slice(&part[..n]);
            filled += n;
            *at += n as u64;
        }
        Ok(filled)
    }
}

impl ISequentialStream_Impl for Contents_Impl {
    fn Read(&self, to: *mut std::ffi::c_void, wanted: u32, got: *mut u32) -> HRESULT {
        if to.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        // SAFETY: the caller has room for as much as it asks for.
        let out = unsafe { std::slice::from_raw_parts_mut(to.cast::<u8>(), wanted as usize) };
        let result = self.fill(out);
        if let Some(got) = unsafe { got.as_mut() } {
            *got = *result.as_ref().unwrap_or(&0) as u32;
        }
        match result {
            Ok(n) if n < wanted as usize => S_FALSE,
            Ok(_) => S_OK,
            Err(e) => e.code(),
        }
    }

    fn Write(&self, _: *const std::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Contents_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, out: *mut u64) -> Result<()> {
        let mut at = self.at.lock().unwrap();
        let start = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.size,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = start.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        if let Some(out) = unsafe { out.as_mut() } {
            *out = *at;
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, to: Ref<IStream>, wanted: u64, read: *mut u64, written: *mut u64) -> Result<()> {
        let to = to.ok()?;
        let mut part = vec![0; 256 << 10];
        let mut done = 0;
        while done < wanted {
            let most = (wanted - done).min(part.len() as u64) as usize;
            let n = self.fill(&mut part[..most])?;
            if n == 0 {
                break;
            }
            let mut left = &part[..n];
            while !left.is_empty() {
                let mut taken = 0;
                unsafe { to.Write(left.as_ptr().cast(), left.len() as u32, Some(&mut taken)).ok()? };
                if taken == 0 {
                    return Err(STG_E_MEDIUMFULL.into());
                }
                left = &left[(taken as usize).min(left.len())..];
            }
            done += n as u64;
        }
        for out in [read, written] {
            if let Some(out) = unsafe { out.as_mut() } {
                *out = done;
            }
        }
        Ok(())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        let out = unsafe { out.as_mut() }.ok_or(STG_E_INVALIDPOINTER)?;
        *out = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.size, ..Default::default() };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        let at = Mutex::new(*self.at.lock().unwrap());
        Ok(Contents { index: self.index, size: self.size, fetch: self.fetch.clone(), at }.into())
    }
}

/// What a program that pastes would get: every promised file with its contents.
pub mod taking {
    use super::*;

    /// The files somebody has promised on the clipboard, or nothing if there are none. The calling thread needs OLE.
    pub fn list() -> Option<(IDataObject, Vec<PromisedFile>)> {
        let object = unsafe { OleGetClipboard() }.ok()?;
        let mut medium = unsafe { object.GetData(&Formats::register().all()[0]) }.ok()?;
        let bytes = unsafe {
            let handle = medium.u.hGlobal;
            let data = GlobalLock(handle) as *const u8;
            let bytes = (!data.is_null()).then(|| std::slice::from_raw_parts(data, GlobalSize(handle)).to_vec());
            let _ = GlobalUnlock(handle);
            ReleaseStgMedium(&mut medium);
            bytes?
        };
        let (count, rest) = bytes.split_at_checked(4)?;
        let count = u32::from_le_bytes(count.try_into().ok()?) as usize;
        let files = rest.as_chunks::<{ size_of::<FILEDESCRIPTORW>() }>().0.iter().take(count).map(|raw| {
            // SAFETY: there are enough bytes, and any of them make a valid structure of numbers.
            let about = unsafe { raw.as_ptr().cast::<FILEDESCRIPTORW>().read_unaligned() };
            let ticks =
                (about.ftLastWriteTime.dwHighDateTime as u64) << 32 | about.ftLastWriteTime.dwLowDateTime as u64;
            let name = about.cFileName;
            let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            PromisedFile {
                name: String::from_utf16_lossy(&name[..end]).replace('\\', "/"),
                folder: about.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
                size: (about.nFileSizeHigh as u64) << 32 | about.nFileSizeLow as u64,
                modified: (ticks / 10_000_000) as i64 - EPOCH,
            }
        });
        Some((object, files.collect()))
    }

    pub fn contents(object: &IDataObject, index: usize) -> Result<Vec<u8>> {
        let wanted = FORMATETC { lindex: index as i32, ..Formats::register().all()[1] };
        unsafe {
            let mut medium = object.GetData(&wanted)?;
            let stream = (*medium.u.pstm).clone();
            ReleaseStgMedium(&mut medium);
            let stream = stream.ok_or(E_POINTER)?;
            let mut bytes = Vec::new();
            let mut part = vec![0u8; 100_000];
            loop {
                let mut n = 0;
                stream.Read(part.as_mut_ptr().cast(), part.len() as u32, Some(&mut n)).ok()?;
                if n == 0 {
                    return Ok(bytes);
                }
                bytes.extend_from_slice(&part[..n as usize]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<PromisedFile> {
        let file = |name: &str, folder, size| PromisedFile { name: name.into(), folder, size, modified: 1_700_000_000 };
        vec![file("folder", true, 0), file("folder/a.bin", false, 700_000), file("Grüße.txt", false, 5 << 32)]
    }

    #[test]
    fn a_stream_gives_the_file_in_any_order_and_says_when_it_ends() {
        let whole: Vec<u8> = (0..700_000u32).map(|i| i as u8).collect();
        let source = whole.clone();
        // Hands out less than asked for, as a guest does.
        let fetch: Fetch = Arc::new(move |index, at, length| {
            assert_eq!(index, 1);
            let rest = &source[(at as usize).min(source.len())..];
            Ok(rest[..rest.len().min(length).min(4096)].to_vec())
        });
        let object: IDataObject = Promise { files: files(), fetch, formats: Formats::register() }.into();
        assert_eq!(taking::contents(&object, 1).unwrap(), whole);
        let folder = taking::contents(&object, 0).unwrap_err();
        assert_eq!(folder.code(), DV_E_LINDEX);
        unsafe {
            let wanted = FORMATETC { lindex: 1, ..Formats::register().all()[1] };
            let mut medium = object.GetData(&wanted).unwrap();
            let stream = (*medium.u.pstm).clone().unwrap();
            ReleaseStgMedium(&mut medium);
            let mut about = STATSTG::default();
            stream.Stat(&mut about, STATFLAG_NONAME).unwrap();
            assert_eq!(about.cbSize, 700_000);
            stream.Seek(-3, STREAM_SEEK_END, None).unwrap();
            let mut end = [0u8; 8];
            let mut n = 0;
            assert_eq!(stream.Read(end.as_mut_ptr().cast(), 8, Some(&mut n)), S_FALSE);
            assert_eq!(&end[..n as usize], &whole[whole.len() - 3..]);
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_and_not_a_short_file() {
        let fetch: Fetch = Arc::new(|_, at, _| if at == 0 { Ok(vec![1; 10]) } else { Err(io::Error::other("gone")) });
        let object: IDataObject = Promise { files: files(), fetch, formats: Formats::register() }.into();
        assert_eq!(taking::contents(&object, 1).unwrap_err().code(), STG_E_READFAULT);
    }

    #[test]
    fn the_list_has_the_layout_windows_expects() {
        let bytes = describe(&files());
        assert_eq!(bytes.len(), 4 + 3 * 592);
        assert_eq!(bytes[..4], [3, 0, 0, 0]);
        let second = &bytes[4 + 592..];
        let number = |at: usize| u32::from_le_bytes(second[at..at + 4].try_into().unwrap());
        assert_eq!((number(36), number(64), number(68)), (FILE_ATTRIBUTE_NORMAL.0, 0, 700_000));
        let name: Vec<u16> = second[72..592].as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
        assert_eq!(String::from_utf16_lossy(&name[..12]), "folder\\a.bin");
        assert_eq!(name.len(), 260);
    }
}
