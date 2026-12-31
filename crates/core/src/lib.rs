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

#[cfg(windows)]
pub use emupilot_machine::host::local_app_data;
