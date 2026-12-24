//! The note over the screen of a virtual machine that an agent is using, with which the user takes over.

use std::cell::RefCell;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::agents::Usage;
use crate::app::{App, app, try_app};
use crate::gfx::{Align, Canvas, Font, Rect};
use crate::icons::Icon;
use crate::surface::{Surface, Target, color};
use crate::win::*;

const CLASS: PCWSTR = w!("EmuPilotAgentNote");
const TIMER: usize = 1;
const WIDTH: f32 = 470.0;
const HEIGHT: f32 = 30.0;

#[derive(Default)]
pub struct Note {
    pub surface: Surface,
    shown: RefCell<Option<Usage>>,
}

impl Note {
    /// The note is a window next to the console, above it, so it needs no attention when windows move.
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
            let style = WS_CHILD | WS_CLIPSIBLINGS;
            let none = WINDOW_EX_STYLE(0);
            let hwnd =
                CreateWindowExW(none, CLASS, None, style, 0, 0, 0, 0, Some(parent), None, Some(instance()), None);
            self.surface.attach(hwnd.unwrap_or_default());
        }
    }

    /// Shows what the agent does over `console`, or nothing.
    pub fn update(&self, usage: Option<Usage>, console: HWND) {
        let hwnd = self.surface.hwnd.get();
        let usage = usage.filter(|_| is_visible(console));
        if usage.is_none() {
            if is_visible(hwnd) {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER) };
                show(hwnd, false);
            }
            *self.shown.borrow_mut() = None;
            return;
        }
        *self.shown.borrow_mut() = usage;
        let k = dpi_scale(console);
        let r = client_rect(console);
        let mut p = POINT::default();
        unsafe {
            let _ = MapWindowPoints(Some(console), GetParent(hwnd).ok(), std::slice::from_mut(&mut p));
            let (w, h) = (((WIDTH * k) as i32).min(r.right), (HEIGHT * k) as i32);
            let x = p.x + (r.right - w) / 2;
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), x, p.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            SetTimer(Some(hwnd), TIMER, 1000, None);
        }
        invalidate(hwnd);
    }

    fn paint(&self) {
        let s = &self.surface;
        let Some(usage) = self.shown.borrow().clone() else { return };
        Canvas::paint(&s.canvas, s.hwnd.get(), |c| {
            s.begin();
            c.clear(color::BAR);
            c.fill(Rect::new(0.0, 0.0, c.u(3.0), c.height), if usage.taken { color::AMBER } else { color::ACCENT });
            let r = Rect::new(0.0, 0.0, c.width, c.height);
            c.icon(Icon::Agent, c.u(8.0), ((r.h - c.u(18.0)) / 2.0).floor(), c.u(18.0), false);
            let label = if usage.taken { "Hand Back" } else { "Take Control" };
            let w = c.measure(label, Font::Bold) + c.u(18.0);
            let button = Rect::new(r.w - w - c.u(4.0), c.u(4.0), w, r.h - c.u(8.0));
            let fill = if s.is_pressed(&Target::TakeControl) {
                color::PRESSED
            } else if s.is_hot(&Target::TakeControl) {
                color::HOVER
            } else {
                color::PAGE
            };
            c.round(button, 3.0, fill);
            c.text(label, button, Font::Bold, color::HEADING, Align::Center);
            let tip = match usage.taken {
                true => "Let the agent continue",
                false => "Keep the agent from changing anything until you hand the virtual machine back",
            };
            s.add(button, Target::TakeControl, tip);
            let text = match usage.taken {
                true => format!("You have control. {} waits.", usage.name),
                false => format!("{}: {}", usage.name, usage.what),
            };
            let area = Rect::new(c.u(34.0), 0.0, button.x - c.u(42.0), r.h);
            c.text(&text, area, Font::Normal, 0xFFFFFF, Align::Left);
        });
    }

    fn on_message(&self, app: &App, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let hwnd = self.surface.hwnd.get();
        match message {
            WM_PAINT => {
                self.paint();
                let _ = unsafe { ValidateRect(Some(hwnd), None) };
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_MOUSEMOVE => self.surface.mouse_move(point_of(l)),
            WM_MOUSELEAVE => self.surface.mouse_leave(),
            WM_LBUTTONDOWN => {
                self.surface.press(point_of(l));
                unsafe { SetCapture(hwnd) };
            }
            WM_LBUTTONUP => {
                let clicked = self.surface.release(point_of(l));
                let _ = unsafe { ReleaseCapture() };
                if let (Some((Target::TakeControl, _)), Some(vm)) = (clicked, app.console.vm()) {
                    let taken = self.shown.borrow().as_ref().is_some_and(|u| u.taken);
                    app.agents.take(vm.id, !taken);
                    if !taken {
                        app.console.focus();
                    }
                }
            }
            // Agents do not say when they are done.
            WM_TIMER if w.0 == TIMER => app.console.show_agent(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ours = try_app().filter(|a| a.console.note().surface.hwnd.get() == hwnd);
    let handled = ours.and_then(|_| app().console.note().on_message(&app(), message, w, l));
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, w, l) })
}
