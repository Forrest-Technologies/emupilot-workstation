//! The bar that slides in at the top of the screen in full-screen mode.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, Cmd, app, try_app};
use crate::gfx::{Align, Canvas, Font, Rect};
use crate::icons::Icon;
use crate::shell::{paint_tools, run_target};
use crate::surface::{Surface, Target, color};
use crate::win::*;

const CLASS: PCWSTR = w!("EmuPilotFullScreenBar");
const HINT_CLASS: PCWSTR = w!("EmuPilotFullScreenHint");
const TIMER_HIDE: usize = 1;
const TIMER_SLIDE: usize = 2;
const TIMER_HINT: usize = 3;
const LINGER: Duration = Duration::from_millis(1200);
const HINT_DURATION: u32 = 2000;
const HEIGHT: f32 = 34.0;
const HINT_WIDTH: f32 = 320.0;
const HINT_HEIGHT: f32 = 32.0;
const HINT_GAP: f32 = 10.0;
/// The bar slides in and out in this many steps of about 15 ms.
const STEPS: i32 = 7;

#[derive(Default)]
pub struct Bar {
    surface: Surface,
    hint: Surface,
    pinned: Cell<bool>,
    /// A menu opened from the bar keeps it in place.
    busy: Cell<bool>,
    used: Cell<Option<Instant>>,
    /// How far it has come out, in steps, and the direction it moves in.
    step: Cell<i32>,
    leaving: Cell<bool>,
}

impl Bar {
    pub fn create(&self, parent: HWND) {
        unsafe {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure),
                hInstance: instance(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&class);
            let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(
                ex_style,
                CLASS,
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                Some(instance()),
                None,
            );
            self.surface.attach(hwnd.unwrap_or_default());

            let hint_class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(hint_procedure),
                hInstance: instance(),
                lpszClassName: HINT_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&hint_class);
            let hint_ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
            let hint = CreateWindowExW(
                hint_ex,
                HINT_CLASS,
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                Some(instance()),
                None,
            );
            self.hint.attach(hint.unwrap_or_default());
        }
    }

    /// Shows the bar and a brief exit-shortcut banner when entering full screen.
    pub fn announce(&self, app: &App) {
        self.show(app);
        self.show_hint(app);
    }

    pub fn show(&self, app: &App) {
        let hwnd = self.surface.hwnd.get();
        self.used.set(Some(Instant::now()));
        self.leaving.set(false);
        if !is_visible(hwnd) {
            self.step.set(1);
            self.place(app);
            show(hwnd, true);
        }
        unsafe {
            SetTimer(Some(hwnd), TIMER_SLIDE, USER_TIMER_MINIMUM, None);
            SetTimer(Some(hwnd), TIMER_HIDE, 250, None);
        }
    }

    fn show_hint(&self, app: &App) {
        let hwnd = self.hint.hwnd.get();
        let r = window_rect(app.hwnd.get());
        let k = dpi_scale(app.hwnd.get());
        let w = ((HINT_WIDTH * k) as i32).min(r.right - r.left);
        let h = (HINT_HEIGHT * k) as i32;
        let x = (r.left + r.right - w) / 2;
        let y = r.top + ((HEIGHT + HINT_GAP) * k) as i32;
        place(hwnd, RECT { left: x, top: y, right: x + w, bottom: y + h });
        show(hwnd, true);
        invalidate(hwnd);
        unsafe {
            SetTimer(Some(hwnd), TIMER_HINT, HINT_DURATION, None);
        }
    }

    pub fn hide_hint(&self) {
        let hwnd = self.hint.hwnd.get();
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_HINT);
        }
        show(hwnd, false);
    }

    fn hide_bar(&self) {
        let hwnd = self.surface.hwnd.get();
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_HIDE);
            let _ = KillTimer(Some(hwnd), TIMER_SLIDE);
        }
        self.step.set(0);
        show(hwnd, false);
    }

    pub fn hide(&self) {
        self.hide_hint();
        self.hide_bar();
    }

    /// A bar the user has pinned comes back together with the app.
    pub fn returned(&self, app: &App) {
        if self.pinned.get() {
            self.show(app);
        }
    }

    /// Grows from the edge of the monitor; anything above that edge could be another monitor.
    fn place(&self, app: &App) {
        let r = window_rect(app.hwnd.get());
        let k = dpi_scale(app.hwnd.get());
        let w = ((860.0 * k) as i32).min(r.right - r.left);
        let x = (r.left + r.right - w) / 2;
        let h = (HEIGHT * k) as i32 * self.step.get() / STEPS;
        place(self.surface.hwnd.get(), RECT { left: x, top: r.top, right: x + w, bottom: r.top + h });
    }

    fn slide(&self, app: &App) {
        let next = self.step.get() + if self.leaving.get() { -1 } else { 1 };
        if next <= 0 {
            self.hide_bar();
            return;
        }
        if next >= STEPS {
            let _ = unsafe { KillTimer(Some(self.surface.hwnd.get()), TIMER_SLIDE) };
        }
        if next.min(STEPS) != self.step.replace(next.min(STEPS)) {
            self.place(app);
            self.refresh();
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.surface.hwnd.get()
    }

    #[cfg(test)]
    pub fn hint_hwnd(&self) -> HWND {
        self.hint.hwnd.get()
    }

    pub fn refresh(&self) {
        invalidate(self.surface.hwnd.get());
    }

    fn paint_hint(&self) {
        let s = &self.hint;
        Canvas::paint(&s.canvas, s.hwnd.get(), |c| {
            let r = Rect::new(0.0, 0.0, c.width, c.height);
            c.clear(color::TEXT);
            c.frame(r, 0x4A5560);
            c.text("Press Ctrl+Alt+Enter to exit full screen", r, Font::Bold, 0xFFFFFF, Align::Center);
        });
    }

    fn paint(&self, app: &App) {
        let s = &self.surface;
        Canvas::paint(&s.canvas, s.hwnd.get(), |c| {
            s.begin();
            c.clear(color::BAR);
            // While the bar slides, its lower part is what shows.
            let r = Rect::new(0.0, c.height - c.u(HEIGHT).floor(), c.width, c.u(HEIGHT).floor());
            c.frame(r, color::LINE);
            let button = |x: f32| Rect::new(x, r.y + c.u(4.0), c.u(26.0), c.u(26.0));
            let mut x = c.u(6.0);
            if self.pinned.get() {
                c.round(button(x), 3.0, color::PRESSED);
            }
            s.icon_button(c, button(x), Icon::Pin, Target::Pin, "Keep this bar visible");
            x += c.u(28.0);
            s.divider(c, &mut x, r);
            paint_tools(s, c, app, &mut x, r);
            s.tool_button(
                c,
                app,
                &mut x,
                r,
                Icon::Seamless,
                Cmd::ToggleSeamless,
                "Seamless: show guest windows on this desktop",
            );
            s.divider(c, &mut x, r);

            let mut right = c.width - c.u(6.0);
            let window_buttons = [
                (Icon::Close, Target::CloseWindow, "Close"),
                (Icon::RestoreDown, Target::Cmd(Cmd::FullScreen), "Leave full screen (Ctrl+Alt+Enter)"),
                (Icon::Minimize, Target::MinimizeWindow, "Minimize"),
            ];
            for (icon, target, tip) in window_buttons {
                right -= c.u(28.0);
                s.icon_button(c, button(right), icon, target, tip);
            }

            // Tabs of the VMs that are on.
            let current = app.current_vm().map(|v| v.id);
            let tabs: Vec<_> = app.tabs.borrow().iter().flatten().filter_map(|id| app.vm(*id)).collect();
            let tabs: Vec<_> = tabs.into_iter().filter(|v| app.shows_console(v)).collect();
            let w = ((right - x - c.u(8.0)) / tabs.len().max(1) as f32).min(c.u(220.0)).floor();
            for vm in &tabs {
                let area = Rect::new(x, r.y + c.u(4.0), w - c.u(3.0), c.u(26.0));
                let target = Target::Thumbnail(vm.id);
                let active = current == Some(vm.id);
                let fill = if active {
                    color::PAGE
                } else if s.is_hot(&target) {
                    color::HOVER
                } else {
                    color::TAB
                };
                c.round(area, 3.0, fill);
                c.text(&vm.name(), area, if active { Font::Bold } else { Font::Normal }, color::TEXT, Align::Center);
                s.add(area, target, vm.name());
                x += w;
            }
        });
    }

    fn click(&self, app: &App, target: Target, rect: Rect) {
        let main = app.hwnd.get();
        match target {
            Target::Pin => {
                self.pinned.set(!self.pinned.get());
                self.refresh();
            }
            Target::MinimizeWindow => drop(unsafe { ShowWindow(main, SW_MINIMIZE) }),
            Target::CloseWindow => drop(unsafe { PostMessageW(Some(main), WM_CLOSE, WPARAM(0), LPARAM(0)) }),
            Target::Thumbnail(id) => {
                app.show_vm(id);
                app.console.focus();
            }
            other => {
                self.busy.set(true);
                run_target(app, &self.surface, other, rect);
                self.busy.set(false);
                self.used.set(Some(Instant::now()));
            }
        }
    }

    fn on_message(&self, app: &App, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let hwnd = self.surface.hwnd.get();
        match message {
            WM_PAINT => {
                self.paint(app);
                let _ = unsafe { ValidateRect(Some(hwnd), None) };
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_MOUSEMOVE => self.surface.mouse_move(point_of(l)),
            WM_MOUSELEAVE => self.surface.mouse_leave(),
            WM_LBUTTONDOWN => {
                self.surface.press(point_of(l));
                unsafe { SetCapture(hwnd) };
            }
            WM_LBUTTONUP => {
                let clicked = self.surface.release(point_of(l));
                let _ = unsafe { ReleaseCapture() };
                if let Some((target, rect)) = clicked {
                    self.click(app, target, rect);
                }
            }
            WM_TIMER if w.0 == TIMER_HIDE => {
                let (mut p, r) = (POINT::default(), window_rect(hwnd));
                let _ = unsafe { GetCursorPos(&mut p) };
                let inside = p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom;
                // Another program in front must not end up below a bar that belongs to a hidden window.
                let in_front = !unsafe { GetActiveWindow() }.is_invalid();
                if unsafe { IsIconic(app.hwnd.get()) }.as_bool() || !in_front {
                    self.hide();
                } else if inside || self.pinned.get() || self.busy.get() {
                    self.used.set(Some(Instant::now()));
                } else if self.used.get().is_none_or(|t| t.elapsed() > LINGER) {
                    self.leaving.set(true);
                    unsafe { SetTimer(Some(hwnd), TIMER_SLIDE, USER_TIMER_MINIMUM, None) };
                }
            }
            WM_TIMER if w.0 == TIMER_SLIDE => self.slide(app),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ours = try_app().filter(|a| a.console.bar().surface.hwnd.get() == hwnd);
    let handled = ours.and_then(|_| app().console.bar().on_message(&app(), message, w, l));
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, w, l) })
}

unsafe extern "system" fn hint_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ours = try_app().filter(|a| a.console.bar().hint.hwnd.get() == hwnd);
    if let Some(app) = ours {
        let bar = app.console.bar();
        match message {
            WM_PAINT => {
                bar.paint_hint();
                let _ = unsafe { ValidateRect(Some(hwnd), None) };
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
            WM_TIMER if w.0 == TIMER_HINT => {
                bar.hide_hint();
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}
