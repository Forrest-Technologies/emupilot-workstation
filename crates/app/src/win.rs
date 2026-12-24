//! Small conveniences over the raw Win32 API.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{GetThreadDesktop, HDESK, SetThreadDesktop};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }.unwrap_or_default().into()
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn low(value: isize) -> i32 {
    (value & 0xFFFF) as u16 as i16 as i32
}

pub fn high(value: isize) -> i32 {
    ((value >> 16) & 0xFFFF) as u16 as i16 as i32
}

pub fn point_of(l: LPARAM) -> POINT {
    POINT { x: low(l.0), y: high(l.0) }
}

pub fn send(hwnd: HWND, message: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(w)), Some(LPARAM(l))) }.0
}

pub fn text_of(hwnd: HWND) -> String {
    let mut buffer = vec![0u16; unsafe { GetWindowTextLengthW(hwnd) } as usize + 1];
    let n = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..n as usize])
}

pub fn set_text(hwnd: HWND, text: &str) {
    if text_of(hwnd) != text {
        let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(text)) };
    }
}

pub fn client_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    r
}

pub fn window_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

pub fn invalidate(hwnd: HWND) {
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

pub fn show(hwnd: HWND, visible: bool) {
    let _ = unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
}

/// The guest has an input method of its own, and wants the keys rather than what this one makes of them.
pub fn without_ime(hwnd: HWND) {
    unsafe { ImmAssociateContext(hwnd, HIMC::default()) };
}

pub fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

pub fn place(hwnd: HWND, r: RECT) {
    let _ = unsafe { MoveWindow(hwnd, r.left, r.top, (r.right - r.left).max(0), (r.bottom - r.top).max(0), true) };
}

pub fn dpi_of(hwnd: HWND) -> u32 {
    unsafe { GetDpiForWindow(hwnd) }.max(96)
}

pub fn dpi_scale(hwnd: HWND) -> f32 {
    dpi_of(hwnd) as f32 / 96.0
}

pub fn monitor_info(hwnd: HWND) -> MONITORINFO {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
    }
    info
}

#[cfg(test)]
thread_local! {
    /// Tests must not depend on, or move, the pointer of whoever uses this computer.
    pub static POINTER_OVER: std::cell::Cell<HWND> = const { std::cell::Cell::new(HWND(std::ptr::null_mut())) };
}

#[cfg(test)]
pub fn window_under_pointer() -> HWND {
    POINTER_OVER.get()
}

#[cfg(not(test))]
pub fn window_under_pointer() -> HWND {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
        WindowFromPoint(p)
    }
}

/// Limits the pointer to a part of the screen, or lifts the limit.
pub fn confine_pointer(area: Option<RECT>) {
    if cfg!(test) {
        return;
    }
    let mut current = RECT::default();
    unsafe {
        let known = GetClipCursor(&mut current).is_ok();
        if area.is_none() || !known || area != Some(current) {
            let _ = ClipCursor(area.as_ref().map(|r| r as *const RECT));
        }
    }
}

/// Tells the taskbar to stay behind a window that covers its monitor.
pub fn mark_full_screen(hwnd: HWND, full: bool) {
    let taskbar = || -> Result<()> {
        unsafe {
            let list: ITaskbarList2 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
            list.HrInit()?;
            list.MarkFullscreenWindow(hwnd, full)
        }
    };
    // Windows usually finds out by itself.
    let _ = taskbar();
}

/// The font Windows uses in message boxes, scaled for a monitor.
pub fn message_font(dpi: u32) -> HFONT {
    let mut metrics = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
    unsafe {
        let _ = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(&mut metrics as *mut _ as *mut c_void),
            0,
            dpi,
        );
        CreateFontIndirectW(&metrics.lfMessageFont)
    }
}

// ---- Work posted from other threads ------------------------------------------------------------------

pub const WM_RUN_QUEUE: u32 = WM_APP + 1;

type Job = Box<dyn FnOnce() + Send>;
static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static MAIN: AtomicIsize = AtomicIsize::new(0);

pub fn set_main_window(hwnd: HWND) {
    MAIN.store(hwnd.0 as isize, Ordering::SeqCst);
}

/// Runs `job` on the user interface thread, soon.
pub fn on_ui(job: impl FnOnce() + Send + 'static) {
    QUEUE.lock().unwrap().push_back(Box::new(job));
    let hwnd = HWND(MAIN.load(Ordering::SeqCst) as *mut c_void);
    let _ = unsafe { PostMessageW(Some(hwnd), WM_RUN_QUEUE, WPARAM(0), LPARAM(0)) };
}

pub fn run_queue() {
    loop {
        // The lock must not be held while the job runs, because jobs open dialogs.
        let Some(job) = QUEUE.lock().unwrap().pop_front() else { break };
        job();
    }
}

/// Runs `job` on a thread that may show windows, without keeping the main window from working.
pub fn on_window_thread(job: impl FnOnce() + Send + 'static) {
    let main = HWND(MAIN.load(Ordering::SeqCst) as *mut c_void);
    let desktop = unsafe { GetThreadDesktop(GetWindowThreadProcessId(main, None)) }.map_or(0, |d| d.0 as isize);
    std::thread::spawn(move || {
        unsafe {
            // New threads begin on the desktop the process was started on, which is another one in tests.
            let _ = SetThreadDesktop(HDESK(desktop as *mut c_void));
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        job();
        unsafe { CoUninitialize() };
    });
}

pub fn local_time() -> time::OffsetDateTime {
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    time::OffsetDateTime::now_utc().to_offset(offset)
}

// ---- Message boxes and file pickers ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Info,
    Warning,
    Error,
}

/// Shows buttons as given and returns the index of the one chosen, or `None` when dismissed.
pub fn ask(owner: HWND, title: &str, detail: &str, tone: Tone, buttons: &[&str], default: usize) -> Option<usize> {
    ask_with(owner, title, detail, tone, buttons, default, None)
}

/// Asks above all other windows, but leaves the keyboard to the program the user is working with.
pub fn ask_on_top(title: &str, detail: &str, tone: Tone, buttons: &[&str], default: usize) -> Option<usize> {
    unsafe extern "system" fn created(hwnd: HWND, message: u32, _: WPARAM, _: LPARAM, _: isize) -> HRESULT {
        if message == TDN_CREATED.0 as u32 {
            let flash = FLASHWINFO {
                cbSize: size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
                ..Default::default()
            };
            unsafe {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                let _ = FlashWindowEx(&flash);
            }
        }
        S_OK
    }
    ask_with(HWND::default(), title, detail, tone, buttons, default, Some(created))
}

fn ask_with(
    owner: HWND,
    title: &str,
    detail: &str,
    tone: Tone,
    buttons: &[&str],
    default: usize,
    callback: PFTASKDIALOGCALLBACK,
) -> Option<usize> {
    use crate::form::{Event, Form, run};
    use crate::icons::Icon;
    // Keep long diagnostics selectable and scrollable. Button IDs never overlap
    // IDOK or IDCANCEL, so dismissal cannot accidentally grant a permission.
    let widths: Vec<i16> = buttons.iter().map(|b| ((b.chars().count() as i16) * 4 + 18).clamp(54, 155)).collect();
    let width = (widths.iter().sum::<i16>() + 6 * buttons.len() as i16 + 18).max(300);
    let rows = detail.lines().map(|s| s.chars().count().div_ceil(60).max(1)).sum::<usize>();
    let body = if detail.is_empty() { 0 } else { (rows.clamp(3, 12) as i16) * 11 + 8 };
    let mut form = Form::new(crate::APP_NAME, width, body + 74);
    form.passive = callback.is_some();
    let icon = match tone {
        Tone::Info => Icon::Info,
        Tone::Warning => Icon::Warning,
        Tone::Error => Icon::Error,
    };
    form.icon(8, icon, 12, 12, 18).text(9, title, 38, 11, width - 50, 29);
    if body > 0 {
        form.read_only_memo(10, 12, 38, width - 24, body);
    }
    let mut x = width - 12;
    for (i, label) in buttons.iter().enumerate().rev() {
        x -= widths[i];
        form.button(100 + i as u16, label, x, body + 49, widths[i]);
        x -= 6;
    }
    let answer = run(owner, &form, &mut |d, event| match event {
        Event::Init => {
            d.bold(9);
            if body > 0 {
                d.set_text(10, detail);
            }
            let id = 100 + default as u16;
            send(d.hwnd, DM_SETDEFID, id as usize, 0);
            if let Some(created) = callback {
                unsafe {
                    let _ = created(d.hwnd, TDN_CREATED.0 as u32, WPARAM(0), LPARAM(0), 0);
                }
            } else {
                d.focus(id);
            }
            true
        }
        Event::Click(id) if id >= 100 => {
            d.end(id as isize);
            true
        }
        _ => false,
    });
    (answer as usize).checked_sub(100).filter(|i| *i < buttons.len())
}

pub fn show_error(owner: HWND, title: &str, detail: &str) {
    ask(owner, title, detail, Tone::Error, &["OK"], 0);
}

pub fn confirm(owner: HWND, title: &str, detail: &str, action: &str) -> bool {
    ask(owner, title, detail, Tone::Warning, &[action, "Cancel"], 1) == Some(0)
}

pub enum Pick<'a> {
    Open(&'a [(&'a str, &'a str)]),
    Save { name: &'a str, filter: (&'a str, &'a str), extension: &'a str },
    Folder,
}

/// `filters` pair a description with patterns such as `*.iso;*.img`.
pub fn pick_one(owner: HWND, title: &str, kind: Pick, start: Option<&Path>) -> Option<PathBuf> {
    pick_inner(owner, title, kind, start).ok()
}

fn pick_inner(owner: HWND, title: &str, kind: Pick, start: Option<&Path>) -> Result<PathBuf> {
    let saving = matches!(kind, Pick::Save { .. });
    let class = if saving { &FileSaveDialog } else { &FileOpenDialog };
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(&HSTRING::from(title))?;
        let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
        let filters: Vec<(HSTRING, HSTRING)> = match &kind {
            Pick::Open(f) => f.iter().map(|(a, b)| ((*a).into(), (*b).into())).collect(),
            Pick::Save { filter, .. } => vec![(filter.0.into(), filter.1.into())],
            Pick::Folder => Vec::new(),
        };
        let specs: Vec<COMDLG_FILTERSPEC> = filters
            .iter()
            .map(|(a, b)| COMDLG_FILTERSPEC { pszName: PCWSTR(a.as_ptr()), pszSpec: PCWSTR(b.as_ptr()) })
            .collect();
        if !specs.is_empty() {
            dialog.SetFileTypes(&specs)?;
        }
        match kind {
            Pick::Folder => options |= FOS_PICKFOLDERS,
            Pick::Save { name, extension, .. } => {
                dialog.SetFileName(&HSTRING::from(name))?;
                dialog.SetDefaultExtension(&HSTRING::from(extension))?;
            }
            Pick::Open(_) => {}
        }
        dialog.SetOptions(options)?;
        if let Some(folder) = start.filter(|p| p.is_dir()) {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder), None)?;
            dialog.SetFolder(&item)?;
        }
        dialog.Show(Some(owner))?;
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(name.to_string().unwrap_or_default());
        CoTaskMemFree(Some(name.0 as *const c_void));
        Ok(path)
    }
}

/// Any number of files that exist.
pub fn pick_files(owner: HWND, title: &str) -> Vec<PathBuf> {
    let pick = || unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(&HSTRING::from(title))?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_ALLOWMULTISELECT)?;
        dialog.Show(Some(owner))?;
        let chosen = dialog.GetResults()?;
        (0..chosen.GetCount()?)
            .map(|i| {
                let name = chosen.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = PathBuf::from(name.to_string().unwrap_or_default());
                CoTaskMemFree(Some(name.0 as *const c_void));
                Ok(path)
            })
            .collect::<Result<Vec<_>>>()
    };
    pick().unwrap_or_default()
}

/// Opens a file, folder or address with whatever handles it.
pub fn shell_open(owner: HWND, target: &str) {
    unsafe { ShellExecuteW(Some(owner), w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL) };
}

pub fn reveal_in_explorer(path: &Path) {
    let mut argument = std::ffi::OsString::from("/select,");
    argument.push(path);
    let _ = std::process::Command::new("explorer.exe").arg(argument).spawn();
}
