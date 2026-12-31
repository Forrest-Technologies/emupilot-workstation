//! Everything EmuPilot Workstation does that is not drawing windows.

pub mod cloud;
pub mod compress;
pub mod download;
pub mod forward;
pub mod hardware;
#[cfg_attr(unix, path = "unix_host.rs")]
pub mod host;
pub mod library;
pub mod ovf;
#[cfg_attr(unix, path = "unix_process.rs")]
pub mod process;
pub mod remote;
mod resources;
pub mod setup;
pub mod shares;
pub mod transfer;
pub mod update;
pub mod vm;

// Keep the original import paths for the desktop, MCP and integration tests.
pub use emupilot_machine::{
    agents, base64, catalog, display, guest, image, iso, keys, lan, model, net, packed, plan, prefs, qmp, settings,
    snapshot,
};

/// Use the account's folder even when a relay inherited a reduced environment.
#[cfg(windows)]
pub fn local_app_data() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    // SAFETY: Windows returns a terminated path allocated by the COM allocator.
    // Copy it before freeing, including any unpaired UTF-16 code units.
    let known = unsafe {
        SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).ok().map(|text| {
            let path = std::ffi::OsString::from_wide(text.as_wide());
            CoTaskMemFree(Some(text.0.cast()));
            path
        })
    };
    known.or_else(|| std::env::var_os("LOCALAPPDATA")).filter(|p| !p.is_empty()).map(Into::into)
}
