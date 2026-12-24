//! Shared folders, as a web server that only this computer can reach.
//!
//! Windows comes with a WebDAV client that turns such a server into a network drive, so no driver is needed.
//! Every request becomes calls to the host, which decides what the guest may do. Nothing here touches the
//! guest's own files.

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use emupilot_tools_proto::{FILE_CHUNK, FileCall, FileEntry, FileError, FileReply};
use windows::Win32::System::Com::CoCreateGuid;

/// Name of the share, below which the shared folders appear.
pub const SHARE: &str = "Shared Folders";
const PORT: u16 = 9843;
const MAX_CONNECTIONS: usize = 64;
const MAX_HEADERS: u64 = 64 << 10;
const MAX_XML: u64 = 1 << 20;
const IDLE: Duration = Duration::from_secs(120);

pub trait Host: Send + Sync + 'static {
    fn call(&self, call: FileCall, payload: &[u8]) -> Result<(FileReply, Vec<u8>), FileError>;
}

/// Starts serving and returns the port.
pub fn serve(host: Arc<dyn Host>) -> io::Result<u16> {
    let any_port = |_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
    let main = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)).or_else(any_port)?;
    let port = main.local_addr()?.port();
    // Windows tries this address first when it looks for `localhost`.
    let other = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok();
    let open = Arc::new(AtomicUsize::new(0));
    for listener in [Some(main), other].into_iter().flatten() {
        let (host, open) = (host.clone(), open.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    open.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let (host, open) = (host.clone(), open.clone());
                std::thread::spawn(move || {
                    let _ = converse(stream, port, &*host);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
    }
    Ok(port)
}

// ---- Requests ------------------------------------------------------------------------------------------

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

fn bad(problem: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, problem)
}

fn read_line(input: &mut impl BufRead, left: &mut u64) -> io::Result<String> {
    let mut line = Vec::new();
    let n = input.take(*left).read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    *left -= n as u64;
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| bad("the request is not text"))
}

fn read_request(input: &mut impl BufRead) -> io::Result<Request> {
    let mut left = MAX_HEADERS;
    let first = read_line(input, &mut left)?;
    let words: Vec<&str> = first.split(' ').collect();
    let [method, target, "HTTP/1.1"] = words[..] else { return Err(bad("this is not a web request")) };
    let mut headers = Vec::new();
    loop {
        let line = read_line(input, &mut left)?;
        if line.is_empty() {
            return Ok(Request { method: method.into(), target: target.into(), headers });
        }
        let (name, value) = line.split_once(':').ok_or_else(|| bad("a header has no value"))?;
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
}

/// What follows the headers.
enum Body<'a, R: BufRead> {
    Sized(io::Take<&'a mut R>),
    /// Bytes left in the current chunk, and whether the last one was seen.
    Chunked(&'a mut R, u64, bool),
}

impl<'a, R: BufRead> Body<'a, R> {
    fn of(request: &Request, input: &'a mut R) -> io::Result<Self> {
        match (request.header("transfer-encoding"), request.header("content-length")) {
            (Some(coding), None) if coding.eq_ignore_ascii_case("chunked") => Ok(Body::Chunked(input, 0, false)),
            (None, Some(length)) => {
                Ok(Body::Sized(input.take(length.parse().map_err(|_| bad("the length is not a number"))?)))
            }
            (None, None) => Ok(Body::Sized(input.take(0))),
            _ => Err(bad("the length of the request is not clear")),
        }
    }

    /// The end of the connection must not look like the end of a file.
    fn is_complete(&self) -> bool {
        match self {
            Body::Sized(rest) => rest.limit() == 0,
            Body::Chunked(_, _, ended) => *ended,
        }
    }
}

impl<R: BufRead> Read for Body<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Body::Sized(rest) => rest.read(buffer),
            Body::Chunked(_, _, true) => Ok(0),
            Body::Chunked(input, left, ended) => {
                if *left == 0 {
                    let line = read_line(input, &mut 1024)?;
                    let size = line.split(';').next().unwrap_or_default().trim();
                    *left = u64::from_str_radix(size, 16).map_err(|_| bad("a chunk has no length"))?;
                    if *left == 0 {
                        let mut trailers = MAX_HEADERS;
                        while !read_line(input, &mut trailers)?.is_empty() {}
                        *ended = true;
                        return Ok(0);
                    }
                }
                let n = input.by_ref().take(*left).read(buffer)?;
                *left -= n as u64;
                if n > 0 && *left == 0 {
                    read_line(input, &mut 2)?;
                }
                Ok(n)
            }
        }
    }
}

/// Reads until `buffer` is full or the input ends.
fn fill(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

// ---- Names and times -----------------------------------------------------------------------------------

fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        rest = after;
        if *first == b'%' {
            let (hex, after) = rest.split_at_checked(2)?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            rest = after;
        } else {
            bytes.push(*first);
        }
    }
    String::from_utf8(bytes).ok()
}

fn encode(path: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b);
    path.bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A place on this server.
#[derive(Debug, Clone, PartialEq)]
enum Place {
    /// Holds nothing but the share.
    Top,
    /// A path the way the host wants it.
    In(String),
}

impl Place {
    /// Takes the path of a request, or the address in a `Destination` header.
    fn parse(target: &str) -> Option<Self> {
        let path = match target.split_once("://") {
            Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
            None => target,
        };
        let path = path.split(['?', '#']).next().unwrap_or_default();
        let parts: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(decode).collect::<Option<_>>()?;
        if parts.iter().any(|p| p.contains('/')) {
            return None;
        }
        match parts.split_first() {
            None => Some(Place::Top),
            Some((share, rest)) if share.eq_ignore_ascii_case(SHARE) => Some(Place::In(rest.join("/"))),
            _ => None,
        }
    }

    fn address(path: &str) -> String {
        encode(&if path.is_empty() { format!("/{SHARE}") } else { format!("/{SHARE}/{path}") })
    }
}

/// Year, month, day, hour, minute and second of a Unix time.
fn calendar(seconds: i64) -> (i64, usize, i64, i64, i64, i64) {
    let (days, rest) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    // Counts years from March, so that a leap day is the last one.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day = z.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + (month <= 2) as i64;
    (year, month as usize, date, rest / 3600, rest / 60 % 60, rest % 60)
}

const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `Wed, 23 Dec 2026 18:50:00 GMT`
fn web_time(seconds: i64) -> String {
    let (y, m, d, h, min, s) = calendar(seconds);
    let day = DAYS[seconds.div_euclid(86400).rem_euclid(7) as usize];
    format!("{day}, {d:02} {} {y:04} {h:02}:{min:02}:{s:02} GMT", MONTHS[m - 1])
}

fn parse_web_time(text: &str) -> Option<i64> {
    let words: Vec<&str> = text.split([' ', ':']).filter(|w| !w.is_empty()).collect();
    let [_, day, month, year, hour, minute, second, ..] = words[..] else { return None };
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month))? as i64 + 1;
    let number = |w: &str| w.parse::<i64>().ok().filter(|n| (0..=9999).contains(n));
    let (d, y) = (number(day)?, number(year)?);
    let (y, m) = if month <= 2 { (y - 1, month + 9) } else { (y, month - 3) };
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some(days * 86400 + number(hour)? * 3600 + number(minute)? * 60 + number(second)?)
}

// ---- Answers -------------------------------------------------------------------------------------------

struct Answer {
    status: &'static str,
    headers: String,
    body: Vec<u8>,
}

impl Answer {
    fn new(status: &'static str) -> Self {
        Self { status, headers: String::new(), body: Vec::new() }
    }

    fn with(mut self, name: &str, value: &str) -> Self {
        self.headers += &format!("{name}: {value}\r\n");
        self
    }

    fn xml(self, text: String) -> Self {
        let mut answer = self.with("Content-Type", "application/xml; charset=\"utf-8\"");
        answer.body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>{text}").into_bytes();
        answer
    }
}

fn status_of(error: FileError) -> &'static str {
    match error {
        FileError::NotFound => "404 Not Found",
        FileError::Denied => "403 Forbidden",
        FileError::Exists => "412 Precondition Failed",
        FileError::InUse => "423 Locked",
        FileError::Full => "507 Insufficient Storage",
        FileError::Other => "500 Internal Server Error",
    }
}

/// For requests that make something new: what is missing then is the folder it should go to.
fn status_of_new(error: FileError) -> &'static str {
    match error {
        FileError::NotFound => "409 Conflict",
        FileError::Exists => "405 Method Not Allowed",
        other => status_of(other),
    }
}

const NAMESPACES: &str = "xmlns:D=\"DAV:\" xmlns:Z=\"urn:schemas-microsoft-com:\"";
const METHODS: &str = "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, MKCOL, COPY, MOVE, LOCK, UNLOCK";
const TIMES: [&str; 2] = ["Win32CreationTime", "Win32LastModifiedTime"];

fn describe(address: &str, e: &FileEntry, space: Option<(u64, u64)>) -> String {
    let attributes = if e.folder { 0x10 } else { 0x20 } | e.read_only as u32 | (e.hidden as u32) << 1;
    let (created, modified) = (web_time(e.created), web_time(e.modified));
    let (y, m, d, h, min, s) = calendar(e.created);
    let kind = if e.folder {
        "<D:resourcetype><D:collection/></D:resourcetype>".to_owned()
    } else {
        format!("<D:resourcetype/><D:getcontentlength>{}</D:getcontentlength><D:getetag>{}</D:getetag>", e.size, tag(e))
    };
    let space = space.map_or_else(String::new, |(free, total)| {
        format!(
            "<D:quota-available-bytes>{free}</D:quota-available-bytes><D:quota-used-bytes>{}</D:quota-used-bytes>",
            total.saturating_sub(free)
        )
    });
    format!(
        "<D:response><D:href>{address}</D:href><D:propstat><D:prop><D:displayname>{}</D:displayname>{kind}{space}\
         <D:creationdate>{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}Z</D:creationdate>\
         <D:getlastmodified>{modified}</D:getlastmodified><D:supportedlock><D:lockentry><D:lockscope><D:exclusive/>\
         </D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock><D:lockdiscovery/>\
         <Z:Win32FileAttributes>{attributes:08X}</Z:Win32FileAttributes>\
         <Z:Win32CreationTime>{created}</Z:Win32CreationTime>\
         <Z:Win32LastModifiedTime>{modified}</Z:Win32LastModifiedTime>\
         <Z:Win32LastAccessTime>{modified}</Z:Win32LastAccessTime>\
         </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        escape(&e.name)
    )
}

fn tag(e: &FileEntry) -> String {
    format!("\"{:x}-{:x}\"", e.size, e.modified)
}

fn folder(name: &str) -> FileEntry {
    FileEntry { name: name.into(), folder: true, size: 0, modified: 0, created: 0, read_only: false, hidden: false }
}

fn look(host: &dyn Host, path: &str) -> Result<FileEntry, FileError> {
    if path.is_empty() {
        return Ok(folder(SHARE));
    }
    match host.call(FileCall::Look { path: path.into() }, &[])?.0 {
        FileReply::Entry { entry } => Ok(entry),
        _ => Err(FileError::Other),
    }
}

fn list(host: &dyn Host, path: &str) -> Result<Vec<FileEntry>, FileError> {
    let (_, json) = host.call(FileCall::List { path: path.into() }, &[])?;
    serde_json::from_slice(&json).map_err(|_| FileError::Other)
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

fn find_properties(host: &dyn Host, place: &Place, deep: bool) -> Result<Answer, FileError> {
    let mut found = Vec::new();
    match place {
        Place::Top => {
            found.push(describe("/", &folder(""), None));
            if deep {
                found.push(describe(&Place::address(""), &folder(SHARE), None));
            }
        }
        Place::In(path) => {
            let this = look(host, path)?;
            // Windows takes the size of the drive from the answer for a folder.
            let space = this.folder.then(|| host.call(FileCall::Space { path: path.clone() }, &[]));
            let space = match space {
                Some(Ok((FileReply::Space { free, total }, _))) => Some((free, total)),
                _ => None,
            };
            found.push(describe(&Place::address(path), &this, space));
            if deep && this.folder {
                let inside = list(host, path)?;
                found.extend(inside.iter().map(|e| describe(&Place::address(&join(path, &e.name)), e, None)));
            }
        }
    }
    let text = format!("<D:multistatus {NAMESPACES}>{}</D:multistatus>", found.concat());
    Ok(Answer::new("207 Multi-Status").xml(text))
}

/// Windows sets a file's times and attributes this way after it wrote it.
fn change_properties(host: &dyn Host, path: &str, xml: &str) -> Result<Answer, FileError> {
    let value = |name: &str| {
        let (_, rest) = xml.split_once(&format!("{name}>"))?;
        parse_web_time(rest.split('<').next()?)
    };
    let [created, modified] = TIMES.map(value);
    if created.is_some() || modified.is_some() {
        host.call(FileCall::SetTimes { path: path.into(), created, modified }, &[])?;
    }
    let names: String = TIMES
        .iter()
        .chain(&["Win32LastAccessTime", "Win32FileAttributes"])
        .filter(|n| xml.contains(**n))
        .map(|n| format!("<Z:{n}/>"))
        .collect();
    Ok(Answer::new("207 Multi-Status").xml(format!(
        "<D:multistatus {NAMESPACES}><D:response><D:href>{}</D:href><D:propstat><D:prop>{names}</D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>",
        Place::address(path)
    )))
}

/// Programs only write to files they could lock. All of them go through the one client in this guest, which
/// keeps them apart by itself, so everybody gets a lock.
fn lock(host: &dyn Host, request: &Request, path: &str, xml: &str) -> Result<Answer, FileError> {
    let mut status = "200 OK";
    match look(host, path) {
        Ok(entry) if entry.read_only => return Err(FileError::Denied),
        Ok(_) => {}
        Err(FileError::NotFound) => {
            host.call(FileCall::Create { path: path.into() }, &[])?;
            status = "201 Created";
        }
        Err(e) => return Err(e),
    }
    let known = request.header("if").and_then(|v| Some(v.split_once("<opaquelocktoken:")?.1.split_once('>')?.0));
    let token = known.filter(|_| xml.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| {
        let id = unsafe { CoCreateGuid() }.unwrap_or_default();
        format!("{id:?}").to_lowercase()
    });
    let text = format!(
        "<D:prop {NAMESPACES}><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope>\
         <D:exclusive/></D:lockscope><D:depth>0</D:depth><D:timeout>Second-3600</D:timeout><D:locktoken>\
         <D:href>opaquelocktoken:{}</D:href></D:locktoken><D:lockroot><D:href>{}</D:href></D:lockroot>\
         </D:activelock></D:lockdiscovery></D:prop>",
        escape(&token),
        Place::address(path)
    );
    Ok(Answer::new(status).with("Lock-Token", &format!("<opaquelocktoken:{token}>")).xml(text))
}

fn copy(host: &dyn Host, from: &str, to: &str, replace: bool, depth: usize) -> Result<(), FileError> {
    let is_folder = look(host, from)?.folder;
    host.call(FileCall::Copy { from: from.into(), to: to.into(), replace }, &[])?;
    if is_folder && depth > 0 {
        for entry in list(host, from)? {
            copy(host, &join(from, &entry.name), &join(to, &entry.name), replace, depth - 1)?;
        }
    }
    Ok(())
}

/// Returns whether there was such a file before.
fn store(host: &dyn Host, path: &str, body: &mut Body<impl BufRead>) -> io::Result<Result<bool, FileError>> {
    let existed = look(host, path).is_ok();
    let mut buffer = vec![0; FILE_CHUNK];
    let mut offset = 0;
    let mut result = host.call(FileCall::Create { path: path.into() }, &[]);
    loop {
        // What cannot be stored still has to be read, or the client would not see the answer.
        let n = fill(body, &mut buffer)?;
        if n == 0 {
            break;
        }
        if result.is_ok() {
            result = host.call(FileCall::Write { path: path.into(), offset }, &buffer[..n]);
        }
        offset += n as u64;
    }
    if !body.is_complete() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(result.map(|_| existed))
}

/// First and last byte of the part that was asked for. `None` stands for everything.
fn range_of(request: &Request, size: u64) -> Option<(u64, u64)> {
    let (first, last) = request.header("range")?.strip_prefix("bytes=")?.split_once('-')?;
    let end = size.checked_sub(1)?;
    match (first.parse::<u64>(), last.parse::<u64>()) {
        (Ok(first), Ok(last)) if first <= last && first <= end => Some((first, last.min(end))),
        (Ok(first), Err(_)) if last.is_empty() && first <= end => Some((first, end)),
        (Err(_), Ok(count)) if first.is_empty() && count > 0 => Some((size.saturating_sub(count), end)),
        _ => None,
    }
}

/// Returns what went wrong while that could still be reported.
fn send_file(host: &dyn Host, request: &Request, path: &str, out: &mut impl Write) -> io::Result<Option<FileError>> {
    let entry = match look(host, path) {
        Ok(entry) if entry.folder => return Ok(Some(FileError::Denied)),
        Ok(entry) => entry,
        Err(e) => return Ok(Some(e)),
    };
    let range = range_of(request, entry.size);
    let (mut at, end) = range.map_or((0, entry.size), |(first, last)| (first, last + 1));
    let read = |at: u64| {
        let length = (end - at).min(FILE_CHUNK as u64) as u32;
        host.call(FileCall::Read { path: path.into(), offset: at, length }, &[]).map(|r| r.1)
    };
    let sends_body = request.method == "GET" && at < end;
    let mut part = match sends_body.then(|| read(at)).transpose() {
        Ok(part) => part,
        Err(e) => return Ok(Some(e)),
    };
    let status = if range.is_some() { "206 Partial Content" } else { "200 OK" };
    write!(out, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n", end - at)?;
    write!(out, "Accept-Ranges: bytes\r\nLast-Modified: {}\r\nETag: {}\r\n", web_time(entry.modified), tag(&entry))?;
    if range.is_some() {
        write!(out, "Content-Range: bytes {at}-{}/{}\r\n", end - 1, entry.size)?;
    }
    out.write_all(b"\r\n")?;
    while let Some(bytes) = part.take() {
        if bytes.is_empty() {
            // The file has become shorter. Only the end of the connection can say so now.
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        out.write_all(&bytes)?;
        at += bytes.len() as u64;
        if at < end {
            part = Some(read(at).map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?);
        }
    }
    Ok(None)
}

// ---- Conversation --------------------------------------------------------------------------------------

/// Web pages must not get at the files through the guest's browser. Browsers say where a request comes from,
/// and a page from elsewhere that pretends to live here has another name for this computer.
fn is_local(request: &Request, port: u16) -> bool {
    let names = [format!("localhost:{port}"), format!("127.0.0.1:{port}"), format!("[::1]:{port}")];
    let named = request.header("host").is_some_and(|h| names.iter().any(|n| n.eq_ignore_ascii_case(h)));
    named && request.header("origin").is_none() && request.header("sec-fetch-site").is_none()
}

fn converse(stream: TcpStream, port: u16, host: &dyn Host) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(IDLE))?;
    // Not clones: programs that are started would inherit them, and keep the connection open.
    let mut input = BufReader::with_capacity(64 << 10, &stream);
    let mut out = BufWriter::with_capacity(64 << 10, &stream);
    loop {
        let request = match read_request(&mut input) {
            Ok(request) => request,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                return out.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
            Err(e) => return Err(e),
        };
        if request.header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
            out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            out.flush()?;
        }
        let mut body = Body::of(&request, &mut input)?;
        let local = is_local(&request, port);
        let place = Place::parse(&request.target);
        let answer = match (request.method.as_str(), &place) {
            _ if !local => Some(Answer::new("403 Forbidden")),
            ("GET" | "HEAD", Some(Place::In(path))) if !path.is_empty() => {
                send_file(host, &request, path, &mut out)?.map(|e| Answer::new(status_of(e)))
            }
            ("PUT", Some(Place::In(path))) => Some(match store(host, path, &mut body)? {
                Ok(true) => Answer::new("204 No Content"),
                Ok(false) => Answer::new("201 Created"),
                Err(e) => Answer::new(status_of_new(e)),
            }),
            _ => {
                let mut xml = String::new();
                body.by_ref().take(MAX_XML).read_to_string(&mut xml)?;
                Some(respond(host, &request, place.as_ref(), &xml))
            }
        };
        // The next request starts where this one ends.
        io::copy(&mut body, &mut io::sink())?;
        if let Some(Answer { status, headers, body }) = answer {
            write!(out, "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n", body.len())?;
            out.write_all(&body)?;
        }
        out.flush()?;
        if request.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) {
            return Ok(());
        }
    }
}

fn respond(host: &dyn Host, request: &Request, place: Option<&Place>, xml: &str) -> Answer {
    let method = request.method.as_str();
    if method == "OPTIONS" {
        return Answer::new("200 OK").with("DAV", "1, 2").with("MS-Author-Via", "DAV").with("Allow", METHODS);
    }
    let Some(place) = place else { return Answer::new("404 Not Found") };
    if method == "PROPFIND" {
        let deep = match request.header("depth") {
            Some("0") => false,
            Some("1") => true,
            _ => return Answer::new("403 Forbidden"),
        };
        return find_properties(host, place, deep).unwrap_or_else(|e| Answer::new(status_of(e)));
    }
    let not_allowed = || Answer::new("405 Method Not Allowed").with("Allow", METHODS);
    let Place::In(path) = place else { return not_allowed() };
    let result = match method {
        "MKCOL" if !xml.is_empty() => return Answer::new("415 Unsupported Media Type"),
        "MKCOL" => match host.call(FileCall::MakeFolder { path: path.clone() }, &[]) {
            Ok(_) => return Answer::new("201 Created"),
            Err(e) => return Answer::new(status_of_new(e)),
        },
        "DELETE" => host.call(FileCall::Remove { path: path.clone() }, &[]).map(|_| Answer::new("204 No Content")),
        "MOVE" | "COPY" => {
            let Some(Place::In(to)) = request.header("destination").and_then(Place::parse) else {
                return Answer::new("502 Bad Gateway");
            };
            let replace = !request.header("overwrite").is_some_and(|o| o.eq_ignore_ascii_case("f"));
            let status = if look(host, &to).is_ok() { "204 No Content" } else { "201 Created" };
            let result = if method == "MOVE" {
                host.call(FileCall::Move { from: path.clone(), to, replace }, &[]).map(drop)
            } else {
                copy(host, path, &to, replace, if request.header("depth") == Some("0") { 0 } else { 64 })
            };
            result.map(|_| Answer::new(status))
        }
        "PROPPATCH" => change_properties(host, path, xml),
        "LOCK" => lock(host, request, path, xml),
        "UNLOCK" => return Answer::new("204 No Content"),
        _ => return not_allowed(),
    };
    result.unwrap_or_else(|e| Answer::new(status_of(e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use emupilot_core::model::{SharedFolder, SharedFolders};

    impl Host for SharedFolders {
        fn call(&self, call: FileCall, payload: &[u8]) -> Result<(FileReply, Vec<u8>), FileError> {
            emupilot_core::shares::answer(self, &call, payload)
        }
    }

    struct Client {
        port: u16,
        input: BufReader<TcpStream>,
        out: TcpStream,
    }

    impl Client {
        fn ask(&mut self, method: &str, path: &str, headers: &str, body: &[u8]) -> (u16, String, Vec<u8>) {
            write!(self.out, "{method} {path} HTTP/1.1\r\nHost: localhost:{}\r\n{headers}", self.port).unwrap();
            if !headers.contains("chunked") {
                write!(self.out, "Content-Length: {}\r\n", body.len()).unwrap();
            }
            self.out.write_all(b"\r\n").unwrap();
            self.out.write_all(body).unwrap();
            let mut left = u64::MAX;
            let mut first = read_line(&mut self.input, &mut left).unwrap();
            let mut text = String::new();
            loop {
                let line = read_line(&mut self.input, &mut left).unwrap();
                if !line.is_empty() {
                    text += &format!("{line}\n");
                } else if first.contains(" 100 ") {
                    first = read_line(&mut self.input, &mut left).unwrap();
                } else {
                    break;
                }
            }
            let length = text.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap().parse().unwrap();
            let mut body = vec![0; if method == "HEAD" { 0 } else { length }];
            self.input.read_exact(&mut body).unwrap();
            (first.split(' ').nth(1).unwrap().parse().unwrap(), text, body)
        }
    }

    #[test]
    fn a_client_can_work_with_shared_files() {
        let base = std::env::temp_dir().join(format!("ftt-dav-{}", std::process::id()));
        std::fs::create_dir_all(base.join("sub")).unwrap();
        let share = |name: &str, read_only| SharedFolder {
            name: name.into(),
            path: base.to_string_lossy().into_owned(),
            read_only,
            enabled: true,
        };
        let folders = vec![share("Work & Play", false), share("Fixed", true)];
        let port = serve(Arc::new(SharedFolders { enabled: true, map_drive: true, folders })).unwrap();
        let out = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let mut c = Client { port, input: BufReader::new(out.try_clone().unwrap()), out };
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();

        let (status, headers, _) = c.ask("OPTIONS", "/", "", b"");
        assert!(status == 200 && headers.contains("DAV: 1, 2"));
        let (status, _, xml) = c.ask("PROPFIND", "/", "Depth: 1\r\n", b"");
        assert!(status == 207 && text(xml).contains("<D:href>/Shared%20Folders</D:href>"));
        let (_, _, xml) = c.ask("PROPFIND", "/Shared%20Folders", "Depth: 1\r\n", b"");
        let xml = text(xml);
        assert!(xml.contains("/Shared%20Folders/Work%20%26%20Play</D:href>") && xml.contains("Work &amp; Play"));
        assert!(xml.contains("quota-available-bytes"));
        roxmltree::Document::parse(&xml).unwrap();

        // The way Windows writes a file: empty first, then locked, filled and given its times.
        let file = "/Shared%20Folders/work%20&%20play/sub/%C3%BCber.bin";
        assert_eq!(c.ask("PROPFIND", file, "Depth: 0\r\n", b"").0, 404);
        assert_eq!(c.ask("PUT", file, "", b"").0, 201);
        let (status, headers, xml) = c.ask("LOCK", file, "Timeout: Second-3600\r\n", b"<lockinfo/>");
        let token = headers.lines().find_map(|l| l.strip_prefix("Lock-Token: ")).unwrap().to_owned();
        assert!(status == 200 && text(xml).contains(token.trim_matches(['<', '>'])));
        let (_, headers, _) = c.ask("LOCK", file, &format!("If: ({token})\r\n"), b"");
        assert!(headers.contains(&token), "the lock was renewed");
        let content: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(c.ask("PUT", file, "Expect: 100-continue\r\n", &content).0, 204);
        let times = "<D:propertyupdate><D:set><D:prop><Z:Win32LastModifiedTime>Sun, 09 Sep 2001 01:46:40 GMT\
                     </Z:Win32LastModifiedTime></D:prop></D:set></D:propertyupdate>";
        let (status, _, xml) = c.ask("PROPPATCH", file, "", times.as_bytes());
        assert!(status == 207 && text(xml).contains("<Z:Win32LastModifiedTime/>"));
        assert_eq!(c.ask("UNLOCK", file, &format!("Lock-Token: {token}\r\n"), b"").0, 204);
        assert_eq!(std::fs::read(base.join("sub/über.bin")).unwrap(), content);

        let (status, headers, bytes) = c.ask("GET", file, "", b"");
        assert!(status == 200 && bytes == content);
        assert!(headers.contains("Last-Modified: Sun, 09 Sep 2001 01:46:40 GMT"), "{headers}");
        assert_eq!(c.ask("HEAD", file, "", b"").0, 200);
        let (status, headers, bytes) = c.ask("GET", file, "Range: bytes=10-19\r\n", b"");
        assert!(status == 206 && bytes == content[10..20] && headers.contains("bytes 10-19/700000"));
        assert_eq!(c.ask("GET", file, "Range: bytes=-5\r\n", b"").2, content[699_995..]);

        let chunks = b"3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n";
        assert_eq!(c.ask("PUT", file, "Transfer-Encoding: chunked\r\n", chunks).0, 204);
        assert_eq!(c.ask("GET", file, "", b"").2, b"abcde");
        assert_eq!(c.ask("MKCOL", "/Shared%20Folders/Work%20%26%20Play/new", "", b"").0, 201);
        assert_eq!(c.ask("MKCOL", "/Shared%20Folders/Work%20%26%20Play/new", "", b"").0, 405);
        assert_eq!(c.ask("MKCOL", "/Shared%20Folders/Work%20%26%20Play/no/new", "", b"").0, 409);
        let to =
            |name: &str| format!("Destination: http://localhost:{port}/Shared%20Folders/Work%20%26%20Play/{name}\r\n");
        assert_eq!(c.ask("MOVE", file, &(to("new/moved") + "Overwrite: F\r\n"), b"").0, 201);
        assert_eq!(c.ask("COPY", "/Shared%20Folders/Work%20%26%20Play/new", &to("again"), b"").0, 201);
        assert_eq!(std::fs::read(base.join("again/moved")).unwrap(), b"abcde");
        assert_eq!(c.ask("DELETE", "/Shared%20Folders/Work%20%26%20Play/new", "", b"").0, 204);

        assert_eq!(c.ask("GET", "/Shared%20Folders/Fixed/again/moved", "", b"").2, b"abcde");
        assert_eq!(c.ask("PUT", "/Shared%20Folders/Fixed/again/moved", "", b"other").0, 403);
        assert_eq!(c.ask("LOCK", "/Shared%20Folders/Fixed/again/moved", "", b"<lockinfo/>").0, 403);
        assert_eq!(c.ask("GET", "/Shared%20Folders/Fixed/%2e%2e/x", "", b"").0, 404);
        assert_eq!(c.ask("GET", "/Shared%20Folders/Fixed/a%2fb", "", b"").0, 404);

        // Pages in the guest's browser.
        assert_eq!(c.ask("PROPFIND", "/", "Depth: 1\r\nOrigin: https://example.com\r\n", b"").0, 403);
        c.port = 1;
        assert_eq!(c.ask("GET", "/Shared%20Folders/Fixed/again/moved", "", b"").0, 403);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn times_go_both_ways() {
        for (seconds, text) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (951_782_399, "Mon, 28 Feb 2000 23:59:59 GMT"),
            (951_782_400, "Tue, 29 Feb 2000 00:00:00 GMT"),
            (1_798_051_800, "Wed, 23 Dec 2026 18:50:00 GMT"),
            (-86_400, "Wed, 31 Dec 1969 00:00:00 GMT"),
        ] {
            assert_eq!(web_time(seconds), text);
            assert_eq!(parse_web_time(text), Some(seconds));
        }
        assert_eq!(parse_web_time("yesterday"), None);
    }
}
