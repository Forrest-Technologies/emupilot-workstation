//! The guest's screen, keyboard and mouse, as QEMU offers them.
//!
//! There are two ways to QEMU. [`bus`] shares the memory of a virtio GPU's screen and hears about every change at
//! once. [`rfb`] is the VNC server, which looks for changes 30 times a second and sends them as pixels. It serves
//! the simple adapters, whose memory cannot be shared, and steps in whenever the other one is not available. Desktops of
//! spaces come the same way, from another server.

#[cfg(windows)]
mod bus;
mod clipboard;
mod rfb;

#[cfg(windows)]
use std::ffi::c_void;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE};
#[cfg(windows)]
use windows::Win32::System::Memory::{
    FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile, VirtualQuery,
};

use crate::qmp::Qmp;

const MAX_DIMENSION: usize = 16384;
/// The same as in QEMU's VNC server.
const KEY_DISTANCE: Duration = Duration::from_millis(10);

/// How long it takes until a screen nobody looked at is up to date.
const CATCH_UP: Duration = Duration::from_millis(120);

pub mod button {
    pub const LEFT: u8 = 1;
    pub const MIDDLE: u8 = 2;
    pub const RIGHT: u8 = 4;
    pub const WHEEL_UP: u8 = 8;
    pub const WHEEL_DOWN: u8 = 16;
    pub const SIDE: u8 = 32;
    pub const EXTRA: u8 = 64;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Area {
    pub fn union(self, other: Area) -> Area {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Area { x, y, w: (self.x + self.w).max(other.x + other.w) - x, h: (self.y + self.h).max(other.y + other.h) - y }
    }
}

/// Premultiplied `0xAARRGGBB`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShape {
    pub width: usize,
    pub height: usize,
    pub hot_x: usize,
    pub hot_y: usize,
    pub pixels: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayEvent {
    Updated,
    Resized,
    Cursor,
    /// The guest switched between positions and relative motion.
    Pointer,
    /// A program on a desktop copied something, or wants to have what we offered.
    Clipboard,
    Closed,
}

/// The guest's screen. Pixels are `0x??RRGGBB`, row by row.
#[derive(Default)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// From one row to the next, in pixels.
    pub stride: usize,
    pixels: Pixels,
}

enum Pixels {
    Own(Vec<u32>),
    /// The GPU draws into this while we look at it.
    #[cfg(windows)]
    Shared {
        memory: Mapping,
        offset: usize,
    },
}

impl Default for Pixels {
    fn default() -> Self {
        Pixels::Own(Vec::new())
    }
}

impl Frame {
    fn blank(width: usize, height: usize) -> Self {
        Self { width, height, stride: width, pixels: Pixels::Own(vec![0; width * height]) }
    }

    /// None when the memory is too small for such a picture. `offset` and `stride` are in bytes.
    #[cfg(windows)]
    fn shared(memory: Mapping, offset: usize, width: usize, height: usize, stride: usize) -> Option<Self> {
        let end = stride.checked_mul(height)?.checked_add(offset)?;
        let fits = stride / 4 >= width && stride.is_multiple_of(4) && offset.is_multiple_of(4) && end <= memory.size;
        fits.then_some(Self { width, height, stride: stride / 4, pixels: Pixels::Shared { memory, offset } })
    }

    pub fn contains(&self, r: &Area) -> bool {
        r.x + r.w <= self.width && r.y + r.h <= self.height
    }

    /// Where the pixel at `x`, `y` is. The memory may change at any time, so copy from it, and do not make a
    /// reference to it. It is there as long as the frame is.
    pub fn at(&self, x: usize, y: usize) -> *const u32 {
        assert!(x < self.width && y < self.height);
        let start = match &self.pixels {
            Pixels::Own(pixels) => pixels.as_ptr(),
            #[cfg(windows)]
            Pixels::Shared { memory, offset } => memory.start.wrapping_byte_add(*offset).cast(),
        };
        start.wrapping_add(y * self.stride + x)
    }

    /// A copy of a part.
    pub fn read(&self, r: &Area) -> Vec<u32> {
        assert!(self.contains(r));
        let mut copy: Vec<u32> = Vec::with_capacity(r.w * r.h);
        if r.w > 0 {
            for y in 0..r.h {
                // SAFETY: the row lies within the frame, and `copy` has room for it.
                unsafe {
                    std::ptr::copy_nonoverlapping(self.at(r.x, r.y + y), copy.as_mut_ptr().add(y * r.w), r.w);
                }
            }
            // SAFETY: the loop above filled every row.
            unsafe { copy.set_len(r.w * r.h) };
        }
        copy
    }

    /// The pixels when they are our own, which they become if they are not yet.
    fn own(&mut self) -> &mut Vec<u32> {
        #[cfg(windows)]
        if let Pixels::Shared { .. } = self.pixels {
            *self = Self::blank(self.width, self.height);
        }
        match &mut self.pixels {
            Pixels::Own(pixels) => pixels,
            #[cfg(windows)]
            Pixels::Shared { .. } => unreachable!(),
        }
    }
}

/// Read access to memory that another process shares.
#[cfg(windows)]
struct Mapping {
    start: *const u8,
    size: usize,
}

// SAFETY: nothing about the view belongs to a thread.
#[cfg(windows)]
unsafe impl Send for Mapping {}

#[cfg(windows)]
impl Mapping {
    /// Takes over the handle.
    fn new(handle: HANDLE) -> io::Result<Self> {
        // SAFETY: the view stays valid without the handle, and its size is asked for before it is used.
        unsafe {
            let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
            let error = io::Error::last_os_error();
            let _ = CloseHandle(handle);
            if view.Value.is_null() {
                return Err(error);
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            VirtualQuery(Some(view.Value), &mut info, size_of::<MEMORY_BASIC_INFORMATION>());
            Ok(Self { start: view.Value.cast(), size: info.RegionSize })
        }
    }
}

#[cfg(windows)]
impl Drop for Mapping {
    fn drop(&mut self) {
        let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: self.start as *mut c_void };
        let _ = unsafe { UnmapViewOfFile(view) };
    }
}

/// Who needs to see changes at once. Otherwise the screen is only looked at now and then.
#[derive(Default)]
struct Viewers {
    window: bool,
    others: u32,
}

impl Viewers {
    fn any(&self) -> bool {
        self.window || self.others > 0
    }
}

/// Keeps the picture up to date although no window shows it.
pub struct Watching<'a>(&'a Display);

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        self.0.shared.viewers.lock().unwrap().others -= 1;
    }
}

/// What both ways to QEMU report to.
struct Shared {
    frame: Mutex<Frame>,
    dirty: Mutex<Option<Area>>,
    cursor: Mutex<Option<Arc<CursorShape>>>,
    /// Where the guest wants its pointer, and whether it wants to have one.
    spot: Mutex<Option<(i32, i32, bool)>>,
    absolute: AtomicBool,
    resizable: AtomicBool,
    leds: AtomicU8,
    locks_corrected: AtomicBool,
    closed: AtomicBool,
    viewers: Mutex<Viewers>,
    visibility: Condvar,
    /// Changes the guest made, for measurements.
    updates: AtomicU32,
    copied: Mutex<Option<String>>,
    is_asked: AtomicBool,
}

impl Shared {
    fn new(frame: Frame) -> Self {
        Self {
            frame: Mutex::new(frame),
            dirty: Mutex::new(None),
            cursor: Mutex::new(None),
            spot: Mutex::new(None),
            absolute: AtomicBool::new(true),
            resizable: AtomicBool::new(false),
            leds: AtomicU8::new(0),
            locks_corrected: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            viewers: Mutex::new(Viewers { window: true, others: 0 }),
            visibility: Condvar::new(),
            updates: AtomicU32::new(0),
            copied: Mutex::new(None),
            is_asked: AtomicBool::new(false),
        }
    }

    /// Whether somebody has to be told, because the last change is not known to have been picked up.
    fn mark(&self, area: Area) -> bool {
        self.updates.fetch_add(1, Ordering::Relaxed);
        let mut dirty = self.dirty.lock().unwrap();
        let news = dirty.is_none();
        *dirty = Some(dirty.map_or(area, |d| d.union(area)));
        news
    }

    fn set_leds(&self, lights: u8) {
        if self.leds.swap(lights, Ordering::Relaxed) != lights {
            self.locks_corrected.store(false, Ordering::Relaxed);
        }
    }

    /// Whether that is new.
    fn set_absolute(&self, absolute: bool) -> bool {
        self.absolute.swap(absolute, Ordering::Relaxed) != absolute
    }
}

/// Input on its way to QEMU. It waits on a thread of its own, so that it never holds up the interface.
trait Link: Send + Sync {
    fn key(&self, scancode: u8, extended: bool, down: bool);
    fn pointer(&self, x: usize, y: usize, buttons: u8);
    fn motion(&self, dx: i32, dy: i32, buttons: u8);
    fn request_size(&self, width: usize, height: usize, dpi: u32);
    /// Widths have to be a multiple of this.
    fn width_step(&self) -> usize;
    /// Whether [`button::SIDE`] and [`button::EXTRA`] arrive.
    fn has_side_buttons(&self) -> bool;
    /// A key by what it means, which only desktops understand.
    fn symbol(&self, _symbol: u32, _down: bool) {}
    fn tell(&self, _word: &clipboard::Word) {}
    fn close(&self);
}

enum Outgoing {
    /// A position and the buttons that are held there.
    Position(u8, Vec<u8>),
    Other(Vec<u8>),
    /// A key that goes down or up. The virtual keyboard loses some of them when they come in a burst, so they
    /// keep a distance.
    Key(Vec<u8>),
}

fn deliver(mut stream: impl io::Write, waiting: &Receiver<Outgoing>) {
    let (mut next, mut last_key) = (waiting.recv(), None::<Instant>);
    while let Ok(message) = next {
        let later = waiting.try_recv();
        let written = match (&message, &later) {
            // Only the last of several positions matters when the engine is behind.
            (Outgoing::Position(a, _), Ok(Outgoing::Position(b, _))) if a == b => Ok(()),
            (Outgoing::Position(_, bytes) | Outgoing::Other(bytes), _) => stream.write_all(bytes),
            (Outgoing::Key(bytes), _) => {
                std::thread::sleep(last_key.map_or(Duration::ZERO, |last| KEY_DISTANCE.saturating_sub(last.elapsed())));
                last_key = Some(Instant::now());
                stream.write_all(bytes)
            }
        };
        if written.is_err() {
            break;
        }
        next = later.or_else(|_| waiting.recv());
    }
}

type Outbox = Sender<Outgoing>;

pub struct Display {
    shared: Arc<Shared>,
    link: Box<dyn Link>,
    /// Why the slower way had to do.
    pub detour: Option<String>,
}

/// How to reach the display of a QEMU process.
pub struct Route<'a> {
    pub qmp: &'a Qmp,
    pub process: u32,
    /// The VNC server's socket.
    pub vnc: &'a Path,
    /// The screen belongs to a virtio GPU, and QEMU was told to offer it.
    pub shared_memory: bool,
}

impl Display {
    /// `on_event` runs on the threads that hear from QEMU.
    pub fn connect(route: &Route, on_event: impl Fn(DisplayEvent) + Send + Sync + 'static) -> Result<Self> {
        let on_event: OnEvent = Arc::new(on_event);
        #[cfg(windows)]
        let fast = route.shared_memory.then(|| bus::connect(route.qmp, route.process, on_event.clone()));
        #[cfg(windows)]
        let detour = match fast {
            Some(Ok(display)) => return Ok(display),
            Some(Err(e)) => Some(format!("{e:#}")),
            None => None,
        };
        #[cfg(unix)]
        let detour = None;
        let mut display = rfb::connect(route.vnc, rfb::Peer::Machine, on_event)?;
        display.detour = detour;
        Ok(display)
    }

    /// Shows what an X server for programs draws. `path` is its socket.
    pub fn connect_desktop(path: &Path, on_event: impl Fn(DisplayEvent) + Send + Sync + 'static) -> Result<Self> {
        rfb::connect(path, rfb::Peer::Desktop, Arc::new(on_event))
    }

    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    pub fn with_frame<R>(&self, f: impl FnOnce(&Frame) -> R) -> R {
        f(&self.shared.frame.lock().unwrap())
    }

    pub fn size(&self) -> (usize, usize) {
        self.with_frame(|f| (f.width, f.height))
    }

    /// Region changed since the last call. The next change is an event again only after this was asked.
    pub fn take_dirty(&self) -> Option<Area> {
        self.shared.dirty.lock().unwrap().take()
    }

    pub fn cursor(&self) -> Option<Arc<CursorShape>> {
        self.shared.cursor.lock().unwrap().clone()
    }

    /// Where the guest shows its pointer, for whoever has to draw it. `Some(None)` when it hides it, and None when
    /// it did not say.
    pub fn cursor_spot(&self) -> Option<Option<(i32, i32)>> {
        self.shared.spot.lock().unwrap().map(|(x, y, on)| on.then_some((x, y)))
    }

    /// False when the guest has no tablet and only understands relative motion.
    pub fn is_absolute(&self) -> bool {
        self.shared.absolute.load(Ordering::Relaxed)
    }

    pub fn can_resize(&self) -> bool {
        self.shared.resizable.load(Ordering::Relaxed)
    }

    pub fn has_side_buttons(&self) -> bool {
        self.link.has_side_buttons()
    }

    /// Bit 0 scroll lock, bit 1 num lock, bit 2 caps lock.
    pub fn leds(&self) -> u8 {
        self.shared.leds.load(Ordering::Relaxed)
    }

    /// How often the guest changed its screen so far.
    pub fn updates(&self) -> u32 {
        self.shared.updates.load(Ordering::Relaxed)
    }

    /// Whether it makes sense to press lock keys now. A guest that did not report a change after the last
    /// time does not report them at all.
    pub fn may_correct_locks(&self) -> bool {
        !self.shared.locks_corrected.swap(true, Ordering::Relaxed)
    }

    pub fn set_visible(&self, visible: bool) {
        self.shared.viewers.lock().unwrap().window = visible;
        self.shared.visibility.notify_all();
    }

    /// For somebody who looks at the screen without a window. What they see first can be a second old if nobody
    /// was looking before.
    pub fn watch(&self) -> Watching<'_> {
        let mut viewers = self.shared.viewers.lock().unwrap();
        let was_seen = viewers.any();
        viewers.others += 1;
        drop(viewers);
        if !was_seen {
            self.shared.visibility.notify_all();
            std::thread::sleep(CATCH_UP);
        }
        Watching(self)
    }

    /// `scancode` is a PC set 1 make code; `extended` marks keys with an `E0` prefix.
    pub fn key(&self, scancode: u8, extended: bool, down: bool) {
        self.link.key(scancode, extended, down);
    }

    /// Presses or releases a letter on a desktop, whether or not a keyboard has it.
    pub fn letter(&self, letter: char, down: bool) {
        let symbol = match letter {
            '\n' | '\r' => 0xFF0D,
            '\t' => 0xFF09,
            '\u{8}' => 0xFF08,
            '\u{1b}' => 0xFF1B,
            ' '..='~' | '\u{a0}'..='\u{ff}' => letter as u32,
            other if other.is_control() => return,
            other => 0x0100_0000 | other as u32,
        };
        self.link.symbol(symbol, down);
    }

    /// Tells the programs of a desktop that they could have a text. They ask for it when somebody pastes.
    pub fn offer(&self) {
        self.link.tell(&clipboard::Word::Has(true));
    }

    /// Whether a program asked since the last call.
    pub fn take_question(&self) -> bool {
        self.shared.is_asked.swap(false, Ordering::SeqCst)
    }

    /// What to answer to that.
    pub fn provide(&self, text: &str) {
        let is_short = text.len() < clipboard::MOST / 2;
        self.link.tell(&clipboard::Word::Text(if is_short { text.into() } else { String::new() }));
    }

    /// What a program of a desktop copied since the last call.
    pub fn take_copied(&self) -> Option<String> {
        self.shared.copied.lock().unwrap().take()
    }

    pub fn pointer(&self, x: usize, y: usize, buttons: u8) {
        self.link.pointer(x, y, buttons);
    }

    pub fn pointer_relative(&self, dx: i32, dy: i32, buttons: u8) {
        self.link.motion(dx, dy, buttons);
    }

    /// The largest resolution the guest can have in that space.
    pub fn fit(&self, width: usize, height: usize) -> (usize, usize) {
        (width - width % self.link.width_step(), height & !1)
    }

    /// Asks the guest to change its resolution; honoured by GPUs with a hot-plug capable driver.
    pub fn request_size(&self, width: usize, height: usize, dpi: u32) {
        if self.can_resize() {
            self.link.request_size(width, height, dpi);
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.set_visible(true);
        self.link.close();
    }
}

type OnEvent = Arc<dyn Fn(DisplayEvent) + Send + Sync>;

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn only_the_latest_position_is_sent() {
        let (outbox, waiting) = channel();
        let at = |x: u8, buttons| Outgoing::Position(buttons, vec![x, buttons]);
        let messages = [at(1, 0), at(2, 0), at(2, 1), at(3, 1), at(3, 0), Outgoing::Other(vec![9]), at(4, 0), at(5, 0)];
        messages.into_iter().for_each(|m| outbox.send(m).unwrap());
        drop(outbox);
        let mut wire = Vec::new();
        deliver(&mut wire, &waiting);
        assert_eq!(wire, [2, 0, 3, 1, 3, 0, 9, 5, 0]);
    }

    #[test]
    fn changes_add_up_until_somebody_looks() {
        let s = Shared::new(Frame::blank(9, 9));
        assert!(s.mark(Area { x: 1, y: 1, w: 2, h: 2 }));
        assert!(!s.mark(Area { x: 5, y: 0, w: 1, h: 1 }));
        assert_eq!(s.dirty.lock().unwrap().take(), Some(Area { x: 1, y: 0, w: 5, h: 3 }));
        assert!(s.mark(Area { x: 0, y: 0, w: 1, h: 1 }));
    }

    #[test]
    fn frames_hand_out_copies_of_parts() {
        let mut f = Frame::blank(3, 2);
        f.own().copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(f.read(&Area { x: 1, y: 0, w: 2, h: 2 }), [2, 3, 5, 6]);
        assert!(f.read(&Area { x: 3, y: 2, w: 0, h: 0 }).is_empty());
    }
}
