//! Disk images, through `qemu-img`.

use std::fs::{self, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::host::{Qemu, as_printed, name_of, text_of};
use crate::model::{CONFIG_EXTENSION, VmConfig, is_own_file};
use crate::packed::server::{self, Cached, Private};
use crate::packed::sink::{Below, Sink};
use crate::packed::writer::{Writer, tidy};
use crate::packed::{self, Image};

/// Once this much of a compressed disk is left over from earlier contents, and it is a quarter of the file, the
/// file is written anew.
const TIDY: u64 = 64 << 20;
const CONVERSION_CONCURRENCY: &str = "2";

/// Images that may build on each other. This also ends a circle.
const DEEPEST: usize = 100;

/// Formats that no other file can be taken for, as QEMU calls them.
const IMAGES: [&str; 7] = ["qcow2", "qcow", "qed", "vmdk", "vhdx", "vpc", "vdi"];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ImageInfo {
    pub virtual_size: u64,
    #[serde(default)]
    pub actual_size: u64,
    pub format: String,
    #[serde(default)]
    pub backing_filename: Option<String>,
    #[serde(default)]
    full_backing_filename: Option<String>,
    #[serde(default)]
    snapshots: Vec<serde_json::Value>,
    #[serde(default)]
    backing_filename_format: Option<String>,
}

const SEPARATORS: [char; 2] = ['/', '\\'];

/// The file that QEMU means by a name it printed about an image in the folder `home`, see [`as_printed`]. `None` if
/// that is not certain, because then QEMU could open another file than the one that was looked at.
fn recognize(folder: &Path, home: &Path, printed: &str) -> Option<String> {
    if printed.is_ascii() {
        return Some(printed.to_owned());
    }
    if !cfg!(windows) {
        return (!printed.contains(char::REPLACEMENT_CHARACTER)).then(|| printed.to_owned());
    }
    // Windows would sign in to another computer only to list its files.
    if !is_path(printed) || is_remote(&folder.join(printed), home) {
        return None;
    }
    let mut found = String::new();
    for part in printed.split_inclusive(SEPARATORS) {
        let name = part.trim_end_matches(SEPARATORS);
        if name.is_ascii() {
            found += part;
            continue;
        }
        let entries = std::fs::read_dir(folder.join(&found)).ok()?.flatten();
        let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
        let mut fitting = names.filter(|entry| as_printed(entry).eq_ignore_ascii_case(name));
        let (Some(only), None) = (fitting.next(), fitting.next()) else { return None };
        found = found + &only + &part[name.len()..];
    }
    Some(found)
}

/// Names of other files that hold a part of an image, apart from its backing file. QEMU opens them before it tells
/// anything about the image. `None` stands for a name that cannot be read. A file that QEMU takes for a VMware disk
/// because it was told so can begin with anything.
fn parts_inside(path: &Path, format: Option<&str>) -> std::io::Result<Vec<Option<String>>> {
    const MOST: u64 = 2 << 20;
    let mut file = std::fs::File::open(path)?;
    let mut start = Vec::new();
    (&mut file).take(MOST).read_to_end(&mut start)?;
    let big = |at: usize| start.get(at..at + 4).map_or(0, |b| u32::from_be_bytes(b.try_into().unwrap()));
    let little = |at: usize| start.get(at..at + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()));
    // For QEMU, a name ends at the first zero.
    let name = |bytes: &[u8]| name_of(bytes.split(|b| *b == 0).next().unwrap_or_default());
    if start.starts_with(b"QFI\xfb") && format != Some("vmdk") {
        const HAS_DATA_FILE: u32 = 4;
        const DATA_FILE: u32 = 0x4441_5441;
        let mut names = Vec::new();
        if big(4) >= 3 && big(76) & HAS_DATA_FILE != 0 {
            let mut at = big(100) as usize;
            while let Some(content) = start.get(at + 8..).filter(|_| big(at) != 0) {
                let length = big(at + 4) as usize;
                if big(at) == DATA_FILE {
                    names.push(content.get(..length).and_then(name));
                }
                at += 8 + length.next_multiple_of(8);
            }
        }
        return Ok(names);
    }
    let (size, description) = (little(12), little(28));
    let mut text = start;
    if text.starts_with(b"KDMV") {
        // An image without a size of its own only holds a description of others. QEMU ignores the overflow.
        if size != 0 {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(description.wrapping_mul(512)))?;
        text.clear();
        file.take(MOST).read_to_end(&mut text)?;
    } else if format != Some("vmdk") && !text.windows(8).take(2048).any(|w| w == b"version=") {
        return Ok(Vec::new());
    }
    Ok(extents(&text).into_iter().map(name).collect())
}

/// What the description of a VMware disk has in quotes after the kind of an extent. QEMU accepts any space between
/// them, also a new line, and cuts off long names.
fn extents(text: &[u8]) -> Vec<&[u8]> {
    const KINDS: [&[u8]; 5] = [b"FLAT", b"SPARSE", b"ZERO", b"VMFS", b"SESPARSE"];
    let quotes = text.iter().enumerate().filter(|(_, b)| **b == b'"').map(|(at, _)| at);
    let names = quotes.filter_map(|at| {
        let space = |b: &u8| b" \t\n\x0b\x0c\r".contains(b);
        let before = &text[..at];
        let before = &before[..before.iter().rposition(|b| !space(b))? + 1];
        let name = text[at + 1..].split(|b| b"\r\n\"".contains(b)).next()?;
        (KINDS.iter().any(|kind| before.ends_with(kind)) && !name.is_empty()).then(|| &name[..name.len().min(511)])
    });
    names.collect()
}

/// Whether a part of an image in the folder `home` may be looked for on this computer. Windows has names without a
/// drive that lead anywhere, such as `\??\UNC\server\share`.
fn is_local(name: &str, home: &Path) -> bool {
    let path = Path::new(name);
    is_path(name) && (path.is_absolute() || !name.starts_with(SEPARATORS)) && !is_remote(&home.join(path), home)
}

/// Fails if an image has a part, apart from its backing file, that is not next to it. QEMU must not open one before
/// this: it would connect to another computer at once.
fn require_parts_beside(folder: &Path, file: &str, format: Option<&str>) -> Result<()> {
    let image = folder.join(file);
    let home = image.parent().unwrap_or(folder);
    let mut waiting = vec![(image.clone(), format)];
    let mut seen = std::collections::HashSet::new();
    while let Some((path, format)) = waiting.pop() {
        if !path.is_file() || !seen.insert(path.clone()) {
            continue;
        }
        for name in parts_inside(&path, format).with_context(|| format!("reading '{}'", path.display()))? {
            // Relative names begin where QEMU runs, or where the whole image is, also inside of a part.
            let local = name.as_deref().filter(|name| is_local(name, home));
            let places = local.into_iter().flat_map(|name| [folder, home].map(|f| f.join(name)));
            let found: Vec<_> = places.filter(|p| p.exists()).collect();
            if found.is_empty() || !found.iter().all(|part| is_beside(part, &image)) {
                let name = name.as_deref().unwrap_or("?");
                bail!("A part of '{file}' is in another folder: '{name}'. Move it next to the image first.");
            }
            waiting.extend(found.into_iter().map(|part| (part, None)));
        }
    }
    Ok(())
}

/// Whether QEMU takes a name for a path. Before a colon it expects the kind of address, unless the path is complete.
fn is_path(name: &str) -> bool {
    Path::new(name).is_absolute() || !name.contains(':')
}

/// Whether a path leads to another computer or a device, unless `folder` is there as well. Windows would sign in to
/// that computer only to see whether the file exists.
fn is_remote(path: &Path, folder: &Path) -> bool {
    use std::path::{Component, Prefix};
    let place = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => None,
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                Some((server.to_ascii_lowercase(), share.to_ascii_lowercase()))
            }
            _ => Some((prefix.as_os_str().to_owned(), Default::default())),
        },
        _ => None,
    };
    let there = place(path);
    there.is_some() && there != place(folder)
}

/// The path without links, as far as the drive can tell.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_owned())
}

/// Whether a file is in the folder of an image, which may itself be a link.
fn is_beside(file: &Path, image: &Path) -> bool {
    let (file, target) = (real(file), real(image));
    file.parent() == target.parent() || file.parent() == image.parent().map(real).as_deref()
}

/// The format of a disk that a machine uses, where its name decides. A guest can write anything to a raw disk, also
/// what looks like an image that refers to files of the host, so QEMU must never guess.
fn known_format(file: &str) -> Option<&'static str> {
    let extension = Path::new(file).extension()?;
    ["raw", "img"].iter().any(|e| extension.eq_ignore_ascii_case(e)).then_some("raw")
}

/// An output on the same filesystem as the disk, in a directory owned by this operation.
pub(crate) struct ImageStage(PathBuf);

impl ImageStage {
    pub(crate) fn new(folder: &Path) -> Result<Self> {
        let path = folder.join(format!(".disk-{}", uuid::Uuid::new_v4()));
        let directory = fs::DirBuilder::new();
        #[cfg(unix)]
        let directory = {
            use std::os::unix::fs::DirBuilderExt;
            let mut directory = directory;
            directory.mode(0o700);
            directory
        };
        directory.create(&path)?;
        Ok(Self(path))
    }

    pub(crate) fn file(&self) -> PathBuf {
        self.0.join("image")
    }

    fn relative_file(&self) -> String {
        format!("{}/image", self.0.file_name().unwrap().to_str().unwrap())
    }
}

impl Drop for ImageStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Images<'a> {
    pub qemu: &'a Qemu,
    /// Relative image and backing-file names resolve against this folder, which keeps VMs movable.
    pub folder: &'a Path,
}

impl Images<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.qemu.img());
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let nice = Path::new("/usr/bin/nice");
            if nice.is_file() {
                command = Command::new(nice);
                command.args(["-n", "10"]).arg(self.qemu.img());
            }
        }
        #[cfg(target_os = "android")]
        crate::host::packaged(&mut command);
        #[cfg(windows)]
        {
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            let flags = crate::host::CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS;
            std::os::windows::process::CommandExt::creation_flags(&mut command, flags);
        }
        match args.split_first() {
            Some((&"convert", rest)) => command.args(["convert", "-m", CONVERSION_CONCURRENCY]).args(rest),
            _ => command.args(args),
        };
        command.current_dir(self.folder).stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let output = self.command(args).output().context("running qemu-img")?;
        if !output.status.success() {
            bail!("{}", image_error(&text_of(&output.stderr)));
        }
        Ok(text_of(&output.stdout))
    }

    pub fn create(&self, file: &str, bytes: u64, preallocate: bool) -> Result<()> {
        let options = if preallocate { "preallocation=falloc" } else { "preallocation=off" };
        self.run(&["create", "-q", "-f", "qcow2", "-o", options, file, &bytes.to_string()])?;
        Ok(())
    }

    pub fn create_overlay(&self, file: &str, backing: &str) -> Result<()> {
        let info = self.info(backing)?;
        // The disks further down need not be available for this.
        let size = info.virtual_size.to_string();
        self.run(&["create", "-q", "-u", "-f", "qcow2", "-b", backing, "-F", &info.format, file, &size])?;
        Ok(())
    }

    /// `-U` lets a running VM's disks be inspected.
    pub fn info(&self, file: &str) -> Result<ImageInfo> {
        self.info_as(file, known_format(file))
    }

    /// Looks at an image from elsewhere, whose format has to be found out. Whoever made it decides what it refers
    /// to, so it may not take in other files of this computer. It can build on an image in another folder, as the
    /// linked clones of other products do.
    pub fn inspect(&self, file: &str) -> Result<ImageInfo> {
        if packed::is_packed(&self.folder.join(file)) {
            return self.info(file);
        }
        require_parts_beside(self.folder, file, None)?;
        let first = self.info_as(file, None)?;
        if let (Some("raw"), Some(other)) = (known_format(file), &first.backing_filename) {
            bail!("'{file}' only holds the differences to another image, '{other}'.");
        }
        // Nothing below is opened before it is known to be a harmless file.
        let image = self.folder.join(file);
        let home = image.parent().unwrap_or(self.folder);
        let mut info = first.clone();
        for _ in 0..DEEPEST {
            let Some(below) = info.full_backing_filename.or(info.backing_filename) else { return Ok(first) };
            if server::is_address(&below) {
                ensure!(server::resolve(self.folder, &below).is_some(), "{}", without_base(file));
                return Ok(first);
            }
            let path = self.folder.join(&below);
            ensure!(
                is_path(&below) && !is_remote(&path, home) && path.is_file(),
                "'{file}' depends on '{below}', which is not a file on this computer."
            );
            require_parts_beside(self.folder, &below, info.backing_filename_format.as_deref())?;
            info = self.info_as(&below, info.backing_filename_format.as_deref())?;
            // Any file can pass for a raw disk.
            if !IMAGES.contains(&&*info.format) && !is_beside(&path, &image) {
                bail!(
                    "A part of '{file}' is in another folder: '{below}'. Clone or export the virtual machine it \
                     belongs to, or move it next to the image."
                );
            }
        }
        bail!("'{file}' depends on too many other images.")
    }

    /// Fails for an overlay without the compressed disk that it depends on.
    fn require_base(&self, file: &str) -> Result<()> {
        if compressed_base(self.folder, file) == Some(None) {
            bail!(without_base(file));
        }
        Ok(())
    }

    /// The same for an image of a known format. What a raw disk holds may look like another one.
    pub fn info_as(&self, file: &str, format: Option<&str>) -> Result<ImageInfo> {
        let path = self.folder.join(file);
        if packed::is_packed(&path) {
            // What a guest sees is always raw, even if it looks like an image that refers to other files.
            let (virtual_size, actual_size) = (Image::open(&path)?.size(), std::fs::metadata(&path)?.len());
            let format = packed::FORMAT.to_owned();
            return Ok(ImageInfo {
                virtual_size,
                actual_size,
                format,
                backing_filename: None,
                full_backing_filename: None,
                snapshots: Vec::new(),
                backing_filename_format: None,
            });
        }
        let mut args = vec!["info", "-U", "--output=json"];
        if let Some(format) = format {
            args.extend(["-f", format]);
        }
        args.push(file);
        let json = self.run(&args)?;
        let mut info: ImageInfo =
            serde_json::from_str(&json).with_context(|| format!("reading information about {file}"))?;
        self.recognize_backing(file, &mut info)?;
        Ok(info)
    }

    fn recognize_backing(&self, file: &str, info: &mut ImageInfo) -> Result<()> {
        let mut names = [&mut info.backing_filename, &mut info.full_backing_filename].map(Option::as_mut);
        if names.iter().flatten().all(|name| name.is_ascii()) {
            return Ok(());
        }
        let image = self.folder.join(file);
        let home = image.parent().unwrap_or(self.folder);
        let unclear = || format!("The name of the image that '{file}' depends on cannot be read.");
        // Only a qcow2 image is known to have it here, and exactly.
        let written = read_backing_name(&image).with_context(unclear)?;
        let beside = &file[..file.rfind(SEPARATORS).map_or(0, |i| i + 1)];
        for (name, beside) in names.iter_mut().zip(["", beside]) {
            let Some(name) = name else { continue };
            let known = written.as_ref().map(|written| match Path::new(written).is_absolute() || !is_path(written) {
                true => written.clone(),
                false => format!("{beside}{written}"),
            });
            let known = known.filter(|known| as_printed(known) == **name);
            **name = known.or_else(|| recognize(self.folder, home, name)).with_context(unclear)?;
        }
        Ok(())
    }

    /// A compaction target must belong to the machine and be an ordinary file.
    pub fn compact_file(folder: &Path, file: &str) -> Result<Metadata> {
        ensure!(
            is_own_file(file) && !file.starts_with('-') && !file.contains(':'),
            "'{file}' is not in the folder of the virtual machine."
        );
        let metadata = fs::symlink_metadata(folder.join(file))?;
        ensure!(metadata.is_file(), "'{file}' must be a regular file to compact it.");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(metadata.nlink() == 1, "'{file}' has other links.");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(metadata.file_attributes() & 0x400 == 0, "'{file}' is a reparse point.");
        }
        Ok(metadata)
    }

    pub fn compact_info(&self, file: &str, format: &str) -> Result<ImageInfo> {
        ensure!(
            format == "raw" || parts_inside(&self.folder.join(file), Some(format))?.is_empty(),
            "'{file}' has external data files and cannot be compacted."
        );
        let info = self.info_as(file, Some(format))?;
        ensure!(info.snapshots.is_empty(), "'{file}' has internal snapshots and cannot be compacted.");
        Ok(info)
    }

    pub fn compact_standalone(
        &self,
        file: &str,
        format: &str,
        before: &ImageInfo,
        progress: &dyn Fn(f32),
        still_offline: impl FnOnce() -> Result<()>,
        cancelled: &AtomicBool,
    ) -> Result<u64> {
        let original = Self::compact_file(self.folder, file)?;
        let stage = ImageStage::new(self.folder)?;
        let output = stage.relative_file();
        self.run_image(&["convert", "-p", "-f", format, "-O", format, file, &output], progress, Some(cancelled))?;
        let after = self.info_as(&output, Some(format))?;
        ensure!(after.virtual_size == before.virtual_size, "Compaction changed the disk capacity.");
        if after.actual_size >= before.actual_size {
            return Ok(before.actual_size);
        }
        let target = stage.file();
        let disk = fs::File::options().write(true).open(&target)?;
        disk.set_permissions(original.permissions())?;
        disk.sync_all()?;
        drop(disk);
        let current = Self::compact_file(self.folder, file)?;
        ensure!(
            current.len() == original.len() && current.modified()? == original.modified()?,
            "The disk changed during compaction."
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                current.ino() == original.ino() && current.dev() == original.dev(),
                "The disk changed during compaction."
            );
        }
        still_offline()?;
        fs::rename(target, self.folder.join(file))?;
        Ok(after.actual_size)
    }

    /// Copies any supported image, flattening its backing chain. `progress` receives 0 to 100.
    pub fn convert(&self, from: &str, to: &str, format: &str, options: &str, progress: &dyn Fn(f32)) -> Result<()> {
        self.convert_from(from, known_format(from), to, format, options, progress)
    }

    /// Copies an image from elsewhere as qcow2, see [`Images::inspect`].
    pub fn import(&self, from: &str, to: &str, progress: &dyn Fn(f32)) -> Result<()> {
        let found = self.inspect(from)?.format;
        self.convert_from(from, Some(&found), to, "qcow2", "", progress)
    }

    fn convert_from(
        &self,
        from: &str,
        known: Option<&str>,
        to: &str,
        format: &str,
        options: &str,
        progress: &dyn Fn(f32),
    ) -> Result<()> {
        let mut args = vec!["convert", "-p", "-O", format];
        if !options.is_empty() {
            args.extend(["-o", options]);
        }
        let source = self.source(from)?;
        if let Some(known) = if source._export.is_some() { Some("raw") } else { known } {
            args.extend(["-f", known]);
        }
        args.extend([source.name.as_str(), to]);
        self.run_with_progress(&args, progress)
    }

    /// Starts the server, if one of these files depends on a compressed disk.
    fn serve(&self, files: &[&str]) -> Result<()> {
        if files.iter().any(|f| server::is_address(f) || compressed_base(self.folder, f).is_some()) {
            server::ensure(self.folder)?;
        }
        Ok(())
    }

    /// Makes `file` readable for QEMU, if it is or depends on a compressed disk.
    fn source(&self, file: &str) -> Result<Source> {
        let path = self.folder.join(file);
        if !packed::is_packed(&path) {
            self.require_base(file)?;
            self.serve(&[file])?;
            return Ok(Source { name: file.to_owned(), _export: None });
        }
        let export = Private::new(Arc::new(Cached::new(Image::open(&path)?)))?;
        Ok(Source { name: export.address(), _export: Some(export) })
    }

    /// Merges `file` into its backing file and leaves `file` itself unchanged.
    pub fn commit(&self, file: &str, progress: &dyn Fn(f32)) -> Result<()> {
        self.serve(&[file])?;
        self.run_with_progress(&["commit", "-p", "-d", file], progress)
    }

    /// Moves `file` onto another backing file, copying whatever differs so its contents stay the same.
    pub fn rebase(&self, file: &str, backing: Option<&str>, progress: &dyn Fn(f32)) -> Result<()> {
        self.serve(&[file, backing.unwrap_or(file)])?;
        match backing {
            Some(backing) => {
                let format = if server::is_address(backing) { "raw".to_owned() } else { self.info(backing)?.format };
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
        self.serve(&[file])?;
        let bytes = bytes.to_string();
        let mut args = vec!["resize", "-q"];
        if let Some(format) = known_format(file) {
            args.extend(["-f", format]);
        }
        args.extend([file, &bytes]);
        self.run(&args)?;
        Ok(())
    }

    /// Compresses any supported image, flattening its backing chain. Nothing is stored but the result.
    /// `format` is that of the source, unless it is from elsewhere, see [`Images::inspect`].
    fn pack(&self, from: &str, format: Option<&str>, to: &Path, progress: &dyn Fn(f32)) -> Result<()> {
        let info = format.map_or_else(|| self.inspect(from), |format| self.info_as(from, Some(format)))?;
        let (size, format) = (info.virtual_size, format.unwrap_or(&info.format));
        let source = self.source(from)?;
        let format = if source._export.is_some() { "raw" } else { format };
        let writer = Writer::create(to, size)?;
        let result = self.fill(&["-f", format, &source.name], Sink::new(writer, None, Arc::default()), progress, None);
        if result.is_err() {
            let _ = std::fs::remove_file(to);
        }
        result
    }

    /// Compresses the image `from` as `packed`, with an overlay called `file` that machines use. `file` can be the
    /// image itself, which is then replaced as the last step.
    pub fn compress(
        &self,
        from: &str,
        format: Option<&str>,
        file: &str,
        packed: &str,
        progress: &dyn Fn(f32),
    ) -> Result<()> {
        self.compress_into(self, from, format, file, packed, progress)
    }

    /// Compresses the image `from` for the machine in the folder of `other`.
    pub fn compress_to(
        &self,
        from: &str,
        format: &str,
        other: &Images,
        file: &str,
        packed: &str,
        progress: &dyn Fn(f32),
    ) -> Result<()> {
        self.compress_into(other, from, Some(format), file, packed, progress)
    }

    fn compress_into(
        &self,
        other: &Images,
        from: &str,
        format: Option<&str>,
        file: &str,
        packed: &str,
        progress: &dyn Fn(f32),
    ) -> Result<()> {
        let (target, partial) = (other.folder.join(packed), other.folder.join(format!("{packed}.partial")));
        let _ = std::fs::remove_file(&partial);
        self.pack(from, format, &partial, progress)?;
        std::fs::rename(&partial, &target)?;
        let result = other.cover(file, &target);
        if result.is_err() {
            let _ = std::fs::remove_file(target);
        }
        result
    }

    /// Creates an empty compressed disk with an overlay called `file`.
    pub fn create_compressed(&self, file: &str, packed: &str, bytes: u64) -> Result<()> {
        let target = self.folder.join(packed);
        Writer::create(&target, bytes)?.commit()?;
        let result = self.cover(file, &target);
        if result.is_err() {
            let _ = std::fs::remove_file(target);
        }
        result
    }

    /// Puts a new, empty overlay for the compressed disk `packed` in the place of `file`, in one step.
    fn cover(&self, file: &str, packed: &Path) -> Result<()> {
        ensure!(is_own_file(file), "'{file}' is not in the folder of the virtual machine.");
        let image = Image::open(packed)?;
        let (address, size) = (server::address(image.id()), image.size().to_string());
        let stage = ImageStage::new(self.folder)?;
        let temporary = stage.relative_file();
        let target = stage.file();
        self.run(&["create", "-q", "-u", "-f", "qcow2", "-b", &address, "-F", "raw", &temporary, &size])?;
        // What `file` held is gone afterwards, so QEMU has to be able to open everything first.
        server::ensure(self.folder)?;
        self.run(&["info", "-U", "--backing-chain", &temporary])?;
        let result = fs::File::options()
            .write(true)
            .open(&target)
            .and_then(|f| f.sync_all())
            .and_then(|()| fs::rename(&target, self.folder.join(file)));
        result.with_context(|| format!("replacing '{file}'"))
    }

    /// Moves what an overlay holds into the compressed disk `packed` below it, and empties the overlay. Only
    /// blocks that changed are compressed. Cancellation keeps the overlay and its guest data intact.
    pub fn fold(&self, file: &str, packed: &str, cancelled: &Arc<AtomicBool>, progress: &dyn Fn(f32)) -> Result<()> {
        ensure!(!cancelled.load(Ordering::Relaxed), "cancelled");
        let info = self.info(file)?;
        let path = self.folder.join(packed);
        let image = Image::open(&path)?;
        ensure!(
            info.backing_filename.as_deref() == Some(server::address(image.id()).as_str()),
            "'{file}' does not belong to the compressed disk '{packed}'."
        );
        let address = server::address(image.id());
        let others = dependents(self.folder, &|b| b == address, Some(file))?;
        if let Some(other) = others.first() {
            bail!("'{other}' depends on '{packed}' as well, and would be damaged. Move it to another folder first.");
        }
        // Without its backing file, the overlay shows only what it holds itself.
        let alone = Alone::new(file);
        let map = self.run(&[&["map", "--output=json"][..], &alone.arguments()].concat())?;
        let replaced = replaced(&serde_json::from_str::<Vec<Extent>>(&map).context("reading the disk's map")?);
        if replaced.is_empty() && info.virtual_size == image.size() {
            return Ok(());
        }
        let writer = Writer::append(&path, info.virtual_size)?;
        let sink = Sink::new(writer, Some(Below { image, replaced }), cancelled.clone());
        self.fill(&alone.arguments(), sink, progress, Some(cancelled))?;
        // From here on both hold the same, so it does no harm when this is interrupted.
        ensure!(!cancelled.load(Ordering::Relaxed), "cancelled");
        self.cover(file, &path)
    }

    /// Frees what earlier contents of a compressed disk still occupy, if it is worth the time or `always`.
    pub fn tidy(&self, packed: &str, always: bool, cancelled: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
        ensure!(!cancelled.load(Ordering::Relaxed), "cancelled");
        let path = self.folder.join(packed);
        let (length, live) = (std::fs::metadata(&path)?.len(), Image::open(&path)?.live_bytes());
        let excess = length.saturating_sub(live);
        if excess > 0 && (always || (excess >= TIDY && excess >= length / 4)) {
            tidy(&path, cancelled, progress)?;
        }
        Ok(())
    }

    /// Hands the contents of an image, given by arguments of `qemu-img`, to `sink`.
    fn fill(&self, from: &[&str], sink: Sink, progress: &dyn Fn(f32), cancelled: Option<&AtomicBool>) -> Result<()> {
        let sink = Arc::new(sink);
        let export = Private::new(sink.clone())?;
        let to = export.address();
        // The target starts out empty. QEMU writes in order, which the sink relies on.
        let mut args = vec!["convert", "-p", "-n", "--target-is-zero", "-O", "raw"];
        args.extend(from);
        args.push(&to);
        let copied = self.run_image(&args, progress, cancelled).map_err(|e| match sink.problem() {
            Some(problem) => e.context(problem),
            None => e,
        });
        let result = copied.and_then(|()| sink.finish());
        if result.is_err() {
            // The connection may outlive this, and the next attempt writes to the same place.
            sink.abandon();
        }
        result
    }

    fn run_with_progress(&self, args: &[&str], progress: &dyn Fn(f32)) -> Result<()> {
        self.run_image(args, progress, None)
    }

    fn run_image(&self, args: &[&str], progress: &dyn Fn(f32), cancelled: Option<&AtomicBool>) -> Result<()> {
        let mut child =
            self.command(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running qemu-img")?;
        let mut stderr = child.stderr.take().unwrap();
        let errors = std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = stderr.read_to_end(&mut text);
            text_of(&text)
        });
        // qemu-img repeats "    (12.34/100%)\r", so only the end of the output matters.
        let stdout = child.stdout.take().unwrap();
        let read = move || {
            let mut stdout = stdout;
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
        };
        let status = if let Some(cancelled) = cancelled {
            std::thread::scope(|scope| {
                let waiter = scope.spawn(move || wait_for_conversion(child, cancelled));
                read();
                waiter.join().expect("waiting for qemu-img")
            })
        } else {
            read();
            child.wait()
        }?;
        let errors = errors.join().unwrap_or_default();
        ensure!(!cancelled.is_some_and(|stop| stop.load(Ordering::Relaxed)), "cancelled");
        if !status.success() {
            bail!("{}", image_error(&errors));
        }
        Ok(())
    }
}

fn wait_for_conversion(mut child: Child, cancelled: &AtomicBool) -> std::io::Result<ExitStatus> {
    while !cancelled.load(Ordering::Relaxed) {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break,
        }
    }
    // Reap the child after cancellation, including when it never writes progress or reaches the sink.
    let _ = child.kill();
    child.wait()
}

/// Overlays that a machine in `folder` could use, and that refer to a compressed disk by an address that is
/// `wanted`. Fails if one cannot be read, because it might be one of them.
fn dependents(folder: &Path, wanted: &dyn Fn(&str) -> bool, except: Option<&str>) -> Result<Vec<String>> {
    let except = except.map(|file| real(&folder.join(file)));
    let mut found = Vec::new();
    let entries = std::fs::read_dir(folder)?.map(|e| Ok(e?.path())).collect::<Result<Vec<_>>>()?;
    let attached = configurations(folder)
        .flat_map(|(_, config)| files_of(&config))
        .filter(|f| Path::new(f).is_absolute())
        .map(PathBuf::from);
    // Opening a socket or a pipe could take forever.
    for path in entries.into_iter().chain(attached).filter(|p| p.is_file()) {
        let own = |except: &PathBuf| real(&path) == *except;
        // This is what an interrupted attempt to replace an overlay leaves.
        if path.extension().is_some_and(|e| e == "new") || except.as_ref().is_some_and(own) {
            continue;
        }
        if known_format(&path.to_string_lossy()).is_some() {
            continue;
        }
        let depends = match read_backing_name(&path) {
            Ok(backing) => backing.is_some_and(|b| wanted(&b)),
            Err(e) if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("qcow2")) => {
                return Err(e).with_context(|| format!("reading '{}'", path.display()));
            }
            Err(_) => false,
        };
        if depends {
            found.push(path.file_name().unwrap_or_default().to_string_lossy().into_owned());
        }
    }
    Ok(found)
}

/// The machines whose configuration is in `folder`.
fn configurations(folder: &Path) -> impl Iterator<Item = (PathBuf, VmConfig)> {
    let paths = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path());
    let paths = paths.filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(CONFIG_EXTENSION)));
    paths.filter_map(|p| VmConfig::load(&p).ok().map(|config| (p, config)))
}

fn files_of(config: &VmConfig) -> Vec<String> {
    let snapshots = config.snapshots.items.iter();
    let frozen = snapshots.flat_map(|s| s.disks.values().chain(s.config.disks.iter().map(|d| &d.file)));
    config.disks.iter().map(|d| &d.file).chain(frozen).cloned().collect()
}

/// Whether something in `folder` other than the machine `own` needs one of its files.
pub fn is_used_by_others(folder: &Path, file: &str, own: &Path) -> bool {
    let by_overlay = || dependents(folder, &|b| is_same(b, file), None).map_or(true, |found| !found.is_empty());
    is_used_by_machines(folder, file, own) || by_overlay()
}

/// Whether a machine in `folder` other than `own` has one of its files as a disk.
pub fn is_used_by_machines(folder: &Path, file: &str, own: &Path) -> bool {
    configurations(folder).any(|(p, c)| real(&p) != real(own) && files_of(&c).iter().any(|f| is_same(f, file)))
}

/// Whether a name in a configuration or an overlay means this file of its folder.
fn is_same(other: &str, file: &str) -> bool {
    is_own_file(other) && other.eq_ignore_ascii_case(file)
}

/// Deletes a file of a virtual machine. A compressed disk stays while an overlay depends on it.
pub fn delete_file(path: &Path) -> Result<()> {
    if packed::is_packed(path)
        && let Some(folder) = path.parent()
    {
        // Without its identity, any overlay could be one that needs it.
        let address = Image::open(path).ok().map(|image| server::address(image.id()));
        let wanted = |b: &str| address.as_ref().map_or_else(|| server::is_address(b), |a| a == b);
        if !dependents(folder, &wanted, None)?.is_empty() {
            return Ok(());
        }
    }
    Ok(std::fs::remove_file(path)?)
}

/// Whether an overlay is the only one that depends on a compressed disk, and does so directly.
pub fn is_only_dependent(folder: &Path, file: &str, packed: &Path) -> bool {
    let others = |image: Image| dependents(folder, &|b| b == server::address(image.id()), Some(file));
    Image::open(packed).and_then(others).is_ok_and(|others| others.is_empty())
}

/// Whether a file only holds changes to a compressed disk that a machine in `folder` cannot use, because another
/// overlay does or it is somewhere else.
pub fn is_bound_elsewhere(path: &Path, folder: &Path) -> bool {
    let (Some(beside), Some(name)) = (path.parent(), path.file_name()) else { return false };
    let Ok(Some((lowest, address))) = lowest_overlay(beside, &name.to_string_lossy()) else { return false };
    let Some(packed) = server::resolve(beside, &address) else { return true };
    // With snapshots, there are more overlays between the file and the compressed disk. A machine that writes to
    // one of them would damage what is above.
    let written = |(_, config): (PathBuf, VmConfig)| {
        config.disks.iter().any(|d| lowest != path && real(&beside.join(&d.file)) == real(&lowest))
    };
    real(beside) != real(folder)
        || !is_only_dependent(beside, &lowest.to_string_lossy(), &packed)
        || configurations(beside).any(written)
}

/// The compressed disk at the end of the chain that `file` begins. The inner `None` says that there is one, but
/// it cannot be found from `folder`.
pub fn compressed_base(folder: &Path, file: &str) -> Option<Option<PathBuf>> {
    let (_, address) = lowest_overlay(folder, file).ok()??;
    Some(server::resolve(folder, &address))
}

/// The overlay in the chain that `file` begins that is directly on a compressed disk, and the disk's address.
pub fn lowest_overlay(folder: &Path, file: &str) -> std::io::Result<Option<(PathBuf, String)>> {
    let mut path = folder.join(file);
    // Longer chains than this are not made by the app, and could go in circles.
    for _ in 0..256 {
        if known_format(&path.to_string_lossy()).is_some() {
            return Ok(None);
        }
        let Some(backing) = read_backing_name(&path)? else { return Ok(None) };
        if server::is_address(&backing) {
            return Ok(Some((path, backing)));
        }
        path = path.parent().unwrap_or(folder).join(backing);
    }
    Ok(None)
}

/// The backing file that a qcow2 image names, without the help of QEMU.
pub fn backing_name(path: &Path) -> Option<String> {
    read_backing_name(path).ok().flatten()
}

fn read_backing_name(path: &Path) -> std::io::Result<Option<String>> {
    let mut file = std::fs::File::open(path)?;
    let Some((offset, length)) = backing_place(&mut file)?.filter(|(offset, length)| *offset != 0 && *length <= 1023)
    else {
        return Ok(None);
    };
    let mut name = vec![0; length as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut name)?;
    let unclear = || std::io::Error::new(std::io::ErrorKind::InvalidData, "the name of another image is not text");
    name_of(&name).map(Some).ok_or_else(unclear)
}

/// Where a qcow2 image holds the name of its backing file, and how long it is. `None` for any other file.
fn backing_place(file: &mut std::fs::File) -> std::io::Result<Option<(u64, u32)>> {
    let mut header = Vec::new();
    file.take(20).read_to_end(&mut header)?;
    let whole = header.len() == 20 && header.starts_with(b"QFI\xfb");
    let place = || {
        (u64::from_be_bytes(header[8..16].try_into().unwrap()), u32::from_be_bytes(header[16..].try_into().unwrap()))
    };
    Ok(whole.then(place))
}

/// Whether a file certainly is a qcow2 image without a backing file.
pub fn stands_alone(path: &Path) -> bool {
    let place = std::fs::File::open(path).and_then(|mut file| backing_place(&mut file));
    place.is_ok_and(|place| place.is_some_and(|(offset, _)| offset == 0))
}

fn without_base(file: &str) -> String {
    format!(
        "'{file}' only holds the changes to a compressed disk, which could not be found, is damaged, or of which \
         there is more than one copy. Clone or export the virtual machine it belongs to."
    )
}

/// An image under the name that QEMU can open it by.
struct Source {
    name: String,
    _export: Option<Private>,
}

/// A qcow2 image without its backing file, as an argument of `qemu-img`.
struct Alone(String);

impl Alone {
    fn new(file: &str) -> Self {
        if file.is_ascii() {
            let file = serde_json::json!({ "driver": "file", "filename": file });
            return Self(format!("json:{}", serde_json::json!({ "driver": "qcow2", "backing": null, "file": file })));
        }
        // Windows does not hand over arguments as UTF-8, which is all that QEMU accepts as JSON.
        Self(format!("driver=qcow2,backing=,file.driver=file,file.filename={}", file.replace(',', ",,")))
    }

    fn arguments(&self) -> Vec<&str> {
        let options = (!self.0.starts_with("json:")).then_some("--image-opts");
        options.into_iter().chain([&*self.0]).collect()
    }
}

/// A stretch of a disk, from `qemu-img map`.
#[derive(Deserialize)]
struct Extent {
    start: u64,
    length: u64,
    present: bool,
}

fn replaced(extents: &[Extent]) -> Vec<Range<u64>> {
    let mut ranges: Vec<Range<u64>> = Vec::new();
    for e in extents.iter().filter(|e| e.present) {
        match ranges.last_mut() {
            Some(last) if last.end == e.start => last.end += e.length,
            _ => ranges.push(e.start..e.start + e.length),
        }
    }
    ranges
}

fn last_percent(text: &str) -> Option<f32> {
    let end = text.rfind("/100%)")?;
    let start = text[..end].rfind('(')? + 1;
    text[start..end].trim().parse().ok()
}

fn image_error(stderr: &str) -> String {
    let mut lines = stderr.lines().filter(|l| !l.trim().is_empty() && !l.contains(": warning: "));
    let line = lines.next().unwrap_or("qemu-img failed without an explanation");
    line.trim_start_matches("qemu-img: ").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn cancellation_reaps_a_conversion_without_progress() {
        use std::time::Instant;

        let child = Command::new("/bin/sleep").arg("15").spawn().unwrap();
        let cancelled = AtomicBool::new(false);
        let started = Instant::now();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| wait_for_conversion(child, &cancelled));
            std::thread::sleep(Duration::from_millis(50));
            cancelled.store(true, Ordering::Relaxed);
            assert!(!waiter.join().unwrap().unwrap().success());
        });
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn reads_the_latest_progress_figure() {
        assert_eq!(last_percent("    (1.00/100%)\r    (42.50/100%)\r"), Some(42.5));
        assert_eq!(last_percent("    (1.00/1"), None);
    }

    #[test]
    #[cfg(windows)]
    fn paths_to_other_computers_are_recognized() {
        let remote = |path: &str, folder: &str| is_remote(Path::new(path), Path::new(folder));
        for path in [r"\\evil\share\x", "//evil/share/x", r"\\?\UNC\evil\share\x", r"\\.\PhysicalDrive0"] {
            assert!(remote(path, r"C:\VMs\A") && remote(path, r"\\nas\vms\A"), "{path}");
        }
        assert!(!remote(r"\\NAS\vms\base.qcow2", r"\\nas\vms\A"));
        assert!(!remote(r"D:\base.qcow2", r"C:\VMs") && !remote(r"\\?\D:\base.qcow2", r"\\nas\vms"));
        let home = Path::new(r"C:\VMs\A");
        for name in [r"\\evil\share\x", r"\??\UNC\evil\share\x", r"\x", "nbd://evil/x", "C:x"] {
            assert!(!is_local(name, home), "{name}");
        }
        assert!(is_local("x.vmdk", home) && is_local(r"D:\x.vmdk", home));
    }

    #[test]
    fn finds_the_extents_of_vmware_disks() {
        let long = "x".repeat(600);
        let text = format!(
            "version=1\nparentFileNameHint=\"C:\\Other\\base.vmdk\"\nRW 1 FLAT \"a.vmdk\" 0\nRW 1 SPARSE\n\t\"b.vmdk\"\n\
             RW 1 VMFSSPARSE\"c.vmdk\nRW 1 ZERO\nRW 1 FLAT \"{long}\" 0\nddb.uuid = \"60 00\"\n"
        );
        let found: Vec<_> = extents(text.as_bytes()).into_iter().map(|n| String::from_utf8_lossy(n)).collect();
        assert_eq!(found, ["a.vmdk", "b.vmdk", "c.vmdk", &long[..511]]);
    }

    #[test]
    fn shortens_errors() {
        assert_eq!(image_error("qemu-img: Could not open 'x': No such file\nmore"), "Could not open 'x': No such file");
        assert!(image_error("").contains("without an explanation"));
    }
}
