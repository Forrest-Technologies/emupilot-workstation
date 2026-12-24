//! The control interface for AI agents: a server for the Model Context Protocol that lets them create, use and
//! examine virtual machines, from the screen down to the firmware.
//!
//! It knows nothing about windows or how the user is asked. Whoever embeds it implements [`Host`].

mod devicetree;
mod image;
mod protocol;
pub mod relay;
mod tools;
pub mod transport;

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use emupilot_core::agents::Right;
use emupilot_core::setup::Software;
use emupilot_core::vm::{Env, Vm};

pub use protocol::{Link, Server};

/// An agent, or rather the program it runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// What it calls itself, which proves nothing.
    pub name: String,
    /// Tells apart those that are connected at the same time.
    pub connection: u64,
}

/// The application the virtual machines belong to.
pub trait Host: Send + Sync {
    fn env(&self) -> Arc<Env>;

    fn vms(&self) -> Vec<Arc<Vm>>;

    /// Takes a virtual machine that `caller` has just made into the library.
    fn add(&self, caller: &Caller, file: &Path) -> Result<Arc<Vm>>;

    /// Deletes a virtual machine with its files.
    fn delete(&self, vm: &Arc<Vm>) -> Result<()>;

    /// EmuPilot Tools and the drivers for Windows guests. Can take a while, because they may have to be downloaded.
    fn software(&self) -> Result<Software>;

    /// Language and time zone for new guests, such as `en-CA` and `Eastern Standard Time`.
    fn region(&self) -> (String, String);

    /// Returns when the caller may do that, and fails when not. Can take a while, because the user may be asked.
    fn allow(&self, caller: &Caller, right: &Right) -> Result<()>;

    /// The caller is about to do something with a virtual machine, which it may. With `acts` it changes something,
    /// and this fails while the user wants to be alone with it.
    fn notice(&self, caller: &Caller, vm: &Arc<Vm>, what: &str, acts: bool) -> Result<()>;
}
