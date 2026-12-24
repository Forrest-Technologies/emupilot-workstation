//! Disk images, through `qemu-img`.

use std::io::Read;

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::host::Qemu;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ImageInfo {
    pub virtual_size: u64,
    #[serde(default)]
    pub actual_size: u64,
    pub format: String,
    #[serde(default)]
    pub backing_filename: Option<String>,
}

pub struct Images<'a> {
    pub qemu: &'a Qemu,
    /// Relative image and backing-file names resolve against this folder, which keeps VMs movable.
    pub folder: &'a Path,
}

impl Images<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.qemu.img());
        #[cfg(target_os = "android")]
        crate::host::packaged(&mut command);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, crate::host::CREATE_NO_WINDOW);
        command.args(args).current_dir(self.folder).stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let output = self.command(args).output().context("running qemu-img")?;
        if !output.status.success() {
            bail!("{}", image_error(&String::from_utf8_lossy(&output.stderr)));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn create(&self, file: &str, bytes: u64, preallocate: bool) -> Result<()> {
        let options = if preallocate { "preallocation=falloc" } else { "preallocation=off" };
        self.run(&["create", "-q", "-f", "qcow2", "-o", options, file, &bytes.to_string()])?;
        Ok(())
    }

    pub fn create_overlay(&self, file: &str, backing: &str) -> Result<()> {
        let format = self.info(backing)?.format;
        self.run(&["create", "-q", "-f", "qcow2", "-b", backing, "-F", &format, file])?;
        Ok(())
    }

    /// `-U` lets a running VM's disks be inspected.
    pub fn info(&self, file: &str) -> Result<ImageInfo> {
        let json = self.run(&["info", "-U", "--output=json", file])?;
        serde_json::from_str(&json).with_context(|| format!("reading information about {file}"))
    }

    /// Copies any supported image, flattening its backing chain. `progress` receives 0 to 100.
    pub fn convert(&self, from: &str, to: &str, format: &str, options: &str, progress: &dyn Fn(f32)) -> Result<()> {
        let mut args = vec!["convert", "-p", "-O", format];
        if !options.is_empty() {
            args.extend(["-o", options]);
        }
        args.extend([from, to]);
        self.run_with_progress(&args, progress)
    }

    /// Merges `file` into its backing file and leaves `file` itself unchanged.
    pub fn commit(&self, file: &str, progress: &dyn Fn(f32)) -> Result<()> {
        self.run_with_progress(&["commit", "-p", "-d", file], progress)
    }

    /// Moves `file` onto another backing file, copying whatever differs so its contents stay the same.
    pub fn rebase(&self, file: &str, backing: Option<&str>, progress: &dyn Fn(f32)) -> Result<()> {
        match backing {
            Some(backing) => {
                let format = self.info(backing)?.format;
                self.run_with_progress(&["rebase", "-p", "-b", backing, "-F", &format, file], progress)
            }
            None => self.run_with_progress(&["rebase", "-p", "-b", "", file], progress),
        }
    }

    /// Rewrites only the backing-file reference. The new backing file must hold identical data.
    pub fn repoint(&self, file: &str, backing: &str) -> Result<()> {
        let format = self.info(backing)?.format;
        self.run(&["rebase", "-u", "-b", backing, "-F", &format, file])?;
        Ok(())
    }

    pub fn resize(&self, file: &str, bytes: u64) -> Result<()> {
        self.run(&["resize", "-q", file, &bytes.to_string()])?;
        Ok(())
    }

    fn run_with_progress(&self, args: &[&str], progress: &dyn Fn(f32)) -> Result<()> {
        let mut child =
            self.command(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running qemu-img")?;
        let mut stderr = child.stderr.take().unwrap();
        let errors = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        // qemu-img repeats "    (12.34/100%)\r", so only the end of the output matters.
        let mut stdout = child.stdout.take().unwrap();
        let mut chunk = [0u8; 256];
        let mut tail = Vec::new();
        while let Ok(n @ 1..) = stdout.read(&mut chunk) {
            tail.extend_from_slice(&chunk[..n]);
            if let Some(percent) = last_percent(&String::from_utf8_lossy(&tail)) {
                progress(percent);
            }
            let excess = tail.len().saturating_sub(32);
            tail.drain(..excess);
        }
        let status = child.wait()?;
        let errors = errors.join().unwrap_or_default();
        if !status.success() {
            bail!("{}", image_error(&errors));
        }
        Ok(())
    }
}

fn last_percent(text: &str) -> Option<f32> {
    let end = text.rfind("/100%)")?;
    let start = text[..end].rfind('(')? + 1;
    text[start..end].trim().parse().ok()
}

fn image_error(stderr: &str) -> String {
    let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("qemu-img failed without an explanation");
    line.trim_start_matches("qemu-img: ").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_latest_progress_figure() {
        assert_eq!(last_percent("    (1.00/100%)\r    (42.50/100%)\r"), Some(42.5));
        assert_eq!(last_percent("    (1.00/1"), None);
    }

    #[test]
    fn shortens_errors() {
        assert_eq!(image_error("qemu-img: Could not open 'x': No such file\nmore"), "Could not open 'x': No such file");
        assert!(image_error("").contains("without an explanation"));
    }
}
