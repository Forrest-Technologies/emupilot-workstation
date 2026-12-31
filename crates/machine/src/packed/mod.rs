//! Compressed disk images (`*.brimg`).
//!
//! The disk is cut into blocks of 128 KiB, and each one is a Brotli stream of its own. Any block can be read
//! without the ones before it, so a guest runs from the compressed file and nothing is ever unpacked to disk.
//! Blocks of zeros take no space.
//!
//! QEMU has no driver for this format. A qcow2 overlay takes what the guest writes, and reads everything else
//! through the block server in [`server`]. [`fold`](crate::image::Images::fold) moves the overlay's contents
//! into the compressed file once the guest is off.
//!
//! # Layout
//!
//! Two 4 KiB slots for the header, then blocks and indexes in any order. Data is only ever added at the end. A
//! new index becomes valid when the older of the two headers is replaced, so an interruption at any point leaves
//! the previous contents readable.

pub mod nbd;
pub mod server;
pub mod sink;
pub mod writer;

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use uuid::Uuid;

pub const EXTENSION: &str = "brimg";
/// What [`crate::image::ImageInfo::format`] says about these images.
pub const FORMAT: &str = "brotli";
pub const BLOCK: usize = 128 << 10;

const MAGIC: &[u8; 8] = b"EPBRDISK";
const VERSION: u32 = 1;
/// The smallest Brotli window that covers a block.
const WINDOW: u8 = 18;
const SLOT: usize = 4096;
const DATA_START: u64 = 2 * SLOT as u64;
const HEADER: usize = 80;
/// Entries that are kept together. Large disks are mostly empty, and empty groups take no memory.
const GROUP: usize = 64;
/// The size of a block in the index.
const RECORD: usize = 24;
/// The largest disk the app creates, 32 TiB.
const MAX_SIZE: u64 = 32 << 40;

/// Dedicated compression and private conversion threads can yield CPU and I/O to live guests.
fn background_thread() {
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn setpriority(which: std::ffi::c_int, who: u32, priority: std::ffi::c_int) -> std::ffi::c_int;
        }

        const PRIO_PROCESS: std::ffi::c_int = 0;
        // SAFETY: On Linux, zero selects the calling thread. The arguments are scalar values.
        unsafe { setpriority(PRIO_PROCESS, 0, 10) };
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative_priority: std::ffi::c_int) -> std::ffi::c_int;
        }

        const QOS_CLASS_UTILITY: u32 = 0x11;
        // SAFETY: This changes only the calling thread; utility uses a relative priority of zero.
        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) };
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> *mut c_void;
            fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
        }

        const THREAD_MODE_BACKGROUND_BEGIN: i32 = 0x0001_0000;
        // SAFETY: The pseudo-handle identifies this dedicated thread and does not need closing.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
}

/// Where a block is stored. No length means that it holds zeros, the full length that it is not compressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Entry {
    offset: u64,
    length: u32,
    checksum: u32,
}

#[derive(Debug, Clone)]
struct Header {
    id: Uuid,
    generation: u64,
    size: u64,
    index_offset: u64,
    index_length: u64,
    index_checksum: u32,
}

impl Header {
    fn encode(&self) -> [u8; SLOT] {
        let mut slot = [0; SLOT];
        slot[..8].copy_from_slice(MAGIC);
        slot[8..12].copy_from_slice(&VERSION.to_le_bytes());
        slot[12..16].copy_from_slice(&(BLOCK as u32).to_le_bytes());
        slot[16..32].copy_from_slice(self.id.as_bytes());
        slot[32..40].copy_from_slice(&self.generation.to_le_bytes());
        slot[40..48].copy_from_slice(&self.size.to_le_bytes());
        slot[48..56].copy_from_slice(&self.index_offset.to_le_bytes());
        slot[56..64].copy_from_slice(&self.index_length.to_le_bytes());
        slot[64..68].copy_from_slice(&self.index_checksum.to_le_bytes());
        let checksum = crc32fast::hash(&slot[..HEADER - 4]);
        slot[HEADER - 4..HEADER].copy_from_slice(&checksum.to_le_bytes());
        slot
    }

    /// `None` for a slot that was never written, or not completely.
    fn decode(slot: &[u8; SLOT]) -> Result<Option<Self>> {
        if &slot[..8] != MAGIC || crc32fast::hash(&slot[..HEADER - 4]) != u32_at(slot, HEADER - 4) {
            return Ok(None);
        }
        let (version, block) = (u32_at(slot, 8), u32_at(slot, 12));
        ensure!(
            version == VERSION && block as usize == BLOCK,
            "it was made by a newer version of EmuPilot Workstation"
        );
        Ok(Some(Self {
            id: Uuid::from_slice(&slot[16..32])?,
            generation: u64_at(slot, 32),
            size: u64_at(slot, 40),
            index_offset: u64_at(slot, 48),
            index_length: u64_at(slot, 56),
            index_checksum: u32_at(slot, 64),
        }))
    }
}

/// Where the header of a generation goes, so that the one before it stays.
fn slot(generation: u64) -> u64 {
    (generation + 1) % 2 * SLOT as u64
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

#[derive(Debug, Clone, Default)]
struct Index(Vec<Option<Box<[Entry; GROUP]>>>);

impl Index {
    fn get(&self, block: u64) -> Entry {
        let (group, at) = (block as usize / GROUP, block as usize % GROUP);
        self.0.get(group).and_then(Option::as_ref).map_or_else(Entry::default, |g| g[at])
    }

    fn set(&mut self, block: u64, entry: Entry) {
        let (group, at) = (block as usize / GROUP, block as usize % GROUP);
        if self.0.len() <= group {
            self.0.resize(group + 1, None);
        }
        self.0[group].get_or_insert_with(|| Box::new([Entry::default(); GROUP]))[at] = entry;
    }

    fn stored(&self) -> impl Iterator<Item = (u64, Entry)> {
        let groups = self.0.iter().enumerate().filter_map(|(n, group)| Some((n, group.as_ref()?)));
        groups
            .flat_map(|(n, group)| group.iter().enumerate().map(move |(at, e)| ((n * GROUP + at) as u64, *e)))
            .filter(|(_, e)| e.length > 0)
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (block, entry) in self.stored() {
            bytes.extend(block.to_le_bytes());
            bytes.extend(entry.offset.to_le_bytes());
            bytes.extend(entry.length.to_le_bytes());
            bytes.extend(entry.checksum.to_le_bytes());
        }
        bytes
    }

    fn decode(bytes: &[u8], header: &Header, file_length: u64) -> Result<Self> {
        let mut index = Self::default();
        let (records, rest) = bytes.as_chunks::<RECORD>();
        ensure!(rest.is_empty(), "its index is damaged");
        for record in records {
            let block = u64_at(record, 0);
            let entry = Entry { offset: u64_at(record, 8), length: u32_at(record, 16), checksum: u32_at(record, 20) };
            let inside = entry.offset.checked_add(entry.length.into()).is_some_and(|end| end <= file_length);
            let sound = block < header.size.div_ceil(BLOCK as u64)
                && (1..=BLOCK as u32).contains(&entry.length)
                && entry.offset >= DATA_START;
            ensure!(inside && sound, "its index is damaged");
            index.set(block, entry);
        }
        Ok(index)
    }
}

/// A compressed disk, open for reading.
pub struct Image {
    file: File,
    header: Header,
    index: Index,
}

impl Image {
    pub fn open(path: &Path) -> Result<Self> {
        Self::read(path).with_context(|| format!("'{}' cannot be used", path.display()))
    }

    fn read(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        let mut newest: Option<Header> = None;
        for n in 0..2 {
            let mut slot = [0; SLOT];
            if length < DATA_START || read_at(&file, &mut slot, n * SLOT as u64).is_err() {
                bail!("it is not a compressed disk");
            }
            if let Some(header) = Header::decode(&slot)?
                && newest.as_ref().is_none_or(|n| header.generation > n.generation)
            {
                newest = Some(header);
            }
        }
        let header = newest.context("it is not a compressed disk, or was not completely written")?;
        let end = header.index_offset.checked_add(header.index_length);
        let sound = header.size <= MAX_SIZE
            && header.index_length <= header.size.div_ceil(BLOCK as u64) * RECORD as u64
            && end.is_some_and(|end| end <= length);
        ensure!(sound, "its header is damaged");
        let mut bytes = vec![0; header.index_length as usize];
        read_at(&file, &mut bytes, header.index_offset)?;
        ensure!(crc32fast::hash(&bytes) == header.index_checksum, "its index is damaged");
        let index = Index::decode(&bytes, &header, length)?;
        Ok(Self { file, header, index })
    }

    pub fn id(&self) -> Uuid {
        self.header.id
    }

    pub fn size(&self) -> u64 {
        self.header.size
    }

    pub fn is_zero(&self, block: u64) -> bool {
        self.index.get(block).length == 0
    }

    /// Bytes that belong to the current contents.
    pub fn live_bytes(&self) -> u64 {
        DATA_START + self.header.index_length + self.index.stored().map(|(_, e)| u64::from(e.length)).sum::<u64>()
    }

    /// Fills `out`, which has to be [`BLOCK`] long. What lies beyond the end of the disk is zero.
    pub fn read_block(&self, block: u64, out: &mut [u8]) -> io::Result<()> {
        let entry = self.index.get(block);
        if entry.length == 0 {
            out.fill(0);
            return Ok(());
        }
        let stored = self.stored(entry)?;
        if stored.len() == BLOCK {
            out.copy_from_slice(&stored);
            return Ok(());
        }
        decompress(&stored, out)
    }

    fn stored(&self, entry: Entry) -> io::Result<Vec<u8>> {
        let mut stored = vec![0; entry.length as usize];
        read_at(&self.file, &mut stored, entry.offset)?;
        if crc32fast::hash(&stored) != entry.checksum {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a block of the compressed disk is damaged"));
        }
        Ok(stored)
    }
}

/// The base 2 logarithm of the memory that a Brotli stream asks for.
fn window(stream: &[u8]) -> Option<u8> {
    let first = *stream.first()?;
    match (first & 1, first >> 1 & 7, first >> 4 & 7) {
        (0, ..) => Some(16),
        (_, 0, 0) => Some(17),
        // An extension with windows of up to 1 GiB.
        (_, 0, 1) => None,
        (_, 0, n) => Some(8 + n),
        (_, n, _) => Some(17 + n),
    }
}

fn decompress(stored: &[u8], out: &mut [u8]) -> io::Result<()> {
    if window(stored).is_none_or(|w| w > WINDOW) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a compressed block needs too much memory"));
    }
    let length = out.len();
    let mut rest = &mut *out;
    let result = brotli::BrotliDecompress(&mut &stored[..], &mut rest);
    let missing = rest.len();
    if result.is_err() || missing != 0 {
        let what = format!("a compressed block holds {} of {length} bytes", length - missing);
        return Err(io::Error::new(io::ErrorKind::InvalidData, what));
    }
    Ok(())
}

/// Goes by the name as well, because a guest decides what a raw disk begins with.
pub fn is_packed(path: &Path) -> bool {
    let begins = |file: &File, offset: u64| {
        let mut magic = [0; 8];
        read_at(file, &mut magic, offset).is_ok() && &magic == MAGIC
    };
    has_extension(path, EXTENSION)
        && path.is_file()
        && File::open(path).is_ok_and(|f| begins(&f, 0) || begins(&f, SLOT as u64))
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

/// The compressed disks that `folder` has something to do with.
#[derive(Default)]
struct Known {
    /// Those that machines use. Linked clones use the ones of the machine they came from.
    used: BTreeSet<PathBuf>,
    /// Everything else, such as copies.
    other: Vec<PathBuf>,
    /// Those that disks of machines belong to, whether they are there or not.
    needed: BTreeSet<Uuid>,
    /// There is a disk that is damaged so badly that nobody knows what it belongs to.
    unclear: bool,
}

impl Known {
    fn of(folder: &Path) -> Self {
        let mut known = Self::default();
        let Ok(entries) = std::fs::read_dir(folder) else { return known };
        for path in entries.flatten().map(|e| e.path()) {
            if has_extension(&path, EXTENSION) {
                known.other.push(path);
            } else if has_extension(&path, crate::model::CONFIG_EXTENSION)
                && let Ok(config) = crate::model::VmConfig::load(&path)
            {
                let snapshots = config.snapshots.items.iter().flat_map(|s| &s.config.disks);
                for disk in config.disks.iter().chain(snapshots) {
                    let Some(name) = &disk.compressed else { continue };
                    let path = folder.join(name);
                    if path.is_file() {
                        known.used.insert(path);
                    }
                    match crate::image::lowest_overlay(folder, &disk.file) {
                        Ok(lowest) => known.needed.extend(lowest.and_then(|(_, address)| server::id_in(&address))),
                        Err(e) => known.unclear |= e.kind() != io::ErrorKind::NotFound,
                    }
                }
            }
        }
        known.other.retain(|p| !known.used.contains(p));
        known
    }

    fn is_empty(&self) -> bool {
        self.used.is_empty() && self.other.is_empty()
    }

    /// The disk with this identity. A copy has the same one, and must never be taken for the disk in use.
    fn find(&self, id: Uuid) -> Option<(PathBuf, Image)> {
        let only = |paths: &mut dyn Iterator<Item = &PathBuf>| {
            let mut matches = paths.filter_map(|p| Some((p, Image::open(p).ok().filter(|i| i.id() == id)?)));
            let first = matches.next();
            let several = first.is_some() && matches.next().is_some();
            (first.map(|(path, image)| (path.clone(), image)), several)
        };
        let (used, several) = only(&mut self.used.iter());
        if used.is_some() {
            return used.filter(|_| !several);
        }
        // What is left would be an older copy of one that is damaged, replaced or not there.
        if self.unclear || self.needed.contains(&id) {
            return None;
        }
        let (other, several) = only(&mut self.other.iter());
        other.filter(|_| !several)
    }
}

#[cfg(unix)]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buffer, offset)
}

#[cfg(unix)]
fn write_at(file: &File, buffer: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buffer, offset)
}

#[cfg(windows)]
fn read_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(file, buffer, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => (buffer, offset) = (&mut buffer[n..], offset + n as u64),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn write_at(file: &File, mut buffer: &[u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        match std::os::windows::fs::FileExt::seek_write(file, buffer, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => (buffer, offset) = (&buffer[n..], offset + n as u64),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
