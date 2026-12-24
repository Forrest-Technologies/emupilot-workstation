//! Follows the windows on the desktop while the host shows them in Seamless.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use emupilot_tools_proto::{GuestMessage, GuestWindow, MAX_WINDOWS, Rect, WindowAction};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::session::{Outbox, WM_LOOK};
use crate::{apps, display};

/// Shortest time between two looks, about one frame.
const FRAME: Duration = Duration::from_millis(12);
const TIMER_SOON: usize = 1;
/// Catches what no event tells, and puts back what Explorer changes.
const TIMER_REGULAR: usize = 2;
/// Stands for the whole screen while Windows shows a consent prompt, the lock screen or the like.
const SECURE_DESKTOP: u64 = 1;

/// Surfaces of the desktop itself, which Seamless leaves out.
const SHELL: [&str; 9] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "EdgeUiInputTopWndClass",
    "Windows.Internal.Shell.TabProxyWindow",
    "ApplicationManager_DesktopShellWindow",
    "ForegroundStaging",
];

static LOOK_PENDING: AtomicBool = AtomicBool::new(false);
static TARGET: AtomicIsize = AtomicIsize::new(0);

/// What stays the same for as long as a window exists, or changes with its title.
struct Details {
    title: String,
    app: String,
    icon: u64,
}

pub struct Tracker {
    hwnd: HWND,
    outbox: Arc<Outbox>,
    hooks: Vec<HWINEVENTHOOK>,
    details: HashMap<u64, Details>,
    last_look: Cell<Option<Instant>>,
    last_report: Option<GuestMessage>,
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _: u32, _: HWND, object: i32, child: i32, _: u32, _: u32) {
    let window = object == OBJID_WINDOW.0 && child == CHILDID_SELF as i32;
    if window && !LOOK_PENDING.swap(true, Ordering::SeqCst) {
        let target = HWND(TARGET.load(Ordering::SeqCst) as *mut _);
        let _ = unsafe { PostMessageW(Some(target), WM_LOOK, WPARAM(0), LPARAM(0)) };
    }
}

impl Tracker {
    pub fn new(hwnd: HWND, outbox: Arc<Outbox>) -> Self {
        Self { hwnd, outbox, hooks: Vec::new(), details: HashMap::new(), last_look: Cell::new(None), last_report: None }
    }

    /// The host repeats this when it reconnects, and then needs a complete report again.
    pub fn start(&mut self, work_area: Rect, scale: u32) {
        display::enter_unity(work_area, scale);
        self.last_report = None;
        if self.hooks.is_empty() {
            TARGET.store(self.hwnd.0 as isize, Ordering::SeqCst);
            let ranges = [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_DESKTOPSWITCH),
                (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER),
                (EVENT_OBJECT_STATECHANGE, EVENT_OBJECT_NAMECHANGE),
                (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            ];
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            self.hooks = ranges
                .iter()
                .map(|(first, last)| unsafe { SetWinEventHook(*first, *last, None, Some(on_event), 0, 0, flags) })
                .filter(|h| !h.is_invalid())
                .collect();
            unsafe { SetTimer(Some(self.hwnd), TIMER_REGULAR, 500, None) };
        }
        self.look();
    }

    pub fn stop(&mut self) {
        if self.hooks.is_empty() {
            return;
        }
        for hook in self.hooks.drain(..) {
            let _ = unsafe { UnhookWinEvent(hook) };
        }
        for timer in [TIMER_SOON, TIMER_REGULAR] {
            let _ = unsafe { KillTimer(Some(self.hwnd), timer) };
        }
        self.details.clear();
        display::leave_unity();
    }

    pub fn on_timer(&mut self, timer: usize) {
        match timer {
            TIMER_SOON => _ = unsafe { KillTimer(Some(self.hwnd), TIMER_SOON) },
            TIMER_REGULAR if !self.hooks.is_empty() => display::hold_unity(),
            _ => {}
        }
        self.look();
    }

    /// Reports the windows if anything about them changed.
    pub fn look(&mut self) {
        LOOK_PENDING.store(false, Ordering::SeqCst);
        if self.hooks.is_empty() {
            return;
        }
        let since = self.last_look.get().map_or(FRAME, |at| at.elapsed());
        if since < FRAME {
            // More events are certain to follow while something moves.
            LOOK_PENDING.store(true, Ordering::SeqCst);
            unsafe { SetTimer(Some(self.hwnd), TIMER_SOON, (FRAME - since).as_millis() as u32 + 1, None) };
            return;
        }
        self.last_look.set(Some(Instant::now()));
        let report = self.report();
        if self.last_report.as_ref() != Some(&report) {
            self.outbox.send(report.clone(), Vec::new());
            self.last_report = Some(report);
        }
    }

    pub fn report(&mut self) -> GuestMessage {
        let screen = display::screen();
        if !on_ordinary_desktop() {
            let window = GuestWindow {
                id: SECURE_DESKTOP,
                title: "Windows Security".into(),
                rect: screen,
                popup: false,
                minimized: false,
                maximized: true,
                resizable: false,
                owner: 0,
                icon: 0,
                app: "windows-security".into(),
            };
            return GuestMessage::Windows { screen, work_area: screen, active: SECURE_DESKTOP, windows: vec![window] };
        }
        let windows: Vec<GuestWindow> =
            top_level_windows().into_iter().filter_map(|h| self.describe(h)).take(MAX_WINDOWS).collect();
        self.details.retain(|id, _| windows.iter().any(|w| w.id == *id));
        let foreground = id_of(unsafe { GetForegroundWindow() });
        let active = if windows.iter().any(|w| w.id == foreground) { foreground } else { 0 };
        GuestMessage::Windows { screen, work_area: display::work_area(), active, windows }
    }

    fn describe(&mut self, hwnd: HWND) -> Option<GuestWindow> {
        let shape = Shape::of(hwnd)?;
        let id = id_of(hwnd);
        let title = title_of(hwnd);
        let known = self.details.get(&id).filter(|d| d.title == title);
        if known.is_none() {
            let app = apps::identity(hwnd);
            let icon = if shape.popup { 0 } else { apps::icon_mark(hwnd, &app) };
            self.details.insert(id, Details { title: title.clone(), app, icon });
        }
        let details = &self.details[&id];
        Some(GuestWindow {
            id,
            title,
            rect: shape.rect,
            popup: shape.popup,
            minimized: shape.minimized,
            maximized: shape.maximized,
            resizable: shape.resizable,
            owner: shape.owner,
            icon: details.icon,
            app: details.app.clone(),
        })
    }
}

pub fn id_of(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

fn window_of(id: u64) -> Option<HWND> {
    let hwnd = HWND(id as usize as *mut _);
    unsafe { IsWindow(Some(hwnd)) }.as_bool().then_some(hwnd)
}

/// From the topmost to the bottommost.
pub fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn add(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector below, for as long as the enumeration runs.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(hwnd) };
        true.into()
    }
    let mut found: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumWindows(Some(add), LPARAM(&mut found as *mut _ as isize)) };
    found
}

pub fn title_of(hwnd: HWND) -> String {
    let mut text = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut text) };
    String::from_utf16_lossy(&text[..n as usize])
}

pub fn class_of(hwnd: HWND) -> String {
    let mut text = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut text) };
    String::from_utf16_lossy(&text[..n as usize])
}

fn dwm_value<T: Default>(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut value = T::default();
    let (pointer, size) = (&mut value as *mut T as *mut _, size_of::<T>() as u32);
    unsafe { DwmGetWindowAttribute(hwnd, attribute, pointer, size) }.is_ok().then_some(value)
}

struct Shape {
    rect: Rect,
    popup: bool,
    minimized: bool,
    maximized: bool,
    resizable: bool,
    owner: u64,
}

impl Shape {
    /// `None` for windows the user cannot see.
    fn of(hwnd: HWND) -> Option<Self> {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || dwm_value::<u32>(hwnd, DWMWA_CLOAKED).unwrap_or(0) != 0 {
                return None;
            }
            let class = class_of(hwnd);
            if SHELL.contains(&class.as_str()) {
                return None;
            }
            let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
            let ex_style = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
            if ex_style.contains(WS_EX_LAYERED) {
                let (mut alpha, mut flags) = (255, LAYERED_WINDOW_ATTRIBUTES_FLAGS::default());
                let known = GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok();
                if known && flags.contains(LWA_ALPHA) && alpha == 0 {
                    return None;
                }
            }
            // Overlays that let every click through show nothing the user works with.
            if ex_style.contains(WS_EX_LAYERED | WS_EX_TRANSPARENT) {
                return None;
            }
            let minimized = IsIconic(hwnd).as_bool();
            let mut r = dwm_value::<RECT>(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS).unwrap_or_default();
            if r.right <= r.left || r.bottom <= r.top {
                GetWindowRect(hwnd, &mut r).ok()?;
            }
            if !minimized && (r.right - r.left < 2 || r.bottom - r.top < 2) {
                return None;
            }
            let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
            // The same rules the taskbar uses, except that dialogs count as windows too.
            let small = ex_style.0 & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 != 0;
            let listed = ex_style.contains(WS_EX_APPWINDOW) || owner.is_invalid() && !small;
            let dialog = !owner.is_invalid() && style.contains(WS_CAPTION) && !ex_style.contains(WS_EX_TOOLWINDOW);
            // Notifications and other parts of the shell.
            let surface = class == "Windows.UI.Core.CoreWindow" || class == "XamlExplorerHostIslandWindow";
            Some(Self {
                rect: Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top },
                popup: surface || !(listed || dialog),
                minimized,
                maximized: IsZoomed(hwnd).as_bool(),
                resizable: style.contains(WS_MAXIMIZEBOX),
                // Many programs own their windows with an invisible helper, which the host never hears about.
                owner: if IsWindowVisible(owner).as_bool() { id_of(owner) } else { 0 },
            })
        }
    }
}

/// Whether the desktop that gets the input is the one with the user's windows.
pub fn on_ordinary_desktop() -> bool {
    unsafe {
        let Ok(desktop) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) else { return false };
        let mut name = [0u16; 64];
        let size = size_of_val(&name) as u32;
        let known =
            GetUserObjectInformationW(HANDLE(desktop.0), UOI_NAME, Some(name.as_mut_ptr() as *mut _), size, None);
        let _ = CloseDesktop(desktop);
        known.is_ok() && String::from_utf16_lossy(&name).trim_end_matches('\0').eq_ignore_ascii_case("default")
    }
}

/// Windows only lets the program that got the last input bring a window to the front.
fn bring_to_front(hwnd: HWND) {
    let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
    unsafe {
        SendInput(&[nothing], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn act(id: u64, action: WindowAction) {
    if id == 0 {
        // The user went back to the host. Giving the desktop the focus closes open menus.
        if action == WindowAction::Activate
            && let Ok(desktop) = unsafe { FindWindowW(w!("Progman"), None) }
        {
            bring_to_front(desktop);
        }
        return;
    }
    let Some(hwnd) = window_of(id) else { return };
    unsafe {
        match action {
            WindowAction::Activate => {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                }
                bring_to_front(hwnd);
            }
            WindowAction::Close => _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0)),
            WindowAction::Minimize => _ = ShowWindowAsync(hwnd, SW_MINIMIZE),
            WindowAction::Maximize => _ = ShowWindowAsync(hwnd, SW_MAXIMIZE),
            WindowAction::Restore => {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                bring_to_front(hwnd);
            }
        }
    }
}

pub fn move_window(id: u64, rect: Rect) {
    let Some(hwnd) = window_of(id) else { return };
    unsafe {
        // `rect` is what the user sees, while Windows counts invisible borders for resizing as well.
        let mut outer = RECT::default();
        let Some(seen) = dwm_value::<RECT>(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS) else { return };
        if GetWindowRect(hwnd, &mut outer).is_err() {
            return;
        }
        let (left, top) = (seen.left - outer.left, seen.top - outer.top);
        let (w, h) = (rect.w + left + outer.right - seen.right, rect.h + top + outer.bottom - seen.bottom);
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        let _ = SetWindowPos(hwnd, None, rect.x - left, rect.y - top, w, h, flags);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads only. The tests run on somebody's desktop.
    #[test]
    fn describes_the_windows_on_this_desktop() {
        let mut tracker = Tracker::new(HWND::default(), Arc::default());
        let start = Instant::now();
        let GuestMessage::Windows { screen, windows, .. } = tracker.report() else { panic!() };
        let first = start.elapsed();
        let start = Instant::now();
        tracker.report();
        eprintln!("first look {first:?}, next {:?}", start.elapsed());
        for w in &windows {
            eprintln!(
                "{:>9x} own {:>7x} {:?} pop {} min {} max {} res {} {:?} {:?}",
                w.id,
                w.owner,
                w.rect,
                w.popup as u8,
                w.minimized as u8,
                w.maximized as u8,
                w.resizable as u8,
                w.title,
                w.app
            );
        }
        assert!(screen.w > 0);
        assert!(windows.iter().all(|w| w.minimized || w.rect.w > 1 && w.rect.h > 1));
        let ids: std::collections::HashSet<_> = windows.iter().map(|w| w.id).collect();
        assert_eq!(ids.len(), windows.len());
    }
}
