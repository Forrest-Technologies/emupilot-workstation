//! Everything EmuPilot Workstation does that is not drawing windows.

pub mod forward;
pub mod hardware;
pub mod host;
pub mod library;
pub mod ovf;
pub mod process;
pub mod remote;
pub mod setup;
pub mod shares;
pub mod vm;

// Keep the original import paths for the desktop, MCP and integration tests.
pub use emupilot_machine::{
    agents, base64, catalog, display, guest, image, iso, keys, lan, model, net, plan, prefs, qmp, snapshot,
};
