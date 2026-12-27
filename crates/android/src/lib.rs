//! EmuPilot on Android: spaces with Linux systems next to Android, machines with systems of their own, and windows to
//! all of them.
//!
//! Everything that decides or draws is in modules that know nothing of Android, so that it is tested, and looked
//! at, on a desktop. What needs the device is in `device` and `host`.

pub mod app;
pub mod canvas;
pub mod console;
pub mod inspect;
pub mod keys;
pub mod model;
mod signs;
pub mod terminal;
pub mod watch;

#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod agents;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod desktop;
#[cfg(target_os = "android")]
mod device;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod host;
#[cfg(target_os = "android")]
mod java;
#[cfg(target_os = "android")]
mod rights;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod shell;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod windows;

/// Where Android starts the app.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    device::run(app);
}
