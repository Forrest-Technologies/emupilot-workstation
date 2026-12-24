//! Native controls keep keyboard navigation, accessibility and hit testing. Only their surfaces change.
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::form::{bgr, class_of};
use crate::surface::color;
use crate::win::{client_rect, dpi_scale, send, text_of};

pub fn init() {
    use windows::Win32::System::LibraryLoader::*;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        // On modern Windows, opt into dark native popup menus before any window exists.
        // The export is optional. Keep the system module loaded for the process lifetime.
        if let Ok(lib) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            && let Some(proc) = GetProcAddress(lib, PCSTR(std::ptr::without_provenance(135)))
        {
            let prefer: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
            prefer(2);
        }
    });
}

pub fn attach(hwnd: HWND) {
    if !hwnd.0.is_null() {
        unsafe {
            let _ = SetWindowSubclass(hwnd, Some(surface), 1, 0);
        }
    }
}

unsafe extern "system" fn surface(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        if msg == WM_ERASEBKGND {
            return LRESULT(1);
        }
        if msg == WM_PAINT || msg == WM_PRINTCLIENT {
            let mut ps = PAINTSTRUCT::default();
            let dc = if msg == WM_PAINT { BeginPaint(hwnd, &mut ps) } else { HDC(w.0 as *mut _) };
            if !dc.0.is_null() {
                let saved = SaveDC(dc);
                draw(hwnd, dc);
                let _ = RestoreDC(dc, saved);
            }
            if msg == WM_PAINT {
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        let result = DefSubclassProc(hwnd, msg, w, l);
        if matches!(
            msg,
            WM_SETFOCUS
                | WM_KILLFOCUS
                | WM_ENABLE
                | WM_SETTEXT
                | CB_SETCURSEL
                | TCM_SETCURSEL
                | WM_KEYUP
                | WM_LBUTTONUP
                | BM_SETCHECK
                | BM_SETSTATE
                | BM_SETSTYLE
                | WM_UPDATEUISTATE
                | WM_LBUTTONDOWN
        ) {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        result
    }
}

fn draw(hwnd: HWND, dc: HDC) {
    let r = client_rect(hwnd);
    let unit = |x: f32| (x * dpi_scale(hwnd)).round() as i32;
    let class = class_of(hwnd);
    let combo = class == "ComboBox";
    let tab = class == "SysTabControl32";
    unsafe {
        let focus = GetFocus() == hwnd;
        let enabled = IsWindowEnabled(hwnd).as_bool();
        let font = send(hwnd, WM_GETFONT, 0, 0);
        if font != 0 {
            let _ = SelectObject(dc, HGDIOBJ(font as *mut _));
        }
        let _ = SetBkMode(dc, TRANSPARENT);
        let fill = |rect: RECT, c| {
            let _ = SetDCBrushColor(dc, COLORREF(bgr(c)));
            FillRect(dc, &rect, HBRUSH(GetStockObject(DC_BRUSH).0));
        };
        let label = |mut rect: RECT, text: &str, c| {
            if text.is_empty() {
                return;
            }
            let _ = SetTextColor(dc, COLORREF(bgr(c)));
            let mut buf: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(dc, &mut buf, &mut rect, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        };
        if class == "Button" {
            let kind = GetWindowLongW(hwnd, GWL_STYLE) & BS_TYPEMASK;
            let choice = matches!(kind, BS_AUTORADIOBUTTON | BS_AUTOCHECKBOX);
            let pressed = send(hwnd, BM_GETSTATE, 0, 0) & 4 != 0;
            let primary = kind == BS_DEFPUSHBUTTON && enabled;
            let mut text = r;
            let mut ink = if enabled { color::TEXT } else { color::FADED };
            if choice {
                fill(r, color::PAGE);
                let checked = send(hwnd, BM_GETCHECK, 0, 0) == 1;
                let side = unit(12.0).min(r.bottom);
                let top = (r.bottom - side) / 2;
                let shape = |inset: i32, c| {
                    let _ = SetDCBrushColor(dc, COLORREF(bgr(c)));
                    let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
                    let _ = SelectObject(dc, GetStockObject(NULL_PEN));
                    let bounds =
                        RECT { left: inset, top: top + inset, right: side - inset, bottom: top + side - inset };
                    if kind == BS_AUTORADIOBUTTON {
                        let _ = Ellipse(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
                    } else {
                        fill(bounds, c);
                    }
                };
                shape(0, if focus || checked { color::ACCENT } else { color::FADED });
                shape(unit(1.0), color::BAR);
                if checked {
                    shape(unit(3.0), if enabled { color::ACCENT } else { color::FADED });
                }
                text.left = side + unit(5.0);
                if focus {
                    ink = color::ACCENT;
                }
            } else {
                fill(r, if focus || primary { color::ACCENT } else { color::LINE });
                if primary && !pressed {
                    ink = color::PAGE;
                }
                fill(
                    RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 },
                    if pressed {
                        color::PRESSED
                    } else if primary {
                        color::ACCENT
                    } else if focus {
                        color::HOVER
                    } else {
                        color::TAB
                    },
                );
            }
            let mut buf: Vec<u16> = text_of(hwnd).encode_utf16().collect();
            if !buf.is_empty() {
                let _ = SetTextColor(dc, COLORREF(bgr(ink)));
                let flags = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | if choice { DT_LEFT } else { DT_CENTER };
                DrawTextW(dc, &mut buf, &mut text, flags);
            }
            return;
        }
        fill(r, if tab { color::PAGE } else { color::TAB });
        if combo {
            fill(r, if focus { color::ACCENT } else { color::LINE });
            fill(RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, color::BAR);
            if GetWindowLongW(hwnd, GWL_STYLE) & 3 == CBS_DROPDOWNLIST {
                label(
                    RECT { left: unit(5.0), right: r.right - unit(18.0), ..r },
                    &text_of(hwnd),
                    if enabled { color::TEXT } else { color::FADED },
                );
            }
            label(RECT { left: r.right - unit(15.0), ..r }, "⌄", color::ACCENT);
            return;
        }
        let count = send(hwnd, if tab { TCM_GETITEMCOUNT } else { HDM_GETITEMCOUNT }, 0, 0).max(0) as usize;
        let selected = if tab { send(hwnd, TCM_GETCURSEL, 0, 0) } else { -1 };
        for i in 0..count {
            let mut buf = [0u16; 256];
            let mut cell = RECT::default();
            let ptr = &mut cell as *mut _ as isize;
            if tab {
                let mut item = TCITEMW {
                    mask: TCIF_TEXT,
                    pszText: PWSTR(buf.as_mut_ptr()),
                    cchTextMax: 256,
                    ..Default::default()
                };
                send(hwnd, TCM_GETITEMW, i, &mut item as *mut _ as isize);
                send(hwnd, TCM_GETITEMRECT, i, ptr);
            } else {
                let mut item =
                    HDITEMW { mask: HDI_TEXT, pszText: PWSTR(buf.as_mut_ptr()), cchTextMax: 256, ..Default::default() };
                send(hwnd, HDM_GETITEMW, i, &mut item as *mut _ as isize);
                send(hwnd, HDM_GETITEMRECT, i, ptr);
            }
            let active = selected == i as isize;
            cell.top = 0;
            cell.bottom = r.bottom;
            if active {
                fill(cell, if focus { color::PRESSED } else { color::HOVER });
                fill(RECT { top: r.bottom - unit(2.0), ..cell }, color::ACCENT);
            }
            cell.left += unit(5.0);
            let len = buf.iter().position(|v| *v == 0).unwrap_or(buf.len());
            label(cell, &String::from_utf16_lossy(&buf[..len]), if active { color::ACCENT } else { color::TEXT });
        }
    }
}
