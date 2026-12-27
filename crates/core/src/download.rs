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
    let _ = std::fs::remove_file(&partial);
    let result = resume(url, target, goes_on);
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

/// The same, but it goes on with what an earlier attempt left in `<target>.partial`, and leaves that behind if it does
/// not get to the end. Only for what has a checksum, because the file may have become another one in the meantime.
pub fn resume(url: &str, target: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<()> {
    /// How often a connection may break off without a single byte more before it is given up.
    const PATIENCE: u32 = 5;
    let partial = target.with_added_extension("partial");
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let have = || std::fs::metadata(&partial).map_or(0, |m| m.len());
    let mut tries = 0;
    loop {
        let before = have();
        match fetch(url, &partial, goes_on)? {
            None => return Ok(std::fs::rename(&partial, target)?),
            // The server does not send parts of files, or has no more of this one.
            Some((33 | 36, _)) if before > 0 => std::fs::remove_file(&partial)?,
            Some((_, reason)) if before > 0 && reason.contains("416") => std::fs::remove_file(&partial)?,
            Some((_, reason)) if have() == 0 => bail!(reason),
            Some((_, reason)) => {
                tries = if have() > before { 1 } else { tries + 1 };
                if tries >= PATIENCE {
                    bail!(reason);
                }
                for _ in 0..4 << tries {
                    if !goes_on(have()) {
                        bail!(CANCELLED);
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
    }
}

const CANCELLED: &str = "The download was cancelled.";

/// Images often come made smaller. Replaces such a file by what is in it, and leaves any other as it is.
pub fn unpack(file: &Path) -> Result<()> {
    use std::fs::File;
    use std::io::{BufReader, Read, Write};
    /// In KiB. Enough for whatever is made with the usual tools.
    const MEMORY: u32 = 1 << 17;
    let mut start = [0; 6];
    let short = File::open(file)?.read(&mut start)?;
    let from = BufReader::with_capacity(1 << 16, File::open(file)?);
    let mut from: Box<dyn Read> = match &start[..short] {
        [0xfd, b'7', b'z', b'X', b'Z', 0] => Box::new(lzma_rust2::XzReader::new_mem_limit(from, true, MEMORY)),
        [0x1f, 0x8b, 8, ..] => Box::new(flate2::bufread::MultiGzDecoder::new(from)),
        [0x28, 0xb5, 0x2f, 0xfd, ..] => {
            Box::new(ruzstd::decoding::StreamingDecoder::new(from).map_err(std::io::Error::other)?)
        }
        _ => return Ok(()),
    };
    let whole = file.with_added_extension("whole");
    let result = (|| -> Result<()> {
        let mut to = std::io::BufWriter::with_capacity(1 << 20, File::create(&whole)?);
        std::io::copy(&mut from, &mut to).context("What was downloaded cannot be unpacked")?;
        to.flush()?;
        Ok(std::fs::rename(&whole, file)?)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&whole);
    }
    result
}

/// Adds to the file what it still lacks. If it did not get to the end, this gives curl's number for that, and the reason.
fn fetch(url: &str, file: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<Option<(i32, String)>> {
    let (Some(folder), Some(name)) = (file.parent(), file.file_name()) else { bail!("A file needs a name.") };
    let mut child = hidden(&system_program("curl"))
        // It may not understand every letter in the path to the user's folder.
        .current_dir(folder)
        // Without this first, a configuration file of the user applies.
        .arg("--disable")
        .args(["--fail", "--location", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https"])
        // Gives up on a connection over which nothing arrives any more.
        .args(["--connect-timeout", "30", "--speed-limit", "1", "--speed-time", "60"])
        .args(["--user-agent", "EmuPilot-Workstation", "--continue-at", "-", "--output"])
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
            bail!(CANCELLED);
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let mut reason = String::new();
        if let Some(mut errors) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut errors, &mut reason);
        }
        let reason = reason.trim();
        let reason = if reason.is_empty() { "The connection failed." } else { reason };
        return Ok(Some((status.code().unwrap_or(0), reason.to_owned())));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_made_smaller_is_unpacked() {
        let file = std::env::temp_dir().join(format!("emupilot-unpack-{}", uuid::Uuid::new_v4()));
        let whole: Vec<u8> = (0..100_000u32).flat_map(|n| (n / 7).to_le_bytes()).collect();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &whole).unwrap();
        let zstd = ruzstd::encoding::compress_to_vec(&whole[..], ruzstd::encoding::CompressionLevel::Fastest);
        for packed in [gz.finish().unwrap(), zstd, whole.clone()] {
            std::fs::write(&file, &packed).unwrap();
            unpack(&file).unwrap();
            assert!(std::fs::read(&file).unwrap() == whole);
        }
        std::fs::write(&file, [0x1f, 0x8b, 8, 0, 1, 2, 3]).unwrap();
        assert!(unpack(&file).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(!file.with_added_extension("whole").exists());
    }
}
