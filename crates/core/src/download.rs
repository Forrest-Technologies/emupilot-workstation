//! Downloads with curl, which comes with Windows and knows about proxies, certificates and redirects.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// A program that comes with Windows. One of the same name in another folder must not run instead.
pub(crate) fn system_program(name: &str) -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => Path::new(&root).join("System32").join(name).with_extension("exe"),
        _ => name.into(),
    }
}

pub(crate) fn hidden(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, crate::host::CREATE_NO_WINDOW);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    command
}

/// Downloads `url` to the file `target`, which only exists afterwards if everything arrived. `goes_on` learns how many
/// bytes there are so far, and ends the download by returning `false`.
pub fn download(url: &str, target: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<()> {
    let partial = target.with_added_extension("partial");
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let _ = std::fs::remove_file(&partial);
    let result = fetch(url, &partial, goes_on).and_then(|()| Ok(std::fs::rename(&partial, target)?));
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

fn fetch(url: &str, file: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<()> {
    let (Some(folder), Some(name)) = (file.parent(), file.file_name()) else { bail!("A file needs a name.") };
    let mut child = hidden(&system_program("curl"))
        // It may not understand every letter in the path to the user's folder.
        .current_dir(folder)
        // Without this first, a configuration file of the user applies.
        .arg("--disable")
        .args(["--fail", "--location", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https"])
        // Gives up on a connection over which nothing arrives any more.
        .args(["--connect-timeout", "30", "--speed-limit", "1", "--speed-time", "60"])
        .args(["--user-agent", "EmuPilot-Workstation", "--output"])
        .arg(name)
        .args(["--", url])
        .spawn()
        .context("starting curl")?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if !goes_on(std::fs::metadata(file).map_or(0, |m| m.len())) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("The download was cancelled.");
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let mut reason = String::new();
        if let Some(mut errors) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut errors, &mut reason);
        }
        bail!("{}", if reason.trim().is_empty() { "The connection failed." } else { reason.trim() });
    }
    Ok(())
}
