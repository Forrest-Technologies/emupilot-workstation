//! The icon in the notification area while the app works without a window: for virtual machines that keep running
//! in the background, and for agents.

use std::cell::Cell;

use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::APP_NAME;
use crate::app::{App, Cmd};
use crate::menus::{self, Entry};
use crate::shell::power_icon;
use crate::win::*;

pub const WM_TRAY: u32 = WM_APP + 2;

#[derive(Default)]
pub struct Tray {
    shown: Cell<bool>,
}

impl Tray {
    pub fn show(&self, app: &App, visible: bool) {
        self.shown.set(visible);
        self.change(app, if visible { NIM_ADD } else { NIM_DELETE });
    }

    /// Brings the text up to date.
    pub fn refresh(&self, app: &App) {
        if self.shown.get() {
            self.change(app, NIM_MODIFY);
        }
    }

    /// The taskbar has started again and forgotten its icons.
    pub fn restore(&self, app: &App) {
        if self.shown.get() {
            self.change(app, NIM_ADD);
        }
    }

    fn change(&self, app: &App, message: NOTIFY_ICON_MESSAGE) {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: app.hwnd.get(),
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_TRAY,
            ..Default::default()
        };
        let running: Vec<String> =
            app.vms.borrow().iter().filter(|vm| vm.power().is_live()).map(|vm| vm.name()).collect();
        let text = match running.as_slice() {
            [] => APP_NAME.to_owned(),
            [one] => format!("{APP_NAME}: '{one}' is running"),
            _ => format!("{APP_NAME}: {} virtual machines are running", running.len()),
        };
        // The last place is for the zero at the end.
        let room = data.szTip.len() - 1;
        for (to, unit) in data.szTip[..room].iter_mut().zip(text.encode_utf16()) {
            *to = unit;
        }
        unsafe {
            let size = GetSystemMetrics(SM_CXSMICON);
            let name = PCWSTR(std::ptr::without_provenance(1));
            let icon = LoadImageW(Some(instance()), name, IMAGE_ICON, size, size, LR_SHARED);
            data.hIcon = HICON(icon.unwrap_or_default().0);
            let _ = Shell_NotifyIconW(message, &data);
            if message == NIM_ADD {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
            }
        }
    }

    pub fn on_message(&self, app: &App, w: WPARAM, l: LPARAM) {
        const KEY: u32 = NIN_SELECT | NINF_KEY;
        match low(l.0) as u32 {
            NIN_SELECT | KEY => app.reveal(),
            WM_CONTEXTMENU => {
                let hwnd = app.hwnd.get();
                let mut entries = vec![entry(&format!("&Open {APP_NAME}"), None, Cmd::Reveal), Entry::Separator];
                for vm in app.vms.borrow().iter().filter(|vm| vm.power().is_live()) {
                    let icon = power_icon(vm.power());
                    entries.push(entry(&menus::escape(&vm.name()), Some(icon), Cmd::ShowVm(vm.id)));
                }
                if entries.len() > 2 {
                    entries.push(Entry::Separator);
                }
                entries.push(entry("E&xit", None, Cmd::Quit));
                // Without this the menu would stay open when the user clicks somewhere else.
                let _ = unsafe { SetForegroundWindow(hwnd) };
                if let Some(cmd) = menus::track(hwnd, entries, point_of(LPARAM(w.0 as isize)), None) {
                    app.run(cmd, None);
                }
            }
            _ => {}
        }
    }
}

fn entry(text: &str, icon: Option<crate::icons::Icon>, cmd: Cmd) -> Entry {
    Entry::Item { text: text.into(), keys: "", icon, cmd, enabled: true, checked: false }
}
