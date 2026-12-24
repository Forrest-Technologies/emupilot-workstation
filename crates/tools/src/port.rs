//! The virtio serial port that leads to the host.
//!
//! Its driver does not end a waiting read when the host's program disconnects, and refuses reads and writes
//! while nobody is connected. A frame that stops half way therefore times out, and the port is opened again,
//! which makes the host start over as well.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emupilot_tools_proto::{GuestMessage, HostMessage, PORT_NAME, read_frame, write_frame};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::*;
use windows::Win32::System::Threading::*;
use windows::core::*;

/// The driver hands each write to the device in one piece, which limits its size.
const LARGEST_WRITE: usize = 32 << 10;
/// Longest silence in the middle of a frame.
const PATIENCE: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_millis(250);

pub struct Port {
    input: BufReader<Input>,
    output: Arc<Output>,
}

struct Input {
    file: Arc<OwnedHandle>,
    event: OwnedHandle,
    within_frame: bool,
}

pub struct Output {
    file: Arc<OwnedHandle>,
    event: OwnedHandle,
    turn: Mutex<()>,
}

fn new_event() -> io::Result<OwnedHandle> {
    // SAFETY: the handle is new and has no other owner.
    unsafe { Ok(OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0)) }
}

pub fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// Finishes an operation that may still be running, giving up after `timeout`.
fn finish(file: HANDLE, started: Result<()>, state: &OVERLAPPED, timeout: Duration) -> Result<usize> {
    let mut done = 0;
    unsafe {
        if let Err(e) = started {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(e);
            }
            let limit = timeout.as_millis().min(INFINITE as u128) as u32;
            if WaitForSingleObject(state.hEvent, limit) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(file, Some(state));
                // The buffer belongs to the driver until the operation has really ended.
                return match GetOverlappedResult(file, state, &mut done, true) {
                    Ok(()) => Ok(done as usize),
                    Err(_) => Err(ERROR_TIMEOUT.to_hresult().into()),
                };
            }
        }
        GetOverlappedResult(file, state, &mut done, false)?;
    }
    Ok(done as usize)
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let file = raw(&self.file);
        let start = Instant::now();
        loop {
            let timeout = if self.within_frame { PATIENCE } else { Duration::MAX };
            let mut state = OVERLAPPED { hEvent: raw(&self.event), ..Default::default() };
            let started = unsafe { ReadFile(file, Some(buffer), None, Some(&mut state)) };
            match finish(file, started, &state, timeout) {
                Ok(n) if n > 0 => return Ok(n),
                Err(e) if e.code() == ERROR_TIMEOUT.to_hresult() => return Err(io::ErrorKind::TimedOut.into()),
                Err(e) if e.code() != ERROR_NO_SYSTEM_RESOURCES.to_hresult() => return Err(e.into()),
                // The host is not connected.
                _ if self.within_frame && start.elapsed() > PATIENCE => return Err(io::ErrorKind::TimedOut.into()),
                _ => std::thread::sleep(RETRY),
            }
        }
    }
}

impl Port {
    pub fn open() -> io::Result<Self> {
        let path = HSTRING::from(format!(r"\\.\Global\{PORT_NAME}"));
        let access = GENERIC_READ.0 | GENERIC_WRITE.0;
        let file = unsafe {
            let handle = CreateFileW(&path, access, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None)?;
            Arc::new(OwnedHandle::from_raw_handle(handle.0))
        };
        let input = Input { file: file.clone(), event: new_event()?, within_frame: false };
        let output = Output { file, event: new_event()?, turn: Mutex::new(()) };
        Ok(Self { input: BufReader::with_capacity(64 << 10, input), output: Arc::new(output) })
    }

    pub fn output(&self) -> Arc<Output> {
        self.output.clone()
    }

    pub fn next(&mut self) -> io::Result<(HostMessage, Vec<u8>)> {
        self.input.get_mut().within_frame = false;
        self.input.fill_buf()?;
        self.input.get_mut().within_frame = true;
        read_frame(&mut self.input)
    }
}

impl Output {
    /// Messages are lost while no host is connected, and it gets a fresh start when it returns.
    pub fn send(&self, message: &GuestMessage, payload: &[u8]) -> io::Result<()> {
        write_frame(&mut Turn(self), message, payload)
    }
}

struct Turn<'a>(&'a Output);

impl Write for Turn<'_> {
    fn write(&mut self, frame: &[u8]) -> io::Result<usize> {
        let _turn = self.0.turn.lock().unwrap();
        let file = raw(&self.0.file);
        let mut rest = frame;
        while !rest.is_empty() {
            let piece = &rest[..rest.len().min(LARGEST_WRITE)];
            let mut state = OVERLAPPED { hEvent: raw(&self.0.event), ..Default::default() };
            let started = unsafe { WriteFile(file, Some(piece), None, Some(&mut state)) };
            match finish(file, started, &state, PATIENCE) {
                Ok(n) if n > 0 => rest = &rest[n..],
                _ => return Err(io::ErrorKind::NotConnected.into()),
            }
        }
        Ok(frame.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
