//! The Windows driver disc, downloaded once and kept.

use std::path::Path;

use anyhow::{Result, bail};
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
