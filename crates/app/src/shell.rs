//! The main window: menu and tool bar, library, tabs, pages, thumbnails and status bar.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emupilot_core::catalog;
use emupilot_core::host::Accel;
use emupilot_core::model::{Media, SerialTarget, VmConfig};
use emupilot_core::vm::{Power, Status, Vm};
use uuid::Uuid;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::app::{App, Closing, Cmd, app, try_app};
use crate::console::Picture;
use crate::form::image_list;
use crate::gfx::{Align, Canvas, Font, Rect, with_factory};
use crate::icons::Icon;
use crate::menus::{self, numbered};
use crate::surface::{Surface, Target, color};
use crate::tray::WM_TRAY;
use crate::win::*;
use crate::{APP_NAME, inspector, seamless};

pub const CLASS: PCWSTR = w!("EmuPilotWorkstationMain");
/// Another instance was started and wants this one to show itself.
pub const WM_REVEAL: u32 = WM_APP + 3;
const ID_SEARCH: usize = 10;
const ID_TREE: usize = 11;
const ID_NOTES: usize = 12;
const TIMER_PICTURES: usize = 1;
const TIMER_MINUTE: usize = 2;
const EN_CHANGE: u32 = 0x0300;
const EN_KILLFOCUS: u32 = 0x0200;

/// Set by display threads; previews follow at a leisurely pace.
static PICTURES: AtomicBool = AtomicBool::new(false);

pub fn picture_changed() {
    PICTURES.store(true, Ordering::Relaxed);
}

/// Repaints the status bar, whose hint depends on where the input goes.
pub fn status_changed() {
    if let Some(app) = try_app() {
        invalidate(app.hwnd.get());
    }
}

#[derive(Clone, PartialEq)]
enum Node {
    Root,
    Favorites,
    Machine(Uuid),
}

/// Rectangles of the current layout.
#[derive(Clone, Copy, Default)]
struct Layout {
    bar: Rect,
    library: Rect,
    tabs: Rect,
    page: Rect,
    thumbnails: Rect,
    status: Rect,
}

#[derive(Default)]
pub struct Shell {
    pub surface: Surface,
    search: Cell<HWND>,
    tree: Cell<HWND>,
    notes: Cell<HWND>,
    font: Cell<HFONT>,
    layout: Cell<Layout>,
    nodes: RefCell<Vec<Node>>,
    /// What the tree currently shows, to avoid rebuilding it for nothing.
    listed: RefCell<Vec<(Node, String, Icon)>>,
    filling: Cell<bool>,
    notes_of: Cell<Option<Uuid>>,
    collapsed: RefCell<[bool; 3]>,
    /// Previews and when they were copied.
    pictures: RefCell<HashMap<Uuid, (Instant, Picture)>>,
    open_menu: Cell<Option<usize>>,
    dragging: Cell<bool>,
    dragged_tab: Cell<Option<usize>>,
    message: RefCell<Option<(String, Instant)>>,
    sizes: RefCell<HashMap<PathBuf, (Instant, String)>>,
    scroll: Cell<f32>,
    /// What had the keyboard when the user went to another program.
    focus: Cell<HWND>,
}

const POWER_SECTION: usize = 0;
const NOTES_SECTION: usize = 1;
const DETAILS_SECTION: usize = 2;

impl Shell {
    pub fn create(&self, app: &App) {
        unsafe {
            let icon = LoadIconW(Some(instance()), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default();
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(procedure),
                hInstance: instance(),
                hIcon: icon,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&class);
            let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
            let title = HSTRING::from(APP_NAME);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                &title,
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None,
                Some(instance()),
                None,
            )
            .expect("the main window could not be created");
            crate::form::dark_frame(hwnd);
            app.hwnd.set(hwnd);
            set_main_window(hwnd);
            self.surface.attach(hwnd);
            app.console.create(hwnd);

            let child = |class: PCWSTR, style: u32, id: usize| {
                let style = WINDOW_STYLE(style) | WS_CHILD | WS_CLIPSIBLINGS;
                let menu = HMENU(id as *mut _);
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    None,
                    style,
                    0,
                    0,
                    0,
                    0,
                    Some(hwnd),
                    Some(menu),
                    Some(instance()),
                    None,
                )
                .unwrap_or_default()
            };
            self.search.set(child(w!("Edit"), ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, ID_SEARCH));
            let hint = w!("Type here to search");
            send(self.search.get(), EM_SETCUEBANNER, 0, hint.0 as isize);
            let tree_style = TVS_HASBUTTONS
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS
                | TVS_FULLROWSELECT
                | TVS_TRACKSELECT
                | WS_TABSTOP.0;
            self.tree.set(child(w!("SysTreeView32"), tree_style, ID_TREE));
            crate::form::dark_control(self.tree.get());
            send(self.tree.get(), TVM_SETEXTENDEDSTYLE, TVS_EX_DOUBLEBUFFER as usize, TVS_EX_DOUBLEBUFFER as isize);
            let notes_style = ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN;
            self.notes.set(child(w!("Edit"), notes_style as u32 | WS_VSCROLL.0 | WS_TABSTOP.0, ID_NOTES));
            let hint = w!("Type here to enter a description of this virtual machine.");
            send(self.notes.get(), EM_SETCUEBANNER, 1, hint.0 as isize);

            crate::form::dark_control(self.search.get());
            crate::form::dark_control(self.notes.get());
            self.rescale();
            SetTimer(Some(hwnd), TIMER_PICTURES, 500, None);
            SetTimer(Some(hwnd), TIMER_MINUTE, 60_000, None);
            let _ = windows::Win32::System::DataExchange::AddClipboardFormatListener(hwnd);
        }
    }

    pub fn restore_window(&self, app: &App, show_command: SHOW_WINDOW_CMD) {
        let (rect, maximized) = app.prefs(|p| (p.window, p.maximized));
        let hwnd = app.hwnd.get();
        if let Some([left, top, right, bottom]) = rect {
            let r = RECT { left, top, right, bottom };
            // A monitor may have been unplugged since.
            if !unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONULL) }.is_invalid() {
                place(hwnd, r);
            }
        } else {
            let work = monitor_info(hwnd).rcWork;
            let k = dpi_scale(hwnd);
            let (w, h) =
                (((1180.0 * k) as i32).min(work.right - work.left), ((780.0 * k) as i32).min(work.bottom - work.top));
            let (x, y) = ((work.left + work.right - w) / 2, (work.top + work.bottom - h) / 2);
            place(hwnd, RECT { left: x, top: y, right: x + w, bottom: y + h });
        }
        let command = if maximized && show_command == SW_SHOWNORMAL { SW_SHOWMAXIMIZED } else { show_command };
        let _ = unsafe { ShowWindow(hwnd, command) };
    }

    pub fn save_window(&self, app: &App) {
        if app.is_hidden() {
            return;
        }
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let _ = unsafe { GetWindowPlacement(app.hwnd.get(), &mut placement) };
        let r = placement.rcNormalPosition;
        let maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32;
        app.change_prefs(|p| (p.window, p.maximized) = (Some([r.left, r.top, r.right, r.bottom]), maximized));
    }

    fn rescale(&self) {
        let hwnd = self.surface.hwnd.get();
        let k = dpi_scale(hwnd);
        let old = self.font.replace(message_font((k * 96.0) as u32));
        for child in [self.search.get(), self.tree.get(), self.notes.get()] {
            send(child, WM_SETFONT, self.font.get().0 as usize, 1);
        }
        let _ = unsafe { DeleteObject(old.into()) };
        send(self.tree.get(), TVM_SETITEMHEIGHT, (30.0 * k) as usize, 0);
        let icons = image_list(TREE_ICONS, (16.0 * k) as i32);
        let old = send(self.tree.get(), TVM_SETIMAGELIST, TVSIL_NORMAL as usize, icons.0);
        let _ = unsafe { ImageList_Destroy(Some(HIMAGELIST(old))) };
    }

    // ---- Layout --------------------------------------------------------------------------------------

    /// Applies the current state of `app` to every part of the window.
    pub fn update(&self, app: &App) {
        self.fill_tree(app);
        self.arrange(app);
        self.show_notes(app);
        app.console.refresh_bar();
        invalidate(app.hwnd.get());
    }

    fn arrange(&self, app: &App) {
        let hwnd = app.hwnd.get();
        let area = client_rect(hwnd);
        let (w, h) = (area.right as f32, area.bottom as f32);
        let k = dpi_scale(hwnd);
        let u = |v: f32| (v * k).round();
        let vm = app.current_vm();
        let console = vm.as_ref().is_some_and(|v| app.shows_console(v));
        if app.full_screen.get().is_some() {
            [self.search.get(), self.tree.get(), self.notes.get()].iter().for_each(|c| show(*c, false));
            self.layout.set(Layout { page: Rect::new(0.0, 0.0, w, h), ..Default::default() });
            place(app.console.hwnd.get(), area);
            show(app.console.hwnd.get(), true);
            return;
        }

        let (library, width, thumbnails, status) =
            app.prefs(|p| (p.show_library, p.library_width as f32, p.show_thumbnails, p.show_status_bar));
        let mut l = Layout { bar: Rect::new(0.0, 0.0, w, u(34.0)), ..Default::default() };
        let mut bottom = h;
        if status {
            l.status = Rect::new(0.0, bottom - u(24.0), w, u(24.0));
            bottom = l.status.y;
        }
        let mut workspace = w;
        if library {
            let width = u(width.clamp(140.0, 600.0)).min(w * 0.6);
            l.library = Rect::new(w - width, l.bar.bottom(), width, bottom - l.bar.bottom());
            workspace = w - width - u(4.0);
        }
        if thumbnails {
            l.thumbnails = Rect::new(0.0, bottom - u(96.0), workspace, u(96.0));
            bottom = l.thumbnails.y;
        }
        l.tabs = Rect::new(0.0, bottom - u(32.0), workspace, u(28.0));
        l.page = Rect::new(0.0, l.bar.bottom(), workspace, (l.tabs.y - l.bar.bottom()).max(0.0));
        self.layout.set(l);

        let lib = l.library;
        let search = Rect::new(lib.x + u(30.0), lib.y + u(35.0), lib.w - u(42.0), u(17.0));
        let tree = Rect::new(lib.x + u(1.0), lib.y + u(62.0), lib.w - u(2.0), lib.h - u(63.0));
        place(self.search.get(), search.native());
        place(self.tree.get(), tree.native());
        show(self.search.get(), library);
        show(self.tree.get(), library);
        if console {
            place(app.console.hwnd.get(), l.page.native());
        }
        show(app.console.hwnd.get(), console);
        let notes = vm.is_some() && !console && !self.collapsed.borrow()[NOTES_SECTION];
        if !notes {
            show(self.notes.get(), false);
        }
    }

    // ---- Library -------------------------------------------------------------------------------------

    fn fill_tree(&self, app: &App) {
        let filter = text_of(self.search.get()).trim().to_lowercase();
        let favorites = app.prefs(|p| p.favorites.clone());
        let mut machines: Vec<_> = app
            .vms
            .borrow()
            .iter()
            .map(|v| (v.id, v.name(), v.power(), favorites.contains(&v.file)))
            .filter(|m| filter.is_empty() || m.1.to_lowercase().contains(&filter))
            .collect();
        machines.sort_by_key(|m| m.1.to_lowercase());
        let entry = |m: &(Uuid, String, Power, bool)| (Node::Machine(m.0), m.1.clone(), power_icon(m.2));
        let mut wanted = Vec::new();
        if machines.iter().any(|m| m.3) {
            wanted.push((Node::Favorites, "Favorites".to_owned(), Icon::YouAreHere));
            wanted.extend(machines.iter().filter(|m| m.3).map(entry));
        }
        wanted.push((Node::Root, "Local sessions".to_owned(), Icon::Computer));
        wanted.extend(machines.iter().map(entry));

        let tree = self.tree.get();
        let same_nodes = {
            let listed = self.listed.borrow();
            listed.len() == wanted.len() && listed.iter().zip(&wanted).all(|(a, b)| a.0 == b.0)
        };
        self.filling.set(true);
        if !same_nodes {
            send(tree, WM_SETREDRAW, 0, 0);
            send(tree, TVM_DELETEITEM, 0, TVI_ROOT.0);
            let mut parent = HTREEITEM::default();
            for (index, (node, text, icon)) in wanted.iter().enumerate() {
                let is_root = !matches!(node, Node::Machine(_));
                let mut text = wide(text);
                let insert = TVINSERTSTRUCTW {
                    hParent: if is_root { TVI_ROOT } else { parent },
                    hInsertAfter: TVI_LAST,
                    Anonymous: TVINSERTSTRUCTW_0 {
                        item: TVITEMW {
                            mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_PARAM | TVIF_STATE,
                            pszText: PWSTR(text.as_mut_ptr()),
                            iImage: tree_icon(*icon),
                            iSelectedImage: tree_icon(*icon),
                            lParam: LPARAM(index as isize),
                            state: TVIS_EXPANDED,
                            stateMask: TVIS_EXPANDED,
                            ..Default::default()
                        },
                    },
                };
                let item = HTREEITEM(send(tree, TVM_INSERTITEMW, 0, &insert as *const _ as isize));
                if is_root {
                    parent = item;
                }
            }
            send(tree, WM_SETREDRAW, 1, 0);
            *self.nodes.borrow_mut() = wanted.iter().map(|w| w.0.clone()).collect();
        } else if *self.listed.borrow() != wanted {
            self.for_each_item(|item, index| {
                let (_, text, icon) = &wanted[index];
                let mut text = wide(text);
                let change = TVITEMW {
                    mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_HANDLE,
                    hItem: item,
                    pszText: PWSTR(text.as_mut_ptr()),
                    iImage: tree_icon(*icon),
                    iSelectedImage: tree_icon(*icon),
                    ..Default::default()
                };
                send(tree, TVM_SETITEMW, 0, &change as *const _ as isize);
            });
        }
        *self.listed.borrow_mut() = wanted;

        // The selection follows the active tab.
        let active = app.tabs.borrow().get(app.active.get()).copied().flatten();
        let selected = self.selected_node();
        let matches = match active {
            Some(id) => selected == Some(Node::Machine(id)),
            None => !matches!(selected, Some(Node::Machine(_))),
        };
        if !matches {
            let mut found = HTREEITEM::default();
            self.for_each_item(|item, index| {
                if active.map(Node::Machine) == Some(self.nodes.borrow()[index].clone()) {
                    found = item;
                }
            });
            send(tree, TVM_SELECTITEM, TVGN_CARET as usize, found.0);
        }
        self.filling.set(false);
    }

    fn for_each_item(&self, mut f: impl FnMut(HTREEITEM, usize)) {
        let tree = self.tree.get();
        let mut item = send(tree, TVM_GETNEXTITEM, TVGN_ROOT as usize, 0);
        while item != 0 {
            f(HTREEITEM(item), self.index_of(HTREEITEM(item)));
            let mut child = send(tree, TVM_GETNEXTITEM, TVGN_CHILD as usize, item);
            while child != 0 {
                f(HTREEITEM(child), self.index_of(HTREEITEM(child)));
                child = send(tree, TVM_GETNEXTITEM, TVGN_NEXT as usize, child);
            }
            item = send(tree, TVM_GETNEXTITEM, TVGN_NEXT as usize, item);
        }
    }

    fn index_of(&self, item: HTREEITEM) -> usize {
        let mut query = TVITEMW { mask: TVIF_PARAM | TVIF_HANDLE, hItem: item, ..Default::default() };
        send(self.tree.get(), TVM_GETITEMW, 0, &mut query as *mut _ as isize);
        query.lParam.0 as usize
    }

    fn selected_node(&self) -> Option<Node> {
        let item = send(self.tree.get(), TVM_GETNEXTITEM, TVGN_CARET as usize, 0);
        (item != 0).then(|| self.nodes.borrow().get(self.index_of(HTREEITEM(item))).cloned()).flatten()
    }

    fn on_tree(&self, app: &App, header: &NMHDR) -> Option<LRESULT> {
        match header.code {
            TVN_SELCHANGEDW if !self.filling.get() => match self.selected_node() {
                Some(Node::Machine(id)) => {
                    // Opening a tab changes the selection again, so wait until this notification is over.
                    on_ui(move || crate::app::app().show_vm(id));
                }
                _ => {
                    let home = app.tabs.borrow().iter().position(|t| t.is_none());
                    if let Some(home) = home {
                        on_ui(move || crate::app::app().select_tab(home));
                    }
                }
            },
            NM_DBLCLK => {
                if let Some(Node::Machine(id)) = self.selected_node()
                    && let Some(vm) = app.vm(id)
                    && matches!(vm.power(), Power::Off | Power::Suspended)
                {
                    on_ui(move || crate::app::app().run(Cmd::PowerOn, Some(vm)));
                    return Some(LRESULT(1));
                }
            }
            NM_RCLICK => {
                let mut p = POINT::default();
                let _ = unsafe { GetCursorPos(&mut p) };
                let mut hit = TVHITTESTINFO { pt: p, ..Default::default() };
                let _ = unsafe { ScreenToClient(self.tree.get(), &mut hit.pt) };
                send(self.tree.get(), TVM_HITTEST, 0, &mut hit as *mut _ as isize);
                let node = (hit.hItem.0 != 0).then(|| self.nodes.borrow()[self.index_of(hit.hItem)].clone());
                on_ui(move || {
                    let app = crate::app::app();
                    match node {
                        Some(Node::Machine(id)) => {
                            if let Some(vm) = app.vm(id) {
                                let entries = menus::machine(&app, Some(&vm), true);
                                if let Some(cmd) = menus::track(app.hwnd.get(), entries, p, None) {
                                    app.run(cmd, Some(vm));
                                }
                            }
                        }
                        _ => {
                            if let Some(cmd) = menus::track(app.hwnd.get(), menus::top(&app, 0), p, None) {
                                app.run(cmd, None);
                            }
                        }
                    }
                });
                return Some(LRESULT(1));
            }
            TVN_KEYDOWN => {
                let key = unsafe { &*(header as *const _ as *const NMTVKEYDOWN) }.wVKey;
                if let Some(Node::Machine(id)) = self.selected_node()
                    && let Some(vm) = app.vm(id)
                {
                    let cmd = match VIRTUAL_KEY(key) {
                        VK_F2 => Some(Cmd::Rename),
                        VK_DELETE => Some(Cmd::RemoveFromLibrary),
                        VK_RETURN => Some(Cmd::PowerOn),
                        _ => None,
                    };
                    if let Some(cmd) = cmd {
                        on_ui(move || crate::app::app().run(cmd, Some(vm)));
                    }
                }
            }
            _ => {}
        }
        None
    }

    // ---- Description ---------------------------------------------------------------------------------

    fn show_notes(&self, app: &App) {
        let vm = app.current_vm();
        let id = vm.as_ref().map(|v| v.id);
        if self.notes_of.get() != id {
            self.save_notes(app);
            self.notes_of.set(id);
            self.scroll.set(0.0);
            let text = vm.map(|v| v.status().config.description).unwrap_or_default();
            set_text(self.notes.get(), &text.replace('\n', "\r\n"));
        }
    }

    pub fn save_notes(&self, app: &App) {
        let Some(vm) = self.notes_of.get().and_then(|id| app.vm(id)) else { return };
        let text = text_of(self.notes.get()).replace("\r\n", "\n");
        if vm.status().config.description != text
            && let Err(e) = vm.edit(false, |c| c.description = text)
        {
            self.say(&format!("The description was not saved: {e:#}"));
        }
    }

    /// Shows a message in the status bar for a few seconds.
    pub fn say(&self, text: &str) {
        *self.message.borrow_mut() = Some((text.to_owned(), Instant::now()));
        invalidate(self.surface.hwnd.get());
    }

    // ---- Painting ------------------------------------------------------------------------------------

    fn paint(&self, app: &App) {
        if app.full_screen.get().is_some() {
            return;
        }
        let l = self.layout.get();
        Canvas::paint(&self.surface.canvas, app.hwnd.get(), |c| {
            self.surface.begin();
            c.clear(color::WINDOW);
            self.paint_bar(c, app, l.bar);
            if l.library.w > 0.0 {
                self.paint_library(c, l.library);
                let grip = Rect::new(l.library.x - c.u(4.0), l.library.y, c.u(4.0), l.library.h);
                self.surface.add(grip, Target::Splitter, "");
            }
            self.paint_tabs(c, app, l.tabs);
            match app.current_vm() {
                Some(vm) if !app.shows_console(&vm) => self.paint_summary(c, app, l.page, &vm),
                Some(_) => c.fill(l.page, 0x000001),
                None => self.paint_home(c, app, l.page),
            }
            if l.thumbnails.w > 0.0 {
                self.paint_thumbnails(c, app, l.thumbnails);
            }
            if l.status.w > 0.0 {
                self.paint_status(c, app, l.status);
            }
        });
    }

    fn paint_bar(&self, c: &Canvas, app: &App, r: Rect) {
        let s = &self.surface;
        c.fill(r, color::BAR);
        c.fill(Rect::new(r.x, r.bottom() - 1.0, r.w, 1.0), color::LINE);
        c.icon(Icon::App, c.u(6.0), c.u(4.0), c.u(26.0), false);
        let zoomed = unsafe { IsZoomed(app.hwnd.get()).as_bool() };
        let mut end = r.right() - c.u(4.0);
        for (icon, target, tip) in [
            (Icon::Close, Target::CloseWindow, "Close (Alt+F4)"),
            (
                if zoomed { Icon::RestoreDown } else { Icon::Maximize },
                Target::MaximizeWindow,
                if zoomed { "Restore" } else { "Maximize" },
            ),
            (Icon::Minimize, Target::MinimizeWindow, "Minimize"),
        ] {
            end -= c.u(36.0);
            let area = Rect::new(end, c.u(4.0), c.u(36.0), c.u(26.0));
            s.icon_button(c, area, icon, target, tip);
        }
        // Reserve blank caption space even on small displays for dragging and snapping.
        let limit = end - c.u(32.0);
        let mut x = c.u(38.0);
        for (i, title) in menus::TITLES.iter().enumerate() {
            s.menu_title(c, &mut x, r, i, title, self.open_menu.get() == Some(i));
        }
        s.divider(c, &mut x, r);
        if app.current_vm().is_some() {
            if limit - x >= c.u(196.0) {
                paint_tools(s, c, app, &mut x, r);
            } else {
                let paused = app.current_vm().is_some_and(|vm| vm.power() == Power::Running);
                if paused {
                    s.tool_button(c, app, &mut x, r, Icon::Pause, Cmd::TogglePause, "Pause");
                } else {
                    s.tool_button(c, app, &mut x, r, Icon::Play, Cmd::PowerOn, "Start or resume");
                }
                s.drop_button(c, &mut x, r, Target::PowerMenu, "Power");
            }
        }
        if limit - x < c.u(84.0) {
            return;
        }
        s.tool_button(c, app, &mut x, r, Icon::Agent, Cmd::ConnectAgent, "Connect an AI agent via MCP");
        s.tool_button(c, app, &mut x, r, Icon::Library, Cmd::ToggleLibrary, "Show or hide the library");
        s.tool_button(c, app, &mut x, r, Icon::Thumbnails, Cmd::ToggleThumbnails, "Show or hide the thumbnail bar");
        if limit - x < c.u(38.0) {
            return;
        }
        if app.current_vm().is_none() {
            s.tool_button(c, app, &mut x, r, Icon::Settings, Cmd::Preferences, "Preferences");
            return;
        }
        s.divider(c, &mut x, r);
        s.tool_button(c, app, &mut x, r, Icon::FullScreen, Cmd::FullScreen, "Full screen (Ctrl+Alt+Enter)");
        if limit - x < c.u(88.0) {
            return;
        }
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
        s.tool_button(c, app, &mut x, r, Icon::Stretch, Cmd::FitGuest, "Fit the guest to the window now");
        s.drop_button(c, &mut x, r, Target::StretchMenu, "How to scale the guest");
        if limit - x < c.u(38.0) {
            return;
        }
        s.divider(c, &mut x, r);
        let tip = "Inspect the hardware: processors, memory, devices and firmware (Ctrl+I)";
        s.tool_button(c, app, &mut x, r, Icon::Cpu, Cmd::InspectHardware, tip);
    }

    fn paint_library(&self, c: &Canvas, r: Rect) {
        c.fill(r, color::PAGE);
        c.fill(Rect::new(r.right() - 1.0, r.y, 1.0, r.h), color::LINE);
        let head = Rect::new(r.x + c.u(10.0), r.y, r.w - c.u(40.0), c.u(28.0));
        c.text("MACHINES", head, Font::Bold, color::HEADING, Align::Left);
        let close = Rect::new(r.right() - c.u(26.0), r.y + c.u(4.0), c.u(20.0), c.u(20.0));
        self.surface.icon_button(c, close, Icon::Close, Target::Cmd(Cmd::ToggleLibrary), "Hide the library (F9)");
        let field = Rect::new(r.x + c.u(8.0), r.y + c.u(30.0), r.w - c.u(16.0), c.u(26.0));
        c.frame(field, color::LINE);
        c.icon(Icon::Search, field.x + c.u(5.0), field.y + c.u(6.0), c.u(14.0), false);
    }

    fn paint_tabs(&self, c: &Canvas, app: &App, r: Rect) {
        let s = &self.surface;
        let tabs = app.tabs.borrow().clone();
        let gap = c.u(6.0);
        let wanted: Vec<f32> = tabs
            .iter()
            .map(|t| {
                let name = t.map_or_else(|| "Home".to_owned(), |id| app.vm(id).map(|v| v.name()).unwrap_or_default());
                (c.measure(&name, Font::Normal) + c.u(58.0)).clamp(c.u(90.0), c.u(240.0))
            })
            .collect();
        // Tabs shrink together when there is not enough room.
        let total: f32 = wanted.iter().map(|w| w + gap).sum();
        let shrink = ((r.w - c.u(8.0)) / total.max(1.0)).min(1.0);
        let mut x = r.x + c.u(4.0);
        for (i, tab) in tabs.iter().enumerate() {
            let w = (wanted[i] * shrink).floor();
            let area = Rect::new(x, r.y, w, r.h);
            let active = i == app.active.get();
            let target = Target::Tab(i);
            let vm = tab.and_then(|id| app.vm(id));
            let fill = if active {
                color::PAGE
            } else if s.is_hot(&target) {
                color::HOVER
            } else {
                color::TAB
            };
            c.fill(area, fill);
            if active {
                c.fill(Rect::new(area.x, area.bottom() - c.u(2.0), area.w, c.u(2.0)), color::ACCENT);
            }
            let icon = vm.as_ref().map_or(Icon::Home, |v| power_icon(v.power()));
            let size = c.u(16.0);
            c.icon(icon, area.x + c.u(8.0), area.y + c.u(6.0), size, false);
            let name = vm.as_ref().map_or_else(|| "Home".into(), |v| v.name());
            let text = Rect::new(area.x + c.u(29.0), area.y, area.w - c.u(52.0), area.h);
            c.text(&name, text, Font::Normal, color::TEXT, Align::Left);
            s.add(area, target.clone(), if shrink < 1.0 || w >= c.u(239.0) { name } else { String::new() });
            let close = Rect::new(area.right() - c.u(22.0), area.y + c.u(6.0), c.u(17.0), c.u(17.0));
            if active || s.is_hot(&target) || s.is_hot(&Target::CloseTab(i)) {
                s.icon_button(c, close, Icon::Close, Target::CloseTab(i), "Close");
            }
            x += w + gap;
        }
    }

    fn paint_home(&self, c: &Canvas, app: &App, r: Rect) {
        let s = &self.surface;
        c.fill(r, color::PAGE);
        let width = (r.w - 2.0 * c.u(48.0).min(r.w * 0.06)).min(c.u(600.0));
        let left = r.x + ((r.w - width) / 2.0).floor();
        let compact = r.h < c.u(340.0);
        let spacious = r.h >= c.u(480.0) && width >= c.u(370.0);
        let top = r.y + if compact { c.u(6.0) } else { (r.h * 0.08).min(c.u(72.0)) };
        let line = |dy, h| Rect::new(left, top + c.u(dy), width, c.u(h));
        c.text("EMUPILOT   /   WORKSTATION", line(0.0, 20.0), Font::Bold, color::ACCENT, Align::Left);
        if !compact {
            c.text("Workspace", line(22.0, 42.0), Font::Banner, color::HEADING, Align::Left);
            if spacious {
                let host = &app.env.host;
                let spec = format!("{} CPUs   /   {} GB RAM", host.cpus, host.memory_mib.div_ceil(1024));
                c.text(
                    &spec,
                    Rect { x: left + width - c.measure(&spec, Font::Normal), ..line(34.0, 24.0) },
                    Font::Normal,
                    color::MUTED,
                    Align::Left,
                );
            }
        }
        let actions = [
            (Icon::NewVm, "Create a machine", "Choose a guest OS, memory, disk and network", Cmd::NewVm),
            (Icon::Open, "Open a machine", "Load a saved configuration", Cmd::OpenVm),
            (Icon::Import, "Import a machine", "Use a VMX, OVF, OVA or virtual disk", Cmd::Import),
            (Icon::Agent, "Connect an AI agent", "Get the MCP configuration for your client", Cmd::ConnectAgent),
        ];
        let mut y = top + c.u(if compact { 26.0 } else { 78.0 });
        let footer = if spacious { 116.0 } else { 58.0 };
        let h = ((r.bottom() - y - c.u(footer)) / 4.0).clamp(c.u(32.0), c.u(78.0));
        for (icon, title, detail, cmd) in actions {
            let area = Rect::new(left, y, width, h - c.u(5.0));
            let primary = cmd == Cmd::NewVm;
            let agent = cmd == Cmd::ConnectAgent;
            let key = match cmd {
                Cmd::NewVm => "Ctrl + N",
                Cmd::OpenVm => "Ctrl + O",
                _ => "",
            };
            let target = Target::Cmd(cmd);
            let hot = s.is_hot(&target);
            c.round(
                area,
                7.0,
                if s.is_pressed(&target) {
                    color::PRESSED
                } else if hot {
                    color::HOVER
                } else if primary {
                    0x153638
                } else if agent {
                    0x242943
                } else {
                    color::BAR
                },
            );
            let mid = area.y + area.h * 0.5;
            c.icon(icon, left + c.u(15.0), mid - c.u(11.0), c.u(22.0), false);
            let desc = area.h >= c.u(48.0) && width >= c.u(320.0);
            let label =
                Rect::new(left + c.u(52.0), mid - c.u(if desc { 20.0 } else { 10.0 }), width - c.u(84.0), c.u(20.0));
            c.text(
                title,
                label,
                Font::Heading,
                if primary || hot {
                    color::ACCENT
                } else if agent {
                    0xC2C9FF
                } else {
                    color::HEADING
                },
                Align::Left,
            );
            if width > c.u(400.0) && !key.is_empty() {
                let badge = Rect::new(area.right() - c.u(100.0), mid - c.u(11.0), c.u(58.0), c.u(22.0));
                c.round(badge, 4.0, color::PAGE);
                c.text(key, badge, Font::Small, color::MUTED, Align::Center);
            }
            if desc {
                c.text(detail, Rect { y: mid, ..label }, Font::Normal, color::MUTED, Align::Left);
            }
            c.icon(Icon::ChevronRight, area.right() - c.u(24.0), mid - c.u(5.0), c.u(10.0), false);
            s.add(area, target, detail);
            y += h;
        }
        if spacious {
            let enabled = app.prefs(|p| p.agents.enabled);
            let strip = Rect::new(left, y + c.u(4.0), width, c.u(32.0));
            c.round(
                Rect::new(left + c.u(6.0), strip.y + c.u(13.0), c.u(6.0), c.u(6.0)),
                3.0,
                if enabled { color::ACCENT } else { color::FADED },
            );
            c.text(
                if enabled { "Agent access enabled" } else { "Agent access disabled" },
                Rect { x: left + c.u(22.0), ..strip },
                Font::Normal,
                color::TEXT,
                Align::Left,
            );
            s.link(
                c,
                Rect { x: strip.right() - c.u(116.0), w: c.u(116.0), ..strip },
                "Review permissions",
                Target::Cmd(Cmd::AgentPermissions),
                true,
            );
            y += c.u(43.0);
            c.fill(Rect::new(left, y, width, 1.0), color::LINE);
        }
        let mut line = Rect::new(left, y + c.u(10.0), width, c.u(20.0));
        for notice in self.notices(app) {
            if line.bottom() > r.bottom() {
                break;
            }
            c.icon(notice.icon, line.x, line.y + c.u(2.0), c.u(16.0), false);
            let text = Rect::new(line.x + c.u(24.0), line.y, line.w - c.u(24.0), line.h);
            let used = c.measure(&notice.text, Font::Normal);
            if notice.action.is_none() || used + c.u(150.0) < text.w {
                c.text(&notice.text, text, Font::Normal, color::TEXT, Align::Left);
            }
            if let Some((label, target)) = notice.action {
                s.link(
                    c,
                    Rect { x: if used + c.u(150.0) < text.w { text.x + used + c.u(8.0) } else { text.x }, ..text },
                    label,
                    target,
                    true,
                );
            }
            line.y += c.u(26.0);
        }
    }

    /// What keeps this computer from running VMs, or from running them fast.
    fn notices(&self, app: &App) -> Vec<Notice> {
        let mut notices = Vec::new();
        match app.env.qemu() {
            Err(_) => notices.push(Notice {
                icon: Icon::Stop,
                text: "QEMU was not found. It runs the virtual machines.".into(),
                action: Some(("Install QEMU", Target::Link("https://qemu.weilnetz.de/"))),
            }),
            Ok(qemu) => notices.push(Notice {
                icon: Icon::Info,
                text: format!("QEMU {} is installed.", qemu.version_text()),
                action: None,
            }),
        }
        if app.env.host.whpx {
            let arch = emupilot_core::model::Arch::HOST.label();
            let text = format!("{arch} acceleration available");
            notices.push(Notice { icon: Icon::Info, text, action: None });
        } else {
            notices.push(Notice {
                icon: Icon::Pause,
                text: "Virtual machines run slowly until 'Windows Hypervisor Platform' is turned on.".into(),
                action: Some(("Enable acceleration", Target::Link("optionalfeatures.exe"))),
            });
        }
        notices.extend(app.updates.notice());
        notices
    }

    fn paint_summary(&self, c: &Canvas, app: &App, r: Rect, vm: &Arc<Vm>) {
        let s = &self.surface;
        let status = vm.status();
        let config = &status.config;
        c.fill(r, color::PAGE);
        c.fill(Rect { h: c.u(108.0), ..r }, color::BAR);
        c.fill(Rect { h: c.u(108.0), w: c.u(4.0), ..r }, color::ACCENT);
        let pad = c.u(24.0);
        let mut line = Rect::new(r.x + pad, r.y + c.u(14.0), r.w - 2.0 * pad, c.u(34.0));
        c.text(&config.name, line, Font::Title, color::HEADING, Align::Left);
        line.y += c.u(42.0);
        line.h = c.u(24.0);

        if let Some(activity) = &status.activity {
            let percent = activity.percent.map(|p| format!(" {p:.0}%")).unwrap_or_default();
            c.text(&format!("{}...{percent}", activity.label), line, Font::Normal, color::MUTED, Align::Left);
            let bar = Rect::new(line.x, line.y + c.u(28.0), c.u(280.0).min(line.w), c.u(4.0));
            c.fill(bar, color::TAB);
            c.fill(Rect { w: bar.w * activity.percent.unwrap_or(100.0) / 100.0, ..bar }, color::ACCENT);
        } else {
            let live = status.power.is_live();
            let first = match status.power {
                Power::Suspended => "Resume this virtual machine",
                Power::Paused => "Resume this virtual machine",
                _ if live => "Show the console",
                _ => "Start machine",
            };
            let cmd = if live && status.power != Power::Paused { Cmd::ConsoleView } else { Cmd::PowerOn };
            for (icon, text, cmd) in [
                (if live { Icon::Display } else { Icon::Play }, first, cmd),
                (Icon::Settings, "Configure hardware and access", Cmd::Settings),
            ] {
                c.icon(icon, line.x, line.y + c.u(4.0), c.u(16.0), false);
                let (enabled, _) = app.state_of(&cmd, Some(vm));
                s.link(c, Rect { x: line.x + c.u(24.0), ..line }, text, Target::Cmd(cmd), enabled);
                line.y += line.h;
            }
        }

        let top = r.y + c.u(118.0);
        let wide = r.w > c.u(640.0);
        let column = if wide { (r.w - 3.0 * pad) * 0.42 } else { r.w - 2.0 * pad };
        let mut y = top - self.scroll.get();
        let view = Rect::new(r.x, top - c.u(4.0), r.w, r.bottom() - top + c.u(4.0));
        let collapsed = *self.collapsed.borrow();
        let mut notes = Rect::default();
        c.clip(view, || {
            if self.section(c, r.x + pad, &mut y, column, POWER_SECTION, "Hardware") {
                for (icon, name, value, id) in devices(app, vm, config, &mut self.sizes.borrow_mut()) {
                    let row = Rect::new(r.x + pad, y, column, c.u(22.0));
                    let target = Target::Cmd(Cmd::DeviceSettings(id));
                    if s.is_hot(&target) {
                        c.fill(row, color::HOVER);
                    }
                    c.icon(icon, row.x + c.u(4.0), row.y + c.u(3.0), c.u(16.0), false);
                    let split = c.u(130.0);
                    c.text(
                        &name,
                        Rect::new(row.x + c.u(28.0), row.y, split - c.u(6.0), row.h),
                        Font::Normal,
                        color::TEXT,
                        Align::Left,
                    );
                    let value_at = Rect::new(row.x + c.u(28.0) + split, row.y, row.w - split - c.u(32.0), row.h);
                    c.text(&value, value_at, Font::Normal, color::MUTED, Align::Left);
                    if row.y >= view.y && row.bottom() <= view.bottom() {
                        s.add(row, target, "");
                    }
                    y += row.h;
                }
                y += c.u(10.0);
            }
            if self.section(c, r.x + pad, &mut y, column, NOTES_SECTION, "Description") {
                notes = Rect::new(r.x + pad, y, column, c.u(90.0));
                c.frame(notes, color::LINE);
                y += notes.h + c.u(14.0);
            }

            let (right, width) =
                if wide { (r.x + 2.0 * pad + column, r.w - 3.0 * pad - column) } else { (r.x + pad, column) };
            let mut y = if wide { top - self.scroll.get() } else { y };
            let preview = Rect::new(right, y, width.min(c.u(420.0)), (width.min(c.u(420.0)) * 0.625).floor());
            self.paint_picture(c, preview, vm);
            if status.power.is_live() {
                s.add(preview, Target::Cmd(Cmd::ConsoleView), "Show the console");
            }
            y += preview.h + c.u(16.0);
            if self.section(c, right, &mut y, width, DETAILS_SECTION, "Runtime") {
                for (name, value) in details(vm, &status) {
                    let label = c.u(130.0);
                    let (_, height) = with_factory(|f| f.measure(&value, Font::Normal, c.k, width - label));
                    c.text(
                        &format!("{name}:"),
                        Rect::new(right, y, label, c.u(20.0)),
                        Font::Normal,
                        color::MUTED,
                        Align::Wrap,
                    );
                    c.text(
                        &value,
                        Rect::new(right + label, y, width - label, height + 2.0),
                        Font::Normal,
                        color::TEXT,
                        Align::Wrap,
                    );
                    y += height + c.u(5.0);
                }
            }
        });
        // The text box is a real control, which cannot be cut off at the edge of the page.
        let visible = !collapsed[NOTES_SECTION] && notes.y >= view.y && notes.bottom() <= view.bottom();
        if visible {
            place(self.notes.get(), notes.inset(c.u(4.0)).native());
        }
        if is_visible(self.notes.get()) != visible {
            show(self.notes.get(), visible);
        }
    }

    /// Draws a heading and returns whether the section is open.
    fn section(&self, c: &Canvas, x: f32, y: &mut f32, w: f32, index: usize, title: &str) -> bool {
        let open = !self.collapsed.borrow()[index];
        let r = Rect::new(x, *y, w, c.u(22.0));
        let icon = if open { Icon::ChevronDown } else { Icon::ChevronRight };
        c.icon(icon, r.x, r.y + c.u(6.0), c.u(10.0), false);
        c.text(title, Rect::new(r.x + c.u(16.0), r.y, w, r.h), Font::Heading, color::ACCENT, Align::Left);
        c.fill(Rect::new(r.x, r.bottom(), w, 1.0), color::LINE);
        self.surface.add(r, Target::Section(index), "");
        *y += r.h + c.u(6.0);
        open
    }

    /// The VM's screen, or what stands in for it.
    fn paint_picture(&self, c: &Canvas, r: Rect, vm: &Vm) {
        c.fill(r, 0x101418);
        let Some(session) = vm.session() else {
            let size = (r.h * 0.4).min(c.u(48.0)).round();
            let icon = if vm.power() == Power::Suspended { Icon::Suspend } else { Icon::VmOff };
            return c.icon(
                icon,
                r.x + ((r.w - size) / 2.0).floor(),
                r.y + ((r.h - size) / 2.0).floor(),
                size,
                vm.power() == Power::Off,
            );
        };
        let mut pictures = self.pictures.borrow_mut();
        let (copied, picture) = pictures.entry(vm.id).or_insert_with(|| (Instant::now(), Picture::default()));
        // Moving the pointer repaints the window far more often than a preview has to change.
        if picture.last(c).is_none() || copied.elapsed() > Duration::from_millis(400) {
            picture.copy(c, &session);
            *copied = Instant::now();
        }
        if let Some((bitmap, w, h)) = picture.last(c) {
            let fit = (r.w / w as f32).min(r.h / h as f32);
            let (dw, dh) = ((w as f32 * fit).round(), (h as f32 * fit).round());
            let to = Rect::new(r.x + ((r.w - dw) / 2.0).floor(), r.y + ((r.h - dh) / 2.0).floor(), dw, dh);
            c.draw_bitmap(bitmap, to, None, true);
        }
    }

    fn paint_thumbnails(&self, c: &Canvas, app: &App, r: Rect) {
        c.fill(r, color::BAR);
        c.fill(Rect::new(r.x, r.y, r.w, 1.0), color::LINE);
        let mut x = r.x + c.u(8.0);
        let vms: Vec<_> = app.vms.borrow().iter().filter(|v| v.power().is_live()).cloned().collect();
        if vms.is_empty() {
            return c.text("No virtual machines are powered on", r, Font::Normal, color::MUTED, Align::Center);
        }
        let active = app.current_vm().map(|v| v.id);
        for vm in vms {
            let area = Rect::new(x, r.y + c.u(7.0), c.u(108.0), c.u(66.0));
            let target = Target::Thumbnail(vm.id);
            if active == Some(vm.id) || self.surface.is_hot(&target) {
                c.fill(area.inset(-c.u(2.0)), color::ACCENT);
            }
            self.paint_picture(c, area, &vm);
            let label = Rect::new(area.x, area.bottom() + c.u(1.0), area.w, c.u(18.0));
            c.text(&vm.name(), label, Font::Small, color::TEXT, Align::Center);
            self.surface.add(area, target, vm.name());
            x += area.w + c.u(12.0);
        }
    }

    fn paint_status(&self, c: &Canvas, app: &App, r: Rect) {
        let s = &self.surface;
        c.fill(r, color::BAR);
        c.fill(Rect::new(r.x, r.y, r.w, 1.0), color::LINE);
        let vm = app.current_vm();
        let mut right = r.right() - c.u(10.0);
        if let Some(vm) = &vm {
            let config = vm.status().config;
            let live = vm.power().is_live();
            let side = c.u(22.0);
            let mut place = |icon: Icon, target: Target, tip: String, on: bool| {
                right -= side;
                let area = Rect::new(right, r.y + 1.0, side, r.h - 1.0);
                if s.is_hot(&target) {
                    c.fill(area, color::HOVER);
                }
                let size = c.u(14.0);
                c.icon(
                    icon,
                    area.x + ((side - size) / 2.0).floor(),
                    area.y + ((area.h - size) / 2.0).floor(),
                    size,
                    !on,
                );
                s.add(area, target, tip);
            };
            if config.sound {
                place(Icon::Sound, Target::Cmd(Cmd::DeviceSettings("sound".into())), "Sound card".into(), live);
            }
            for (i, nic) in config.nics.iter().enumerate().rev() {
                let state = if nic.connect_at_power_on { "" } else { ", disconnected" };
                let tip =
                    format!("{}: {}{state}", numbered("Network Adapter", i), menus::network_summary(&nic.network));
                place(Icon::Network, Target::Nic(nic.id.clone()), tip, live && nic.connect_at_power_on);
            }
            for (icon, name, drive) in menus::drives(&config).rev() {
                let on = live && drive.connect_at_power_on && drive.media != Media::None;
                let tip = format!("{name}: {}", media_text(&drive.media));
                place(icon, Target::Optical(drive.id.clone()), tip, on);
            }
            for (i, disk) in config.disks.iter().enumerate().rev() {
                let tip = format!("{}: {}", numbered("Hard Disk", i), disk.file);
                place(Icon::Disk, Target::Cmd(Cmd::DeviceSettings(disk.id.clone())), tip, live);
            }
        }
        let text = Rect::new(r.x + c.u(10.0), r.y, (right - r.x - c.u(20.0)).max(0.0), r.h);
        c.text(&self.hint(app, vm.as_ref()), text, Font::Normal, color::MUTED, Align::Left);
    }

    fn hint(&self, app: &App, vm: Option<&Arc<Vm>>) -> String {
        if let Some((text, since)) = &*self.message.borrow()
            && since.elapsed() < Duration::from_secs(8)
        {
            return text.clone();
        }
        let Some(vm) = vm else { return String::new() };
        let status = vm.status();
        if let Some(activity) = &status.activity {
            return format!(
                "{}...{}",
                activity.label,
                activity.percent.map(|p| format!(" {p:.0}%")).unwrap_or_default()
            );
        }
        if !app.shows_console(vm) {
            return status.power.label().into();
        }
        if status.power == Power::Paused {
            return "Paused. Press Ctrl+Shift+P to continue.".into();
        }
        let config = &status.config;
        if status.power == Power::Running
            && status.accel == Some(Accel::Tcg)
            && config.setup_volume.is_some()
            && catalog::guest(&config.guest, config.arch).family == catalog::Family::Windows
        {
            let keys = if app.console.has_input() { "Ctrl+Alt to release input" } else { "Ctrl+G for input" };
            return format!("Emulated Windows setup can show the same screen for several minutes. {keys}.");
        }
        let follows = app.console.follows_pointer();
        match app.console.has_input() {
            true if follows => "To return to your computer, move the pointer outside or press Ctrl+Alt.",
            true => "To return to your computer, press Ctrl+Alt.",
            false if follows && !app.console.is_resting() => {
                "To direct input to this virtual machine, move the pointer inside or press Ctrl+G."
            }
            false => "To direct input to this virtual machine, click inside or press Ctrl+G.",
        }
        .into()
    }

    // ---- Input ---------------------------------------------------------------------------------------

    /// Opens a menu of the menu bar; also used for Alt and a letter.
    fn open_bar(&self, app: &App, index: usize) {
        let titles: Vec<RECT> = (0..menus::TITLES.len())
            .filter_map(|i| self.surface.rect_of(&Target::Menu(i)))
            .map(|r| self.surface.screen_rect(r))
            .collect();
        if titles.len() != menus::TITLES.len() {
            return;
        }
        let hwnd = app.hwnd.get();
        let chosen = menus::track_bar(app, hwnd, index, titles, |open| {
            self.open_menu.set(open);
            self.paint(app);
        });
        if let Some(cmd) = chosen {
            app.run(cmd, None);
        }
    }

    fn click(&self, app: &App, target: Target, rect: Rect) {
        match target {
            Target::Tab(_) | Target::Menu(_) | Target::Splitter => {}
            Target::MinimizeWindow | Target::MaximizeWindow | Target::CloseWindow => {
                let hwnd = app.hwnd.get();
                let action = match target {
                    Target::CloseWindow => SC_CLOSE,
                    Target::MinimizeWindow => SC_MINIMIZE,
                    _ if unsafe { IsZoomed(hwnd).as_bool() } => SC_RESTORE,
                    _ => SC_MAXIMIZE,
                };
                let _ = unsafe { PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(action as usize), LPARAM(0)) };
            }
            Target::CloseTab(index) => app.close_tab(index),
            Target::Section(index) => {
                let mut collapsed = self.collapsed.borrow_mut();
                collapsed[index] = !collapsed[index];
                drop(collapsed);
                self.update(app);
            }
            Target::Thumbnail(id) => app.show_vm(id),
            other => run_target(app, &self.surface, other, rect),
        }
    }

    fn on_message(&self, app: &App, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let hwnd = app.hwnd.get();
        let s = &self.surface;
        if let Some(brush) = crate::form::dark_colors(message, w) {
            return Some(LRESULT(brush));
        }
        match message {
            WM_NCHITTEST if app.full_screen.get().is_none() => {
                let mut p = point_of(l);
                let _ = unsafe { ScreenToClient(hwnd, &mut p) };
                let r = client_rect(hwnd);
                let edge = (5.0 * dpi_scale(hwnd)) as i32;
                if !unsafe { IsZoomed(hwnd).as_bool() } {
                    let hit = match (p.x < edge, p.x >= r.right - edge, p.y < edge, p.y >= r.bottom - edge) {
                        (true, _, true, _) => HTTOPLEFT,
                        (_, true, true, _) => HTTOPRIGHT,
                        (true, _, _, true) => HTBOTTOMLEFT,
                        (_, true, _, true) => HTBOTTOMRIGHT,
                        (true, _, _, _) => HTLEFT,
                        (_, true, _, _) => HTRIGHT,
                        (_, _, true, _) => HTTOP,
                        (_, _, _, true) => HTBOTTOM,
                        _ => HTCLIENT,
                    };
                    if hit != HTCLIENT {
                        return Some(LRESULT(hit as isize));
                    }
                }
                let caption = self.layout.get().bar.contains(p) && s.region_at(p).is_none();
                return Some(LRESULT(if caption { HTCAPTION } else { HTCLIENT } as isize));
            }
            WM_RUN_QUEUE => run_queue(),
            WM_REVEAL => app.reveal(),
            WM_TRAY => app.tray.on_message(app, w, l),
            _ if message == taskbar_created() => app.tray.restore(app),
            WM_PAINT => {
                self.paint(app);
                let _ = unsafe { ValidateRect(Some(hwnd), None) };
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                if w.0 as u32 != SIZE_MINIMIZED {
                    self.arrange(app);
                    invalidate(hwnd);
                }
            }
            WM_GETMINMAXINFO => {
                let info = unsafe { &mut *(l.0 as *mut MINMAXINFO) };
                let k = dpi_scale(hwnd);
                info.ptMinTrackSize = POINT { x: (560.0 * k) as i32, y: (380.0 * k) as i32 };
            }
            WM_DPICHANGED => {
                self.rescale();
                if app.full_screen.get().is_some() {
                    app.cover_monitor();
                } else {
                    place(hwnd, unsafe { *(l.0 as *const RECT) });
                }
                seamless::sync(app);
                self.update(app);
            }
            WM_DISPLAYCHANGE => app.cover_monitor(),
            WM_POWERBROADCAST if w.0 as u32 == PBT_APMRESUMEAUTOMATIC => {
                app.vms.borrow().iter().filter(|vm| vm.power() == Power::Running).for_each(|vm| vm.sync_clock());
            }
            WM_TIMER if w.0 == TIMER_PICTURES => {
                let expired = self.message.borrow().as_ref().is_some_and(|m| m.1.elapsed() > Duration::from_secs(8));
                if expired {
                    *self.message.borrow_mut() = None;
                }
                let has_pictures = self.layout.get().thumbnails.w > 0.0
                    || app.current_vm().is_some_and(|v| v.power().is_live() && !app.shows_console(&v));
                if expired || (PICTURES.swap(false, Ordering::Relaxed) && has_pictures) {
                    invalidate(hwnd);
                }
            }
            WM_TIMER if w.0 == TIMER_MINUTE => {
                for vm in app.vms.borrow().iter() {
                    let options = vm.status().config.options;
                    if options.auto_protect.enabled && vm.power() == Power::Running {
                        app.task(vm, "Scheduled snapshot failed", |vm| vm.auto_protect());
                    }
                }
                crate::updates::confirm();
                app.look_for_updates();
                app.exit_when_idle();
            }
            WM_MOUSEMOVE => {
                let p = point_of(l);
                if self.dragging.get() {
                    let width = ((client_rect(hwnd).right - p.x) as f32 / dpi_scale(hwnd)) as i32;
                    app.env.prefs.lock().unwrap().library_width = width.clamp(140, 600);
                    self.arrange(app);
                    invalidate(hwnd);
                } else if let Some(from) = self.dragged_tab.get()
                    && let Some((Target::Tab(to), _)) = s.region_at(p)
                    && to != from
                {
                    app.tabs.borrow_mut().swap(from, to);
                    self.dragged_tab.set(Some(to));
                    app.select_tab(to);
                }
                s.mouse_move(p);
            }
            WM_MOUSELEAVE => s.mouse_leave(),
            WM_SETCURSOR if low(l.0) == HTCLIENT as i32 && w.0 == hwnd.0 as usize => {
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                    let _ = ScreenToClient(hwnd, &mut p);
                }
                let shape = match s.region_at(p) {
                    Some((Target::Splitter, _)) => IDC_SIZEWE,
                    Some((Target::Cmd(Cmd::PowerOn | Cmd::Settings | Cmd::ConsoleView) | Target::Link(_), r))
                        if r.y > self.layout.get().page.y =>
                    {
                        IDC_HAND
                    }
                    _ => IDC_ARROW,
                };
                unsafe { SetCursor(LoadCursorW(None, shape).ok()) };
                return Some(LRESULT(1));
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let _ = unsafe { SetFocus(Some(hwnd)) };
                match s.press(point_of(l)) {
                    Some((Target::Menu(index), _)) => {
                        s.release(POINT { x: -1, y: -1 });
                        self.open_bar(app, index);
                    }
                    Some((Target::Tab(index), _)) => {
                        app.select_tab(index);
                        self.dragged_tab.set(Some(index));
                        unsafe { SetCapture(hwnd) };
                    }
                    Some((Target::Splitter, _)) => {
                        self.dragging.set(true);
                        unsafe { SetCapture(hwnd) };
                    }
                    _ => drop(unsafe { SetCapture(hwnd) }),
                }
            }
            WM_LBUTTONUP => {
                let clicked = s.release(point_of(l));
                self.dragged_tab.set(None);
                let _ = unsafe { ReleaseCapture() };
                if self.dragging.replace(false) {
                    app.change_prefs(|_| {});
                    app.console.layout_changed();
                } else if let Some((target, rect)) = clicked {
                    self.click(app, target, rect);
                }
            }
            WM_MBUTTONUP => {
                if let Some((Target::Tab(index) | Target::CloseTab(index), _)) = s.region_at(point_of(l)) {
                    app.close_tab(index);
                }
            }
            WM_RBUTTONUP => {
                if let Some((target, rect)) = s.region_at(point_of(l)) {
                    let vm = match &target {
                        Target::Tab(index) => {
                            app.select_tab(*index);
                            app.current_vm()
                        }
                        Target::Thumbnail(id) => app.vm(*id),
                        Target::Optical(_) | Target::Nic(_) => {
                            self.click(app, target, rect);
                            None
                        }
                        _ => None,
                    };
                    if let Some(vm) = vm {
                        let mut p = point_of(l);
                        let _ = unsafe { ClientToScreen(hwnd, &mut p) };
                        if let Some(cmd) = menus::track(hwnd, menus::machine(app, Some(&vm), true), p, None) {
                            app.run(cmd, Some(vm));
                        }
                    }
                }
            }
            WM_MOUSEWHEEL => {
                let step = high(w.0 as isize) as f32 / 120.0 * 48.0 * dpi_scale(hwnd);
                let limit = 400.0 * dpi_scale(hwnd);
                self.scroll.set((self.scroll.get() - step).clamp(0.0, limit));
                invalidate(hwnd);
            }
            WM_SYSCHAR | WM_CHAR if w.0 == 0x1B => return None,
            WM_SYSCOMMAND if w.0 & 0xFFF0 == SC_KEYMENU as usize => {
                let letter = char::from_u32(l.0 as u32).map(|c| c.to_ascii_uppercase());
                let index = match letter {
                    Some('F') | Some('\0') => 0,
                    Some('E') => 1,
                    Some('V') => 2,
                    Some('M') => 3,
                    Some('T') => 4,
                    Some('H') => 5,
                    _ => return None,
                };
                self.open_bar(app, index);
            }
            WM_MENUSELECT => menus::menu_selected(w, l),
            WM_COMMAND => match (w.0 & 0xFFFF, (w.0 >> 16) as u32) {
                (ID_SEARCH, EN_CHANGE) => self.fill_tree(app),
                (ID_NOTES, EN_KILLFOCUS) => self.save_notes(app),
                _ => return None,
            },
            WM_NOTIFY => {
                let header = unsafe { &*(l.0 as *const NMHDR) };
                if header.idFrom == ID_TREE {
                    return self.on_tree(app, header);
                }
            }
            WM_ACTIVATE => {
                if low(w.0 as isize) as u32 == WA_INACTIVE {
                    let focus = unsafe { GetFocus() };
                    let ours = unsafe { IsChild(hwnd, focus) }.as_bool() && focus != app.console.hwnd.get();
                    self.focus.set(if ours { focus } else { hwnd });
                } else if unsafe { IsIconic(hwnd) }.as_bool() {
                    return None;
                } else if app.full_screen.get().is_some() {
                    app.cover_monitor();
                    app.console.focus();
                    app.console.bar().returned(app);
                } else {
                    let last = self.focus.get();
                    let _ = unsafe { SetFocus(Some(if is_visible(last) { last } else { hwnd })) };
                }
            }
            WM_CLIPBOARDUPDATE => seamless::host_clipboard_changed(app),
            WM_DROPFILES => {
                let files = crate::console::dropped_files(windows::Win32::UI::Shell::HDROP(w.0 as *mut _));
                files.iter().for_each(|f| app.open_path(f));
            }
            WM_COPYDATA => {
                let data = unsafe { &*(l.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT) };
                if let Some(path) = crate::forwarded_path(data) {
                    on_ui(move || crate::app::app().open_path(&path));
                }
                return Some(LRESULT(1));
            }
            WM_CLOSE => {
                self.save_notes(app);
                if app.full_screen.get().is_some() {
                    app.leave_full_screen();
                }
                match app.closing() {
                    Closing::Stay => {}
                    Closing::Hide => {
                        self.save_window(app);
                        app.hide();
                    }
                    Closing::Exit => {
                        self.save_window(app);
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                }
            }
            WM_QUERYENDSESSION => return Some(LRESULT(1)),
            WM_ENDSESSION if w.0 != 0 => {
                self.save_notes(app);
                self.save_window(app);
                crate::updates::confirm();
            }
            WM_DESTROY => {
                if app.is_hidden() {
                    app.tray.show(app, false);
                }
                unsafe { PostQuitMessage(0) }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// What Windows sends to all windows when the taskbar has started again.
fn taskbar_created() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

pub struct Notice {
    pub icon: Icon,
    pub text: String,
    pub action: Option<(&'static str, Target)>,
}

/// Buttons that act on the current VM, on the tool bar and the full-screen bar.
pub fn paint_tools(s: &Surface, c: &Canvas, app: &App, x: &mut f32, r: Rect) {
    let vm = app.current_vm();
    let power = vm.as_ref().map(|v| v.power());
    let (icon, cmd, tip) = match power {
        Some(Power::Running) => (Icon::Pause, Cmd::TogglePause, "Pause"),
        Some(Power::Suspended | Power::Paused) => (Icon::Play, Cmd::PowerOn, "Resume"),
        _ => (Icon::Play, Cmd::PowerOn, "Power on"),
    };
    s.tool_button(c, app, x, r, icon, cmd, tip);
    s.drop_button(c, x, r, Target::PowerMenu, "Power");
    s.divider(c, x, r);
    s.tool_button(c, app, x, r, Icon::Keys, Cmd::SendCad, "Send Ctrl+Alt+Del to the virtual machine");
    s.divider(c, x, r);
    s.tool_button(c, app, x, r, Icon::SnapTake, Cmd::TakeSnapshot, "Take a snapshot");
    s.tool_button(c, app, x, r, Icon::SnapRevert, Cmd::RevertToSnapshot, "Revert to the current snapshot");
    s.tool_button(c, app, x, r, Icon::SnapManage, Cmd::SnapshotManager, "Manage snapshots (Ctrl+M)");
    s.divider(c, x, r);
}

/// Handles the targets every surface has in common.
pub fn run_target(app: &App, surface: &Surface, target: Target, rect: Rect) {
    let vm = app.current_vm();
    let entries = match &target {
        Target::Cmd(cmd) => return app.run(cmd.clone(), None),
        Target::Link(address) => return shell_open(app.hwnd.get(), address),
        Target::PowerMenu => menus::power(app, vm.as_ref()),
        Target::StretchMenu => menus::stretch(app),
        Target::Optical(id) => vm.as_ref().map(|v| menus::media_drive(app, v, id)).unwrap_or_default(),
        Target::Nic(id) => vm.as_ref().map(|v| menus::network_adapter(app, v, id)).unwrap_or_default(),
        _ => return,
    };
    let r = surface.screen_rect(rect);
    if let Some(cmd) = menus::track(surface.hwnd.get(), entries, POINT { x: r.left, y: r.bottom }, Some(r)) {
        app.run(cmd, vm);
    }
}

const TREE_ICONS: &[Icon] =
    &[Icon::Computer, Icon::YouAreHere, Icon::VmOff, Icon::VmOn, Icon::VmPaused, Icon::VmSuspended];

fn tree_icon(icon: Icon) -> i32 {
    TREE_ICONS.iter().position(|i| *i == icon).unwrap_or(0) as i32
}

pub fn power_icon(power: Power) -> Icon {
    match power {
        Power::Off => Icon::VmOff,
        Power::Suspended => Icon::VmSuspended,
        Power::Paused => Icon::VmPaused,
        Power::Starting | Power::Running | Power::Suspending | Power::Restarting => Icon::VmOn,
    }
}

pub fn media_text(media: &Media) -> String {
    match media {
        Media::None => "Empty".into(),
        Media::Image(path) => menus::file_name(path),
        Media::HostDrive(letter) => format!("Drive {letter}"),
    }
}

pub fn memory_text(mib: u64) -> String {
    if mib >= 1024 && mib.is_multiple_of(1024) { format!("{} GB", mib / 1024) } else { format!("{mib} MB") }
}

pub fn size_text(bytes: u64) -> String {
    let gib = bytes as f64 / (1u64 << 30) as f64;
    if gib >= 1.0 {
        let text = format!("{gib:.1}");
        format!("{} GB", text.trim_end_matches(".0"))
    } else {
        format!("{} MB", bytes >> 20)
    }
}

type SizeCache = HashMap<PathBuf, (Instant, String)>;

/// Icon, name, value and identifier of every device on the summary page.
fn devices(app: &App, vm: &Arc<Vm>, config: &VmConfig, sizes: &mut SizeCache) -> Vec<(Icon, String, String, String)> {
    let mut list = vec![
        (Icon::Memory, "Memory".to_owned(), memory_text(config.memory_mib), "memory".to_owned()),
        (Icon::Cpu, "Processors".into(), config.cpu.total().to_string(), "cpu".into()),
    ];
    for (i, disk) in config.disks.iter().enumerate() {
        let size = disk_size(app, vm, &disk.file, sizes);
        list.push((Icon::Disk, format!("{} ({})", numbered("Hard Disk", i), disk.bus.label()), size, disk.id.clone()));
    }
    for (icon, name, drive) in menus::drives(config) {
        list.push((icon, name, media_text(&drive.media), drive.id.clone()));
    }
    for (i, nic) in config.nics.iter().enumerate() {
        list.push((
            Icon::Network,
            numbered("Network Adapter", i),
            menus::network_summary(&nic.network),
            nic.id.clone(),
        ));
    }
    if config.usb {
        list.push((Icon::Usb, "USB Controller".into(), "Present".into(), "usb".into()));
    }
    if config.sound {
        list.push((Icon::Sound, "Sound Card".into(), "Auto detect".into(), "sound".into()));
    }
    for (i, port) in config.serial_ports.iter().enumerate() {
        let value = match &port.target {
            SerialTarget::File(path) => menus::file_name(path),
            SerialTarget::Tcp(number) => format!("localhost:{number}"),
        };
        list.push((Icon::Serial, numbered("Serial Port", i), value, port.id.clone()));
    }
    list.push((Icon::Display, "Display".into(), "Auto detect".into(), "display".into()));
    list
}

/// Asking `qemu-img` takes a moment, so the answer is fetched in the background and kept for a while.
fn disk_size(app: &App, vm: &Arc<Vm>, file: &str, sizes: &mut SizeCache) -> String {
    let key = vm.folder().join(file);
    let known = sizes.get(&key).cloned();
    if known.as_ref().is_none_or(|k| k.0.elapsed() > Duration::from_secs(60)) && app.env.qemu().is_ok() {
        sizes.insert(key.clone(), (Instant::now(), known.as_ref().map(|k| k.1.clone()).unwrap_or_default()));
        let (vm, file) = (vm.clone(), file.to_owned());
        std::thread::spawn(move || {
            let text = vm.disk_info(&file).map_or_else(|_| "Not available".into(), |i| size_text(i.virtual_size));
            on_ui(move || {
                let app = crate::app::app();
                app.shell.sizes.borrow_mut().insert(key, (Instant::now(), text));
                invalidate(app.hwnd.get());
            });
        });
    }
    known.map(|k| k.1).unwrap_or_default()
}

fn details(vm: &Vm, status: &Status) -> Vec<(&'static str, String)> {
    let config = &status.config;
    let guest = catalog::guest(&config.guest, config.arch);
    let mut list = vec![
        ("State", status.power.label().to_owned()),
        ("Configuration file", vm.file.display().to_string()),
        ("Guest OS", if status.guest.os.is_empty() { guest.name.to_owned() } else { status.guest.os.clone() }),
    ];
    if let Some(accel) = status.accel {
        let text = match accel {
            Accel::Whpx => "Hardware (Windows Hypervisor Platform)",
            Accel::Tcg => "Emulated (slower)",
        };
        list.push(("Acceleration", text.into()));
        let tools = match &status.guest.tools {
            Some(version) => format!("Running ({version})"),
            None if status.guest.agent => "Not installed (QEMU guest agent is running)".into(),
            None => "Not running".into(),
        };
        list.push(("EmuPilot Tools", tools));
    }
    let address = status.guest.addresses.first().cloned().unwrap_or_else(|| "Not available".into());
    list.push(("Primary IP address", address));
    if !config.snapshots.is_empty() {
        let current = config.snapshots.current.and_then(|id| config.snapshots.get(id).ok()).map(|s| s.name.as_str());
        let count = config.snapshots.items.len();
        list.push(("Snapshots", format!("{count}, current: {}", current.unwrap_or("none"))));
    }
    list
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Keep the resizable system window and its keyboard commands, but give
    // Direct2D the entire frame. Maximized windows must respect the taskbar.
    if message == WM_NCCALCSIZE {
        if w.0 != 0 && unsafe { IsZoomed(hwnd).as_bool() && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 != 0 }
        {
            unsafe {
                (*(l.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0] = monitor_info(hwnd).rcWork;
            }
        }
        return LRESULT(0);
    }
    if message == WM_NCACTIVATE {
        return LRESULT(1);
    }
    if message == WM_NCPAINT {
        return LRESULT(0);
    }
    let handled = try_app().filter(|a| a.hwnd.get() == hwnd).and_then(|a| a.shell.on_message(&a, message, w, l));
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, w, l) })
}

/// Shortcuts that work while the guest does not have the keyboard.
pub fn accelerator(message: &MSG) -> bool {
    if message.message != WM_KEYDOWN && message.message != WM_SYSKEYDOWN {
        return false;
    }
    let app = app();
    if app.console.has_input() || inspector::owns(&app, message.hwnd) {
        return false;
    }
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let key = message.wParam.0 as u16;
    let letter = char::from_u32(key as u32).unwrap_or('\0');
    let cmd = match (down(VK_CONTROL), down(VK_MENU), down(VK_SHIFT), letter) {
        (true, false, false, 'N') => Cmd::NewVm,
        (true, false, false, 'O') => Cmd::OpenVm,
        (true, false, false, 'W') => Cmd::CloseTab,
        (true, false, false, 'P') => Cmd::Preferences,
        (true, false, false, 'B') => Cmd::PowerOn,
        (true, false, false, 'D') => Cmd::Settings,
        (true, false, false, 'M') => Cmd::SnapshotManager,
        (true, false, false, 'G') => Cmd::GrabInput,
        (true, false, false, 'I') => Cmd::InspectHardware,
        (true, false, true, 'P') => Cmd::TogglePause,
        (true, false, shift, _) if key == VK_TAB.0 => {
            if shift {
                Cmd::PreviousTab
            } else {
                Cmd::NextTab
            }
        }
        (true, true, _, _) if key == VK_RETURN.0 => Cmd::FullScreen,
        (true, true, _, _) if key == VK_INSERT.0 => Cmd::SendCad,
        (false, false, false, _) if key == VK_F9.0 => Cmd::ToggleLibrary,
        (false, false, false, _) if key == VK_F11.0 => Cmd::FullScreen,
        (_, false, ..) if message.hwnd == app.hwnd.get() => return app.console.grab_with_key(message),
        _ => return false,
    };
    // Holding the keys a little longer must not leave full screen again.
    let repeated = message.lParam.0 & 1 << 30 != 0;
    if !repeated || matches!(cmd, Cmd::PreviousTab | Cmd::NextTab) {
        app.run(cmd, None);
    }
    true
}
