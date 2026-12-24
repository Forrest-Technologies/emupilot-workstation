//! Guest windows on the host desktop.
//!
//! The guest's desktop is given the size of the host's monitor, so guest and host pixels line up. Every
//! guest window gets a host window at the same place that shows its part of the guest's screen, and mouse
//! and keyboard input goes back at the same position. The guest stays in charge: dragging a title bar
//! moves the window inside the guest, whose report then moves the host window.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emupilot_core::display::{DisplayEvent, button};
use emupilot_core::vm::{Session, Vm};
use emupilot_tools_proto::{GuestApp, GuestWindow, HostMessage, MAX_WINDOWS, Rect as GuestRect, WindowAction};
use emupilot_winkit::image;
use uuid::Uuid;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{DragAcceptFiles, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, Cmd, app, try_app};
use crate::console::{dropped_files, make_cursor, notches, resize_guest};
use crate::gfx::{Align, Canvas, Font, Rect};
use crate::icons::Icon;
use crate::menus::{self, Entry};
use crate::surface::{Surface, Target, color};
use crate::win::*;
use crate::{keyboard, seamless};

const MIRROR: PCWSTR = w!("EmuPilotSeamlessWindow");
const LAUNCHER: PCWSTR = w!("EmuPilotSeamlessLauncher");
const APP_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
/// How long the guest's idea of the active window is ignored after the user picked one on the host.
const SETTLE: Duration = Duration::from_millis(600);
const MAX_APPS: usize = 400;

/// VMs in Seamless, looked up from the display threads.
static ACTIVE: Mutex<Vec<Uuid>> = Mutex::new(Vec::new());
static REPAINT_PENDING: AtomicBool = AtomicBool::new(false);

pub fn repaint(id: Uuid) {
    if ACTIVE.lock().unwrap().contains(&id) && !REPAINT_PENDING.swap(true, Ordering::SeqCst) {
        on_ui(|| {
            REPAINT_PENDING.store(false, Ordering::SeqCst);
            let active: Vec<_> = app().unity.borrow().values().cloned().collect();
            active.iter().for_each(|u| u.repaint());
        });
    }
}

/// The host window that stands for one guest window.
struct Mirror {
    hwnd: HWND,
    info: RefCell<GuestWindow>,
    /// The part of the guest's screen it shows.
    area: Cell<GuestRect>,
    icon: Cell<HICON>,
}

pub struct Seamless {
    pub vm: Arc<Vm>,
    session: Arc<Session>,
    monitor: MONITORINFO,
    /// Host display scaling in percent.
    scale: u32,
    mirrors: RefCell<Vec<Rc<Mirror>>>,
    apps: RefCell<Vec<GuestApp>>,
    launcher: Surface,
    cursor: Cell<HCURSOR>,
    buttons: Cell<u8>,
    wheel: Cell<i32>,
    held: RefCell<HashSet<(u8, bool)>>,
    active: Cell<u64>,
    chosen: Cell<Option<Instant>>,
}

fn register(class: PCWSTR, procedure: WNDPROC, style: WNDCLASS_STYLES) {
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style,
        lpfnWndProc: procedure,
        hInstance: instance(),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&class) };
}

impl Seamless {
    pub fn enter(app: &App, vm: &Arc<Vm>, session: &Arc<Session>) -> Rc<Self> {
        let main = app.hwnd.get();
        let unity = Rc::new(Self {
            vm: vm.clone(),
            session: session.clone(),
            monitor: monitor_info(main),
            scale: (dpi_scale(main) * 100.0) as u32,
            mirrors: RefCell::default(),
            apps: RefCell::default(),
            launcher: Surface::default(),
            cursor: Cell::default(),
            buttons: Cell::default(),
            wheel: Cell::default(),
            held: RefCell::default(),
            active: Cell::default(),
            chosen: Cell::default(),
        });
        register(MIRROR, Some(mirror_procedure), CS_DBLCLKS);
        register(LAUNCHER, Some(launcher_procedure), CS_DBLCLKS);
        unity.create_launcher();
        ACTIVE.lock().unwrap().push(vm.id);
        unity.keep_visible();
        unity.on_display(DisplayEvent::Cursor);
        unity.announce();
        unity
    }

    /// Tells the guest what Seamless needs from it.
    pub fn announce(&self) {
        let (area, work) = (self.monitor.rcMonitor, self.monitor.rcWork);
        resize_guest(
            &self.vm,
            &self.session,
            (area.right - area.left) as usize,
            (area.bottom - area.top) as usize,
            dpi_of(self.launcher.hwnd.get()),
        );
        let work_area = GuestRect {
            x: work.left - area.left,
            y: work.top - area.top,
            w: work.right - work.left,
            h: work.bottom - work.top,
        };
        self.send(HostMessage::Unity { enabled: true, work_area, scale: self.scale });
        self.send(HostMessage::ListApps);
    }

    pub fn close(&self) {
        ACTIVE.lock().unwrap().retain(|id| *id != self.vm.id);
        self.release_keys();
        self.send(HostMessage::Unity { enabled: false, work_area: GuestRect::default(), scale: 100 });
        for mirror in self.mirrors.take() {
            mirror.destroy();
        }
        let _ = unsafe { DestroyWindow(self.launcher.hwnd.get()) };
        let _ = unsafe { DestroyCursor(self.cursor.take()) };
    }

    fn send(&self, message: HostMessage) {
        let _ = self.vm.send_tools(&message, &[]);
    }

    pub fn keep_visible(&self) {
        self.session.display.set_visible(true);
    }

    #[cfg(test)]
    pub fn launcher_hwnd(&self) -> HWND {
        self.launcher.hwnd.get()
    }

    pub fn has_input(&self) -> bool {
        let focus = unsafe { GetFocus() };
        !focus.is_invalid() && self.mirrors.borrow().iter().any(|m| m.hwnd == focus)
    }

    fn find(&self, id: u64) -> Option<Rc<Mirror>> {
        self.mirrors.borrow().iter().find(|m| m.info.borrow().id == id).cloned()
    }

    // ---- Windows -------------------------------------------------------------------------------------

    /// Brings the host's windows in line with a complete report from the guest.
    pub fn update(&self, active: u64, mut windows: Vec<GuestWindow>) {
        windows.truncate(MAX_WINDOWS);
        // Window procedures run during every call below, so no list stays borrowed.
        let known = self.mirrors.borrow().clone();
        let (kept, gone): (Vec<_>, Vec<_>) = known.into_iter().partition(|m| {
            let info = m.info.borrow();
            windows.iter().any(|w| (w.id, w.popup) == (info.id, info.popup))
        });
        *self.mirrors.borrow_mut() = kept;
        gone.iter().for_each(|m| m.destroy());

        // From the bottom up, so that owners exist before the dialogs that belong to them.
        for window in windows.iter().rev() {
            match self.find(window.id) {
                Some(mirror) => self.change(&mirror, window),
                None => self.create(window),
            }
        }
        self.restack(&windows);
        self.follow_activation(active);
    }

    /// The part of a guest window that is on the guest's screen, and therefore visible to us.
    fn visible_area(&self, r: GuestRect) -> GuestRect {
        let (w, h) = self.session.display.size();
        let (left, top) = (r.x.clamp(0, w as i32), r.y.clamp(0, h as i32));
        let right = r.x.saturating_add(r.w).clamp(left, w as i32);
        let bottom = r.y.saturating_add(r.h).clamp(top, h as i32);
        GuestRect { x: left, y: top, w: right - left, h: bottom - top }
    }

    fn create(&self, window: &GuestWindow) {
        let area = self.visible_area(window.rect);
        let origin = self.monitor.rcMonitor;
        let mut style = WS_POPUP;
        let mut ex_style = WINDOW_EX_STYLE(0);
        if window.popup {
            ex_style |= WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        } else {
            style |= WS_SYSMENU | WS_MINIMIZEBOX;
            if window.resizable {
                style |= WS_MAXIMIZEBOX;
            }
        }
        let owner = self.find(window.owner).filter(|_| !window.popup).map(|m| m.hwnd);
        let title = HSTRING::from(clean(&window.title));
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                MIRROR,
                &title,
                style,
                origin.left + area.x,
                origin.top + area.y,
                area.w.max(1),
                area.h.max(1),
                owner,
                None,
                Some(instance()),
                None,
            )
        };
        let Ok(hwnd) = hwnd else { return };
        without_ime(hwnd);
        let mirror =
            Rc::new(Mirror { hwnd, info: RefCell::new(window.clone()), area: Cell::new(area), icon: Cell::default() });
        self.mirrors.borrow_mut().push(mirror.clone());
        if !window.popup {
            self.set_taskbar_group(hwnd, &window.app);
            unsafe { DragAcceptFiles(hwnd, true) };
            self.send(HostMessage::GetIcon { id: window.id });
        }
        self.round_corners(&mirror);
        let show = match (window.minimized, area.w > 0 && area.h > 0) {
            (true, _) => SW_SHOWMINNOACTIVE,
            (false, true) => SW_SHOWNA,
            (false, false) => SW_HIDE,
        };
        let _ = unsafe { ShowWindow(hwnd, show) };
    }

    fn change(&self, mirror: &Mirror, window: &GuestWindow) {
        let old = mirror.info.replace(window.clone());
        if old.title != window.title {
            set_text(mirror.hwnd, &clean(&window.title));
        }
        if old.icon != window.icon && !window.popup {
            self.send(HostMessage::GetIcon { id: window.id });
        }
        // Only a change in the guest matters: a report sent before the guest heard about something the user
        // did on the host must not undo it.
        if old.minimized != window.minimized {
            let iconic = unsafe { IsIconic(mirror.hwnd) }.as_bool();
            if iconic != window.minimized {
                let _ = unsafe {
                    ShowWindow(mirror.hwnd, if window.minimized { SW_SHOWMINNOACTIVE } else { SW_SHOWNOACTIVATE })
                };
            }
        }
        if window.minimized {
            return;
        }
        let area = self.visible_area(window.rect);
        if mirror.area.replace(area) != area {
            self.place(mirror);
        }
        if old.maximized != window.maximized {
            self.round_corners(mirror);
        }
    }

    fn place(&self, mirror: &Mirror) {
        let (area, origin) = (mirror.area.get(), self.monitor.rcMonitor);
        let visible = area.w > 0 && area.h > 0;
        let flags =
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        let (x, y) = (origin.left + area.x, origin.top + area.y);
        let _ = unsafe { SetWindowPos(mirror.hwnd, None, x, y, area.w.max(1), area.h.max(1), flags) };
        invalidate(mirror.hwnd);
    }

    /// Puts our windows in the guest's order. Nothing happens while the order already matches, because
    /// moving them would also pull them in front of host windows that lie in between.
    fn restack(&self, windows: &[GuestWindow]) {
        let wanted: Vec<HWND> = windows
            .iter()
            .filter(|w| !w.popup && !w.minimized)
            .filter_map(|w| self.find(w.id))
            .map(|m| m.hwnd)
            .collect();
        let mut actual = Vec::new();
        let mut next = unsafe { GetTopWindow(None) };
        while let Ok(hwnd) = next {
            if wanted.contains(&hwnd) {
                actual.push(hwnd);
            }
            next = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        if actual == wanted {
            return;
        }
        for pair in wanted.windows(2) {
            let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER;
            let _ = unsafe { SetWindowPos(pair[1], Some(pair[0]), 0, 0, 0, 0, flags) };
        }
    }

    /// When the guest activates a window by itself, such as a new dialog, the host does the same, but only
    /// if the user is already working in one of the guest's windows.
    fn follow_activation(&self, active: u64) {
        if self.chosen.get().is_some_and(|at| at.elapsed() < SETTLE) || self.active.replace(active) == active {
            return;
        }
        let Some(mirror) = self.find(active).filter(|m| !m.info.borrow().popup) else { return };
        let foreground = unsafe { GetForegroundWindow() };
        let ours = self.mirrors.borrow().iter().any(|m| m.hwnd == foreground) || foreground == self.launcher.hwnd.get();
        if ours && foreground != mirror.hwnd {
            let _ = unsafe { SetForegroundWindow(mirror.hwnd) };
        }
    }

    /// Windows of one guest program share a taskbar button, separate from EmuPilot Workstation's own.
    fn set_taskbar_group(&self, hwnd: HWND, app: &str) {
        let mut hasher = DefaultHasher::new();
        app.to_lowercase().hash(&mut hasher);
        let id = format!("ForrestTechnologies.EmuPilotWorkstation.{}.{:x}", self.vm.id.simple(), hasher.finish());
        let set = || -> Result<()> {
            unsafe {
                let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd)?;
                store.SetValue(&APP_ID, &PROPVARIANT::from(id.as_str()))?;
                store.Commit()
            }
        };
        // Grouping is cosmetic.
        let _ = set();
    }

    /// Windows 11 rounds its windows, and the corners would show the guest's wallpaper.
    fn round_corners(&self, mirror: &Mirror) {
        if !self.vm.status().guest.os.contains("Windows 11") {
            return;
        }
        let shape = if mirror.info.borrow().maximized { DWMWCP_DONOTROUND } else { DWMWCP_ROUND };
        let _ = unsafe {
            let (value, size) = (&shape as *const _ as *const c_void, size_of_val(&shape) as u32);
            DwmSetWindowAttribute(mirror.hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, value, size)
        };
    }

    pub fn set_icon(&self, id: u64, png: &[u8]) {
        let Some(mirror) = self.find(id) else { return };
        let Ok(picture) = image::decode(png) else { return };
        if picture.width == 0 || picture.width > 512 || picture.height == 0 || picture.height > 512 {
            return;
        }
        let Ok(icon) = image::to_icon(&picture) else { return };
        for kind in [ICON_SMALL, ICON_BIG] {
            send(mirror.hwnd, WM_SETICON, kind as usize, icon.0 as isize);
        }
        let _ = unsafe { DestroyIcon(mirror.icon.replace(icon)) };
    }

    pub fn set_apps(&self, mut apps: Vec<GuestApp>) {
        apps.truncate(MAX_APPS);
        *self.apps.borrow_mut() = apps;
        invalidate(self.launcher.hwnd.get());
    }

    // ---- Picture -------------------------------------------------------------------------------------

    pub fn on_display(&self, event: DisplayEvent) {
        match event {
            DisplayEvent::Resized => {
                let mirrors = self.mirrors.borrow().clone();
                for mirror in &mirrors {
                    let rect = mirror.info.borrow().rect;
                    mirror.area.set(self.visible_area(rect));
                    if !mirror.info.borrow().minimized {
                        self.place(mirror);
                    }
                }
            }
            DisplayEvent::Cursor => {
                let cursor =
                    self.session.display.cursor().and_then(|shape| make_cursor(&shape, 1.0)).unwrap_or_default();
                let old = self.cursor.replace(cursor);
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                    let under = WindowFromPoint(p);
                    if self.mirrors.borrow().iter().any(|m| m.hwnd == under) {
                        self.show_cursor();
                    }
                    let _ = DestroyCursor(old);
                }
            }
            _ => {}
        }
    }

    fn show_cursor(&self) {
        let cursor = self.cursor.get();
        unsafe {
            SetCursor(if cursor.is_invalid() { LoadCursorW(None, IDC_ARROW).ok() } else { Some(cursor) });
        }
    }

    fn repaint(&self) {
        let Some(dirty) = self.session.display.take_dirty() else { return };
        for mirror in self.mirrors.borrow().iter() {
            let area = mirror.area.get();
            let r = RECT {
                left: (dirty.x as i32 - area.x).max(0),
                top: (dirty.y as i32 - area.y).max(0),
                right: ((dirty.x + dirty.w) as i32 - area.x).min(area.w),
                bottom: ((dirty.y + dirty.h) as i32 - area.y).min(area.h),
            };
            if r.left < r.right && r.top < r.bottom {
                let _ = unsafe { InvalidateRect(Some(mirror.hwnd), Some(&r), false) };
            }
        }
    }

    /// Copies straight from the guest's frame, so there is nothing to keep in step per window.
    fn paint(&self, mirror: &Mirror) {
        let mut ps = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(mirror.hwnd, &mut ps) };
        let (r, area) = (ps.rcPaint, mirror.area.get());
        self.session.display.with_frame(|frame| {
            let (x, y) = ((area.x + r.left).max(0) as usize, (area.y + r.top).max(0) as usize);
            let w = ((r.right - r.left) as usize).min(frame.width.saturating_sub(x));
            let h = ((r.bottom - r.top) as usize).min(frame.height.saturating_sub(y));
            if w == 0 || h == 0 {
                return;
            }
            // The first row needed counts as the first row of the picture, which avoids the different
            // meanings the source offset has for pictures stored from the top.
            let bits = frame.at(0, y).cast::<c_void>();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: frame.stride as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let (w, h) = (w as i32, h as i32);
            // SAFETY: the frame has `h` rows of `frame.stride` pixels from there on, as the header says.
            unsafe {
                StretchDIBits(dc, r.left, r.top, w, h, x as i32, 0, w, h, Some(bits), &info, DIB_RGB_COLORS, SRCCOPY)
            };
        });
        let _ = unsafe { EndPaint(mirror.hwnd, &ps) };
    }

    // ---- Input ---------------------------------------------------------------------------------------

    fn pointer(&self, buttons: u8) {
        self.buttons.set(buttons);
        let mut p = POINT::default();
        let _ = unsafe { GetCursorPos(&mut p) };
        let origin = self.monitor.rcMonitor;
        let (w, h) = self.session.display.size();
        let at = |v: i32, limit: usize| v.clamp(0, limit.saturating_sub(1) as i32) as usize;
        self.session.display.pointer(at(p.x - origin.left, w), at(p.y - origin.top, h), buttons);
    }

    fn on_button(&self, hwnd: HWND, bit: u8, down: bool) {
        let buttons = if down { self.buttons.get() | bit } else { self.buttons.get() & !bit };
        // Dragging continues outside the window.
        if down {
            unsafe { SetCapture(hwnd) };
        }
        self.pointer(buttons);
        if buttons == 0 {
            let _ = unsafe { ReleaseCapture() };
        }
    }

    fn on_key(&self, w: WPARAM, l: LPARAM, down: bool) {
        let Some((scancode, extended)) = keyboard::message_code(w, l) else { return };
        if down {
            self.held.borrow_mut().insert((scancode, extended));
        } else if !self.held.borrow_mut().remove(&(scancode, extended)) {
            return;
        }
        self.session.display.key(scancode, extended, down);
    }

    /// The host keeps Alt+Tab and the Windows key, so the guest may miss a key being let go.
    fn release_keys(&self) {
        for (scancode, extended) in self.held.borrow_mut().drain() {
            self.session.display.key(scancode, extended, false);
        }
    }

    fn act(&self, id: u64, action: WindowAction) {
        self.send(HostMessage::WindowAction { id, action });
    }

    fn on_message(&self, mirror: &Mirror, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let hwnd = mirror.hwnd;
        let (id, popup) = {
            let info = mirror.info.borrow();
            (info.id, info.popup)
        };
        match message {
            WM_PAINT => self.paint(mirror),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SETCURSOR => self.show_cursor(),
            WM_MOUSEACTIVATE if popup => return Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_MOUSEMOVE => self.pointer(self.buttons.get()),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => self.on_button(hwnd, button::LEFT, true),
            WM_LBUTTONUP => self.on_button(hwnd, button::LEFT, false),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => self.on_button(hwnd, button::RIGHT, true),
            WM_RBUTTONUP => self.on_button(hwnd, button::RIGHT, false),
            WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => self.on_button(hwnd, button::MIDDLE, true),
            WM_MBUTTONUP => self.on_button(hwnd, button::MIDDLE, false),
            WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
                let (forward, down) = (high(w.0 as isize) == XBUTTON2 as i32, message != WM_XBUTTONUP);
                if self.session.display.has_side_buttons() {
                    self.on_button(hwnd, if forward { button::EXTRA } else { button::SIDE }, down);
                } else if down {
                    let vm = self.vm.clone();
                    std::thread::spawn(move || vm.click_side_button(forward));
                }
                return Some(LRESULT(1));
            }
            WM_MOUSEWHEEL => {
                let count = notches(&self.wheel, high(w.0 as isize));
                let bit = if count > 0 { button::WHEEL_UP } else { button::WHEEL_DOWN };
                let held = self.buttons.get();
                for _ in 0..count.abs() {
                    self.pointer(held | bit);
                    self.pointer(held);
                }
            }
            WM_MOUSEHWHEEL => {
                self.send(HostMessage::ScrollSideways { delta: high(w.0 as isize) });
                return Some(LRESULT(1));
            }
            WM_CAPTURECHANGED => {
                if self.buttons.get() != 0 {
                    self.pointer(0);
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => self.on_key(w, l, true),
            WM_KEYUP | WM_SYSKEYUP => self.on_key(w, l, false),
            WM_CHAR | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR => {}
            WM_SETFOCUS => {
                keyboard::follow_locks(&self.session.display);
                seamless::input_gained(app().hwnd.get(), &self.vm);
            }
            WM_KILLFOCUS => {
                self.release_keys();
                seamless::input_lost(self.vm.id);
                let next = HWND(w.0 as *mut c_void);
                if !self.mirrors.borrow().iter().any(|m| m.hwnd == next) {
                    // Closes open menus, which would otherwise stay on the host's desktop.
                    self.active.set(0);
                    self.act(0, WindowAction::Activate);
                }
            }
            WM_ACTIVATE => {
                if w.0 as u32 & 0xFFFF != WA_INACTIVE && !popup && self.active.replace(id) != id {
                    self.chosen.set(Some(Instant::now()));
                    self.act(id, WindowAction::Activate);
                }
                // The default would only set the focus.
                return None;
            }
            WM_SYSCOMMAND => match w.0 as u32 & 0xFFF0 {
                SC_MINIMIZE => {
                    self.act(id, WindowAction::Minimize);
                    return None;
                }
                SC_RESTORE => {
                    self.act(id, WindowAction::Restore);
                    return None;
                }
                SC_MAXIMIZE => {
                    let maximized = mirror.info.borrow().maximized;
                    self.act(id, if maximized { WindowAction::Restore } else { WindowAction::Maximize });
                }
                // Alt belongs to the guest's menus.
                SC_KEYMENU | SC_MOVE | SC_SIZE => {}
                _ => return None,
            },
            WM_CLOSE => self.act(id, WindowAction::Close),
            WM_DROPFILES => seamless::send_files(&app(), &self.vm, dropped_files(HDROP(w.0 as *mut c_void))),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    // ---- Launcher ------------------------------------------------------------------------------------

    /// A small bar for starting guest programs and leaving Seamless.
    fn create_launcher(&self) {
        let work = self.monitor.rcWork;
        let k = self.scale as f32 / 100.0;
        let (w, h) = ((330.0 * k) as i32, (36.0 * k) as i32);
        let (x, y) = ((work.left + work.right - w) / 2, work.top + (8.0 * k) as i32);
        let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let title = HSTRING::from(self.vm.name());
        let hwnd = unsafe {
            CreateWindowExW(ex_style, LAUNCHER, &title, WS_POPUP, x, y, w, h, None, None, Some(instance()), None)
        };
        let Ok(hwnd) = hwnd else { return };
        self.launcher.attach(hwnd);
        let shape = DWMWCP_ROUND;
        let _ = unsafe {
            let (value, size) = (&shape as *const _ as *const c_void, size_of_val(&shape) as u32);
            DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, value, size)
        };
        show(hwnd, true);
    }

    fn paint_launcher(&self) {
        let s = &self.launcher;
        Canvas::paint(&s.canvas, s.hwnd.get(), |c| {
            s.begin();
            c.clear(color::BAR);
            c.frame(Rect::new(0.0, 0.0, c.width, c.height), color::LINE);
            let size = c.u(18.0);
            let top = ((c.height - size) / 2.0).floor();
            c.icon(Icon::Seamless, c.u(10.0), top, size, false);
            let (exit, apps) = (c.u(82.0), c.u(74.0));
            let name = Rect::new(c.u(36.0), 0.0, c.width - exit - apps - c.u(52.0), c.height);
            c.text(&self.vm.name(), name, Font::Bold, color::HEADING, Align::Left);
            let button = |x: f32, w: f32, text: &str, target: Target| {
                let area = Rect::new(x, c.u(5.0), w, c.height - c.u(10.0));
                let fill = if s.is_pressed(&target) {
                    color::PRESSED
                } else if s.is_hot(&target) {
                    color::HOVER
                } else {
                    color::TAB
                };
                c.round(area, 3.0, fill);
                c.text(text, area, Font::Normal, color::TEXT, Align::Center);
                s.add(area, target, "");
            };
            let ready = !self.apps.borrow().is_empty();
            button(
                c.width - exit - apps - c.u(12.0),
                apps,
                if ready { "Programs" } else { "Waiting..." },
                Target::GuestApps,
            );
            button(c.width - exit - c.u(6.0), exit, "Exit Seamless", Target::Cmd(Cmd::ToggleSeamless));
        });
    }

    fn app_menu(&self) -> Vec<Entry> {
        let item = |a: &GuestApp| Entry::Item {
            text: menus::escape(&clean(&a.name)),
            keys: "",
            icon: None,
            cmd: Cmd::LaunchApp(a.path.clone()),
            enabled: true,
            checked: false,
        };
        let apps = self.apps.borrow();
        let mut folders: Vec<&str> = apps.iter().map(|a| a.folder.as_str()).filter(|f| !f.is_empty()).collect();
        folders.sort_by_key(|f| f.to_lowercase());
        folders.dedup();
        let mut entries: Vec<Entry> = apps.iter().filter(|a| a.folder.is_empty()).map(item).collect();
        for folder in folders {
            let inside = apps.iter().filter(|a| a.folder == folder).map(item).collect();
            entries.push(Entry::Sub(menus::escape(&clean(folder)), None, inside));
        }
        entries
    }

    fn on_launcher_message(&self, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let s = &self.launcher;
        let hwnd = s.hwnd.get();
        match message {
            WM_PAINT => {
                self.paint_launcher();
                let _ = unsafe { ValidateRect(Some(hwnd), None) };
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_NCHITTEST => {
                let mut p = point_of(l);
                let _ = unsafe { ScreenToClient(hwnd, &mut p) };
                // Everything that is not a button moves the bar.
                let hit = if s.region_at(p).is_some() { HTCLIENT } else { HTCAPTION };
                return Some(LRESULT(hit as isize));
            }
            WM_SETCURSOR => {
                unsafe { SetCursor(LoadCursorW(None, IDC_ARROW).ok()) };
            }
            WM_MOUSEMOVE => s.mouse_move(point_of(l)),
            WM_MOUSELEAVE => s.mouse_leave(),
            WM_LBUTTONDOWN => drop(s.press(point_of(l))),
            WM_LBUTTONUP => {
                let vm = self.vm.clone();
                match s.release(point_of(l)) {
                    Some((Target::GuestApps, rect)) => {
                        let r = s.screen_rect(rect);
                        let at = POINT { x: r.left, y: r.bottom };
                        if let Some(cmd) = menus::track(hwnd, self.app_menu(), at, Some(r)) {
                            app().run(cmd, Some(vm));
                        }
                    }
                    // Leaving destroys this window, which has to wait until its message is handled.
                    Some((Target::Cmd(cmd), _)) => on_ui(move || app().run(cmd, Some(vm))),
                    _ => {}
                }
            }
            WM_CLOSE => {}
            _ => return None,
        }
        let _ = w;
        Some(LRESULT(0))
    }
}

impl Mirror {
    fn destroy(&self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
        let icon = self.icon.take();
        if !icon.is_invalid() {
            let _ = unsafe { DestroyIcon(icon) };
        }
    }
}

/// Titles come from the guest, which may put anything in them.
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(200).collect()
}

unsafe extern "system" fn mirror_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let find = |app: &App| {
        let active: Vec<_> = app.unity.borrow().values().cloned().collect();
        active.into_iter().find_map(|u| {
            let mirror = u.mirrors.borrow().iter().find(|m| m.hwnd == hwnd).cloned()?;
            Some((u, mirror))
        })
    };
    let handled = try_app().and_then(|a| find(&a)).and_then(|(u, m)| u.on_message(&m, message, w, l));
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, w, l) })
}

unsafe extern "system" fn launcher_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let unity = try_app().and_then(|a| a.unity.borrow().values().find(|u| u.launcher.hwnd.get() == hwnd).cloned());
    let handled = unity.and_then(|u| u.on_launcher_message(message, w, l));
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, w, l) })
}
