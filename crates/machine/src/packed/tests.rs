use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::nbd::Export;
use super::server::{self, Cached};
use super::sink::{Below, Sink};
use super::writer::{Writer, tidy};
use super::*;
use crate::net::Stream;

const B: u64 = BLOCK as u64;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ep-packed-{}", &Uuid::new_v4().simple().to_string()[..8]));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(seed: u64) -> Vec<u8> {
    let mut data: Vec<u8> = (0..).flat_map(|n: u64| format!("{seed} says {n}. ").into_bytes()).take(BLOCK).collect();
    data[0] = 1;
    data
}

fn noise(seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let step = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    };
    std::iter::repeat_with(step).take(BLOCK).collect()
}

fn write(path: &Path, size: u64, blocks: &[(u64, Vec<u8>)]) {
    let writer = Writer::create(path, size).unwrap();
    blocks.iter().for_each(|(n, data)| writer.put(*n, data.clone()).unwrap());
    writer.commit().unwrap();
}

fn block(image: &Image, number: u64) -> Vec<u8> {
    let mut data = vec![0xAA; BLOCK];
    image.read_block(number, &mut data).unwrap();
    data
}

fn change(path: &Path, offset: u64, bytes: &[u8]) {
    write_at(&File::options().write(true).open(path).unwrap(), bytes, offset).unwrap();
}

#[test]
fn every_kind_of_block_reads_back() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    // The last group of a large disk is far away from the first.
    let far = 5 * GROUP as u64 + 3;
    write(&path, (far + 1) * B, &[(0, text(1)), (1, vec![0; BLOCK]), (2, noise(2)), (far, text(3))]);
    let image = Image::open(&path).unwrap();
    assert_eq!(image.size(), (far + 1) * B);
    assert!(block(&image, 0) == text(1) && block(&image, 2) == noise(2) && block(&image, far) == text(3));
    assert!(image.is_zero(1) && image.is_zero(700) && block(&image, 1).iter().all(|b| *b == 0));
    let length = std::fs::metadata(&path).unwrap().len();
    assert!(length < 2 * B, "text should be small and noise not grow: {length}");
    assert_eq!(length, image.live_bytes());
    assert!(is_packed(&path) && !is_packed(&folder.0));
    let raw = folder.file("a.raw");
    std::fs::copy(&path, &raw).unwrap();
    assert!(!is_packed(&raw), "a guest may have written this");
}

#[test]
fn an_interrupted_change_leaves_the_old_contents() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    write(&path, 4 * B, &[(0, text(1)), (1, noise(1))]);
    let writer = Writer::append(&path, 4 * B).unwrap();
    writer.put(0, text(2)).unwrap();
    writer.put(3, noise(3)).unwrap();
    let before = std::fs::metadata(&path).unwrap().len();
    drop(writer);
    let image = Image::open(&path).unwrap();
    assert!(block(&image, 0) == text(1) && block(&image, 1) == noise(1) && image.is_zero(3));
    assert!(before >= image.live_bytes() && std::fs::metadata(&path).unwrap().len() == image.live_bytes());

    // The next one writes over what was left behind, and completes.
    let writer = Writer::append(&path, 6 * B).unwrap();
    writer.put(0, text(4)).unwrap();
    writer.put(1, vec![0; BLOCK]).unwrap();
    writer.commit().unwrap();
    let image = Image::open(&path).unwrap();
    assert_eq!((image.size(), image.header.generation), (6 * B, 2));
    assert!(block(&image, 0) == text(4) && image.is_zero(1));

    // A header that only got there in part does not count, and what it replaces is still complete.
    change(&path, slot(2) + 40, &[0xFF; 8]);
    let image = Image::open(&path).unwrap();
    assert_eq!((image.size(), image.header.generation), (4 * B, 1));
    assert!(block(&image, 0) == text(1) && block(&image, 1) == noise(1));
}

#[test]
fn tidying_drops_what_is_no_longer_used() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    write(&path, 4 * B, &[(0, noise(1)), (1, noise(2)), (2, text(3))]);
    let writer = Writer::append(&path, 4 * B).unwrap();
    writer.put(0, noise(9)).unwrap();
    writer.put(1, vec![0; BLOCK]).unwrap();
    writer.commit().unwrap();
    let (before, id) = (std::fs::metadata(&path).unwrap().len(), Image::open(&path).unwrap().id());
    let data = std::fs::read(&path).unwrap();
    let cancelled = AtomicBool::new(false);
    assert!(tidy(&path, &cancelled, &|_| cancelled.store(true, Ordering::Relaxed)).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), data);
    tidy(&path, &AtomicBool::new(false), &|_| {}).unwrap();
    let image = Image::open(&path).unwrap();
    let after = std::fs::metadata(&path).unwrap().len();
    assert!(after + 2 * B <= before && after == image.live_bytes(), "{before} {after}");
    assert_eq!(image.id(), id, "overlays refer to it");
    assert!(block(&image, 0) == noise(9) && image.is_zero(1) && block(&image, 2) == text(3));
    assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 1);
}

#[test]
fn damage_is_reported() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    write(&path, 2 * B, &[(0, text(1)), (1, noise(1))]);
    let good = std::fs::read(&path).unwrap();

    change(&path, DATA_START + 40, &[0xFF, 0, 0xFF]);
    let image = Image::open(&path).unwrap();
    let mut data = vec![0; BLOCK];
    assert!((0..2).any(|n| image.read_block(n, &mut data).is_err()));

    // Nothing a file contains may do more than fail.
    for (n, step) in noise(5).chunks(4).take(400).enumerate() {
        let mut bad = good.clone();
        let near_headers = u64::from(u32_at(step, 0)) as usize % if n % 2 == 0 { HEADER } else { bad.len() };
        bad[near_headers] ^= step[3] | 1;
        if n % 5 == 0 {
            bad.truncate(good.len() * (n + 1) / 401);
        }
        std::fs::write(&path, &bad).unwrap();
        if let Ok(image) = Image::open(&path) {
            (0..2).for_each(|n| drop(image.read_block(n, &mut data)));
        }
    }
    for text in ["", "short", &"x".repeat(20_000)] {
        std::fs::write(&path, text).unwrap();
        assert!(Image::open(&path).is_err());
    }
}

#[test]
fn a_sink_keeps_what_is_not_replaced() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    write(&path, 4 * B, &[(0, noise(1)), (1, noise(2)), (2, noise(3)), (3, noise(4))]);
    let image = Image::open(&path).unwrap();
    let untouched = image.index.get(3);
    // The middle of block 0 is written, its end and the start of block 1 are cleared, and so is all of block 2.
    let replaced = vec![B / 4..B / 2, B - 512..B + 512, 2 * B..3 * B];
    let writer = Writer::append(&path, 4 * B).unwrap();
    let sink = Sink::new(writer, Some(Below { image, replaced }), Arc::default());
    sink.write(B / 4, &[7; BLOCK / 4]).unwrap();
    sink.finish().unwrap();

    let image = Image::open(&path).unwrap();
    let (mut first, mut second) = (noise(1), noise(2));
    first[BLOCK / 4..BLOCK / 2].fill(7);
    first[BLOCK - 512..].fill(0);
    second[..512].fill(0);
    assert!(block(&image, 0) == first && block(&image, 1) == second && image.is_zero(2));
    assert_eq!(image.index.get(3), untouched, "it was not even read");
}

#[test]
fn a_sink_takes_pieces_in_order_only() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    let sink = Sink::new(Writer::create(&path, 8 * B).unwrap(), None, Arc::default());
    let long: Vec<u8> = [noise(1), noise(2), noise(3)].concat();
    sink.write(B / 2, &long[..BLOCK / 2]).unwrap();
    sink.write(B, &long[BLOCK / 2..]).unwrap();
    sink.write(5 * B + 4096, &[1; 4096]).unwrap();
    assert!(sink.write(B, &[1; 512]).is_err());
    assert!(sink.problem().unwrap().contains("in order"));
    sink.finish().unwrap();
    let image = Image::open(&path).unwrap();
    let mut all = vec![0; BLOCK / 2];
    all.extend(&long);
    all.resize(4 * BLOCK, 0);
    let read: Vec<u8> = (0..4).flat_map(|n| block(&image, n)).collect();
    assert!(read == all);
    assert_eq!(block(&image, 5).iter().map(|b| *b as usize).sum::<usize>(), 4096);

    let cancelled = Arc::new(AtomicBool::new(false));
    let sink = Sink::new(Writer::append(&path, 8 * B).unwrap(), None, cancelled.clone());
    sink.write(0, &noise(8)).unwrap();
    cancelled.store(true, Ordering::Relaxed);
    assert!(sink.write(B, &noise(8)).is_err());
    assert!(sink.finish().is_err());
    drop(sink);
    assert!(block(&Image::open(&path).unwrap(), 0) == all[..BLOCK]);
}

#[test]
fn an_abandoned_sink_leaves_the_file_alone() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    write(&path, 64 * B, &[(0, noise(1))]);
    let good = std::fs::read(&path).unwrap();
    // Another thread still has the sink, like the connection of a tool that was cancelled.
    let sink = Arc::new(Sink::new(Writer::append(&path, 64 * B).unwrap(), None, Arc::default()));
    (0..40).for_each(|n| sink.write(n * B, &noise(n + 2)).unwrap());
    let other = sink.clone();
    sink.abandon();
    assert!(std::fs::read(&path).unwrap() == good);
    assert!(other.write(50 * B, &noise(3)).is_err() && other.finish().is_err());
    assert!(std::fs::read(&path).unwrap() == good);
}

#[test]
fn blocks_cannot_ask_for_more_memory_than_the_writer_uses() {
    let mut out = vec![0; BLOCK];
    let stream = |window: i32| {
        let parameters = brotli::enc::BrotliEncoderParams { quality: 5, lgwin: window, ..Default::default() };
        let mut stream = Vec::new();
        brotli::BrotliCompress(&mut &text(1)[..], &mut stream, &parameters).unwrap();
        stream
    };
    for size in [10, 16, 17, 18, 22, 24] {
        let stream = stream(size);
        assert_eq!(window(&stream), Some(size as u8));
        assert_eq!(decompress(&stream, &mut out).is_ok(), size <= 18, "{size}");
    }
    assert_eq!(window(&[0b0001_0001]), None);
}

#[test]
fn a_copy_is_never_taken_for_the_disk_in_use() {
    let folder = Folder::new();
    let path = folder.file("m.brimg");
    write(&path, B, &[(0, noise(1))]);
    let id = Image::open(&path).unwrap().id();
    std::fs::copy(&path, folder.file("a.brimg")).unwrap();
    assert!(Known::of(&folder.0).find(id).is_none(), "nothing tells them apart");
    std::fs::copy(&path, folder.file("z.brimg")).unwrap();
    let mut known = Known::of(&folder.0);
    known.other.retain(|p| *p != path);
    known.used.insert(path.clone());
    assert_eq!(known.find(id).unwrap().0, path);
    known.used.extend(known.other.pop());
    assert!(known.find(id).is_none());
}

/// Speaks just enough of the protocol to test the server.
struct Client(Stream);

impl Client {
    fn new(mut stream: Stream) -> Self {
        let mut greeting = [0; 18];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting[..16], b"NBDMAGICIHAVEOPT");
        stream.write_all(&3u32.to_be_bytes()).unwrap();
        Self(stream)
    }

    fn option(&mut self, option: u32, data: &[u8]) -> Vec<(u32, Vec<u8>)> {
        let head = [&b"IHAVEOPT"[..], &option.to_be_bytes(), &(data.len() as u32).to_be_bytes(), data].concat();
        self.0.write_all(&head).unwrap();
        let mut replies = Vec::new();
        loop {
            let mut head = [0; 20];
            self.0.read_exact(&mut head).unwrap();
            let kind = u32::from_be_bytes(head[12..16].try_into().unwrap());
            let mut payload = vec![0; u32::from_be_bytes(head[16..].try_into().unwrap()) as usize];
            self.0.read_exact(&mut payload).unwrap();
            replies.push((kind, payload));
            if kind == 1 || kind >> 31 == 1 {
                return replies;
            }
        }
    }

    fn go(&mut self, name: &str) -> Vec<(u32, Vec<u8>)> {
        self.option(7, &[&(name.len() as u32).to_be_bytes(), name.as_bytes(), &[0, 0]].concat())
    }

    fn request(&mut self, command: u16, offset: u64, length: u32, data: &[u8]) {
        let head = [&[0x25, 0x60, 0x95, 0x13, 0, 0][..], &command.to_be_bytes(), &[9; 8], &offset.to_be_bytes()];
        self.0.write_all(&[&head.concat()[..], &length.to_be_bytes(), data].concat()).unwrap();
    }

    /// Kind and payload of a structured reply, or the error of a simple one.
    fn reply(&mut self) -> std::result::Result<(u16, Vec<u8>), u32> {
        let mut head = [0; 16];
        self.0.read_exact(&mut head).unwrap();
        if head[..4] == [0x67, 0x44, 0x66, 0x98] {
            return Err(u32::from_be_bytes(head[4..8].try_into().unwrap()));
        }
        assert_eq!(head[..4], [0x66, 0x8e, 0x33, 0xef]);
        let mut length = [0; 4];
        self.0.read_exact(&mut length).unwrap();
        let mut payload = vec![0; u32::from_be_bytes(length) as usize];
        self.0.read_exact(&mut payload).unwrap();
        Ok((u16::from_be_bytes([head[6], head[7]]), payload))
    }
}

#[test]
fn answers_like_a_block_device() {
    let folder = Folder::new();
    let path = folder.file("a.brimg");
    write(&path, 64 * B, &[(0, noise(1)), (1, noise(2)), (3, text(3))]);
    let export: Arc<dyn Export> = Arc::new(Cached::new(Image::open(&path).unwrap()));
    let (here, there) = Stream::pair().unwrap();
    let server = std::thread::spawn(move || nbd::serve(there, &|name| (name == "disk").then(|| export.clone())));
    let mut client = Client::new(here);
    assert_eq!(client.option(99, &[])[0].0, 1 << 31 | 1);
    assert_eq!(client.option(8, &[])[0].0, 1);
    let query = [&4u32.to_be_bytes()[..], b"disk", &1u32.to_be_bytes(), &15u32.to_be_bytes(), b"base:allocation"];
    assert_eq!(client.option(10, &query.concat())[0].0, 4);
    assert_eq!(client.go("other")[0].0, 1 << 31 | 6);
    let info = client.go("disk");
    assert_eq!(info[0].1[2..10], (64 * B).to_be_bytes());
    assert_eq!(info[0].1[11] & 2, 2, "read-only");

    // Across a block boundary, and from the middle of one.
    client.request(0, B - 100, 200, &[]);
    let (kind, data) = client.reply().unwrap();
    assert_eq!(kind, 1);
    assert!(data[8..108] == noise(1)[BLOCK - 100..] && data[108..] == noise(2)[..100]);
    client.request(0, 64 * B - 10, 20, &[]);
    assert_eq!(client.reply().unwrap().0, 1 << 15 | 1);
    client.request(1, 0, 4, b"evil");
    assert_eq!(client.reply(), Err(1));
    client.request(7, 512, 4 * BLOCK as u32, &[]);
    let (kind, data) = client.reply().unwrap();
    assert_eq!(kind, 5);
    let numbers: Vec<u32> = data.as_chunks::<4>().0.iter().map(|n| u32::from_be_bytes(*n)).collect();
    assert_eq!(numbers, [1, 2 * BLOCK as u32 - 512, 0, BLOCK as u32, 3, BLOCK as u32, 0, 512, 3]);
    client.request(2, 0, 0, &[]);
    server.join().unwrap().unwrap();
}

#[test]
fn a_folder_is_served_until_it_is_dismissed() {
    let folder = Folder::new();
    // Longer than the path of a socket can be, which is only possible where links are.
    let deep = if cfg!(unix) { folder.file(&"deep".repeat(30)) } else { folder.0.clone() };
    std::fs::create_dir_all(&deep).unwrap();
    server::ensure(&deep).unwrap();
    let socket = deep.join(server::SOCKET);
    assert!(std::fs::symlink_metadata(&socket).is_err(), "nothing to serve");

    let path = deep.join("a.brimg");
    write(&path, B, &[(0, noise(1))]);
    #[cfg(unix)]
    {
        std::fs::write(&socket, b"keep this file").unwrap();
        assert!(server::ensure(&deep).is_err());
        assert!(!server::dismiss(&deep));
        assert_eq!(std::fs::read(&socket).unwrap(), b"keep this file");
        std::fs::remove_file(&socket).unwrap();
    }
    std::thread::scope(|scope| {
        let starts = (0..4).map(|_| scope.spawn(|| server::ensure(&deep))).collect::<Vec<_>>();
        for start in starts {
            start.join().unwrap().unwrap();
        }
    });
    assert!(std::fs::symlink_metadata(&socket).is_ok());
    let address = server::address(Image::open(&path).unwrap().id());
    assert_eq!(server::resolve(&deep, &address), Some(path));
    assert_eq!(server::resolve(&deep, &server::address(Uuid::new_v4())), None);
    assert_eq!(server::resolve(&deep, "nbd+unix:///../a.brimg?socket=emupilot.sock"), None);

    server::dismiss(&deep);
    let deadline = Instant::now() + Duration::from_secs(5);
    let links = || {
        let entries = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten();
        entries.filter(|e| std::fs::read_link(e.path()).is_ok_and(|to| to == deep)).count()
    };
    while links() > 0 {
        assert!(Instant::now() < deadline, "the server did not leave");
        std::thread::sleep(Duration::from_millis(50));
    }
}
