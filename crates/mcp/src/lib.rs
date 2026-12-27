//! The control interface for AI agents: a server for the Model Context Protocol that lets them create, use and
//! examine virtual machines, from the screen down to the firmware.
//!
//! It knows nothing about windows or how the user is asked. Whoever embeds it implements [`Host`], and may add tools of
//! its own with a [`Face`].

mod devicetree;
pub mod http;
pub mod image;
mod protocol;
pub mod relay;
mod tools;
pub mod transport;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use emupilot_core::agents::Right;
use emupilot_core::setup::Software;
use emupilot_core::vm::{Env, Vm};
use serde_json::Value;
use uuid::Uuid;

pub use protocol::{Face, Link, Server};
pub use tools::{Call, Effect, Reply, Stakes, Tool, seat, shortened, size, tool};

/// An agent, or rather the program it runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// What it calls itself, which proves nothing.
    pub name: String,
    /// Tells apart those that are connected at the same time.
    pub connection: u64,
    /// It came over HTTP, so all that is certain about it is that it has the token. The others are programs that could
    /// open the socket of the application.
    pub outside: bool,
    /// Tells apart the tools it uses, which can be several at the same time.
    pub step: u64,
}

/// The application the virtual machines belong to.
pub trait Host: Send + Sync {
    fn env(&self) -> Arc<Env>;

    fn vms(&self) -> Vec<Arc<Vm>>;

    /// Takes a virtual machine that `caller` has just made into the library.
    fn add(&self, caller: &Caller, file: &Path) -> Result<Arc<Vm>>;

    /// Deletes a virtual machine with its files.
    fn delete(&self, vm: &Arc<Vm>) -> Result<()>;

    /// Starts a virtual machine, or lets a suspended one continue. With `firmware` it stops in the settings of that.
    fn start(&self, vm: &Arc<Vm>, firmware: bool) -> Result<()> {
        vm.power_on(firmware)
    }

    /// Returns a virtual machine to a snapshot. It runs afterwards if the snapshot has its memory.
    fn revert(&self, vm: &Arc<Vm>, snapshot: Uuid) -> Result<()> {
        vm.go_to_snapshot(snapshot)
    }

    /// Brings what a link leads to into a file, as [`emupilot_core::download::resume`] does.
    fn download(&self, link: &str, target: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<()> {
        emupilot_core::download::resume(link, target, goes_on)
    }

    /// Where images are kept that were downloaded.
    fn images(&self) -> PathBuf {
        self.env().images()
    }

    /// The file or folder that a path means which only this application knows, such as one of a space on Android.
    fn place(&self, _path: &str) -> Option<Result<PathBuf>> {
        None
    }

    /// Whether agents get to see one of the tools for virtual machines. Not all of them make sense everywhere.
    fn offers(&self, _tool: &str) -> bool {
        true
    }

    /// EmuPilot Tools and the drivers for Windows guests. Can take a while, because they may have to be downloaded.
    fn software(&self) -> Result<Software>;

    /// Language and time zone for new guests, such as `en-CA` and `Eastern Standard Time`.
    fn region(&self) -> (String, String);

    /// Returns when the caller may do that, and fails when not. Can take a while, because the user may be asked.
    fn allow(&self, caller: &Caller, right: &Right) -> Result<()>;

    /// The caller is about to do something with a virtual machine, which it may. With `acts` it changes something,
    /// and this fails while the user wants to be alone with it.
    fn notice(&self, caller: &Caller, vm: &Arc<Vm>, what: &str, acts: bool) -> Result<()>;

    /// An agent wants to use a tool, whatever that is for. Returns when it may, and fails when not. Can take a while,
    /// because the user may be asked. `allow` and `notice` come afterwards, from tools for virtual machines.
    fn begins(&self, _call: &Call, _tool: &Tool, _input: &Value) -> Result<()> {
        Ok(())
    }

    /// A tool that began is done, or was not allowed. `failure` is what the agent was told if it did not work.
    fn ended(&self, _caller: &Caller, _failure: Option<&str>) {}
}
