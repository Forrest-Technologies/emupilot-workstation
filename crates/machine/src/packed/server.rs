//! Lets QEMU read compressed disks.
//!
//! The overlay on top of a compressed disk names it as `nbd+unix:///ID?socket=emupilot.sock`. QEMU and its tools
//! run in the folder of the virtual machine, so the socket is found there wherever the folder is moved. One
//! server per folder answers for all of its compressed disks, and leaves once nobody has used it for a while.
//!
//! The desktop app runs the server as a process of its own, because virtual machines go on when it is closed.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use super::nbd::{self, Export};
use super::{BLOCK, Image, Known};
use crate::net::{Listener, Stream};

pub const SOCKET: &str = "emupilot.sock";
/// Argument that turns [`PROGRAM`] into a server for the folder that follows.
pub const ARGUMENT: &str = "--disk-server";
/// The executable to run as the server. Without it, a thread of this process takes its place.
pub static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

const READY: &str = "ready";
const IDLE_EXIT: Duration = Duration::from_secs(10);
/// Decompressed blocks that are kept for each disk, 64 MiB.
const CACHED: usize = 512;
const AHEAD: u64 = 4;

/// How overlays refer to a compressed disk.
pub fn address(id: Uuid) -> String {
    format!("nbd+unix:///{}?socket={SOCKET}", id.simple())
}

/// The compressed disk that an overlay in `folder` refers to.
pub fn resolve(folder: &Path, backing: &str) -> Option<PathBuf> {
    Known::of(folder).find(id_in(backing)?).map(|(path, _)| path)
}

/// The identity of the compressed disk with this address, if it is one.
pub(super) fn id_in(address: &str) -> Option<Uuid> {
    let name = address.strip_prefix("nbd+unix:///")?.strip_suffix(&format!("?socket={SOCKET}"))?;
    Uuid::try_parse(name).ok()
}

pub fn is_address(backing: &str) -> bool {
    id_in(backing).is_some()
}

fn find(folder: &Path, name: &str) -> Option<(PathBuf, Image)> {
    Known::of(folder).find(Uuid::parse_str(name).ok()?)
}

/// Makes sure that QEMU can read the compressed disks of the machine in `folder`. Costs nothing without any.
pub fn ensure(folder: &Path) -> Result<()> {
    if Known::of(folder).is_empty() {
        return Ok(());
    }
    let started = match PROGRAM.get() {
        Some(program) => start_process(program, folder),
        None => start_thread(folder),
    };
    started.context(
        "The compressed disk could not be made available. The drive that holds the virtual machine has to support \
         sockets, as NTFS, APFS and ext4 do.",
    )
}

// Probe, binding, and final unlink use the same per-folder lock across processes.
fn lock_start(folder: &Path) -> Result<File> {
    #[cfg(unix)]
    let lock = File::open(folder)?;
    #[cfg(windows)]
    let lock = {
        use std::fmt::Write as _;

        use sha2::{Digest, Sha256};

        let folder = folder.canonicalize()?;
        let mut key = String::with_capacity(64);
        for byte in Sha256::digest(folder.as_os_str().as_encoded_bytes()) {
            write!(&mut key, "{byte:02x}").expect("formatting a disk server lock name");
        }
        let dir = crate::host::local_app_data().context("Missing local app data folder")?.join("EmuPilot/disk-servers");
        std::fs::create_dir_all(&dir)?;
        File::options().read(true).write(true).create(true).truncate(false).open(dir.join(key))?
    };
    lock.lock()?;
    Ok(lock)
}

fn socket_exists(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the disk server path is a link"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt;

                if !meta.file_type().is_socket() {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the disk server path is not a socket"));
                }
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether a server is listening and has sent its greeting.
fn answers(socket: &Path) -> io::Result<bool> {
    if !socket_exists(socket)? {
        return Ok(false);
    }
    let mut greeting = [0; 8];
    match Stream::connect(socket) {
        Ok(mut stream) => {
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            match stream.read_exact(&mut greeting) {
                Ok(()) => Ok(true),
                Err(e) if matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset) => {
                    Ok(false)
                }
                Err(e) => Err(e),
            }
        }
        Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => Ok(false),
        Err(e) => Err(e),
    }
}

fn start_process(program: &Path, folder: &Path) -> Result<()> {
    let mut command = Command::new(program);
    command.arg(ARGUMENT).arg(folder).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        let flags = crate::host::CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        std::os::windows::process::CommandExt::creation_flags(&mut command, flags);
    }
    // A guest needs the server for as long as it runs, also when the terminal interrupts this process.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().with_context(|| format!("starting {}", program.display()))?;
    let mut answer = String::new();
    if let Err(error) = BufReader::new(child.stdout.take().unwrap()).read_line(&mut answer) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("reading the disk server greeting");
    }
    // It leaves on its own. Waiting for that keeps no dead process around.
    std::thread::spawn(move || child.wait());
    match answer.trim_end() {
        READY => Ok(()),
        "" => bail!("the disk server ended without an explanation"),
        problem => bail!("{problem}"),
    }
}

fn start_thread(folder: &Path) -> Result<()> {
    let _starting = lock_start(folder)?;
    let near = Near::new(folder)?;
    if answers(&near.socket())? {
        return Ok(());
    }
    let listener = Listener::bind(&near.socket())?;
    let folder = std::path::absolute(folder)?;
    std::thread::Builder::new().name("disk-server".into()).spawn(move || serve(listener, &folder, near))?;
    Ok(())
}

/// Serves `folder` as a process of its own, and says on standard output when it is ready.
pub fn run(folder: &Path) -> Result<()> {
    let folder = &std::path::absolute(folder)?;
    let start = || -> Result<Option<Listener>> {
        let _starting = lock_start(folder)?;
        // The path of a socket is short, but it may be relative.
        std::env::set_current_dir(folder)?;
        let socket = Path::new(SOCKET);
        let listener =
            answers(socket).and_then(|running| if running { Ok(None) } else { Listener::bind(socket).map(Some) });
        // Windows cannot delete a folder that a process works in.
        let _ = std::env::set_current_dir(std::env::temp_dir());
        listener.context("opening the disk server socket")
    };
    let started = start();
    let answer = started.as_ref().map_or_else(|e| format!("{e:#}").replace(['\r', '\n'], " "), |_| READY.to_owned());
    let mut out = io::stdout();
    writeln!(out, "{answer}")?;
    out.flush()?;
    if let Some(listener) = started? {
        serve(listener, folder, Near { folder: folder.clone(), link: false });
    }
    Ok(())
}

/// Ends the server of `folder`, so that the folder can be deleted. Returns whether there was one.
pub fn dismiss(folder: &Path) -> bool {
    let Ok(_starting) = lock_start(folder) else { return false };
    let socket = folder.join(SOCKET);
    socket_exists(&socket).is_ok_and(|exists| exists) && std::fs::remove_file(socket).is_ok()
}

/// A path to a folder that is short enough for a socket.
struct Near {
    folder: PathBuf,
    link: bool,
}

impl Near {
    fn new(folder: &Path) -> Result<Self> {
        let folder = std::path::absolute(folder)?;
        if folder.join(SOCKET).as_os_str().len() <= crate::net::MAX_SOCKET_PATH {
            return Ok(Self { folder, link: false });
        }
        #[cfg(unix)]
        {
            let link = std::env::temp_dir().join(format!("ep-{}", &Uuid::new_v4().simple().to_string()[..12]));
            std::os::unix::fs::symlink(&folder, &link)?;
            Ok(Self { folder: link, link: true })
        }
        #[cfg(windows)]
        bail!("the path of the folder is too long")
    }

    fn socket(&self) -> PathBuf {
        self.folder.join(SOCKET)
    }
}

impl Drop for Near {
    fn drop(&mut self) {
        if self.link {
            let _ = std::fs::remove_file(&self.folder);
        }
    }
}

fn serve(listener: Listener, folder: &Path, near: Near) {
    // `exists` would follow the socket, which Windows cannot do. Another server may have made a new one since.
    let made = || std::fs::symlink_metadata(near.socket()).and_then(|m| m.modified()).ok();
    let socket = made();
    let clients = Arc::new(AtomicUsize::new(0));
    // Clients open the same disk several times, which can then share what is decompressed.
    let open: Arc<Mutex<HashMap<String, std::sync::Weak<Cached>>>> = Arc::default();
    let mut last_used = Instant::now();
    loop {
        match listener.accept(Duration::from_millis(500)) {
            Ok(stream) => {
                last_used = Instant::now();
                clients.fetch_add(1, Ordering::SeqCst);
                let (clients, folder, open) = (clients.clone(), folder.to_owned(), open.clone());
                let count = clients.clone();
                let started = std::thread::Builder::new().spawn(move || {
                    let _ = nbd::serve(stream, &|name| {
                        let mut open = open.lock().unwrap();
                        if let Some(image) = open.get(name).and_then(std::sync::Weak::upgrade) {
                            return Some(image);
                        }
                        let image = Arc::new(Cached::new(find(&folder, name)?.1));
                        open.insert(name.to_owned(), Arc::downgrade(&image));
                        Some(image)
                    });
                    clients.fetch_sub(1, Ordering::SeqCst);
                });
                if started.is_err() {
                    count.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) => {
                // A client that is already gone, for example. Guests still need the server.
                if e.kind() != io::ErrorKind::TimedOut {
                    std::thread::sleep(Duration::from_millis(100));
                }
                let busy = clients.load(Ordering::SeqCst) > 0;
                if busy {
                    last_used = Instant::now();
                }
                if !busy && (made().is_none_or(|m| Some(m) != socket) || last_used.elapsed() >= IDLE_EXIT) {
                    break;
                }
            }
        }
    }
    // Close before waiting for the startup lock so a new probe sees a stopped listener.
    drop(listener);
    if let Ok(_starting) = lock_start(folder)
        && socket.is_some()
        && made() == socket
        && socket_exists(&near.socket()).is_ok_and(|exists| exists)
    {
        let _ = std::fs::remove_file(near.socket());
    }
}

/// One export on a socket of its own, for as long as a single tool needs it.
pub struct Private {
    socket: PathBuf,
    name: String,
    stop: Arc<AtomicBool>,
}

impl Private {
    pub fn new(export: Arc<dyn Export>) -> Result<Self> {
        let name = Uuid::new_v4().simple().to_string();
        let socket = std::env::temp_dir().join(format!("ep-{}.sock", &name[..12]));
        let listener = Listener::bind(&socket).with_context(|| format!("creating {}", socket.display()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, expected) = (stop.clone(), name.clone());
        std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let stream = match listener.accept(Duration::from_millis(200)) {
                    Ok(stream) => stream,
                    Err(e) => {
                        if e.kind() != io::ErrorKind::TimedOut {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        continue;
                    }
                };
                let (export, expected) = (export.clone(), expected.clone());
                std::thread::spawn(move || {
                    nbd::serve_private(stream, &|name| (name == expected).then(|| export.clone()))
                });
            }
        });
        Ok(Self { socket, name, stop })
    }

    pub fn address(&self) -> String {
        let mut path = String::new();
        for byte in self.socket.to_string_lossy().replace('\\', "/").bytes() {
            match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => path.push(byte.into()),
                _ => path += &format!("%{byte:02X}"),
            }
        }
        format!("nbd+unix:///{}?socket={path}", self.name)
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.socket);
    }
}

type Block = Arc<OnceLock<Option<Box<[u8]>>>>;

/// A compressed disk with the blocks that were used last.
pub struct Cached {
    image: Image,
    blocks: Mutex<Recent>,
}

#[derive(Default)]
struct Recent {
    blocks: HashMap<u64, (Block, u64)>,
    clock: u64,
}

impl Cached {
    pub fn new(image: Image) -> Self {
        Self { image, blocks: Mutex::default() }
    }

    /// The contents of a block. When several clients want the same one, the first decompresses it for all.
    fn block(&self, number: u64) -> io::Result<Block> {
        let block = {
            let mut recent = self.blocks.lock().unwrap();
            recent.clock += 1;
            let clock = recent.clock;
            if recent.blocks.len() >= CACHED && !recent.blocks.contains_key(&number) {
                let oldest = recent.blocks.iter().min_by_key(|(_, (_, used))| *used).map(|(n, _)| *n);
                oldest.map(|n| recent.blocks.remove(&n));
            }
            let entry = recent.blocks.entry(number).or_default();
            entry.1 = clock;
            entry.0.clone()
        };
        let mut problem = None;
        let contents = block.get_or_init(|| {
            let mut data = vec![0; BLOCK].into_boxed_slice();
            self.image.read_block(number, &mut data).map_err(|e| problem = Some(e)).ok().map(|()| data)
        });
        if contents.is_none() {
            // The next attempt reads the file again.
            self.blocks.lock().unwrap().blocks.remove(&number);
            return Err(problem.unwrap_or_else(|| io::ErrorKind::InvalidData.into()));
        }
        Ok(block)
    }

    fn has(&self, number: u64) -> bool {
        self.blocks.lock().unwrap().blocks.contains_key(&number)
    }
}

impl Export for Cached {
    fn size(&self) -> u64 {
        self.image.size()
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let (mut number, mut within, mut rest) = (offset / BLOCK as u64, (offset % BLOCK as u64) as usize, buffer);
        while !rest.is_empty() {
            let (part, more) = rest.split_at_mut(rest.len().min(BLOCK - within));
            if self.image.is_zero(number) {
                part.fill(0);
            } else {
                let block = self.block(number)?;
                let contents = block.get().and_then(Option::as_ref).expect("the block was just read");
                part.copy_from_slice(&contents[within..within + part.len()]);
            }
            (number, within, rest) = (number + 1, 0, more);
        }
        Ok(())
    }

    fn stretches(&self, offset: u64, length: u32) -> Vec<(u32, bool)> {
        let end = offset + u64::from(length);
        let mut stretches: Vec<(u32, bool)> = Vec::new();
        let mut at = offset;
        while at < end {
            let number = at / BLOCK as u64;
            let next = ((number + 1) * BLOCK as u64).min(end);
            let (part, empty) = ((next - at) as u32, self.image.is_zero(number));
            match stretches.last_mut() {
                Some((length, last)) if *last == empty => *length += part,
                _ => stretches.push((part, empty)),
            }
            at = next;
        }
        stretches
    }

    fn read_ahead(&self, end: u64) {
        let next = end.div_ceil(BLOCK as u64);
        if next < 2 || !self.has(next - 1) || !self.has(next - 2) {
            return;
        }
        for number in (next..next + AHEAD).take_while(|n| n * (BLOCK as u64) < self.size()) {
            if !self.image.is_zero(number) && !self.has(number) {
                let _ = self.block(number);
            }
        }
    }
}
