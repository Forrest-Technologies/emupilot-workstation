//! Programs: which one a window belongs to, what its icon looks like, and what the Start menu offers.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use emupilot_tools_proto::GuestApp;
use emupilot_winkit::image::{self, Image};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::tracker::class_of;

const APP_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
/// Where the shell lists packaged programs, which have no file to start.
const PACKAGED: &str = r"shell:AppsFolder\";
const MAX_APPS: usize = 400;
const ICON_SIZE: i32 = 48;

fn take_text(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        copy
    }
}

// ---- Windows -------------------------------------------------------------------------------------------

/// The program behind a window: its file, or `shell:AppsFolder\...` for packaged programs, whose windows all
/// belong to the same system process.
pub fn identity(hwnd: HWND) -> String {
    if class_of(hwnd) == "ApplicationFrameWindow"
        && let Some(id) = app_id(hwnd)
    {
        return format!("{PACKAGED}{id}");
    }
    program_file(hwnd).unwrap_or_default()
}

fn app_id(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let value = store.GetValue(&APP_ID).ok()?;
        Some(take_text(PropVariantToStringAlloc(&value).ok()?)).filter(|t| !t.is_empty())
    }
}

fn program_file(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut id));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let mut path = [0u16; 1024];
        let mut size = path.len() as u32;
        let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut size);
        let _ = CloseHandle(process);
        result.ok()?;
        Some(String::from_utf16_lossy(&path[..size as usize]))
    }
}

/// The icon the window itself supplies. A program that hangs must not make us wait.
fn own_icon(hwnd: HWND) -> Option<HICON> {
    let ask = |kind: u32| unsafe {
        let mut answer = 0usize;
        let sent = SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(kind as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            100,
            Some(&mut answer),
        );
        (sent.0 != 0).then_some(answer).filter(|a| *a != 0)
    };
    let class = |index| Some(unsafe { GetClassLongPtrW(hwnd, index) }).filter(|h| *h != 0);
    let found =
        ask(ICON_BIG).or_else(|| class(GCLP_HICON)).or_else(|| ask(ICON_SMALL2)).or_else(|| class(GCLP_HICONSM));
    found.map(|h| HICON(h as *mut _))
}

/// Changes when the icon does.
pub fn icon_mark(hwnd: HWND, app: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    app.hash(&mut hasher);
    if !app.starts_with(PACKAGED) {
        own_icon(hwnd).map(|h| h.0 as usize).hash(&mut hasher);
    }
    hasher.finish()
}

/// A PNG file.
pub fn window_icon(id: u64) -> Option<Vec<u8>> {
    let hwnd = HWND(id as usize as *mut _);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let app = identity(hwnd);
    let own = if app.starts_with(PACKAGED) { None } else { own_icon(hwnd) };
    let picture = own.and_then(|h| image::from_icon(h).ok()).or_else(|| shell_picture(&app))?;
    image::encode_png(&picture).ok()
}

fn shell_picture(name: &str) -> Option<Image> {
    if name.is_empty() {
        return None;
    }
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(name), None).ok()?;
        let bitmap = item.GetImage(SIZE { cx: ICON_SIZE, cy: ICON_SIZE }, SIIGBF_ICONONLY).ok()?;
        let picture = image::from_bitmap(bitmap, true).ok();
        let _ = DeleteObject(bitmap.into());
        picture
    }
}

// ---- Start menu ----------------------------------------------------------------------------------------

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok().map(|t| PathBuf::from(take_text(t)))
}

/// The name Explorer shows, which can be a translated one.
fn display_name(path: &Path) -> String {
    let mut info = SHFILEINFOW::default();
    let size = size_of_val(&info) as u32;
    let found = unsafe {
        SHGetFileInfoW(&HSTRING::from(path), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size, SHGFI_DISPLAYNAME)
    };
    let name = String::from_utf16_lossy(&info.szDisplayName);
    let name = name.trim_end_matches('\0').trim_end_matches(".lnk");
    if found == 0 || name.is_empty() {
        path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    } else {
        name.to_owned()
    }
}

/// Folders inside folders are listed under the outermost one, as the Start menu does.
fn add_shortcuts(dir: &Path, folder: &str, depth: u32, found: &mut Vec<GuestApp>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth < 4 {
                let name = if folder.is_empty() { display_name(&path) } else { folder.to_owned() };
                add_shortcuts(&path, &name, depth + 1, found);
            }
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            let name = display_name(&path);
            if !name.to_lowercase().contains("uninstall") {
                found.push(GuestApp { name, folder: folder.to_owned(), path: path.to_string_lossy().into_owned() });
            }
        }
    }
}

fn add_packaged(found: &mut Vec<GuestApp>) -> Result<()> {
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut next = [None];
            let mut count = 0;
            if items.Next(&mut next, Some(&mut count)).is_err() || count == 0 {
                return Ok(());
            }
            let Some(item) = next[0].take() else { return Ok(()) };
            let id = take_text(item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?);
            // Everything else in this folder also has a shortcut.
            if id.contains('!') {
                let name = take_text(item.GetDisplayName(SIGDN_NORMALDISPLAY)?);
                found.push(GuestApp { name, folder: String::new(), path: format!("{PACKAGED}{id}") });
            }
        }
    }
}

pub fn list() -> Vec<GuestApp> {
    let mut found = Vec::new();
    for folder in [FOLDERID_Programs, FOLDERID_CommonPrograms] {
        if let Some(path) = known_folder(&folder) {
            add_shortcuts(&path, "", 0, &mut found);
        }
    }
    let _ = add_packaged(&mut found);
    let mut seen = HashSet::new();
    found.retain(|a| !a.name.is_empty() && seen.insert((a.folder.to_lowercase(), a.name.to_lowercase())));
    found.sort_by_key(|a| a.name.to_lowercase());
    found.truncate(MAX_APPS);
    found
}

pub fn launch(path: &str) {
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::*;

    #[test]
    fn lists_programs_with_icons() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let apps = list();
        assert!(apps.iter().any(|a| a.path.ends_with(".lnk")), "no shortcuts");
        assert!(apps.iter().any(|a| a.path.starts_with(PACKAGED)), "no packaged programs");
        let packaged = apps.iter().find(|a| a.path.starts_with(PACKAGED)).unwrap();
        let picture = shell_picture(&packaged.path).unwrap();
        assert_eq!((picture.width, picture.height), (ICON_SIZE as u32, ICON_SIZE as u32));
    }
}
