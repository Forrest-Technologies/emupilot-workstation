//! Compresses blocks with a bounded worker pool and adds them to a compressed disk.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{Context, Result, anyhow, ensure};
use uuid::Uuid;

use crate::image::ImageStage;

use super::{
    BLOCK, DATA_START, Entry, Header, Image, Index, MAX_SIZE, SLOT, WINDOW, background_thread, decompress, slot,
    write_at,
};

/// Beyond this, Brotli takes several times as long to save another percent.
const QUALITY: i32 = 5;
const MAX_WORKERS: usize = 2;

type Stored = Vec<(u64, Entry)>;

/// Nothing changes for readers of the file until [`Writer::commit`].
pub struct Writer {
    shared: Arc<Shared>,
    blocks: Option<SyncSender<(u64, Vec<u8>)>>,
    workers: Vec<JoinHandle<Stored>>,
    header: Header,
    index: Index,
    /// Where the new contents begin, until they may be in use.
    start: Option<u64>,
}

struct Shared {
    file: File,
    end: AtomicU64,
    problem: Mutex<Option<io::Error>>,
}

impl Writer {
    pub fn create(path: &Path, size: u64) -> Result<Self> {
        ensure!(size <= MAX_SIZE, "The disk is too large to be compressed.");
        let file = File::options().read(true).write(true).create_new(true).open(path);
        let file = file.with_context(|| format!("creating {}", path.display()))?;
        write_at(&file, &[0; 2 * SLOT], 0)?;
        let id = Uuid::new_v4();
        let header = Header { id, generation: 0, size, index_offset: 0, index_length: 0, index_checksum: 0 };
        Ok(Self::start(file, header, Index::default(), DATA_START))
    }

    /// Continues an existing disk. What the current contents need is not touched.
    pub fn append(path: &Path, size: u64) -> Result<Self> {
        // Whoever made the folder decides where a link leads.
        ensure!(!std::fs::symlink_metadata(path)?.is_symlink(), "'{}' is a link.", path.display());
        let image = Image::open(path)?;
        ensure!((image.size()..=MAX_SIZE).contains(&size), "A compressed disk cannot shrink.");
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        // An interrupted attempt may have left something behind, which is written over.
        let blocks = image.index.stored().map(|(_, e)| e.offset + u64::from(e.length)).max();
        let end = blocks.unwrap_or(DATA_START).max(image.header.index_offset + image.header.index_length);
        let header = Header { size, ..image.header };
        Ok(Self::start(file, header, image.index, end))
    }

    fn start(file: File, header: Header, index: Index, end: u64) -> Self {
        let count = std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).clamp(1, MAX_WORKERS));
        let (blocks, queue) = sync_channel(count * 2);
        let queue = Arc::new(Mutex::new(queue));
        let shared = Arc::new(Shared { file, end: AtomicU64::new(end), problem: Mutex::default() });
        let workers = (0..count).map(|_| {
            let (queue, shared) = (queue.clone(), shared.clone());
            std::thread::spawn(move || {
                background_thread();
                shared.work(&queue)
            })
        });
        Self { workers: workers.collect(), shared, blocks: Some(blocks), header, index, start: Some(end) }
    }

    pub fn size(&self) -> u64 {
        self.header.size
    }

    /// Queues the new contents of a block, waiting while the processors are busy.
    pub fn put(&self, block: u64, data: Vec<u8>) -> io::Result<()> {
        debug_assert_eq!(data.len(), BLOCK);
        if let Some(problem) = &*self.shared.problem.lock().unwrap() {
            return Err(io::Error::new(problem.kind(), problem.to_string()));
        }
        let queue = self.blocks.as_ref().expect("the queue is open until the writer is finished");
        queue.send((block, data)).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    /// Makes the new contents the current ones.
    pub fn commit(mut self) -> Result<()> {
        self.blocks = None;
        for worker in self.workers.drain(..) {
            let stored = worker.join().map_err(|_| anyhow!("compressing failed unexpectedly"))?;
            stored.into_iter().for_each(|(block, entry)| self.index.set(block, entry));
        }
        let problem = self.shared.problem.lock().unwrap().take();
        if let Some(problem) = problem {
            return Err(problem).context("writing the compressed disk");
        }
        let bytes = self.index.encode();
        self.header.generation = self.header.generation.checked_add(1).context("the file is damaged")?;
        self.header.index_offset = self.shared.end.load(Ordering::SeqCst);
        self.header.index_length = bytes.len() as u64;
        self.header.index_checksum = crc32fast::hash(&bytes);
        let file = &self.shared.file;
        write_at(file, &bytes, self.header.index_offset)?;
        file.set_len(self.header.index_offset + self.header.index_length)?;
        // The header may only reach the disk after everything it refers to.
        file.sync_all()?;
        self.start = None;
        write_at(file, &self.header.encode(), slot(self.header.generation))?;
        file.sync_all()?;
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.blocks = None;
        // Nobody is interested in what is still in the queue.
        self.shared.problem.lock().unwrap().get_or_insert_with(|| io::ErrorKind::Interrupted.into());
        self.workers.drain(..).for_each(|w| drop(w.join()));
        // The drive may be full, which is why this ended.
        if let Some(start) = self.start {
            let _ = self.shared.file.set_len(start);
        }
    }
}

impl Shared {
    fn work(&self, queue: &Mutex<Receiver<(u64, Vec<u8>)>>) -> Stored {
        let mut stored = Vec::new();
        let mut check = vec![0; BLOCK];
        loop {
            let next = queue.lock().unwrap().recv();
            let Ok((block, data)) = next else { return stored };
            if self.problem.lock().unwrap().is_some() {
                continue;
            }
            match self.store(&data, &mut check) {
                Ok(entry) => stored.push((block, entry)),
                Err(e) => *self.problem.lock().unwrap() = Some(e),
            }
        }
    }

    fn store(&self, data: &[u8], check: &mut [u8]) -> io::Result<Entry> {
        if is_zero(data) {
            return Ok(Entry::default());
        }
        let compressed = compress(data)?;
        // The original is deleted afterwards, so nobody could tell later that this went wrong.
        let sound = compressed.len() < BLOCK && decompress(&compressed, check).is_ok() && check == data;
        let bytes = if sound { &compressed } else { data };
        let offset = self.end.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        write_at(&self.file, bytes, offset)?;
        Ok(Entry { offset, length: bytes.len() as u32, checksum: crc32fast::hash(bytes) })
    }
}

fn compress(data: &[u8]) -> io::Result<Vec<u8>> {
    let parameters = brotli::enc::BrotliEncoderParams {
        quality: QUALITY,
        lgwin: WINDOW.into(),
        size_hint: data.len(),
        ..Default::default()
    };
    let mut compressed = Vec::with_capacity(BLOCK / 2);
    brotli::BrotliCompress(&mut &data[..], &mut compressed, &parameters)?;
    Ok(compressed)
}

fn is_zero(data: &[u8]) -> bool {
    let (words, rest) = data.as_chunks::<16>();
    words.iter().all(|w| u128::from_ne_bytes(*w) == 0) && rest.iter().all(|b| *b == 0)
}

/// Copies a disk without what earlier contents left behind. The blocks stay as they are, so this only takes as
/// long as copying a file. The copy replaces the original at the end.
pub fn tidy(path: &Path, cancelled: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    let stage = ImageStage::new(folder)?;
    let target = stage.file();
    let copy = || -> Result<()> {
        let image = Image::open(path)?;
        let mut writer = Writer::create(&target, image.size())?;
        writer.header.id = image.id();
        let total = image.live_bytes() as f32;
        for (block, entry) in image.index.stored() {
            ensure!(!cancelled.load(Ordering::Relaxed), "cancelled");
            let bytes = image.stored(entry)?;
            let offset = writer.shared.end.fetch_add(bytes.len() as u64, Ordering::SeqCst);
            write_at(&writer.shared.file, &bytes, offset)?;
            writer.index.set(block, Entry { offset, ..entry });
            progress(offset as f32 / total * 100.0);
        }
        writer.commit()
    };
    copy()?;
    ensure!(!cancelled.load(Ordering::Relaxed), "cancelled");
    Ok(std::fs::rename(&target, path)?)
}
