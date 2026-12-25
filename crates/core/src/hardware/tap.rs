//! Reads what QEMU writes to its log while it writes it.
//!
//! A pipe without room holds the writer until somebody reads. On Windows an emulated processor that reports what it
//! is about to do waits in the middle of its report, so there is time to look at the machine before it does that.
//! Elsewhere a pipe takes some lines before it is full, and the processor can be a moment ahead.

#[cfg(unix)]
use std::io::ErrorKind;
use std::io::Result;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Less than what comes in a line after the part that matters.
#[cfg(windows)]
const PIECE: usize = 16;

pub struct Tap {
    /// What QEMU opens as a file.
    pub path: PathBuf,
    #[cfg(windows)]
    pipe: std::os::windows::io::OwnedHandle,
    #[cfg(unix)]
    pipe: std::fs::File,
}

#[cfg(windows)]
impl Tap {
    pub fn open(_: PathBuf) -> Result<Self> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_INBOUND,
        };
        use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
        use windows::core::HSTRING;

        // This way of writing it needs no quotes on QEMU's side.
        let path = format!("//./pipe/emupilot-{}", uuid::Uuid::new_v4().simple());
        let kind = PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE;
        let mode = PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        let name = HSTRING::from(path.replace('/', "\\"));
        let handle = unsafe { CreateNamedPipeW(&name, kind, mode, 1, 0, 0, 0, None) };
        if handle.is_invalid() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: it was just made and belongs to nobody else.
        Ok(Self { path: path.into(), pipe: unsafe { OwnedHandle::from_raw_handle(handle.0) } })
    }

    /// The next piece, or nothing if none comes in time.
    pub fn read(&mut self, patience: Duration) -> Result<Vec<u8>> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{
            ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_LISTENING, ERROR_PIPE_NOT_CONNECTED, HANDLE,
        };
        use windows::Win32::Storage::FileSystem::ReadFile;
        use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};

        let pipe = HANDLE(self.pipe.as_raw_handle());
        let mut bytes = vec![0; PIECE];
        let mut state = OVERLAPPED::default();
        let mut count = 0;
        // SAFETY: the buffer and the state stay where they are until the read has ended, in all cases.
        let mut result = unsafe { ReadFile(pipe, Some(&mut bytes), None, Some(&mut state)) };
        if result.as_ref().is_err_and(|e| e.code() == ERROR_IO_PENDING.to_hresult()) || result.is_ok() {
            let millis = patience.as_millis().clamp(1, 60_000) as u32;
            result = unsafe { GetOverlappedResultEx(pipe, &state, &mut count, millis, false) };
            if result.is_err() {
                let _ = unsafe { CancelIoEx(pipe, Some(&state)) };
                // It can have come at the last moment.
                if unsafe { GetOverlappedResult(pipe, &state, &mut count, true) }.is_err() {
                    count = 0;
                }
                result = Ok(());
            }
        }
        match result {
            Ok(()) => {
                bytes.truncate(count as usize);
                Ok(bytes)
            }
            // QEMU has not opened it yet, or has closed it already.
            Err(e)
                if [ERROR_PIPE_LISTENING, ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED]
                    .iter()
                    .any(|known| e.code() == known.to_hresult()) =>
            {
                std::thread::sleep(patience.min(Duration::from_millis(1)));
                Ok(Vec::new())
            }
            Err(e) => Err(std::io::Error::other(e)),
        }
    }
}

#[cfg(unix)]
impl Tap {
    /// `path` is a place where there is no file yet.
    pub fn open(path: PathBuf) -> Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the name ends with a zero.
        if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let pipe = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path);
        let pipe = pipe.inspect_err(|_| drop(std::fs::remove_file(&path)))?;
        // The less it holds, the closer the processor stays. One page is the least.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        // SAFETY: only changes the size of this pipe.
        unsafe {
            use std::os::fd::AsRawFd;
            libc::fcntl(pipe.as_raw_fd(), libc::F_SETPIPE_SZ, 4096);
        }
        Ok(Self { path, pipe })
    }

    /// The next piece, or nothing if none comes in time.
    pub fn read(&mut self, patience: Duration) -> Result<Vec<u8>> {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let mut wanted = libc::pollfd { fd: self.pipe.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: there is one of them.
        unsafe { libc::poll(&mut wanted, 1, patience.as_millis().clamp(1, 60_000) as i32) };
        let mut bytes = vec![0; 4096];
        match self.pipe.read(&mut bytes) {
            Ok(count) => {
                if count == 0 {
                    // Nobody writes yet, or not anymore, and then waiting ends at once.
                    std::thread::sleep(patience.min(Duration::from_millis(1)));
                }
                bytes.truncate(count);
                Ok(bytes)
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(unix)]
impl Drop for Tap {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What a tap has said while nobody listened.
struct Flow {
    tap: Tap,
    missed: Vec<u8>,
}

struct Shared {
    flow: Mutex<Flow>,
    /// Since when nobody listens.
    busy: Mutex<Option<Instant>>,
    /// Whether the writer may go on although nobody listens.
    is_free: AtomicBool,
    is_over: AtomicBool,
}

/// Listens to a tap. The writer waits while what it said is being thought about, but not for long: it can have
/// something locked that everybody else in its program needs, and then nothing there would answer anymore.
pub struct Listener {
    shared: Arc<Shared>,
    helper: Option<JoinHandle<()>>,
}

impl Listener {
    /// How long the writer waits at most. On a busy computer it takes a while to ask QEMU something.
    const PATIENCE: Duration = Duration::from_millis(250);
    /// The same for what is done again and again, and usually takes less than that.
    const BRIEF: Duration = Duration::from_millis(80);
    const PULSE: Duration = Duration::from_millis(5);

    pub fn new(tap: Tap) -> Self {
        let flow = Mutex::new(Flow { tap, missed: Vec::new() });
        let (is_free, is_over) = (AtomicBool::new(false), AtomicBool::new(false));
        let shared = Arc::new(Shared { flow, busy: Mutex::new(Some(Instant::now())), is_free, is_over });
        let helper = std::thread::spawn({
            let shared = shared.clone();
            move || {
                while !shared.is_over.load(Ordering::SeqCst) {
                    let is_late = shared.busy.lock().unwrap().is_some_and(|since| since.elapsed() > Self::PATIENCE);
                    if !is_late && !shared.is_free.load(Ordering::SeqCst) {
                        std::thread::park_timeout(Self::PULSE);
                        continue;
                    }
                    let mut flow = shared.flow.lock().unwrap();
                    match flow.tap.read(Duration::from_millis(1)) {
                        Ok(piece) => flow.missed.extend(piece),
                        Err(_) => std::thread::sleep(Self::PULSE),
                    }
                }
            }
        });
        Self { shared, helper: Some(helper) }
    }

    /// The next piece, or nothing if none comes in time. After that, the writer waits for a while.
    pub fn read(&mut self, patience: Duration) -> Result<Vec<u8>> {
        *self.shared.busy.lock().unwrap() = None;
        let mut flow = self.shared.flow.lock().unwrap();
        let piece = match flow.missed.is_empty() {
            true => flow.tap.read(patience),
            false => Ok(std::mem::take(&mut flow.missed)),
        };
        *self.shared.busy.lock().unwrap() = Some(Instant::now());
        piece
    }

    /// The writer waits some more.
    pub fn hold(&self) {
        *self.shared.busy.lock().unwrap() = Some(Instant::now());
    }

    /// Does something for which the writer may have to go on. It waits only if this is done soon.
    pub fn briefly<T>(&self, work: impl FnOnce() -> T) -> T {
        *self.shared.busy.lock().unwrap() = Instant::now().checked_sub(Self::PATIENCE - Self::BRIEF);
        work()
    }

    /// Does something for which the writer has to go on.
    pub fn meanwhile<T>(&self, work: impl FnOnce() -> T) -> T {
        self.shared.is_free.store(true, Ordering::SeqCst);
        if let Some(helper) = &self.helper {
            helper.thread().unpark();
        }
        let result = work();
        self.shared.is_free.store(false, Ordering::SeqCst);
        result
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shared.is_over.store(true, Ordering::SeqCst);
        if let Some(helper) = self.helper.take() {
            helper.thread().unpark();
            let _ = helper.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn place(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("emupilot-{name}-{}", std::process::id()))
    }

    #[test]
    fn a_writer_does_not_wait_forever() {
        let tap = Tap::open(place("listener")).unwrap();
        let path = tap.path.clone();
        let mut listener = Listener::new(tap);
        let writer = std::thread::spawn(move || {
            let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            for number in 0..100u8 {
                file.write_all(&[number; 300]).unwrap();
            }
        });
        let mut all = Vec::new();
        while all.is_empty() {
            all = listener.read(Duration::from_secs(1)).unwrap();
        }
        // Nobody listens now, and still it gets everything said.
        writer.join().unwrap();
        while all.len() < 30_000 {
            all.extend(listener.read(Duration::from_secs(1)).unwrap());
        }
        assert!(all.chunks(300).zip(0..100u8).all(|(piece, number)| piece == [number; 300]), "in the right order");
        assert_eq!(all.len(), 30_000);
    }

    #[test]
    fn a_writer_waits_only_a_moment_for_what_is_done_often() {
        let tap = Tap::open(place("briefly")).unwrap();
        let path = tap.path.clone();
        let mut listener = Listener::new(tap);
        let is_done = Arc::new(AtomicBool::new(false));
        let done = is_done.clone();
        let writer = std::thread::spawn(move || {
            let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            // More than fits into a pipe on any system.
            file.write_all(&[b'x'; 1 << 17]).unwrap();
            done.store(true, Ordering::SeqCst);
        });
        while listener.read(Duration::from_secs(1)).unwrap().is_empty() {}
        let began = Instant::now();
        let is_free = listener.briefly(|| {
            while !is_done.load(Ordering::SeqCst) && began.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(1));
            }
            is_done.load(Ordering::SeqCst)
        });
        assert!(is_free && began.elapsed() >= Listener::BRIEF, "{:?}", began.elapsed());
        writer.join().unwrap();
    }

    #[test]
    fn a_line_comes_while_its_writer_waits() {
        let mut tap = Tap::open(place("tap")).unwrap();
        assert!(tap.read(Duration::from_millis(5)).unwrap().is_empty(), "nobody writes yet");
        let (path, is_done) = (tap.path.clone(), Arc::new(AtomicBool::new(false)));
        let done = is_done.clone();
        let writer = std::thread::spawn(move || {
            let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            file.write_all(&[b'x'; 77]).unwrap();
            done.store(true, Ordering::SeqCst);
        });
        let mut all = Vec::new();
        while all.is_empty() {
            all = tap.read(Duration::from_secs(1)).unwrap();
        }
        #[cfg(windows)]
        {
            std::thread::sleep(Duration::from_millis(50));
            assert!(all.len() < 77 && !is_done.load(Ordering::SeqCst), "it waits until all was read");
        }
        while all.len() < 77 {
            all.extend(tap.read(Duration::from_secs(1)).unwrap());
        }
        writer.join().unwrap();
        assert!(all.len() == 77 && is_done.load(Ordering::SeqCst));
        assert!(tap.read(Duration::from_millis(5)).unwrap().is_empty(), "the writer is gone");
    }
}
