//! What is downloaded once and kept: the Windows driver disc, and systems that need no installation.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use emupilot_core::cloud::Ready;
use emupilot_core::iso;
use emupilot_core::setup::VIRTIO_ISO_URL;
use windows::Win32::Foundation::HWND;

use super::{Progress, with_progress};
use crate::app::App;
use crate::win::*;

/// Asks for permission and downloads the drivers. Returns whether they are there afterwards.
pub fn drivers(app: &App, owner: HWND) -> bool {
    let target = app.software().virtio_iso;
    if target.is_file() {
        return true;
    }
    let detail = format!(
        "Windows guests need the VirtIO drivers for networking, display and EmuPilot Tools. They are published by the \
         Fedora project and signed by Red Hat.\n\nAbout 850 MB are downloaded once from:\n{VIRTIO_ISO_URL}"
    );
    if ask(owner, "Download the Windows guest drivers?", &detail, Tone::Info, &["Download", "Not Now"], 0) != Some(0) {
        return false;
    }
    match with_progress(owner, "Downloading Windows guest drivers", true, move |p| download(&target, p)) {
        Some(Ok(())) => true,
        Some(Err(e)) => {
            show_error(owner, "The drivers could not be downloaded", &format!("{e:#}"));
            false
        }
        None => false,
    }
}

/// Downloads a system unless the current one is there, and returns its image.
pub fn system(app: &App, owner: HWND, ready: &'static Ready) -> Option<PathBuf> {
    let title = format!("Downloading {}", ready.name);
    let (folder, label) = (app.env.images(), title.clone());
    let work = move |progress: &Progress| {
        ready.get(&folder, &emupilot_core::download::resume, &|bytes| {
            let megabytes = bytes / 1_000_000;
            progress.set((megabytes as f32 / ready.megabytes as f32 * 100.0).min(99.0));
            // Once more it is asked after cancelling, and must not say that it goes on.
            if !progress.is_cancelled() {
                progress.label(&format!("{label}: {megabytes} of about {} MB", ready.megabytes));
            }
            !progress.is_cancelled()
        })
    };
    match with_progress(owner, &title, true, work)? {
        Ok(image) => Some(image),
        Err(e) => {
            show_error(owner, "The system could not be downloaded", &format!("{e:#}"));
            None
        }
    }
}

fn download(target: &Path, progress: &Progress) -> Result<()> {
    let unchecked = target.with_extension("download");
    emupilot_core::download::download(VIRTIO_ISO_URL, &unchecked, &|size| {
        progress.label(&format!("Downloading Windows guest drivers: {} MB", size >> 20));
        !progress.is_cancelled()
    })?;
    // A captive portal answers every address with a page of its own.
    if iso::volume_label(&unchecked).is_none_or(|l| !l.to_lowercase().starts_with("virtio-win")) {
        let _ = std::fs::remove_file(&unchecked);
        bail!("The downloaded file is not the driver disc. Check your internet connection.");
    }
    std::fs::rename(&unchecked, target)?;
    Ok(())
}
