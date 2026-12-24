//! The screen of a running VM, and keyboard and mouse input to it.
//!
//! The guest has the keyboard while the console has the focus. Guests that understand positions share the
//! host's pointer, so input follows it: moving in gives the guest the keyboard, moving out takes it back.
//! For guests that only understand motion the pointer is captured by a click. Ctrl+Alt always lets go.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use emupilot_core::display::{Area, CursorShape, DisplayEvent, button};
use emupilot_core::prefs::Stretch;
use emupilot_core::vm::{Power, Session, Vm};
use emupilot_tools_proto::HostMessage;
use uuid::Uuid;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, app, try_app};
use crate::bar::Bar;
use crate::gfx::{Canvas, Rect, dib, icon_from_bitmap, update_bitmap};
use crate::note::Note;
use crate::win::*;
use crate::{keyboard, seamless, shell};

const CLASS: PCWSTR = w!("EmuPilotConsole");
const TIMER_FIT: usize = 1;
const TIMER_BAR: usize = 2;
/// Title bars and tabs in the guest are at the edge of the screen too, so passing by does not bring out the
/// bar. Resting there does.
const BAR_DELAY: u32 = 200;

/// Window showing a VM's frames, looked up from the display threads.
static SHOWN: Mutex<Option<(Uuid, isize)>> = Mutex::new(None);

pub fn repaint(id: Uuid) {
    if let Some((shown, hwnd)) = *SHOWN.lock().unwrap()
        && shown == id
    {
        invalidate(HWND(hwnd as *mut c_void));
    }
}

/// A guest screen uploaded to a window surface.
#[derive(Default)]
pub struct Picture {
    bitmap: Option<(ID2D1Bitmap, u32, usize, usize)>,
}

impl Picture {
    /// Uploads what changed and returns the bitmap with the guest's size.
    pub fn sync(&mut self, canvas: &Canvas, session: &Session) -> Option<(&ID2D1Bitmap, usize, usize)> {
        let dirty = session.display.take_dirty();
        session.display.with_frame(|frame| {
            let (w, h) = (frame.width, frame.height);
            if w == 0 || h == 0 {
                return;
            }
            let fits =
                matches!(&self.bitmap, Some((_, serial, bw, bh)) if (*serial, *bw, *bh) == (canvas.serial, w, h));
            if !fits {
                self.bitmap = canvas.bitmap(w as u32, h as u32).map(|b| (b, canvas.serial, w, h));
            }
            let Some((bitmap, ..)) = &self.bitmap else { return };
            match dirty {
                _ if !fits => update_bitmap(bitmap, frame, &Area { x: 0, y: 0, w, h }),
                Some(part) => update_bitmap(bitmap, frame, &part),
                None => {}
            }
        });
        self.bitmap.as_ref().map(|(b, _, w, h)| (b, *w, *h))
    }

    /// Uploads the whole screen and leaves the record of changes to the window that shows the console.
    pub fn copy(&mut self, canvas: &Canvas, session: &Session) -> Option<(&ID2D1Bitmap, usize, usize)> {
        session.display.with_frame(|frame| {
            let (w, h) = (frame.width, frame.height);
            if w == 0 || h == 0 {
                return;
            }
            if !matches!(&self.bitmap, Some((_, serial, bw, bh)) if (*serial, *bw, *bh) == (canvas.serial, w, h)) {
                self.bitmap = canvas.bitmap(w as u32, h as u32).map(|b| (b, canvas.serial, w, h));
            }
            if let Some((bitmap, ..)) = &self.bitmap {
                update_bitmap(bitmap, frame, &Area { x: 0, y: 0, w, h });
            }
        });
        self.last(canvas)
    }

    /// The bitmap from the last upload, if it still belongs to this surface.
    pub fn last(&self, canvas: &Canvas) -> Option<(&ID2D1Bitmap, usize, usize)> {
        self.bitmap.as_ref().filter(|b| b.1 == canvas.serial).map(|(b, _, w, h)| (b, *w, *h))
    }

    pub fn forget(&mut self) {
        self.bitmap = None;
    }
}

#[derive(Default)]
pub struct Console {
    pub hwnd: Cell<HWND>,
    vm: RefCell<Option<Arc<Vm>>>,
    session: RefCell<Option<Arc<Session>>>,
    canvas: RefCell<Option<Canvas>>,
    picture: RefCell<Picture>,
    buttons: Cell<u8>,
    /// The part of a notch the wheel has turned.
    wheel: Cell<i32>,
    /// The guest only understands motion. The pointer is held in place, and the mouse itself is read.
    captured: Cell<bool>,
    /// Where a mouse that reports positions was last, such as one in a remote session.
    last_position: Cell<Option<POINT>>,
    inside: Cell<bool>,
    /// The pointer touches the upper edge of the full screen.
    at_edge: Cell<bool>,
    /// The user pressed Ctrl+Alt with the pointer inside, so its presence does not mean anything.
    resting: Cell<bool>,
    cursor: Cell<HCURSOR>,
    has_shape: Cell<bool>,
    scroll: Cell<(f32, f32)>,
    bar: Bar,
    note: Note,
    #[cfg(test)]
    pub paints: Cell<u32>,
}

impl Console {
    pub fn create(&self, parent: HWND) {
        unsafe {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(procedure),
                hInstance: instance(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&class);
            let style = WS_CHILD | WS_CLIPSIBLINGS;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                None,
                style,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                Some(instance()),
                None,
            );
            self.hwnd.set(hwnd.unwrap_or_default());
            DragAcceptFiles(self.hwnd.get(), true);
            without_ime(self.hwnd.get());
        }
        self.bar.create(parent);
        self.note.create(parent);
    }

    pub fn vm(&self) -> Option<Arc<Vm>> {
        self.vm.borrow().clone()
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.session.borrow().clone()
    }

    pub fn has_input(&self) -> bool {
        keyboard::active()
    }

    fn is_absolute(&self) -> bool {
        self.session().is_some_and(|s| s.display.is_absolute())
    }

    /// Whether input goes where the pointer is.
    pub fn follows_pointer(&self) -> bool {
        self.is_absolute() && app().prefs(|p| p.grab_on_motion)
    }

    /// Whether the user has let go of the guest with the pointer still over it.
    pub fn is_resting(&self) -> bool {
        self.resting.get()
    }

    fn is_running(&self) -> bool {
        self.vm().is_some_and(|vm| vm.power() == Power::Running && !seamless::in_unity(Some(&vm)))
    }

    /// Shows another VM, or nothing.
    pub fn attach(&self, vm: Option<Arc<Vm>>) {
        let session = vm.as_ref().and_then(|v| v.session());
        let same = match (&*self.session.borrow(), &session) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let had_focus = self.has_input();
        if !same {
            if let Some(old) = self.session() {
                old.display.set_visible(false);
            }
            *SHOWN.lock().unwrap() = session.as_ref().and(vm.as_ref()).map(|v| (v.id, self.hwnd.get().0 as isize));
            if let Some(session) = &session {
                session.display.set_visible(true);
            }
            self.scroll.set((0.0, 0.0));
            self.picture.borrow_mut().forget();
            self.capture_pointer(false);
            *self.vm.borrow_mut() = vm;
            *self.session.borrow_mut() = session;
        }
        if had_focus {
            match self.session() {
                Some(session) if self.is_running() => keyboard::enter(&session),
                _ => self.focus_main(),
            }
        }
        if !same {
            self.update_cursor();
            self.layout_changed();
            self.show_agent();
        }
    }

    /// Shows who else is using this virtual machine.
    pub fn show_agent(&self) {
        let vm = self.session().and(self.vm());
        self.note.update(vm.and_then(|vm| app().agents.usage(vm.id)), self.hwnd.get());
    }

    pub fn note(&self) -> &Note {
        &self.note
    }

    /// Gives the guest the keyboard.
    pub fn focus(&self) {
        if self.is_running() && is_visible(self.hwnd.get()) {
            self.resting.set(false);
            let _ = unsafe { SetFocus(Some(self.hwnd.get())) };
        }
    }

    fn focus_main(&self) {
        let _ = unsafe { SetFocus(Some(app().hwnd.get())) };
    }

    /// The user pressed Ctrl+Alt.
    pub fn leave(&self) {
        self.resting.set(window_under_pointer() == self.hwnd.get());
        self.focus_main();
        if app().full_screen.get().is_some() {
            self.bar.show(&app());
        }
    }

    /// A key typed while the console is on screen goes to the guest, which has the keyboard from then on.
    pub fn grab_with_key(&self, message: &MSG) -> bool {
        let key = VIRTUAL_KEY(message.wParam.0 as u16);
        let alone = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_CAPITAL, VK_NUMLOCK, VK_SCROLL, VK_LWIN, VK_RWIN].contains(&key);
        let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        if alone || down(VK_LWIN) || down(VK_RWIN) || !app().prefs(|p| p.grab_on_key) {
            return false;
        }
        self.focus();
        if !self.has_input() {
            return false;
        }
        keyboard::first_key(message.wParam, message.lParam);
        true
    }

    pub fn layout_changed(&self) {
        invalidate(self.hwnd.get());
        if self.autofit() {
            unsafe { SetTimer(Some(self.hwnd.get()), TIMER_FIT, 300, None) };
        }
    }

    fn autofit(&self) -> bool {
        self.vm().is_some_and(|vm| vm.status().config.options.autofit_guest)
            && !seamless::in_unity(self.vm().as_deref())
    }

    /// Asks the guest to match the console's size.
    pub fn fit_guest(&self) {
        let (Some(vm), Some(session)) = (self.vm(), self.session()) else { return };
        let r = client_rect(self.hwnd.get());
        if r.right < 320 || r.bottom < 200 {
            return;
        }
        resize_guest(&vm, &session, r.right as usize, r.bottom as usize, dpi_of(self.hwnd.get()));
    }

    /// Resizes the main window so the guest is shown pixel for pixel.
    pub fn fit_window(&self, app: &App) {
        let Some(session) = self.session() else { return };
        let (w, h) = session.display.size();
        let hwnd = app.hwnd.get();
        let (outer, inner) = (window_rect(hwnd), client_rect(self.hwnd.get()));
        let work = monitor_info(hwnd).rcWork;
        let width = (outer.right - outer.left - inner.right + w as i32).min(work.right - work.left);
        let height = (outer.bottom - outer.top - inner.bottom + h as i32).min(work.bottom - work.top);
        let x = outer.left.min(work.right - width).max(work.left);
        let y = outer.top.min(work.bottom - height).max(work.top);
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = MoveWindow(hwnd, x, y, width, height, true);
        }
    }

    pub fn on_display(&self, id: Uuid, event: DisplayEvent) {
        if self.vm().is_none_or(|vm| vm.id != id) {
            return;
        }
        match event {
            DisplayEvent::Cursor => self.update_cursor(),
            DisplayEvent::Resized => {
                self.update_cursor();
                invalidate(self.hwnd.get());
            }
            DisplayEvent::Pointer => {
                if self.is_absolute() {
                    self.capture_pointer(false);
                }
                self.show_cursor_if_inside();
                shell::status_changed();
            }
            _ => {}
        }
    }

    // ---- Picture -------------------------------------------------------------------------------------

    /// Where the guest screen is drawn.
    pub fn view(&self, guest: (usize, usize)) -> Rect {
        let area = client_rect(self.hwnd.get());
        let (cw, ch) = (area.right as f32, area.bottom as f32);
        let (gw, gh) = (guest.0.max(1) as f32, guest.1.max(1) as f32);
        let stretch = try_app().map_or(Stretch::KeepAspect, |a| a.prefs(|p| p.stretch));
        let scale = match stretch {
            Stretch::Free => return Rect::new(0.0, 0.0, cw, ch),
            Stretch::None => 1.0,
            Stretch::KeepAspect => {
                let fit = (cw / gw).min(ch / gh);
                // A guest that follows the window can be a few pixels smaller; magnifying that only blurs.
                if (1.0..1.04).contains(&fit) { 1.0 } else { fit }
            }
        };
        let (w, h) = ((gw * scale).round(), (gh * scale).round());
        let (sx, sy) = self.scroll.get();
        let place = |space: f32, size: f32, scroll: f32| {
            if size <= space { ((space - size) / 2.0).floor() } else { -scroll.clamp(0.0, size - space) }
        };
        Rect::new(place(cw, w, sx), place(ch, h, sy), w, h)
    }

    fn paint(&self) {
        let hwnd = self.hwnd.get();
        let Some(session) = self.session() else { return };
        let vm = self.vm();
        #[cfg(test)]
        self.paints.set(self.paints.get() + 1);
        Canvas::paint(&self.canvas, hwnd, |c| {
            c.clear(0x000001);
            if seamless::in_unity(vm.as_deref()) {
                seamless::paint_placeholder(c);
                return;
            }
            if let Some((bitmap, w, h)) = self.picture.borrow_mut().sync(c, &session) {
                let to = self.view((w, h));
                c.draw_bitmap(bitmap, to, None, to.w != w as f32 || to.h != h as f32);
                // Our own pointer stands in for the guest's only as long as it goes where ours goes.
                if !session.display.is_absolute()
                    && let (Some(Some((x, y))), Some(shape)) = (session.display.cursor_spot(), session.display.cursor())
                {
                    let scale = to.w / w as f32;
                    c.clip(to, || c.pointer(&shape, to.x + x as f32 * scale, to.y + y as f32 * scale, scale));
                }
            }
        });
    }

    fn update_cursor(&self) {
        let session = self.session();
        let shape = session.as_ref().and_then(|s| s.display.cursor());
        self.has_shape.set(shape.is_some());
        let shape = shape.filter(|_| session.is_some_and(|s| s.display.cursor_spot() != Some(None)));
        let guest = self.session().map_or((1, 1), |s| s.display.size());
        let scale = self.view(guest).w / guest.0.max(1) as f32;
        let new = shape.and_then(|s| make_cursor(&s, scale)).unwrap_or_default();
        let old = self.cursor.replace(new);
        if !old.is_invalid() {
            let _ = unsafe { DestroyCursor(old) };
        }
        self.show_cursor_if_inside();
    }

    fn show_cursor_if_inside(&self) {
        if window_under_pointer() == self.hwnd.get() {
            self.show_cursor();
        }
    }

    fn show_cursor(&self) {
        let cursor = if self.captured.get() {
            None
        } else if self.has_input() && self.is_absolute() {
            match (self.has_shape.get(), self.cursor.get()) {
                // The guest hides its pointer.
                (true, shape) => Some(shape).filter(|c| !c.is_invalid()),
                (false, _) => Some(dot()),
            }
        } else {
            unsafe { LoadCursorW(None, IDC_ARROW) }.ok()
        };
        unsafe { SetCursor(cursor) };
    }

    // ---- Pointer -------------------------------------------------------------------------------------

    fn capture_pointer(&self, capture: bool) {
        if self.captured.replace(capture) == capture {
            return;
        }
        let mouse = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: if capture { RAWINPUTDEVICE_FLAGS(0) } else { RIDEV_REMOVE },
            hwndTarget: if capture { self.hwnd.get() } else { HWND::default() },
        };
        self.last_position.set(None);
        unsafe {
            let _ = RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32);
        }
        if capture {
            self.hold_pointer();
        } else {
            confine_pointer(None);
        }
        self.show_cursor();
        shell::status_changed();
    }

    /// Keeps the pointer in the middle, where it cannot reach another window. Windows forgets the limits
    /// whenever windows move or change places.
    fn hold_pointer(&self) {
        let r = window_rect(self.hwnd.get());
        let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        confine_pointer(Some(RECT { left: x, top: y, right: x + 1, bottom: y + 1 }));
    }

    fn on_mouse(&self, l: LPARAM) {
        if !self.captured.get() {
            return;
        }
        let mut input = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let target = Some(&mut input as *mut _ as *mut c_void);
        // SAFETY: the union holds a mouse when the header says so.
        let mouse = unsafe {
            if GetRawInputData(HRAWINPUT(l.0 as *mut c_void), RID_INPUT, target, &mut size, header) == u32::MAX
                || input.header.dwType != RIM_TYPEMOUSE.0
            {
                return;
            }
            input.data.mouse
        };
        let mut motion = POINT { x: mouse.lLastX, y: mouse.lLastY };
        if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 != 0 {
            let whole = mouse.usFlags.0 & MOUSE_VIRTUAL_DESKTOP.0 != 0;
            let (w, h) = if whole { (SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN) } else { (SM_CXSCREEN, SM_CYSCREEN) };
            let scale = |v: i32, metric| (v as i64 * unsafe { GetSystemMetrics(metric) } as i64 / 65535) as i32;
            let now = POINT { x: scale(motion.x, w), y: scale(motion.y, h) };
            let before = self.last_position.replace(Some(now)).unwrap_or(now);
            motion = POINT { x: now.x - before.x, y: now.y - before.y };
        }
        self.moved_by(motion);
        self.hold_pointer();
    }

    pub fn moved_by(&self, motion: POINT) {
        if let Some(session) = self.session()
            && motion != POINT::default()
        {
            session.display.pointer_relative(motion.x, motion.y, self.buttons.get());
        }
    }

    fn pointer(&self, at: POINT, buttons: u8) {
        let Some(session) = self.session() else { return };
        self.buttons.set(buttons);
        let display = &session.display;
        if !display.is_absolute() {
            display.pointer_relative(0, 0, buttons);
            return;
        }
        let guest = display.size();
        let view = self.view(guest);
        let map = |v: i32, start: f32, size: f32, limit: usize| {
            (((v as f32 - start) / size * limit as f32).max(0.0) as usize).min(limit.saturating_sub(1))
        };
        display.pointer(map(at.x, view.x, view.w, guest.0), map(at.y, view.y, view.h, guest.1), buttons);
    }

    fn on_button(&self, at: POINT, bit: u8, down: bool) {
        if down {
            if !self.has_input() {
                if !app().prefs(|p| p.grab_on_click) {
                    return;
                }
                self.focus();
                if !self.has_input() {
                    return;
                }
            }
            if !self.is_absolute() && !self.captured.get() {
                // This click only means "take my mouse".
                self.capture_pointer(true);
                return;
            }
            keyboard::before_pointer();
            unsafe { SetCapture(self.hwnd.get()) };
        } else if self.buttons.get() & bit == 0 {
            return;
        }
        let buttons = if down { self.buttons.get() | bit } else { self.buttons.get() & !bit };
        self.pointer(at, buttons);
        if buttons == 0 {
            let _ = unsafe { ReleaseCapture() };
            if window_under_pointer() != self.hwnd.get() {
                self.on_leave();
            }
        }
    }

    fn on_side_button(&self, at: POINT, forward: bool, down: bool) {
        if self.session().is_some_and(|s| s.display.has_side_buttons()) {
            self.on_button(at, if forward { button::EXTRA } else { button::SIDE }, down);
        } else if let Some(vm) = self.vm().filter(|_| down && self.has_input()) {
            std::thread::spawn(move || vm.click_side_button(forward));
        }
    }

    fn on_wheel(&self, screen: POINT, delta: i32) {
        let count = notches(&self.wheel, delta);
        if count == 0 || !self.is_running() || !(self.is_absolute() || self.captured.get()) {
            return;
        }
        let mut at = screen;
        let _ = unsafe { ScreenToClient(self.hwnd.get(), &mut at) };
        let bit = if count > 0 { button::WHEEL_UP } else { button::WHEEL_DOWN };
        keyboard::before_pointer();
        let held = self.buttons.get();
        for _ in 0..count.abs() {
            self.pointer(at, held | bit);
            self.pointer(at, held);
        }
    }

    fn on_move(&self, at: POINT) {
        if !self.inside.replace(true) {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd.get(),
                ..Default::default()
            };
            let _ = unsafe { TrackMouseEvent(&mut track) };
        }
        if self.captured.get() {
            return;
        }
        let app = app();
        let main = app.hwnd.get();
        if unsafe { GetActiveWindow() } == main && self.buttons.get() == 0 {
            if app.full_screen.get().is_some() && at.y <= 1 {
                if !self.at_edge.replace(true) {
                    unsafe { SetTimer(Some(self.hwnd.get()), TIMER_BAR, BAR_DELAY, None) };
                }
            } else {
                self.at_edge.set(false);
            }
            // Someone typing in the library's search box keeps the keyboard.
            if !self.has_input() && !self.resting.get() && self.follows_pointer() && unsafe { GetFocus() } == main {
                self.focus();
            }
        }
        self.pan(at);
        // An agent at work is not disturbed by a pointer that passes by. A click still gets through.
        let elsewhere = self.buttons.get() == 0 && self.vm().is_some_and(|vm| app.agents.is_acting(vm.id));
        if self.has_input() && !elsewhere {
            self.pointer(at, self.buttons.get());
        }
    }

    fn on_leave(&self) {
        self.inside.set(false);
        self.at_edge.set(false);
        let under = window_under_pointer();
        if under == self.hwnd.get() || under == self.bar.hwnd() || self.captured.get() || self.buttons.get() != 0 {
            return;
        }
        self.resting.set(false);
        if self.has_input() && self.follows_pointer() {
            self.focus_main();
        }
        shell::status_changed();
    }

    /// A guest larger than the window moves under the pointer, so every part of it can be reached.
    fn pan(&self, at: POINT) {
        let Some(session) = self.session() else { return };
        let (area, view) = (client_rect(self.hwnd.get()), self.view(session.display.size()));
        let share = |at: i32, space: i32, size: f32| {
            // The outer tenth counts as the edge.
            let position = (at as f32 / space.max(1) as f32 * 1.25 - 0.125).clamp(0.0, 1.0);
            position * (size - space as f32).max(0.0)
        };
        let scroll = (share(at.x, area.right, view.w), share(at.y, area.bottom, view.h));
        if scroll != self.scroll.replace(scroll) {
            invalidate(self.hwnd.get());
        }
    }

    pub fn announce_full_screen(&self) {
        self.bar.announce(&app());
    }

    pub fn hide_bar(&self) {
        self.bar.hide();
    }

    pub fn refresh_bar(&self) {
        self.bar.refresh();
    }
}

pub fn resize_guest(vm: &Vm, session: &Session, width: usize, height: usize, dpi: u32) {
    let (width, height) = session.display.fit(width, height);
    if session.display.size() == (width, height) {
        return;
    }
    if session.display.can_resize() {
        session.display.request_size(width, height, dpi);
    }
    // Display drivers that do not follow the virtual GPU are asked through EmuPilot Tools.
    let _ = vm.send_tools(&HostMessage::SetResolution { width: width as u32, height: height as u32 }, &[]);
}

pub fn make_cursor(shape: &CursorShape, scale: f32) -> Option<HCURSOR> {
    if shape.width == 0 || shape.height == 0 || shape.pixels.len() < shape.width * shape.height {
        return None;
    }
    let scale = scale.clamp(0.25, 4.0);
    let scaled = |v: usize| ((v as f32 * scale).ceil() as usize).max(1);
    // Icons made from bitmaps are square here, which keeps the mask simple.
    let size = scaled(shape.width.max(shape.height)).min(256);
    let (dc, bitmap, bits) = dib(size as i32, size as i32);
    if bits.is_null() {
        return None;
    }
    // SAFETY: the section holds size * size pixels.
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits, size * size) };
    for (i, pixel) in pixels.iter_mut().enumerate() {
        let (x, y) = (((i % size) as f32 / scale) as usize, ((i / size) as f32 / scale) as usize);
        if x < shape.width && y < shape.height {
            *pixel = shape.pixels[y * shape.width + x];
        }
    }
    let hot = |v: usize| ((v as f32 * scale) as u32).min(size as u32 - 1);
    let cursor = icon_from_bitmap(bitmap, size as i32, Some((hot(shape.hot_x), hot(shape.hot_y))));
    unsafe {
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bitmap.into());
    }
    Some(HCURSOR(cursor.0))
}

/// Turns wheel motion into whole notches. Touch pads report it in many small steps.
pub fn notches(rest: &Cell<i32>, delta: i32) -> i32 {
    const NOTCH: i32 = WHEEL_DELTA as i32;
    // Turning back starts at once.
    let before = if (rest.get() > 0) == (delta > 0) { rest.get() } else { 0 };
    rest.set((before + delta) % NOTCH);
    (before + delta) / NOTCH
}

/// Shown while the guest has not described its pointer: it may draw one by itself, but a text screen has none.
fn dot() -> HCURSOR {
    static DOT: std::sync::OnceLock<isize> = std::sync::OnceLock::new();
    let handle = *DOT.get_or_init(|| {
        const SIZE: usize = 5;
        let edge = |i: usize| i.is_multiple_of(SIZE - 1);
        let pixel = |i: usize| match (edge(i % SIZE), edge(i / SIZE)) {
            (true, true) => 0,
            (false, false) => 0xFFFF_FFFF,
            _ => 0xFF00_0000,
        };
        let pixels = (0..SIZE * SIZE).map(pixel).collect();
        let shape = CursorShape { width: SIZE, height: SIZE, hot_x: SIZE / 2, hot_y: SIZE / 2, pixels };
        make_cursor(&shape, dpi_scale(app().hwnd.get())).unwrap_or_default().0 as isize
    });
    HCURSOR(handle as *mut c_void)
}

impl Console {
    pub fn bar(&self) -> &Bar {
        &self.bar
    }

    fn on_message(&self, hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        match message {
            WM_PAINT => {
                self.paint();
                let _ = unsafe { ValidateRect(Some(hwnd), None) };
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                self.layout_changed();
                self.show_agent();
                if self.captured.get() {
                    self.hold_pointer();
                }
            }
            WM_TIMER if w.0 == TIMER_FIT => {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_FIT) };
                if self.autofit() {
                    self.fit_guest();
                }
            }
            WM_TIMER if w.0 == TIMER_BAR => {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_BAR) };
                if self.at_edge.replace(false) && self.buttons.get() == 0 && app().full_screen.get().is_some() {
                    self.bar.show(&app());
                }
            }
            WM_SETFOCUS => {
                if let Some(session) = self.session().filter(|_| self.is_running()) {
                    keyboard::enter(&session);
                }
                self.show_cursor_if_inside();
                shell::status_changed();
                if let Some(vm) = self.vm() {
                    seamless::input_gained(app().hwnd.get(), &vm);
                }
            }
            WM_KILLFOCUS => {
                self.capture_pointer(false);
                if self.buttons.get() != 0 {
                    // Ends a drag through WM_CAPTURECHANGED.
                    let _ = unsafe { ReleaseCapture() };
                }
                keyboard::leave();
                self.show_cursor_if_inside();
                shell::status_changed();
                if let Some(vm) = self.vm() {
                    seamless::input_lost(vm.id);
                }
            }
            WM_INPUT => {
                self.on_mouse(l);
                // Windows wants to clean up.
                return None;
            }
            WM_MOUSELEAVE => self.on_leave(),
            WM_SETCURSOR if low(l.0) == HTCLIENT as i32 => self.show_cursor(),
            WM_MOUSEMOVE => self.on_move(point_of(l)),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => self.on_button(point_of(l), button::LEFT, true),
            WM_LBUTTONUP => self.on_button(point_of(l), button::LEFT, false),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => self.on_button(point_of(l), button::RIGHT, true),
            WM_RBUTTONUP => self.on_button(point_of(l), button::RIGHT, false),
            WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => self.on_button(point_of(l), button::MIDDLE, true),
            WM_MBUTTONUP => self.on_button(point_of(l), button::MIDDLE, false),
            WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
                self.on_side_button(point_of(l), high(w.0 as isize) == XBUTTON2 as i32, message != WM_XBUTTONUP);
                return Some(LRESULT(1));
            }
            WM_MOUSEWHEEL => self.on_wheel(point_of(l), high(w.0 as isize)),
            WM_MOUSEHWHEEL => {
                if let Some(vm) = self.vm() {
                    let _ = vm.send_tools(&HostMessage::ScrollSideways { delta: high(w.0 as isize) }, &[]);
                }
                return Some(LRESULT(1));
            }
            WM_CAPTURECHANGED => {
                if self.buttons.replace(0) != 0 {
                    let mut p = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut p);
                        let _ = ScreenToClient(hwnd, &mut p);
                    }
                    self.pointer(p, 0);
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => keyboard::window_key(w, l, true),
            WM_KEYUP | WM_SYSKEYUP => keyboard::window_key(w, l, false),
            WM_CHAR | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR => {}
            WM_GETDLGCODE => return Some(LRESULT(DLGC_WANTALLKEYS as isize)),
            WM_DROPFILES => {
                let files = dropped_files(HDROP(w.0 as *mut c_void));
                if let Some(vm) = self.vm() {
                    seamless::send_files(&app(), &vm, files);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

pub fn dropped_files(drop: HDROP) -> Vec<std::path::PathBuf> {
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        let files = (0..count)
            .map(|i| {
                let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                let n = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                String::from_utf16_lossy(&name[..n]).into()
            })
            .collect();
        DragFinish(drop);
        files
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let handled =
        try_app().filter(|a| a.console.hwnd.get() == hwnd).and_then(|a| a.console.on_message(hwnd, message, w, l));
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, w, l) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_steps_of_a_touch_pad_add_up() {
        let rest = Cell::new(0);
        assert_eq!([30, 30, 30, 30, 30].map(|d| notches(&rest, d)), [0, 0, 0, 1, 0]);
        assert_eq!(notches(&rest, -120), -1, "turning back is not delayed");
        assert_eq!(notches(&rest, 360), 3);
        assert_eq!([-100, -100].map(|d| notches(&rest, d)), [0, -1]);
        assert_eq!(rest.get(), -80);
    }
}
