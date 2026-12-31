//! The process in the user's session: clipboard, files, programs, the display and Seamless.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use emupilot_tools_proto::copied::{self, CopiedFiles};
use emupilot_tools_proto::{
    Answer, Ask, ClipboardKind, GuestMessage, HostMessage, MAX_PAYLOAD, read_frame, write_frame,
};
use emupilot_winkit::clipboard::{self, Content};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Console::*;
use windows::Win32::System::DataExchange::AddClipboardFormatListener;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::files::{self, Transfers};
use crate::paste::{self, Fetches};
use crate::remote::{self, Remote};
use crate::tracker::{self, Tracker};
use crate::{apps, controls, display, drive};

const CLASS: PCWSTR = w!("EmuPilotToolsSession");
const WM_REQUEST: u32 = WM_APP;
const WM_INPUT_ENDED: u32 = WM_APP + 1;
/// Something about the windows on the desktop may have changed.
pub const WM_LOOK: u32 = WM_APP + 2;
/// How far a program that prints a lot may get ahead of the host.
const MAX_WAITING: usize = 4 << 20;

/// Messages on their way to the host. Only the newest list of windows matters, so a slow connection never
/// makes the picture lag behind.
#[derive(Default)]
pub struct Outbox {
    state: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    messages: VecDeque<(GuestMessage, Vec<u8>)>,
    bytes: usize,
    windows: Option<GuestMessage>,
}

impl Outbox {
    pub fn send(&self, message: GuestMessage, payload: Vec<u8>) {
        if payload.len() > MAX_PAYLOAD as usize {
            return;
        }
        let mut waiting = self.state.lock().unwrap();
        match message {
            GuestMessage::Windows { .. } => waiting.windows = Some(message),
            _ => {
                waiting.bytes += payload.len();
                waiting.messages.push_back((message, payload));
            }
        }
        self.changed.notify_all();
    }

    /// For whatever can produce more than the host takes.
    fn send_in_turn(&self, message: GuestMessage, payload: Vec<u8>) {
        let waiting = self.state.lock().unwrap();
        drop(self.changed.wait_while(waiting, |w| w.bytes > MAX_WAITING).unwrap());
        self.send(message, payload);
    }

    fn next(&self) -> (GuestMessage, Vec<u8>) {
        let waiting = self.state.lock().unwrap();
        let mut waiting = self.changed.wait_while(waiting, |w| w.messages.is_empty() && w.windows.is_none()).unwrap();
        // Windows go first: an icon only makes sense to the host once it knows the window.
        if let Some(windows) = waiting.windows.take() {
            return (windows, Vec::new());
        }
        let (message, payload) = waiting.messages.pop_front().unwrap();
        waiting.bytes -= payload.len();
        self.changed.notify_all();
        (message, payload)
    }
}

enum Clip {
    Changed,
    Set(Content),
    /// Files that were copied on the host.
    Offer(CopiedFiles),
    /// Somebody outside asked for it. The flag says whether they understand files.
    Get(u64, bool),
    /// Somebody outside wants these files of the guest in it.
    Copy(u64, Vec<PathBuf>),
}

struct Session {
    hwnd: HWND,
    outbox: Arc<Outbox>,
    clips: Sender<Clip>,
    drives: Sender<Option<u16>>,
    remote: Remote,
    controls: Sender<(u64, Ask)>,
    tracker: RefCell<Tracker>,
}

thread_local! {
    static SESSION: RefCell<Option<std::rc::Rc<Session>>> = const { RefCell::new(None) };
}

fn standard_handle(which: STD_HANDLE) -> Result<File> {
    let handle = unsafe { GetStdHandle(which)? };
    if handle.is_invalid() {
        return Err(ERROR_INVALID_HANDLE.to_hresult().into());
    }
    // SAFETY: nothing else in this process uses the standard handles.
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

pub fn run() -> Result<()> {
    let input = standard_handle(STD_INPUT_HANDLE)?;
    let mut output = standard_handle(STD_OUTPUT_HANDLE)?;
    unsafe {
        // Window positions have to be real pixels to match the picture the host has.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
    }
    display::recover();

    let hwnd = create_window()?;
    let outbox = Arc::new(Outbox::default());
    let (clips, requests) = channel();
    let (drives, wishes) = channel();
    std::thread::spawn(move || drive::keep(&wishes));
    let tracker = RefCell::new(Tracker::new(hwnd, outbox.clone()));
    let reports = outbox.clone();
    let remote = Remote::new(Arc::new(move |message, payload| reports.send_in_turn(message, payload)));
    let controls = controls::serve(remote.clone());
    let clipboard_remote = remote.clone();
    let session = Session { hwnd, outbox: outbox.clone(), clips, drives, remote, controls, tracker };
    SESSION.set(Some(std::rc::Rc::new(session)));
    unsafe { AddClipboardFormatListener(hwnd)? };

    let target = hwnd.0 as isize;
    let clipboard_outbox = outbox.clone();
    let fetches = Arc::new(Fetches::default());
    let answers = fetches.clone();
    std::thread::spawn(move || share_clipboard(target, &requests, &clipboard_outbox, &clipboard_remote, &fetches));
    let reader_outbox = outbox.clone();
    std::thread::spawn(move || read_requests(input, target, &reader_outbox, &answers));
    std::thread::spawn(move || {
        loop {
            let (message, payload) = outbox.next();
            if write_frame(&mut output, &message, &payload).and_then(|_| output.flush()).is_err() {
                break;
            }
        }
    });

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        unsafe { DispatchMessageW(&message) };
    }
    if let Some(session) = SESSION.take() {
        session.tracker.borrow_mut().stop();
    }
    drive::remove();
    Ok(())
}

fn create_window() -> Result<HWND> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class =
            WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&class);
        // An ordinary window that is never shown, because message-only windows miss broadcasts.
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("EmuPilot Tools"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
}

/// Files are written here as well, so that a slow disk slows down the sender and nothing else.
fn read_requests(input: File, target: isize, outbox: &Arc<Outbox>, fetches: &Fetches) {
    let target = HWND(target as *mut _);
    let mut input = BufReader::with_capacity(64 << 10, input);
    let mut transfers = Transfers::default();
    while let Ok((message, payload)) = read_frame::<HostMessage>(&mut input) {
        if Transfers::concerned_with(&message) {
            if let Some(reply) = transfers.handle(&message, &payload) {
                outbox.send(reply, Vec::new());
            }
            continue;
        }
        match message {
            HostMessage::ClipboardFile { request, result } => {
                fetches.finish(request, result.map(|_| payload));
                continue;
            }
            HostMessage::Hello { .. } => fetches.abandon(),
            _ => {}
        }
        let request = Box::into_raw(Box::new((message, payload)));
        if unsafe { PostMessageW(Some(target), WM_REQUEST, WPARAM(0), LPARAM(request as isize)) }.is_err() {
            // SAFETY: the message was not posted, so the request is still ours.
            drop(unsafe { Box::from_raw(request) });
        }
    }
    let _ = unsafe { PostMessageW(Some(target), WM_INPUT_ENDED, WPARAM(0), LPARAM(0)) };
}

/// Programs can take a while to hand over what was copied, so all of this happens on a thread of its own.
fn share_clipboard(
    owner: isize,
    requests: &Receiver<Clip>,
    outbox: &Arc<Outbox>,
    remote: &Remote,
    fetches: &Arc<Fetches>,
) {
    let owner = HWND(owner as *mut _);
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut known = 0;
    while let Ok(request) = requests.recv() {
        match request {
            Clip::Set(content) => {
                known = content.fingerprint();
                let _ = clipboard::write(owner, &content);
            }
            // Reading it back yields nothing, so it needs no mark. What was known before can be copied again.
            Clip::Offer(list) => {
                known = 0;
                paste::offer(list, fetches, outbox);
            }
            Clip::Changed => {
                let Some(content) = clipboard::read(owner) else { continue };
                let mark = content.fingerprint();
                let Ok((kind, payload)) = as_payload(content) else { continue };
                // Files that were changed and copied again are news, even if their names are not.
                let mark = if kind == ClipboardKind::Files { hash(&payload) } else { mark };
                if std::mem::replace(&mut known, mark) != mark {
                    outbox.send(GuestMessage::Clipboard { kind }, payload);
                }
            }
            Clip::Get(request, files) => {
                let content = clipboard::read(owner).filter(|c| files || !matches!(c, Content::Files(_)));
                let outcome = content.map(as_payload).transpose().map(|content| {
                    let (kind, payload) = content.map_or((None, Vec::new()), |(kind, payload)| (Some(kind), payload));
                    (Answer::Clipboard { kind }, payload)
                });
                remote.answer(request, outcome);
            }
            Clip::Copy(request, paths) => {
                let outcome = as_payload(Content::Files(paths.clone())).and_then(|(_, payload)| {
                    known = hash(&payload);
                    let done = clipboard::write(owner, &Content::Files(paths));
                    done.map(|_| (Answer::Done, Vec::new())).map_err(|e| e.message())
                });
                remote.answer(request, outcome);
            }
        }
    }
}

fn as_payload(content: Content) -> std::result::Result<(ClipboardKind, Vec<u8>), String> {
    Ok(match content {
        Content::Text(text) => (ClipboardKind::Text, text.into_bytes()),
        Content::Picture(png) => (ClipboardKind::Image, png),
        Content::Files(paths) => {
            let files = copied::gather(&paths).map_err(|e| e.to_string())?;
            let list = serde_json::to_vec(&CopiedFiles { offer: 0, files }).map_err(|e| e.to_string())?;
            (ClipboardKind::Files, list)
        }
    })
}

fn hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Work that asks other programs or the shell for something, and may have to wait for them.
fn in_background(work: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        work();
        unsafe { CoUninitialize() };
    });
}

fn scroll_sideways(delta: i32) {
    let mouse = MOUSEINPUT { mouseData: delta as u32, dwFlags: MOUSEEVENTF_HWHEEL, ..Default::default() };
    let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: mouse } };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

impl Session {
    fn on_request(&self, message: HostMessage, payload: Vec<u8>) {
        match message {
            HostMessage::Clipboard { kind } => {
                let clip = match kind {
                    ClipboardKind::Text => Clip::Set(Content::Text(String::from_utf8_lossy(&payload).into_owned())),
                    ClipboardKind::Image => Clip::Set(Content::Picture(payload)),
                    ClipboardKind::Files => match CopiedFiles::parse(&payload) {
                        Some(list) => Clip::Offer(list),
                        None => return,
                    },
                };
                let _ = self.clips.send(clip);
            }
            HostMessage::SetResolution { width, height } => display::request_resolution(width, height),
            HostMessage::SetScale { percent } => display::set_host_scale(percent),
            HostMessage::Unity { enabled: true, work_area, scale } => self.tracker.borrow_mut().start(work_area, scale),
            HostMessage::Unity { enabled: false, .. } => self.tracker.borrow_mut().stop(),
            HostMessage::WindowAction { id, action } => tracker::act(id, action),
            HostMessage::MoveWindow { id, rect } => tracker::move_window(id, rect),
            HostMessage::ScrollSideways { delta } => scroll_sideways(delta),
            HostMessage::GetIcon { id } => {
                let outbox = self.outbox.clone();
                in_background(move || {
                    if let Some(png) = apps::window_icon(id) {
                        outbox.send(GuestMessage::Icon { id }, png);
                    }
                });
            }
            HostMessage::ListApps => {
                let outbox = self.outbox.clone();
                in_background(move || outbox.send(GuestMessage::Apps { apps: apps::list() }, Vec::new()));
            }
            HostMessage::Ask { request, what, .. } => self.on_ask(request, what, payload),
            HostMessage::RunInput { .. } | HostMessage::RunStop { .. } => self.remote.follow(&message, payload),
            HostMessage::Hello { .. } => self.remote.stop_all(),
            HostMessage::Launch { path } => in_background(move || apps::launch(&path)),
            HostMessage::SharedFolders { enabled, map_drive, port } => {
                let _ = self.drives.send((enabled && map_drive).then_some(port));
            }
            _ => {}
        }
    }

    fn on_ask(&self, request: u64, what: Ask, payload: Vec<u8>) {
        match self.remote.take(request, what, payload) {
            None => {}
            Some(Ask::Type { text }) => {
                let remote = self.remote.clone();
                in_background(move || remote.answer(request, remote::type_text(&text).map(|a| (a, Vec::new()))));
            }
            Some(Ask::Windows) => {
                let report = self.tracker.borrow_mut().report();
                if let GuestMessage::Windows { screen, active, windows, .. } = report {
                    self.remote.answer(request, Ok((Answer::Windows { screen, active, windows }, Vec::new())));
                }
            }
            Some(Ask::Clipboard { files }) => _ = self.clips.send(Clip::Get(request, files)),
            Some(Ask::CopyFiles { paths }) => {
                let paths = paths.iter().map(|p| remote::resolve(p)).collect();
                let _ = self.clips.send(Clip::Copy(request, paths));
            }
            Some(Ask::Hibernate) => {
                self.remote.answer(request, Err("Guest hibernation needs the EmuPilot Tools service.".into()));
            }
            Some(Ask::Desktop) => {
                let folder = files::desktop().map(|f| Answer::Folder { path: f.to_string_lossy().into_owned() });
                self.remote.answer(request, folder.map(|a| (a, Vec::new())).map_err(|e| e.to_string()));
            }
            Some(other) => _ = self.controls.send((request, other)),
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let session = SESSION.with_borrow(|s| s.clone()).filter(|s| s.hwnd == hwnd);
    let Some(session) = session else { return unsafe { DefWindowProcW(hwnd, message, w, l) } };
    match message {
        WM_REQUEST => {
            // SAFETY: only `read_requests` sends this, with a box it gave up.
            let (message, payload) = *unsafe { Box::from_raw(l.0 as *mut (HostMessage, Vec<u8>)) };
            session.on_request(message, payload);
        }
        WM_LOOK => session.tracker.borrow_mut().look(),
        WM_TIMER => session.tracker.borrow_mut().on_timer(w.0),
        WM_CLIPBOARDUPDATE => _ = session.clips.send(Clip::Changed),
        // The steps a display offers depend on its resolution.
        WM_DISPLAYCHANGE => display::follow_host_scale(),
        WM_INPUT_ENDED => unsafe { PostQuitMessage(0) },
        // Signing out takes the desktop down anyway, but its settings are kept.
        WM_ENDSESSION if w.0 != 0 => session.tracker.borrow_mut().stop(),
        _ => return unsafe { DefWindowProcW(hwnd, message, w, l) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use emupilot_tools_proto::Rect;

    #[test]
    fn only_the_newest_windows_are_sent() {
        let outbox = Outbox::default();
        let windows = |active| GuestMessage::Windows {
            screen: Rect::default(),
            work_area: Rect::default(),
            active,
            windows: Vec::new(),
        };
        outbox.send(windows(1), Vec::new());
        outbox.send(GuestMessage::Icon { id: 5 }, vec![1]);
        outbox.send(windows(2), Vec::new());
        assert_eq!(outbox.next().0, windows(2));
        assert_eq!(outbox.next(), (GuestMessage::Icon { id: 5 }, vec![1]));
        assert!(outbox.state.lock().unwrap().windows.is_none());
    }
}
