//! The server side of QEMU's network block protocol, as far as QEMU itself uses it.
//!
//! See <https://github.com/NetworkBlockDevice/nbd/blob/master/doc/proto.md>.

use std::io::{self, BufReader, IoSlice, Read, Write};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};

use crate::net::Stream;

use super::background_thread;

const GREETING: &[u8; 16] = b"NBDMAGICIHAVEOPT";
const FIXED_NEWSTYLE: u16 = 1;
const NO_ZEROES: u16 = 1 << 1;
const OPTION_REPLY: u64 = 0x0003_e889_0455_65a9;
const REQUEST: u32 = 0x2560_9513;
const SIMPLE_REPLY: u32 = 0x6744_6698;
const STRUCTURED_REPLY: u32 = 0x668e_33ef;

const OPTION_ABORT: u32 = 2;
const OPTION_INFO: u32 = 6;
const OPTION_GO: u32 = 7;
const OPTION_STRUCTURED: u32 = 8;
const OPTION_SET_CONTEXT: u32 = 10;

const REPLY_ACK: u32 = 1;
const REPLY_INFO: u32 = 3;
const REPLY_CONTEXT: u32 = 4;
const REPLY_UNSUPPORTED: u32 = 1 << 31 | 1;
const REPLY_INVALID: u32 = 1 << 31 | 3;
const REPLY_UNKNOWN: u32 = 1 << 31 | 6;

const COMMAND_READ: u16 = 0;
const COMMAND_WRITE: u16 = 1;
const COMMAND_DISCONNECT: u16 = 2;
const COMMAND_FLUSH: u16 = 3;
const COMMAND_STATUS: u16 = 7;
/// The client wants to know about the first stretch only.
const ONLY_ONE: u16 = 1 << 3;

const CHUNK_DONE: u16 = 1;
const CHUNK_DATA: u16 = 1;
const CHUNK_STATUS: u16 = 5;
const CHUNK_ERROR: u16 = 1 << 15 | 1;

/// Tells which parts are empty.
const ALLOCATION: &[u8] = b"base:allocation";
const ALLOCATION_ID: u32 = 1;
const HOLE_OF_ZEROS: u32 = 3;

const MAX_PAYLOAD: u32 = 32 << 20;
const MAX_OPTION: u32 = 64 << 10;

/// A disk that clients can use.
pub trait Export: Send + Sync {
    fn size(&self) -> u64;

    fn read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()>;

    /// Lengths of the stretches that follow `offset`, and whether each is empty.
    fn stretches(&self, _offset: u64, length: u32) -> Vec<(u32, bool)> {
        vec![(length, false)]
    }

    /// What a client that reads on will probably want next, once it has read up to `end`.
    fn read_ahead(&self, _end: u64) {}

    fn is_writable(&self) -> bool {
        false
    }

    /// Writes arrive one after another, in the order in which the client sent them.
    fn write(&self, _offset: u64, _data: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

enum Job {
    Read { cookie: u64, offset: u64, length: u32 },
    Ahead(u64),
}

/// Serves one client until it leaves.
pub fn serve(stream: Stream, find: &dyn Fn(&str) -> Option<Arc<dyn Export>>) -> io::Result<()> {
    serve_with_priority(stream, find, false)
}

pub(super) fn serve_private(stream: Stream, find: &dyn Fn(&str) -> Option<Arc<dyn Export>>) -> io::Result<()> {
    background_thread();
    serve_with_priority(stream, find, true)
}

fn serve_with_priority(
    stream: Stream,
    find: &dyn Fn(&str) -> Option<Arc<dyn Export>>,
    background: bool,
) -> io::Result<()> {
    let mut reader = BufReader::with_capacity(256 << 10, stream.clone());
    let mut writer = stream.clone();
    let Some((export, structured)) = negotiate(&mut reader, &mut writer, find)? else { return Ok(()) };
    let replies = Replies { stream: Mutex::new(writer), structured };
    // Backpressure queued reads, and stop retaining work if every writer exits.
    let (jobs, queue) = sync_channel(128);
    let queue = Arc::new(Mutex::new(queue));
    let result = std::thread::scope(|scope| {
        let count = std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).clamp(1, 4));
        for _ in 0..if export.is_writable() || background { 1 } else { count } {
            let (export, queue, replies) = (&*export, queue.clone(), &replies);
            scope.spawn(move || {
                if background {
                    background_thread();
                }
                work(export, &queue, replies);
            });
        }
        drop(queue);
        let mut data = Vec::new();
        let result = loop {
            match request(&mut reader, &*export, &replies, &mut data) {
                Ok(Next::Read { cookie, offset, length }) => {
                    if jobs.send(Job::Read { cookie, offset, length }).is_err() {
                        break Err(io::ErrorKind::BrokenPipe.into());
                    }
                    let _ = jobs.try_send(Job::Ahead(offset + u64::from(length)));
                }
                Ok(Next::Continue) => {}
                Ok(Next::Stop) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        drop(jobs);
        result
    });
    stream.shutdown();
    result
}

fn work(export: &dyn Export, queue: &Mutex<Receiver<Job>>, replies: &Replies) {
    let mut buffer = Vec::new();
    loop {
        let job = queue.lock().unwrap().recv();
        match job {
            Ok(Job::Read { cookie, offset, length }) => {
                buffer.resize(length as usize, 0);
                let result = export.read(offset, &mut buffer);
                if replies.data(cookie, offset, result.map(|()| &buffer[..])).is_err() {
                    return;
                }
            }
            Ok(Job::Ahead(end)) => export.read_ahead(end),
            Err(_) => return,
        }
    }
}

enum Next {
    Read { cookie: u64, offset: u64, length: u32 },
    Continue,
    Stop,
}

fn request(reader: &mut impl Read, export: &dyn Export, replies: &Replies, data: &mut Vec<u8>) -> io::Result<Next> {
    let mut head = [0; 28];
    match reader.read_exact(&mut head) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(Next::Stop),
        other => other?,
    }
    let (flags, command) = (u16_at(&head, 4), u16_at(&head, 6));
    let (cookie, offset, length) = (u64_at(&head, 8), u64_at(&head, 16), u32_at(&head, 24));
    if u32_at(&head, 0) != REQUEST {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let inside = offset.checked_add(length.into()).is_some_and(|end| end <= export.size());
    match command {
        COMMAND_DISCONNECT => return Ok(Next::Stop),
        COMMAND_WRITE => {
            if length > MAX_PAYLOAD {
                return Err(io::ErrorKind::InvalidData.into());
            }
            data.resize(length as usize, 0);
            reader.read_exact(data)?;
            let result = if inside { export.write(offset, data) } else { Err(io::ErrorKind::InvalidInput.into()) };
            replies.simple(cookie, result)?;
        }
        COMMAND_READ if inside && length <= MAX_PAYLOAD => return Ok(Next::Read { cookie, offset, length }),
        COMMAND_READ => replies.data(cookie, offset, Err(io::ErrorKind::InvalidInput.into()))?,
        COMMAND_FLUSH => replies.simple(cookie, Ok(()))?,
        COMMAND_STATUS if inside && length > 0 && replies.structured => {
            let mut stretches = export.stretches(offset, length);
            stretches.truncate(if flags & ONLY_ONE != 0 { 1 } else { 4096 });
            replies.status(cookie, &stretches)?;
        }
        _ => replies.simple(cookie, Err(io::ErrorKind::InvalidInput.into()))?,
    }
    Ok(Next::Continue)
}

struct Replies {
    stream: Mutex<Stream>,
    structured: bool,
}

impl Replies {
    fn simple(&self, cookie: u64, result: io::Result<()>) -> io::Result<()> {
        let mut reply = [0; 16];
        reply[..4].copy_from_slice(&SIMPLE_REPLY.to_be_bytes());
        reply[4..8].copy_from_slice(&result.map_or_else(|e| error_number(&e), |()| 0).to_be_bytes());
        reply[8..].copy_from_slice(&cookie.to_be_bytes());
        self.stream.lock().unwrap().write_all(&reply)
    }

    fn data(&self, cookie: u64, offset: u64, result: io::Result<&[u8]>) -> io::Result<()> {
        match result {
            Ok(data) if self.structured => self.chunk(cookie, CHUNK_DATA, &offset.to_be_bytes(), data),
            Ok(data) => {
                let mut head = [0; 16];
                head[..4].copy_from_slice(&SIMPLE_REPLY.to_be_bytes());
                head[8..].copy_from_slice(&cookie.to_be_bytes());
                write_both(&mut *self.stream.lock().unwrap(), &head, data)
            }
            Err(e) if self.structured => {
                let mut payload = [0; 6];
                payload[..4].copy_from_slice(&error_number(&e).to_be_bytes());
                self.chunk(cookie, CHUNK_ERROR, &payload, &[])
            }
            Err(e) => self.simple(cookie, Err(e)),
        }
    }

    fn status(&self, cookie: u64, stretches: &[(u32, bool)]) -> io::Result<()> {
        let mut payload = ALLOCATION_ID.to_be_bytes().to_vec();
        for (length, empty) in stretches {
            payload.extend(length.to_be_bytes());
            payload.extend(if *empty { HOLE_OF_ZEROS } else { 0 }.to_be_bytes());
        }
        self.chunk(cookie, CHUNK_STATUS, &payload, &[])
    }

    fn chunk(&self, cookie: u64, kind: u16, payload: &[u8], data: &[u8]) -> io::Result<()> {
        let mut head = Vec::with_capacity(20 + payload.len());
        head.extend(STRUCTURED_REPLY.to_be_bytes());
        head.extend(CHUNK_DONE.to_be_bytes());
        head.extend(kind.to_be_bytes());
        head.extend(cookie.to_be_bytes());
        head.extend(((payload.len() + data.len()) as u32).to_be_bytes());
        head.extend(payload);
        write_both(&mut *self.stream.lock().unwrap(), &head, data)
    }
}

/// Sends both parts with one call when the system takes them at once.
fn write_both(stream: &mut impl Write, head: &[u8], data: &[u8]) -> io::Result<()> {
    let sent = stream.write_vectored(&[IoSlice::new(head), IoSlice::new(data)])?;
    if sent < head.len() {
        stream.write_all(&head[sent..])?;
    }
    stream.write_all(&data[sent.saturating_sub(head.len())..])
}

fn error_number(error: &io::Error) -> u32 {
    match error.kind() {
        io::ErrorKind::PermissionDenied => 1,
        io::ErrorKind::InvalidInput => 22,
        io::ErrorKind::StorageFull => 28,
        _ => 5,
    }
}

type Agreed = (Arc<dyn Export>, bool);

/// Settles what the client wants to use. `None` when it only had a look.
fn negotiate(
    reader: &mut impl Read,
    writer: &mut impl Write,
    find: &dyn Fn(&str) -> Option<Arc<dyn Export>>,
) -> io::Result<Option<Agreed>> {
    writer.write_all(GREETING)?;
    writer.write_all(&(FIXED_NEWSTYLE | NO_ZEROES).to_be_bytes())?;
    let mut flags = [0; 4];
    match reader.read_exact(&mut flags) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        other => other?,
    }
    let mut structured = false;
    loop {
        let mut head = [0; 16];
        match reader.read_exact(&mut head) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            other => other?,
        }
        let (option, length) = (u32_at(&head, 8), u32_at(&head, 12));
        if head[..8] != GREETING[8..] || length > MAX_OPTION {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = vec![0; length as usize];
        reader.read_exact(&mut data)?;
        let mut reply = |kind: u32, payload: &[u8]| -> io::Result<()> {
            let mut bytes = OPTION_REPLY.to_be_bytes().to_vec();
            bytes.extend(option.to_be_bytes());
            bytes.extend(kind.to_be_bytes());
            bytes.extend((payload.len() as u32).to_be_bytes());
            bytes.extend(payload);
            writer.write_all(&bytes)
        };
        // Everything that names an export starts with it.
        let named = || {
            let length = u32::from_be_bytes(*data.first_chunk()?) as usize;
            let (name, rest) = data[4..].split_at_checked(length)?;
            Some((std::str::from_utf8(name).ok()?, rest))
        };
        match option {
            OPTION_ABORT => {
                let _ = reply(REPLY_ACK, &[]);
                return Ok(None);
            }
            OPTION_STRUCTURED => {
                structured = true;
                reply(REPLY_ACK, &[])?;
            }
            OPTION_SET_CONTEXT => {
                let Some((_, queries)) = named() else {
                    reply(REPLY_INVALID, &[])?;
                    continue;
                };
                if structured && queries.windows(ALLOCATION.len()).any(|w| w == ALLOCATION) {
                    reply(REPLY_CONTEXT, &[&ALLOCATION_ID.to_be_bytes(), ALLOCATION].concat())?;
                }
                reply(REPLY_ACK, &[])?;
            }
            OPTION_INFO | OPTION_GO => {
                let Some((name, _)) = named() else {
                    reply(REPLY_INVALID, &[])?;
                    continue;
                };
                let Some(export) = find(name) else {
                    reply(REPLY_UNKNOWN, b"There is no such disk here.")?;
                    continue;
                };
                // Bit 0 says that the others mean something, 1 that nothing can be written, 2 that flushing
                // works, and 8 that several connections see the same.
                let flags: u16 = if export.is_writable() { 0b101 } else { 0b1_0000_0111 };
                let mut info = 0u16.to_be_bytes().to_vec();
                info.extend(export.size().to_be_bytes());
                info.extend(flags.to_be_bytes());
                reply(REPLY_INFO, &info)?;
                let mut sizes = 3u16.to_be_bytes().to_vec();
                [1, 4096, MAX_PAYLOAD].iter().for_each(|n| sizes.extend(n.to_be_bytes()));
                reply(REPLY_INFO, &sizes)?;
                reply(REPLY_ACK, &[])?;
                if option == OPTION_GO {
                    return Ok(Some((export, structured)));
                }
            }
            _ => reply(REPLY_UNSUPPORTED, &[])?,
        }
    }
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap())
}
