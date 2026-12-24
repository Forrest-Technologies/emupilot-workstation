//! Dialogs described in code. A [`Form`] becomes an in-memory dialog template, so Windows takes care of
//! fonts, scaling, tab order, mnemonics and accessibility.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::gfx::with_factory;
use crate::icons::Icon;
use crate::win::{dpi_scale, instance, send, set_text, show, text_of, wide};

// Missing from the generated bindings.
const CAPTION: Id = 0xfffe;
pub(crate) const DISMISS: Id = 0xfffd;
const SECTION: Id = 0xfffc;
const HEADER: i16 = 21;
const SS_BITMAP: u32 = 0x0E;
const SS_NOPREFIX: u32 = 0x80;
const SS_CENTERIMAGE: u32 = 0x200;
const TBM_GETPOS: u32 = WM_USER;
const DWLP_USER: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(2 * size_of::<isize>() as i32);

pub type Id = u16;

pub const OK: Id = 1;
pub const CANCEL: Id = 2;
/// Labels and other controls nobody refers to.
pub const STATIC: Id = 0xFFFF;

struct Item {
    id: Id,
    class: &'static str,
    text: String,
    style: u32,
    ex_style: u32,
    rect: [i16; 4],
    page: Option<u16>,
}

/// Positions and sizes are dialog units: a quarter of a character wide and an eighth high.
pub struct Form {
    pub passive: bool,
    title: String,
    size: [i16; 2],
    items: Vec<Item>,
    page: Option<u16>,
    icons: Vec<(Id, Icon, i32)>,
}

impl Form {
    pub fn new(title: &str, w: i16, h: i16) -> Self {
        let mut form = Self {
            passive: false,
            title: title.into(),
            size: [w, h],
            items: Vec::new(),
            page: None,
            icons: Vec::new(),
        };
        form.add(CAPTION, "Static", title, SS_NOPREFIX | SS_CENTERIMAGE, 0, [9, -HEADER, w - 36, HEADER]);
        form.add(DISMISS, "Button", "\u{d7}", BS_PUSHBUTTON as u32, 0, [w - 23, 3 - HEADER, 19, 15]);
        form
    }

    /// Controls added from here on are only visible while [`Dlg::show_page`] shows `page`.
    pub fn page(&mut self, page: impl Into<Option<u16>>) -> &mut Self {
        self.page = page.into();
        self
    }

    fn add(&mut self, id: Id, class: &'static str, text: &str, style: u32, ex_style: u32, rect: [i16; 4]) -> &mut Self {
        let visible = if self.page.is_none() { WS_VISIBLE.0 } else { 0 };
        let style = style | WS_CHILD.0 | visible;
        self.items.push(Item { id, class, text: text.into(), style, ex_style, rect, page: self.page });
        self
    }

    pub fn label(&mut self, text: &str, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        self.text(STATIC, text, x, y, w, h)
    }

    /// A label whose text changes.
    pub fn text(&mut self, id: Id, text: &str, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        let prefix = if id == STATIC { 0 } else { SS_NOPREFIX };
        self.add(id, "Static", text, prefix, 0, [x, y, w, h])
    }

    pub fn icon(&mut self, id: Id, icon: Icon, x: i16, y: i16, size: i16) -> &mut Self {
        self.icons.push((id, icon, size as i32));
        self.add(id, "Static", "", SS_BITMAP | SS_CENTERIMAGE, 0, [x, y, size, size])
    }

    pub fn group(&mut self, text: &str, x: i16, y: i16, w: i16, _h: i16) -> &mut Self {
        self.text(SECTION, text, x + 4, y, w - 4, 10)
    }

    fn edit_with(&mut self, id: Id, style: i32, rect: [i16; 4]) -> &mut Self {
        self.add(id, "Edit", "", style as u32 | WS_TABSTOP.0, 0, rect)
    }

    pub fn edit(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        self.edit_with(id, ES_AUTOHSCROLL, [x, y, w, 13])
    }

    pub fn password(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        self.edit_with(id, ES_AUTOHSCROLL | ES_PASSWORD, [x, y, w, 13])
    }

    pub fn number(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        self.edit_with(id, ES_AUTOHSCROLL | ES_NUMBER, [x, y, w, 13])
    }

    pub fn memo(&mut self, id: Id, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        self.edit_with(id, ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | WS_VSCROLL.0 as i32, [x, y, w, h])
    }

    /// Several lines that can be selected and copied, but not changed.
    pub fn read_only_memo(&mut self, id: Id, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        self.edit_with(id, ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY | WS_VSCROLL.0 as i32, [x, y, w, h])
    }

    pub fn read_only(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        self.edit_with(id, ES_AUTOHSCROLL | ES_READONLY, [x, y, w, 13])
    }

    pub fn button(&mut self, id: Id, text: &str, x: i16, y: i16, w: i16) -> &mut Self {
        let style = if id == OK { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        self.add(id, "Button", text, style as u32 | WS_TABSTOP.0, 0, [x, y, w, 14])
    }

    pub fn check(&mut self, id: Id, text: &str, x: i16, y: i16, w: i16) -> &mut Self {
        self.add(id, "Button", text, BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0, 0, [x, y, w, 10])
    }

    /// `first` starts a new group; the buttons that follow belong to it.
    pub fn radio(&mut self, id: Id, text: &str, first: bool, x: i16, y: i16, w: i16) -> &mut Self {
        let group = if first { WS_GROUP.0 | WS_TABSTOP.0 } else { 0 };
        self.add(id, "Button", text, BS_AUTORADIOBUTTON as u32 | group, 0, [x, y, w, 10])
    }

    pub fn combo(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        let style = CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0 | WS_VSCROLL.0;
        self.add(id, "ComboBox", "", style, 0, [x, y, w, 200])
    }

    /// A combo box that also accepts typed text.
    pub fn combo_edit(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        let style = CBS_DROPDOWN as u32 | CBS_AUTOHSCROLL as u32 | WS_TABSTOP.0 | WS_VSCROLL.0;
        self.add(id, "ComboBox", "", style, 0, [x, y, w, 200])
    }

    pub fn list(&mut self, id: Id, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        let style = LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | WS_TABSTOP.0;
        self.add(id, "SysListView32", "", style, 0, [x, y, w, h])
    }

    /// A list that lets the user choose several rows.
    pub fn files(&mut self, id: Id, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        let style = LVS_REPORT | LVS_SHOWSELALWAYS | WS_TABSTOP.0;
        self.add(id, "SysListView32", "", style, 0, [x, y, w, h])
    }

    /// A list of names without a title.
    pub fn names(&mut self, id: Id, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        let style = LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_NOCOLUMNHEADER | WS_TABSTOP.0;
        self.add(id, "SysListView32", "", style, 0, [x, y, w, h])
    }

    pub fn tree(&mut self, id: Id, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        let style = TVS_HASLINES | TVS_HASBUTTONS | TVS_LINESATROOT | TVS_SHOWSELALWAYS | WS_TABSTOP.0;
        self.add(id, "SysTreeView32", "", style, 0, [x, y, w, h])
    }

    pub fn slider(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        self.add(id, "msctls_trackbar32", "", TBS_AUTOTICKS | WS_TABSTOP.0, 0, [x, y, w, 16])
    }

    pub fn progress(&mut self, id: Id, x: i16, y: i16, w: i16) -> &mut Self {
        self.add(id, "msctls_progress32", "", PBS_SMOOTH, 0, [x, y, w, 10])
    }

    pub fn tabs(&mut self, id: Id, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        self.add(id, "SysTabControl32", "", WS_TABSTOP.0 | WS_CLIPSIBLINGS.0, 0, [x, y, w, h])
    }

    /// `text` may contain `<a>links</a>`, reported as [`Event::Click`].
    pub fn link(&mut self, id: Id, text: &str, x: i16, y: i16, w: i16, h: i16) -> &mut Self {
        self.add(id, "SysLink", text, WS_TABSTOP.0, 0, [x, y, w, h])
    }

    /// OK and Cancel in the lower right corner.
    pub fn ok_cancel(&mut self, ok: &str) -> &mut Self {
        let [w, h] = self.size;
        let width = if ok.len() > 10 { 64 } else { 50 };
        self.button(OK, ok, w - 62 - width, h - 20, width).button(CANCEL, "Cancel", w - 57, h - 20, 50)
    }

    fn template(&self) -> Vec<u32> {
        let mut b: Vec<u16> = Vec::new();
        let long = |b: &mut Vec<u16>, v: u32| b.extend([v as u16, (v >> 16) as u16]);
        let align = |b: &mut Vec<u16>| {
            if !b.len().is_multiple_of(2) {
                b.push(0);
            }
        };
        let style = DS_SETFONT as u32 | DS_FIXEDSYS as u32 | DS_CENTER as u32 | WS_POPUP.0;
        b.extend([1, 0xFFFF]);
        long(&mut b, 0);
        long(&mut b, if self.passive { WS_EX_NOACTIVATE.0 } else { 0 });
        long(&mut b, style);
        b.push(self.items.len() as u16);
        b.extend([0, 0, self.size[0] as u16, (self.size[1] + HEADER) as u16]);
        b.extend([0, 0]);
        b.extend(wide(&self.title));
        b.extend([9, 400, 0]);
        b.extend(wide("Segoe UI"));
        for item in &self.items {
            align(&mut b);
            long(&mut b, 0);
            long(&mut b, item.ex_style);
            long(&mut b, item.style);
            let mut rect = item.rect;
            rect[1] += HEADER;
            b.extend(rect.map(|v| v as u16));
            long(&mut b, item.id as u32);
            b.extend(wide(item.class));
            b.extend(wide(&item.text));
            b.push(0);
        }
        align(&mut b);
        b.as_chunks::<2>().0.iter().map(|p| p[0] as u32 | (p[1] as u32) << 16).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    Init,
    /// A button, check box, radio button or link was used.
    Click(Id),
    /// Text or selection changed.
    Change(Id),
    /// A list or tree entry was double-clicked.
    Open(Id),
    Timer,
    /// The window is about to close without OK. Returning `true` keeps it open.
    Cancel,
}

type Handler<'a> = dyn FnMut(&Dlg, Event) -> bool + 'a;

struct State<'a> {
    handler: RefCell<&'a mut Handler<'a>>,
    dlg: Dlg,
}

/// A dialog on screen.
pub struct Dlg {
    pub hwnd: HWND,
    pages: Vec<(HWND, u16)>,
    icons: Vec<(Id, Icon, i32)>,
    bitmaps: RefCell<HashMap<Id, HBITMAP>>,
    fonts: RefCell<Vec<HFONT>>,
}

/// Shows a modal dialog and returns the code passed to [`Dlg::end`], or 0 when cancelled.
///
/// `handler` returns whether it handled the event; an unhandled OK closes the dialog with code 1. Changes
/// the handler makes to controls do not call it again.
pub fn run<'a>(owner: HWND, form: &Form, handler: &'a mut Handler<'a>) -> isize {
    let template = form.template();
    let dlg = Dlg {
        hwnd: HWND::default(),
        pages: Vec::new(),
        icons: form.icons.clone(),
        bitmaps: RefCell::default(),
        fonts: RefCell::default(),
    };
    let mut state = (State { handler: RefCell::new(handler), dlg }, form);
    unsafe {
        DialogBoxIndirectParamW(
            Some(instance()),
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(procedure),
            LPARAM(&mut state as *mut _ as isize),
        )
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> isize {
    unsafe {
        if message == WM_INITDIALOG {
            let state = &mut *(l.0 as *mut (State, &Form));
            state.0.dlg.hwnd = hwnd;
            dark_frame(hwnd);
            let mut child = GetWindow(hwnd, GW_CHILD).unwrap_or_default();
            for item in &state.1.items {
                dark_control(child);
                if let Some(page) = item.page {
                    state.0.dlg.pages.push((child, page));
                }
                child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
            }
            SetWindowLongPtrW(hwnd, DWLP_USER, &state.0 as *const State as isize);
            let dlg = &state.0.dlg;
            dlg.bold(CAPTION);
            for (id, icon, size) in &dlg.icons {
                dlg.set_icon(*id, *icon, *size);
            }
            // `true` means the handler has set the focus itself.
            return !(state.0.handler.borrow_mut())(dlg, Event::Init) as isize;
        }
        if message == WM_CTLCOLORSTATIC && class_of(HWND(l.0 as *mut _)) == "Edit" {
            return dark_colors(WM_CTLCOLOREDIT, w).unwrap_or_default();
        }
        if message == WM_CTLCOLORSTATIC && matches!(GetDlgCtrlID(HWND(l.0 as *mut _)) as Id, SECTION | CAPTION) {
            let brush = dark_colors(message, w).unwrap_or_default();
            let _ = SetTextColor(HDC(w.0 as *mut _), COLORREF(bgr(crate::surface::color::ACCENT)));
            return brush;
        }
        if let Some(brush) = dark_colors(message, w) {
            return brush;
        }
        let state = GetWindowLongPtrW(hwnd, DWLP_USER) as *const State;
        let Some(state) = state.as_ref() else { return 0 };
        let call = |event: Event| match state.handler.try_borrow_mut() {
            Ok(mut handler) => handler(&state.dlg, event),
            Err(_) => true,
        };
        match message {
            WM_NCHITTEST => {
                let mut pt = crate::win::point_of(l);
                let _ = ScreenToClient(hwnd, &mut pt);
                let mut bounds = RECT { bottom: HEADER as i32, ..Default::default() };
                let _ = MapDialogRect(hwnd, &mut bounds);
                if pt.y < bounds.bottom
                    && crate::win::point_of(l).x < crate::win::window_rect(state.dlg.item(DISMISS)).left
                {
                    SetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(0), HTCAPTION as isize);
                    return 1;
                }
                0
            }
            WM_COMMAND => {
                if w.0 as u16 == DISMISS {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    return 1;
                }
                let (id, code) = (w.0 as u16, (w.0 >> 16) as u32);
                let class = if l.0 == 0 { String::new() } else { class_of(HWND(l.0 as *mut _)) };
                let event = match (class.as_str(), code) {
                    ("Edit", EN_CHANGE) => Event::Change(id),
                    ("ComboBox", CBN_SELCHANGE | CBN_EDITCHANGE) => Event::Change(id),
                    ("" | "Button", BN_CLICKED) if id == CANCEL => Event::Cancel,
                    ("" | "Button", BN_CLICKED) => Event::Click(id),
                    _ => return 0,
                };
                let handled = call(event);
                if !handled && (event == Event::Cancel || event == Event::Click(OK)) {
                    state.dlg.end((event != Event::Cancel) as isize);
                }
                1
            }
            WM_NOTIFY => {
                let header = &*(l.0 as *const NMHDR);
                let id = header.idFrom as Id;
                match header.code {
                    LVN_ITEMCHANGED => {
                        let change = &*(l.0 as *const NMLISTVIEW);
                        let selected = |s: u32| s & LVIS_SELECTED.0 != 0;
                        if change.uChanged.0 & LVIF_STATE.0 != 0
                            && selected(change.uNewState) != selected(change.uOldState)
                        {
                            call(Event::Change(id));
                        }
                    }
                    TVN_SELCHANGEDW | TCN_SELCHANGE => drop(call(Event::Change(id))),
                    NM_DBLCLK => drop(call(Event::Open(id))),
                    NM_CLICK | NM_RETURN if class_of(header.hwndFrom) == "SysLink" => drop(call(Event::Click(id))),
                    _ => {}
                }
                0
            }
            WM_HSCROLL => {
                call(Event::Change(GetDlgCtrlID(HWND(l.0 as *mut _)) as Id));
                0
            }
            WM_TIMER => {
                call(Event::Timer);
                1
            }
            WM_DESTROY => {
                state.dlg.bitmaps.borrow_mut().drain().for_each(|(_, b)| _ = DeleteObject(b.into()));
                state.dlg.fonts.borrow_mut().drain(..).for_each(|f| _ = DeleteObject(f.into()));
                0
            }
            _ => 0,
        }
    }
}

pub(crate) fn class_of(hwnd: HWND) -> String {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut name) };
    String::from_utf16_lossy(&name[..n.max(0) as usize])
}

impl Dlg {
    pub fn end(&self, code: isize) {
        let _ = unsafe { EndDialog(self.hwnd, code) };
    }

    pub fn item(&self, id: Id) -> HWND {
        unsafe { GetDlgItem(Some(self.hwnd), id as i32) }.unwrap_or_default()
    }

    fn message(&self, id: Id, message: u32, w: usize, l: isize) -> isize {
        send(self.item(id), message, w, l)
    }

    pub fn show_page(&self, page: u16) {
        for (hwnd, p) in &self.pages {
            show(*hwnd, *p == page);
        }
    }

    pub fn show(&self, id: Id, visible: bool) {
        show(self.item(id), visible);
    }

    pub fn enable(&self, id: Id, enabled: bool) {
        let _ = unsafe { EnableWindow(self.item(id), enabled) };
    }

    pub fn focus(&self, id: Id) {
        let _ = unsafe { SetFocus(Some(self.item(id))) };
        self.message(id, EM_SETSEL, 0, -1);
    }

    pub fn text(&self, id: Id) -> String {
        text_of(self.item(id)).replace("\r\n", "\n")
    }

    pub fn number(&self, id: Id) -> Option<u64> {
        self.text(id).trim().parse().ok()
    }

    pub fn set_text(&self, id: Id, text: &str) {
        set_text(self.item(id), &text.replace("\r\n", "\n").replace('\n', "\r\n"));
    }

    /// Makes the text of a control bold.
    pub fn bold(&self, id: Id) {
        let mut font = LOGFONTW::default();
        let current = HFONT(self.message(id, WM_GETFONT, 0, 0) as *mut _);
        unsafe { GetObjectW(current.into(), size_of::<LOGFONTW>() as i32, Some(&mut font as *mut _ as *mut _)) };
        font.lfWeight = FW_BOLD.0 as i32;
        let bold = unsafe { CreateFontIndirectW(&font) };
        self.message(id, WM_SETFONT, bold.0 as usize, 1);
        self.fonts.borrow_mut().push(bold);
    }

    pub fn hint(&self, id: Id, text: &str) {
        let text = wide(text);
        self.message(id, EM_SETCUEBANNER, 1, text.as_ptr() as isize);
    }

    pub fn checked(&self, id: Id) -> bool {
        self.message(id, BM_GETCHECK, 0, 0) == 1
    }

    pub fn set_checked(&self, id: Id, checked: bool) {
        self.message(id, BM_SETCHECK, checked as usize, 0);
    }

    /// Selects one of several radio buttons.
    pub fn set_radio(&self, ids: &[Id], chosen: usize) {
        ids.iter().enumerate().for_each(|(i, id)| self.set_checked(*id, i == chosen));
    }

    pub fn radio(&self, ids: &[Id]) -> usize {
        ids.iter().position(|id| self.checked(*id)).unwrap_or(0)
    }

    pub fn fill_combo<S: AsRef<str>>(&self, id: Id, entries: impl IntoIterator<Item = S>, selected: Option<usize>) {
        self.message(id, CB_RESETCONTENT, 0, 0);
        for entry in entries {
            let entry = wide(entry.as_ref());
            self.message(id, CB_ADDSTRING, 0, entry.as_ptr() as isize);
        }
        self.message(id, CB_SETCURSEL, selected.unwrap_or(usize::MAX), 0);
    }

    pub fn selected(&self, id: Id) -> Option<usize> {
        let index = match class_of(self.item(id)).as_str() {
            "ComboBox" => self.message(id, CB_GETCURSEL, 0, 0),
            "SysTabControl32" => self.message(id, TCM_GETCURSEL, 0, 0),
            "SysTreeView32" => {
                let item = self.message(id, TVM_GETNEXTITEM, TVGN_CARET as usize, 0);
                if item == 0 {
                    return None;
                }
                let mut query =
                    TVITEMW { mask: TVIF_PARAM | TVIF_HANDLE, hItem: HTREEITEM(item), ..Default::default() };
                self.message(id, TVM_GETITEMW, 0, &mut query as *mut _ as isize);
                query.lParam.0
            }
            _ => self.message(id, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize),
        };
        usize::try_from(index).ok()
    }

    /// Every chosen row of a list.
    pub fn all_selected(&self, id: Id) -> Vec<usize> {
        let next = |after: usize| self.message(id, LVM_GETNEXTITEM, after, LVNI_SELECTED as isize);
        let after = |row: &usize| usize::try_from(next(*row)).ok();
        std::iter::successors(after(&usize::MAX), after).collect()
    }

    pub fn clear_selection(&self, id: Id) {
        let item = LVITEMW { stateMask: LVIS_SELECTED, ..Default::default() };
        self.message(id, LVM_SETITEMSTATE, usize::MAX, &item as *const _ as isize);
    }

    pub fn select(&self, id: Id, index: usize) {
        match class_of(self.item(id)).as_str() {
            "ComboBox" => drop(self.message(id, CB_SETCURSEL, index, 0)),
            "SysTabControl32" => drop(self.message(id, TCM_SETCURSEL, index, 0)),
            _ => {
                let state = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
                let item = LVITEMW { state, stateMask: state, ..Default::default() };
                self.message(id, LVM_SETITEMSTATE, index, &item as *const _ as isize);
                self.message(id, LVM_ENSUREVISIBLE, index, 0);
            }
        }
    }

    pub fn add_tabs(&self, id: Id, names: &[&str]) {
        for (i, name) in names.iter().enumerate() {
            let mut name = wide(name);
            let item = TCITEMW { mask: TCIF_TEXT, pszText: PWSTR(name.as_mut_ptr()), ..Default::default() };
            self.message(id, TCM_INSERTITEMW, i, &item as *const _ as isize);
        }
    }

    /// Column titles and widths in dialog units.
    pub fn set_columns(&self, id: Id, columns: &[(&str, i32)]) {
        let style = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        self.message(id, LVM_SETEXTENDEDLISTVIEWSTYLE, style as usize, style as isize);
        for (i, (title, width)) in columns.iter().enumerate() {
            let mut title = wide(title);
            let mut r = RECT { right: *width, ..Default::default() };
            let _ = unsafe { MapDialogRect(self.hwnd, &mut r) };
            let column = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: r.right,
                pszText: PWSTR(title.as_mut_ptr()),
                ..Default::default()
            };
            self.message(id, LVM_INSERTCOLUMNW, i, &column as *const _ as isize);
        }
    }

    /// Replaces the rows, keeping the selected position. Rows may start with an icon.
    pub fn fill_list(&self, id: Id, rows: &[(Option<Icon>, Vec<String>)]) {
        let selected = self.selected(id);
        let size = (16.0 * dpi_scale(self.hwnd)) as i32;
        let icons: Vec<Icon> = rows.iter().filter_map(|r| r.0).collect();
        if !icons.is_empty() {
            let old = self.message(id, LVM_SETIMAGELIST, LVSIL_SMALL as usize, image_list(&icons, size).0);
            let _ = unsafe { ImageList_Destroy(Some(HIMAGELIST(old))) };
        }
        self.message(id, LVM_DELETEALLITEMS, 0, 0);
        for (row, (icon, cells)) in rows.iter().enumerate() {
            for (column, cell) in cells.iter().enumerate() {
                let mut cell = wide(cell);
                let item = LVITEMW {
                    mask: LVIF_TEXT | if column == 0 && icon.is_some() { LVIF_IMAGE } else { LIST_VIEW_ITEM_FLAGS(0) },
                    iItem: row as i32,
                    iSubItem: column as i32,
                    iImage: row as i32,
                    pszText: PWSTR(cell.as_mut_ptr()),
                    ..Default::default()
                };
                let message = if column == 0 { LVM_INSERTITEMW } else { LVM_SETITEMTEXTW };
                self.message(id, message, row, &item as *const _ as isize);
            }
        }
        if let Some(selected) = selected.filter(|_| !rows.is_empty()) {
            self.select(id, selected.min(rows.len() - 1));
        }
    }

    pub fn set_cell(&self, id: Id, row: usize, column: usize, text: &str) {
        let mut text = wide(text);
        let item = LVITEMW { iSubItem: column as i32, pszText: PWSTR(text.as_mut_ptr()), ..Default::default() };
        self.message(id, LVM_SETITEMTEXTW, row, &item as *const _ as isize);
    }

    /// Replaces the entries of a tree. They are given depth first, each with its depth, and are known by
    /// their position from then on.
    pub fn fill_tree(&self, id: Id, rows: &[(usize, Icon, String)], selected: usize) {
        let icons: Vec<Icon> = rows.iter().map(|r| r.1).collect();
        let list = image_list(&icons, (16.0 * dpi_scale(self.hwnd)) as i32);
        let old = self.message(id, TVM_SETIMAGELIST, TVSIL_NORMAL as usize, list.0);
        let _ = unsafe { ImageList_Destroy(Some(HIMAGELIST(old))) };
        self.message(id, TVM_DELETEITEM, 0, TVI_ROOT.0);
        let mut items: Vec<(usize, HTREEITEM)> = Vec::new();
        for (index, (depth, _, text)) in rows.iter().enumerate() {
            let parent = items.iter().rev().find(|(d, _)| d < depth).map_or(TVI_ROOT, |i| i.1);
            let mut text = wide(text);
            let insert = TVINSERTSTRUCTW {
                hParent: parent,
                hInsertAfter: TVI_LAST,
                Anonymous: TVINSERTSTRUCTW_0 {
                    item: TVITEMW {
                        mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_PARAM,
                        pszText: PWSTR(text.as_mut_ptr()),
                        iImage: index as i32,
                        iSelectedImage: index as i32,
                        lParam: LPARAM(index as isize),
                        ..Default::default()
                    },
                },
            };
            items.push((*depth, HTREEITEM(self.message(id, TVM_INSERTITEMW, 0, &insert as *const _ as isize))));
        }
        for (_, item) in &items {
            self.message(id, TVM_EXPAND, TVE_EXPAND.0 as usize, item.0);
        }
        if let Some((_, item)) = items.get(selected) {
            self.message(id, TVM_SELECTITEM, TVGN_CARET as usize, item.0);
        }
    }

    pub fn set_slider(&self, id: Id, min: u32, max: u32, value: u32) {
        self.message(id, TBM_SETRANGEMIN, 0, min as isize);
        self.message(id, TBM_SETRANGEMAX, 1, max as isize);
        self.message(id, TBM_SETPAGESIZE, 0, 1);
        self.message(id, TBM_SETPOS, 1, value as isize);
    }

    pub fn slider(&self, id: Id) -> u32 {
        self.message(id, TBM_GETPOS, 0, 0) as u32
    }

    pub fn set_progress(&self, id: Id, percent: Option<f32>) {
        let hwnd = self.item(id);
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
        let marquee = PBS_MARQUEE as i32;
        if percent.is_none() != (style & marquee != 0) {
            unsafe { SetWindowLongW(hwnd, GWL_STYLE, style ^ marquee) };
            self.message(id, PBM_SETMARQUEE, percent.is_none() as usize, 30);
        }
        if let Some(percent) = percent {
            self.message(id, PBM_SETPOS, percent as usize, 0);
        }
    }

    pub fn set_icon(&self, id: Id, icon: Icon, units: i32) {
        let mut r = RECT { right: units, ..Default::default() };
        let _ = unsafe { MapDialogRect(self.hwnd, &mut r) };
        let bitmap = with_factory(|f| f.icon_bitmap(icon, r.right.max(16), false));
        self.message(id, STM_SETIMAGE, IMAGE_BITMAP.0 as usize, bitmap.0 as isize);
        if let Some(old) = self.bitmaps.borrow_mut().insert(id, bitmap) {
            let _ = unsafe { DeleteObject(old.into()) };
        }
    }

    pub fn start_timer(&self, millis: u32) {
        unsafe { SetTimer(Some(self.hwnd), 1, millis, None) };
    }

    /// Points at the control that has the problem.
    pub fn complain(&self, id: Id, problem: &str) {
        crate::win::show_error(self.hwnd, problem, "");
        self.focus(id);
    }
}

pub fn image_list(icons: &[Icon], size: i32) -> HIMAGELIST {
    unsafe {
        let list = ImageList_Create(size, size, ILC_COLOR32, icons.len() as i32, 1);
        for icon in icons {
            let bitmap = with_factory(|f| f.icon_bitmap(*icon, size, false));
            ImageList_Add(list, bitmap, None);
            let _ = DeleteObject(bitmap.into());
        }
        list
    }
}

pub fn dark_frame(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::*;
    let enabled = 1i32;
    let none = 0xffff_fffeu32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, (&none as *const u32).cast(), 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&enabled as *const i32).cast(), 4);
    }
}

/// Gives the title bar the color of what is below it, whatever the user has chosen for windows.
pub fn color_caption(hwnd: HWND, rgb: u32) {
    use windows::Win32::Graphics::Dwm::*;
    let color = bgr(rgb);
    let _ = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, (&color as *const u32).cast(), 4) };
}

// COLORREF stores the red channel in the low byte.
pub(crate) fn bgr(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}

pub fn dark_control(hwnd: HWND) {
    use crate::surface::color;
    let bg = bgr(color::BAR) as isize;
    let fg = bgr(color::TEXT) as isize;
    unsafe {
        // The themed button renderer forces black text on group, radio and check labels.
        let kind = GetWindowLongW(hwnd, GWL_STYLE) & BS_TYPEMASK;
        let label = class_of(hwnd) == "Button" && matches!(kind, BS_GROUPBOX | BS_AUTOCHECKBOX | BS_AUTORADIOBUTTON);
        if label {
            let _ = SetWindowTheme(hwnd, w!(""), w!(""));
        } else {
            let _ = SetWindowTheme(hwnd, w!("DarkMode_Explorer"), None);
        }
    }
    match class_of(hwnd).as_str() {
        "Button" if unsafe { GetWindowLongW(hwnd, GWL_STYLE) } & BS_TYPEMASK != BS_GROUPBOX => {
            crate::theme::attach(hwnd)
        }
        "ComboBox" | "SysTabControl32" => crate::theme::attach(hwnd),
        "SysTreeView32" => {
            send(hwnd, TVM_SETBKCOLOR, 0, bg);
            send(hwnd, TVM_SETTEXTCOLOR, 0, fg);
        }
        "SysListView32" => {
            crate::theme::attach(HWND(send(hwnd, LVM_GETHEADER, 0, 0) as *mut _));
            send(hwnd, LVM_SETBKCOLOR, 0, bg);
            send(hwnd, LVM_SETTEXTBKCOLOR, 0, bg);
            send(hwnd, LVM_SETTEXTCOLOR, 0, fg);
        }
        _ => {}
    }
}

pub fn dark_colors(message: u32, w: WPARAM) -> Option<isize> {
    use crate::surface::color;
    let background = match message {
        WM_CTLCOLORSTATIC | WM_CTLCOLORDLG | WM_CTLCOLORBTN => color::PAGE,
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => color::BAR,
        _ => return None,
    };
    let dc = HDC(w.0 as *mut _);
    unsafe {
        let _ = SetTextColor(dc, COLORREF(bgr(color::TEXT)));
        let _ = SetBkColor(dc, COLORREF(bgr(background)));
        let _ = SetDCBrushColor(dc, COLORREF(bgr(background)));
        Some(GetStockObject(DC_BRUSH).0 as isize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Creates the dialog for real; Windows rejects malformed templates.
    #[test]
    fn templates_are_accepted_and_controls_work() {
        crate::init_controls();
        let mut form = Form::new("Test", 200, 120);
        form.label("&Name:", 5, 5, 40, 8).edit(10, 50, 5, 100).combo(11, 50, 25, 100).list(12, 5, 45, 190, 40);
        form.page(1).check(13, "one", 5, 90, 50).page(2).check(14, "two", 5, 90, 50).page(None).ok_cancel("OK");
        let mut seen = Vec::new();
        let code = run(HWND::default(), &form, &mut |d, e| {
            seen.push(e);
            if e == Event::Init {
                d.set_text(10, "a\nb");
                d.fill_combo(11, ["x", "y"], Some(1));
                d.set_columns(12, &[("A", 50), ("B", 50)]);
                d.fill_list(12, &[(Some(Icon::Disk), vec!["1".into(), "2".into()]), (None, vec!["3".into()])]);
                d.select(12, 1);
                assert_eq!((d.selected(11), d.selected(12)), (Some(1), Some(1)));
                assert!(d.text(10).starts_with('a'));
                d.set_checked(13, true);
                assert!(d.checked(13) && !d.checked(14));
                d.show_page(2);
                assert_ne!(unsafe { GetWindowLongW(d.item(14), GWL_STYLE) } as u32 & WS_VISIBLE.0, 0);
                assert_eq!(unsafe { GetWindowLongW(d.item(13), GWL_STYLE) } as u32 & WS_VISIBLE.0, 0);
                d.end(7);
            }
            false
        });
        assert_eq!(code, 7);
        // Setting text and selections from the handler must not call it again.
        assert_eq!(seen, [Event::Init]);
    }
}
