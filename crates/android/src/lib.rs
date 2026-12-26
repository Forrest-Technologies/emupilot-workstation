//! EmuPilot on Android: a library of machines, their settings, and the console of the one that runs.
//!
//! Everything that decides or draws is in modules that know nothing of Android, so that it is tested, and looked
//! at, on a desktop. What needs the device is in `device` and `host`.

pub mod app;
pub mod canvas;
pub mod console;
pub mod keys;
pub mod model;

#[cfg(target_os = "android")]
mod device;
#[cfg(target_os = "android")]
mod host;

/// Where Android starts the app.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    device::run(app);
}
