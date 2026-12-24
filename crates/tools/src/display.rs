//! Screen resolution and scaling, and what Seamless changes about the desktop.
//!
//! Everything Seamless changes is written down first, so the next start can undo it after a crash.

use std::cell::Cell;
use std::sync::Mutex;
use std::time::Duration;

use emupilot_tools_proto::Rect;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const KEY: PCWSTR = w!(r"Software\EmuPilot Tools");
const SAVED_TASKBAR: PCWSTR = w!("TaskbarState");
const SAVED_SCALE: PCWSTR = w!("Scale");
const FOLLOWED_SCALE: PCWSTR = w!("FollowedScale");

// ---- Resolution ----------------------------------------------------------------------------------------

/// The newest size the host asked for, until a thread has dealt with it.
static WANTED: Mutex<Option<(u32, u32)>> = Mutex::new(None);

pub fn request_resolution(width: u32, height: u32) {
    if !(320..=16384).contains(&width) || !(200..=16384).contains(&height) {
        return;
    }
    if WANTED.lock().unwrap().replace((width, height)).is_none() {
        std::thread::spawn(apply_resolution);
    }
}

fn apply_resolution() {
    // The display driver hears about the new size from the device, which can be later than we do.
    let mut attempts = 0;
    loop {
        let Some((width, height)) = *WANTED.lock().unwrap() else { return };
        let done = current_size() == Some((width, height));
        if done || attempts >= 10 {
            let mut wanted = WANTED.lock().unwrap();
            if *wanted == Some((width, height)) {
                *wanted = None;
                return;
            }
            attempts = 0;
            continue;
        }
        attempts += 1;
        set_size(width, height);
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn current_mode() -> Option<DEVMODEW> {
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool().then_some(mode)
}

fn current_size() -> Option<(u32, u32)> {
    current_mode().map(|m| (m.dmPelsWidth, m.dmPelsHeight))
}

fn set_size(width: u32, height: u32) {
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    for n in 0.. {
        if !unsafe { EnumDisplaySettingsW(None, ENUM_DISPLAY_SETTINGS_MODE(n), &mut mode) }.as_bool() {
            break;
        }
        if (mode.dmPelsWidth, mode.dmPelsHeight, mode.dmBitsPerPel) == (width, height, 32) {
            mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL;
            unsafe { ChangeDisplaySettingsW(Some(&mode), CDS_UPDATEREGISTRY) };
            return;
        }
    }
    // Sizes outside the list, which the driver of the virtual GPU accepts once the device has announced them.
    let Some((paths, mut modes)) = active_paths() else { return };
    let Some(source) = paths.first().map(|p| unsafe { p.sourceInfo.Anonymous.modeInfoIdx }) else { return };
    let Some(mode) = modes.get_mut(source as usize) else { return };
    if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return;
    }
    mode.Anonymous.sourceMode.width = width;
    mode.Anonymous.sourceMode.height = height;
    let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE;
    unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
}

fn active_paths() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    unsafe {
        let (mut path_count, mut mode_count) = (0, 0);
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count).ok().ok()?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let (p, m) = (paths.as_mut_ptr(), modes.as_mut_ptr());
        QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, p, &mut mode_count, m, None).ok().ok()?;
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        Some((paths, modes))
    }
}

pub fn screen() -> Rect {
    let (w, h) = current_size().unwrap_or_default();
    Rect { x: 0, y: 0, w: w as i32, h: h as i32 }
}

pub fn work_area() -> Rect {
    let mut r = RECT::default();
    let pointer = &mut r as *mut _ as *mut _;
    let _ = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(pointer), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
}

// ---- Scaling -------------------------------------------------------------------------------------------

/// The steps the Settings app offers. Windows counts them relative to the one it recommends.
const SCALES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// Not in the SDK, but unchanged since Windows 8.1, and what the Settings app itself uses.
#[repr(C)]
struct GetScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    least: i32,
    current: i32,
    most: i32,
}

#[repr(C)]
struct SetScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    step: i32,
}

fn scale_header(kind: i32, size: usize) -> Option<DISPLAYCONFIG_DEVICE_INFO_HEADER> {
    let source = active_paths()?.0.first()?.sourceInfo;
    let kind = DISPLAYCONFIG_DEVICE_INFO_TYPE(kind);
    Some(DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size as u32,
        adapterId: source.adapterId,
        id: source.id,
    })
}

/// Positions in `SCALES`.
#[derive(Debug, Clone, Copy)]
struct Steps {
    recommended: i32,
    current: i32,
    /// The largest one the resolution has room for.
    most: i32,
}

fn scale_steps() -> Option<Steps> {
    let header = scale_header(-3, size_of::<GetScale>())?;
    let mut info = GetScale { header, least: 0, current: 0, most: 0 };
    if unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } != 0 {
        return None;
    }
    // The smallest scale is always 100 percent.
    let recommended = -info.least;
    let current = recommended + info.current.clamp(info.least, info.most.max(info.least));
    Some(Steps { recommended, current, most: recommended + info.most })
}

fn scale() -> Option<u32> {
    SCALES.get(scale_steps()?.current as usize).copied()
}

/// The largest step that is neither above `percent` nor above what the display offers.
fn step_for(percent: u32, most: i32) -> i32 {
    let step = SCALES.iter().rposition(|s| *s <= percent).unwrap_or(0) as i32;
    step.min(most.max(0))
}

fn set_scale(percent: u32) {
    let Some(steps) = scale_steps() else { return };
    let wanted = step_for(percent, steps.most);
    if wanted == steps.current {
        return;
    }
    let Some(header) = scale_header(-4, size_of::<SetScale>()) else { return };
    let info = SetScale { header, step: wanted - steps.recommended };
    unsafe { DisplayConfigSetDeviceInfo(&info.header) };
}

pub fn set_host_scale(percent: u32) {
    HOST_SCALE.set(percent.min(500));
    if percent == 0 {
        take_saved(FOLLOWED_SCALE);
    }
    follow_host_scale();
}

/// Uses the host's scaling as far as the display allows. Somebody who then picks another one in the guest
/// keeps it until the host's scaling or the possible steps change.
pub fn follow_host_scale() {
    let percent = HOST_SCALE.get();
    if percent == 0 || WORK_AREA.get().is_some() {
        return;
    }
    let Some(steps) = scale_steps() else { return };
    let wanted = step_for(percent, steps.most);
    let mark = percent << 16 | (wanted as u32) << 8 | steps.recommended as u32;
    if saved(FOLLOWED_SCALE) != Some(mark) {
        // First, because the change comes back as a message about the display.
        save(FOLLOWED_SCALE, mark);
        set_scale(percent);
    }
}

// ---- Seamless ---------------------------------------------------------------------------------------------

thread_local! {
    /// Where windows may be maximized while Seamless is on.
    static WORK_AREA: Cell<Option<Rect>> = const { Cell::new(None) };
    /// What the host asked for in percent, or 0.
    static HOST_SCALE: Cell<u32> = const { Cell::new(0) };
}

fn saved(name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4;
    let pointer = &mut value as *mut u32 as *mut _;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, KEY, name, RRF_RT_REG_DWORD, None, Some(pointer), Some(&mut size)) }
        .is_ok()
        .then_some(value)
}

/// Keeps the first value, which is the user's own.
fn save_once(name: PCWSTR, value: u32) {
    if saved(name).is_none() {
        save(name, value);
    }
}

fn save(name: PCWSTR, value: u32) {
    let pointer = &value as *const u32 as *const _;
    let _ = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, KEY, name, REG_DWORD.0, Some(pointer), 4) };
}

fn take_saved(name: PCWSTR) -> Option<u32> {
    let value = saved(name);
    let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, name) };
    value
}

fn taskbars() -> Vec<HWND> {
    let mut found = Vec::new();
    for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut after = None;
        while let Ok(hwnd) = unsafe { FindWindowExW(None, after, class, None) } {
            found.push(hwnd);
            after = Some(hwnd);
        }
    }
    found
}

fn taskbar_message(message: u32, state: u32) -> u32 {
    let hwnd = taskbars().first().copied().unwrap_or_default();
    let mut data = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        lParam: LPARAM(state as isize),
        ..Default::default()
    };
    unsafe { SHAppBarMessage(message, &mut data) as u32 }
}

pub fn enter_unity(work_area: Rect, percent: u32) {
    WORK_AREA.set(Some(work_area));
    save_once(SAVED_TASKBAR, taskbar_message(ABM_GETSTATE, 0));
    if let Some(scale) = scale() {
        save_once(SAVED_SCALE, scale);
    }
    set_scale(percent);
    // A taskbar that hides by itself does not take any space away from windows.
    taskbar_message(ABM_SETSTATE, ABS_AUTOHIDE);
    hold_unity();
}

/// Explorer brings its taskbar and its idea of the work area back whenever the display changes.
pub fn hold_unity() {
    let Some(wanted) = WORK_AREA.get() else { return };
    for hwnd in taskbars() {
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }
    let screen = screen();
    let fits = wanted.w > 0 && wanted.h > 0 && wanted.x + wanted.w <= screen.w && wanted.y + wanted.h <= screen.h;
    if fits && work_area() != wanted {
        let mut r = RECT { left: wanted.x, top: wanted.y, right: wanted.x + wanted.w, bottom: wanted.y + wanted.h };
        let _ = unsafe { SystemParametersInfoW(SPI_SETWORKAREA, 1, Some(&mut r as *mut _ as *mut _), SPIF_SENDCHANGE) };
    }
}

pub fn leave_unity() {
    WORK_AREA.set(None);
    recover();
    follow_host_scale();
}

/// Undoes what Seamless changed, now or before a crash.
pub fn recover() {
    if let Some(scale) = take_saved(SAVED_SCALE) {
        set_scale(scale);
    }
    if let Some(state) = take_saved(SAVED_TASKBAR) {
        for hwnd in taskbars() {
            let _ = unsafe { ShowWindow(hwnd, SW_SHOWNA) };
        }
        // Going through the other state makes Explorer work out the work area again.
        taskbar_message(ABM_SETSTATE, ABS_AUTOHIDE);
        taskbar_message(ABM_SETSTATE, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads only. The tests run on somebody's desktop.
    #[test]
    fn reads_the_display() {
        let (screen, work) = (screen(), work_area());
        assert!(screen.w > 0 && work.w > 0 && work.w <= screen.w, "{screen:?} {work:?}");
        assert!(scale().is_none_or(|s| SCALES.contains(&s)));
    }

    #[test]
    fn scaling_stays_within_what_the_display_offers() {
        assert_eq!(step_for(150, 11), 2);
        assert_eq!(step_for(160, 11), 2);
        assert_eq!(step_for(250, 1), 1);
        assert_eq!(step_for(100, 0), 0);
        assert_eq!(step_for(90, 4), 0);
        assert_eq!(step_for(200, -1), 0);
    }
}
