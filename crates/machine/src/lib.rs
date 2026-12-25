//! Shared VM configuration, storage, agent policy and QEMU protocols.

pub mod agents;
pub mod base64;
pub mod catalog;
#[cfg(windows)]
mod dbus;
pub mod display;
pub mod guest;
pub mod host;
pub mod image;
pub mod iso;
pub mod keys;
pub mod lan;
pub mod model;
pub mod net;
pub mod packed;
pub mod plan;
pub mod prefs;
pub mod qmp;
pub mod settings;
pub mod snapshot;
