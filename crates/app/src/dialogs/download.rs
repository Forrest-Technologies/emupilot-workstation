//! The Windows driver disc, downloaded once and kept.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use emupilot_core::host::CREATE_NO_WINDOW;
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

/// Windows comes with curl, which knows about proxies, certificates and redirects.
fn download(target: &Path, progress: &Progress) -> Result<()> {
    let partial = target.with_extension("partial");
    std::fs::create_dir_all(target.parent().unwrap_or(Path::new(".")))?;
    let _ = std::fs::remove_file(&partial);
    let mut child = Command::new("curl.exe")
        .args(["--fail", "--location", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "30", "--output"])
        .arg(&partial)
        .arg(VIRTIO_ISO_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("starting curl")?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if progress.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&partial);
            bail!("The download was cancelled.");
        }
        let size = std::fs::metadata(&partial).map_or(0, |m| m.len());
        progress.label(&format!("Downloading Windows guest drivers: {} MB", size >> 20));
        std::thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let mut reason = String::new();
        if let Some(mut errors) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut errors, &mut reason);
        }
        let _ = std::fs::remove_file(&partial);
        bail!("{}", if reason.trim().is_empty() { "The connection failed." } else { reason.trim() });
    }
    // A captive portal answers every address with a page of its own.
    if iso::volume_label(&partial).is_none_or(|l| !l.to_lowercase().starts_with("virtio-win")) {
        let _ = std::fs::remove_file(&partial);
        bail!("The downloaded file is not the driver disc. Check your internet connection.");
    }
    std::fs::rename(&partial, target)?;
    Ok(())
}
