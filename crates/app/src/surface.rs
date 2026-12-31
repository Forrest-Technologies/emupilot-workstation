//! A painted window with clickable regions, shared by the main window and the full-screen bar.

use std::cell::{Cell, RefCell};

use uuid::Uuid;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, Cmd};
use crate::gfx::{Align, Canvas, Font, Rect};
use crate::icons::Icon;
use crate::inspector::Spot;
use crate::win::*;

pub mod color {
    pub const WINDOW: u32 = 0x0C111B;
    pub const BAR: u32 = 0x192334;
    pub const PAGE: u32 = 0x101824;
    pub const LINE: u32 = 0x35455B;
    pub const TEXT: u32 = 0xE7EEF8;
    pub const MUTED: u32 = 0xAABBD0;
    pub const FADED: u32 = 0x8696AD;
    pub const LINK: u32 = 0x72EBCE;
    pub const HEADING: u32 = 0xF2F7FF;
    pub const HOVER: u32 = 0x283D51;
    pub const PRESSED: u32 = 0x305868;
    pub const ACCENT: u32 = 0x57E5C1;
    pub const TAB: u32 = 0x202D42;
    pub const AMBER: u32 = 0xFFC679;
}

/// What a region does when it is clicked.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Cmd(Cmd),
    /// A title in the menu bar.
    Menu(usize),
    PowerMenu,
    StretchMenu,
    Tab(usize),
    CloseTab(usize),
    /// Heading of a collapsible part of the summary page.
    Section(usize),
    Optical(String),
    Nic(String),
    Thumbnail(Uuid),
    Splitter,
    Pin,
    MinimizeWindow,
    MaximizeWindow,
    CloseWindow,
    /// Takes a virtual machine away from an agent, or gives it back.
    TakeControl,
    /// The program menu of the Seamless launcher.
    GuestApps,
    /// Something in the Hardware Inspector.
    Inspect(Spot),
    Link(&'static str),
}

pub struct Region {
    pub rect: Rect,
    pub target: Target,
    pub tip: String,
}

#[derive(Default)]
pub struct Surface {
    pub hwnd: Cell<HWND>,
    pub canvas: RefCell<Option<Canvas>>,
    pub regions: RefCell<Vec<Region>>,
    hover: RefCell<Option<Target>>,
    pressed: RefCell<Option<Target>>,
    tooltip: Cell<HWND>,
}

impl Surface {
    pub fn attach(&self, hwnd: HWND) {
        self.hwnd.set(hwnd);
        unsafe {
            let style = WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP);
            let tip =
                CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, None, style, 0, 0, 0, 0, Some(hwnd), None, None, None);
            self.tooltip.set(tip.unwrap_or_default());
        }
        let mut empty = wide("");
        send(self.tooltip.get(), TTM_ADDTOOLW, 0, &self.tool(Rect::default(), &mut empty) as *const _ as isize);
    }

    fn tool(&self, rect: Rect, text: &mut [u16]) -> TTTOOLINFOW {
        TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: self.hwnd.get(),
            uId: 1,
            rect: rect.native(),
            lpszText: PWSTR(text.as_mut_ptr()),
            ..Default::default()
        }
    }

    pub fn begin(&self) {
        self.regions.borrow_mut().clear();
    }

    pub fn add(&self, rect: Rect, target: Target, tip: impl Into<String>) {
        self.regions.borrow_mut().push(Region { rect, target, tip: tip.into() });
    }

    pub fn is_hot(&self, target: &Target) -> bool {
        self.hover.borrow().as_ref() == Some(target)
    }

    pub fn is_pressed(&self, target: &Target) -> bool {
        self.is_hot(target) && self.pressed.borrow().as_ref() == Some(target)
    }

    pub fn region_at(&self, p: POINT) -> Option<(Target, Rect)> {
        self.regions.borrow().iter().rev().find(|r| r.rect.contains(p)).map(|r| (r.target.clone(), r.rect))
    }

    pub fn rect_of(&self, target: &Target) -> Option<Rect> {
        self.regions.borrow().iter().find(|r| &r.target == target).map(|r| r.rect)
    }

    pub fn screen_rect(&self, rect: Rect) -> RECT {
        let mut p = POINT::default();
        let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(self.hwnd.get(), &mut p) };
        let r = rect.native();
        RECT { left: r.left + p.x, top: r.top + p.y, right: r.right + p.x, bottom: r.bottom + p.y }
    }

    pub fn mouse_move(&self, p: POINT) {
        let found = {
            let regions = self.regions.borrow();
            regions.iter().rev().find(|r| r.rect.contains(p)).map(|r| (r.target.clone(), r.rect, r.tip.clone()))
        };
        let target = found.as_ref().map(|f| f.0.clone());
        if target != *self.hover.borrow() {
            let (rect, tip) = found.map_or_else(Default::default, |f| (f.1, f.2));
            let mut text = wide(&tip);
            let tool = self.tool(rect, &mut text);
            send(self.tooltip.get(), TTM_NEWTOOLRECTW, 0, &tool as *const _ as isize);
            send(self.tooltip.get(), TTM_UPDATETIPTEXTW, 0, &tool as *const _ as isize);
            send(self.tooltip.get(), TTM_POP, 0, 0);
            *self.hover.borrow_mut() = target;
            invalidate(self.hwnd.get());
        }
        let mut track = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd.get(),
            dwHoverTime: 0,
        };
        let _ = unsafe { TrackMouseEvent(&mut track) };
    }

    pub fn mouse_leave(&self) {
        if self.hover.borrow_mut().take().is_some() {
            invalidate(self.hwnd.get());
        }
    }

    pub fn press(&self, p: POINT) -> Option<(Target, Rect)> {
        let found = self.region_at(p);
        *self.pressed.borrow_mut() = found.as_ref().map(|f| f.0.clone());
        invalidate(self.hwnd.get());
        found
    }

    /// The target when the button came up over the region it went down on.
    pub fn release(&self, p: POINT) -> Option<(Target, Rect)> {
        let pressed = self.pressed.borrow_mut().take()?;
        invalidate(self.hwnd.get());
        self.region_at(p).filter(|(t, _)| *t == pressed)
    }

    // ---- Parts used on more than one surface ---------------------------------------------------------

    fn highlight(&self, c: &Canvas, r: Rect, target: &Target) {
        if self.is_pressed(target) {
            c.round(r, 3.0, color::PRESSED);
        } else if self.is_hot(target) {
            c.round(r, 3.0, color::HOVER);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tool_button(&self, c: &Canvas, app: &App, x: &mut f32, r: Rect, icon: Icon, cmd: Cmd, tip: &str) {
        let state = app.command_state(&cmd, app.current_vm().as_ref());
        let side = c.u(26.0);
        let area = Rect::new(*x, r.y + ((r.h - side) / 2.0).floor(), side, side);
        let target = Target::Cmd(cmd);
        if state.checked {
            c.round(area, 3.0, color::PRESSED);
        } else if state.enabled {
            self.highlight(c, area, &target);
        }
        let size = c.u(18.0);
        let inset = ((side - size) / 2.0).floor();
        c.icon(icon, area.x + inset, area.y + inset, size, !state.enabled);
        self.add(area, target, state.reason.unwrap_or(tip));
        *x += side + c.u(2.0);
    }

    /// The narrow arrow next to a button that opens its menu.
    pub fn drop_button(&self, c: &Canvas, x: &mut f32, r: Rect, target: Target, tip: &str) {
        let (w, h) = (c.u(14.0), c.u(26.0));
        let area = Rect::new(*x - c.u(2.0), r.y + ((r.h - h) / 2.0).floor(), w, h);
        self.highlight(c, area, &target);
        let size = c.u(10.0);
        c.icon(Icon::ChevronDown, area.x + c.u(2.0), area.y + ((h - size) / 2.0).floor(), size, false);
        self.add(area, target, tip);
        *x += w;
    }

    pub fn icon_button(&self, c: &Canvas, area: Rect, icon: Icon, target: Target, tip: &str) {
        self.highlight(c, area, &target);
        let size = (area.h * 0.6).round();
        c.icon(icon, area.x + ((area.w - size) / 2.0).floor(), area.y + ((area.h - size) / 2.0).floor(), size, false);
        self.add(area, target, tip);
    }

    pub fn divider(&self, c: &Canvas, x: &mut f32, r: Rect) {
        let inset = c.u(6.0);
        c.fill(Rect::new(*x + c.u(4.0), r.y + inset, c.k.floor().max(1.0), r.h - 2.0 * inset), color::LINE);
        *x += c.u(10.0);
    }

    pub fn menu_title(&self, c: &Canvas, x: &mut f32, r: Rect, index: usize, text: &str, open: bool) {
        let w = c.measure(text, Font::Normal) + c.u(14.0);
        let area = Rect::new(*x, r.y + c.u(3.0), w, r.h - c.u(6.0));
        let target = Target::Menu(index);
        if open {
            c.round(area, 3.0, color::PRESSED);
        } else {
            self.highlight(c, area, &target);
        }
        c.text(text, area, Font::Normal, color::TEXT, Align::Center);
        self.add(area, target, "");
        *x += w;
    }

    /// Text that behaves like a hyperlink. Returns its width.
    pub fn link(&self, c: &Canvas, r: Rect, text: &str, target: Target, enabled: bool) -> f32 {
        let w = c.measure(text, Font::Normal).min(r.w);
        let hot = enabled && self.is_hot(&target);
        c.text(text, r, Font::Normal, if enabled { color::LINK } else { color::FADED }, Align::Left);
        if hot {
            c.fill(Rect::new(r.x, r.y + (r.h / 2.0 + 8.0 * c.k).round(), w, c.k.floor().max(1.0)), color::LINK);
        }
        if enabled {
            self.add(Rect { w, ..r }, target, "");
        }
        w
    }
}
