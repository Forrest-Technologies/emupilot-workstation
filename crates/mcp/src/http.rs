//! Agents that connect over HTTP, each request on its own: the transport named Streamable HTTP.
//!
//! Whoever wants in needs the token. Pages in a browser are kept out even with it, because nobody means to let them in.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use emupilot_core::base64;
use serde_json::{Value, json};

use crate::protocol::{
    self, CURRENT, INVALID_REQUEST, Link, Permit, Request, Server, UNKNOWN_METHOD, UNSUPPORTED_VERSION, VERSION,
};

/// The path agents use. Others lead nowhere.
pub const PATH: &str = "/mcp";

const HEADER_MISMATCH: i32 = -32020;
/// Enough for a file of 64 MB in Base64.
const LONGEST_BODY: u64 = 96 << 20;
const LONGEST_HEAD: u64 = 64 << 10;
/// What all agents together can have open at the same time.
const MOST_LINES: usize = 32;
const MOST_SESSIONS: usize = 64;
/// How long a connection may be silent between two requests, and in the middle of one.
const IDLE: Duration = Duration::from_secs(120);
const PATIENCE: Duration = Duration::from_secs(20);
/// When an answer takes longer, the agent hears that somebody still works on it, and then again and again.
const LONG: Duration = Duration::from_secs(5);
const SIGN_OF_LIFE: Duration = Duration::from_secs(15);

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lets agents in until it is dropped, and then ends every connection.
pub struct Door {
    house: Arc<House>,
    address: SocketAddr,
    keeper: Option<thread::JoinHandle<()>>,
}

struct House {
    server: Arc<Server>,
    token: String,
    is_open: AtomicBool,
    /// The connections by their numbers, which grow, and whether the token came over them.
    lines: Mutex<HashMap<u64, (TcpStream, bool)>>,
    /// Agents that began with a handshake, by the name they were given for that, and when they were last heard of.
    sessions: Mutex<HashMap<String, (Arc<Link>, Instant)>>,
}

impl Door {
    pub fn open(server: Arc<Server>, listener: TcpListener, token: impl Into<String>) -> io::Result<Self> {
        let address = listener.local_addr()?;
        let house = Arc::new(House {
            server,
            token: token.into(),
            is_open: AtomicBool::new(true),
            lines: Mutex::default(),
            sessions: Mutex::default(),
        });
        let inside = house.clone();
        let keeper = thread::Builder::new().name("mcp door".into()).spawn(move || {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            for line in listener.incoming() {
                if !inside.is_open.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(line) = line else {
                    // Out of files, for example. Others may close some.
                    thread::sleep(Duration::from_millis(100));
                    continue;
                };
                let (number, Ok(copy)) = (NEXT.fetch_add(1, Ordering::Relaxed), line.try_clone()) else { continue };
                {
                    let mut lines = lock(&inside.lines);
                    if lines.len() >= MOST_LINES {
                        // Strangers cannot keep agents out by taking all the places. Agents show the token at once.
                        let oldest = lines.iter().filter(|(_, (_, is_known))| !is_known).map(|(n, _)| *n).min();
                        let Some((stranger, _)) = oldest.and_then(|n| lines.remove(&n)) else { continue };
                        let _ = stranger.shutdown(Shutdown::Both);
                    }
                    lines.insert(number, (copy, false));
                }
                let house = inside.clone();
                if thread::Builder::new()
                    .spawn(move || {
                        // A connection that breaks concerns nobody but the agent, who knows.
                        let _ = house.talk(number, &line);
                        let _ = line.shutdown(Shutdown::Both);
                        lock(&house.lines).remove(&number);
                    })
                    .is_err()
                {
                    lock(&inside.lines).remove(&number);
                }
            }
        })?;
        Ok(Self { house, address, keeper: Some(keeper) })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.house.is_open.store(false, Ordering::SeqCst);
        // It waits for somebody to come in.
        let ip = match self.address.ip() {
            ip if !ip.is_unspecified() => ip,
            IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        };
        let woken = TcpStream::connect_timeout(&(ip, self.address.port()).into(), Duration::from_secs(1));
        if let (Ok(_), Some(keeper)) = (woken, self.keeper.take()) {
            // The port is free after this.
            let _ = keeper.join();
        }
        for (line, _) in lock(&self.house.lines).values() {
            let _ = line.shutdown(Shutdown::Both);
        }
        let sessions = std::mem::take(&mut *lock(&self.house.sessions));
        for (link, _) in sessions.values() {
            self.house.server.close(link);
        }
    }
}

/// Reads what comes over a connection. Until some moment, if there is one, however slowly it comes.
struct Input<'a> {
    line: &'a TcpStream,
    until: Option<Instant>,
}

impl Read for Input<'_> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        if let Some(until) = self.until {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.line.set_read_timeout(Some(left))?;
        }
        self.line.read(to)
    }
}

/// What came before the body of a request.
#[derive(Debug, Default)]
struct Head {
    method: String,
    path: String,
    /// Older programs expect the connection to end with the answer.
    is_old: bool,
    /// By their names in small letters.
    headers: HashMap<String, String>,
}

impl Head {
    /// `None` when the agent has nothing more to ask.
    fn read(input: &mut impl BufRead) -> io::Result<Option<Self>> {
        let mut input = input.take(LONGEST_HEAD);
        let mut next = || -> io::Result<Option<String>> {
            let mut line = Vec::new();
            let n = input.read_until(b'\n', &mut line)?;
            if n > 0 && line.pop() != Some(b'\n') {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok((n > 0).then(|| String::from_utf8_lossy(&line).trim_end().to_owned()))
        };
        let Some(first) = next()? else { return Ok(None) };
        let mut words = first.split(' ');
        let (Some(method), Some(target), Some(version)) = (words.next(), words.next(), words.next()) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let path = target.split('?').next().unwrap_or_default().to_owned();
        let mut head = Head { method: method.into(), path, is_old: version == "HTTP/1.0", ..Head::default() };
        loop {
            match next()?.as_deref() {
                None => return Err(io::ErrorKind::UnexpectedEof.into()),
                Some("") => return Ok(Some(head)),
                Some(line) => {
                    let (name, value) = line.split_once(':').ok_or(io::ErrorKind::InvalidData)?;
                    let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
                    // Two that say different things are how requests are smuggled past others.
                    if head.headers.insert(name.clone(), value.into()).is_some_and(|former| former != value) {
                        let single = ["host", "content-length", "authorization", "origin", "transfer-encoding"];
                        if single.contains(&&*name) || name.starts_with("mcp-") {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                    }
                }
            }
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    fn says(&self, name: &str, word: &str) -> bool {
        self.get(name).is_some_and(|value| value.to_ascii_lowercase().contains(word))
    }

    fn length(&self) -> io::Result<Option<usize>> {
        if self.says("transfer-encoding", "chunked") {
            return Ok(None);
        }
        let length = self.get("content-length").unwrap_or("0").parse::<u64>().ok().filter(|n| *n <= LONGEST_BODY);
        Ok(Some(length.ok_or(io::ErrorKind::InvalidData)? as usize))
    }

    /// Read only received bytes into memory, even for a very large declared length.
    fn body(
        &self,
        input: &mut impl BufRead,
        bytes: &mut Permit,
        proceed: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Vec<u8>> {
        let mut body = Vec::new();
        let fixed = self.length()?;
        if let Some(length) = fixed {
            bytes.reserve(length)?;
        }
        proceed()?;
        let append = |input: &mut dyn BufRead, body: &mut Vec<u8>, length: usize| -> io::Result<()> {
            while body.len() < length {
                let chunk = input.fill_buf()?;
                if chunk.is_empty() {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                let n = chunk.len().min(length - body.len());
                if body.len() + n > body.capacity() {
                    let capacity = (body.len() + n).max(body.capacity() * 2).min(length);
                    body.reserve_exact(capacity - body.len());
                }
                body.extend_from_slice(&chunk[..n]);
                input.consume(n);
            }
            Ok(())
        };
        if let Some(length) = fixed {
            append(input, &mut body, length)?;
            return Ok(body);
        }
        let line = |input: &mut dyn BufRead| -> io::Result<String> {
            let mut line = Vec::new();
            input.take(1024).read_until(b'\n', &mut line)?;
            if line.last() != Some(&b'\n') {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(String::from_utf8_lossy(&line).trim().to_owned())
        };
        loop {
            let size = line(input)?;
            let size = u64::from_str_radix(size.split(';').next().unwrap_or_default().trim(), 16);
            let size = size.map_err(|_| io::ErrorKind::InvalidData)?;
            if size == 0 {
                // What may follow is of no interest.
                while !line(input)?.is_empty() {}
                return Ok(body);
            }
            if size > LONGEST_BODY - body.len() as u64 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let before = body.len();
            let length = before + size as usize;
            if length > body.capacity() {
                let capacity = length.max(body.capacity() * 2).min(LONGEST_BODY as usize);
                bytes.reserve(capacity)?;
                body.reserve_exact(capacity - before);
            }
            append(input, &mut body, length)?;
            if !line(input)?.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }
}

/// Whether a request that a browser marks with where it comes from is from a page on this computer.
fn is_from_here(origin: &str) -> bool {
    let host = origin.split_once("://").map_or("", |(_, rest)| rest);
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Compares without telling by the time it takes how much was right.
fn same(one: &str, other: &str) -> bool {
    one.len() == other.len() && one.bytes().zip(other.bytes()).fold(0, |sum, (a, b)| sum | (a ^ b)) == 0
}

/// A name in a header, where only plain signs can be.
fn decoded(value: &str) -> Option<String> {
    match value.strip_prefix("=?base64?").and_then(|rest| rest.strip_suffix("?=")) {
        Some(text) => String::from_utf8(base64::decode(text)?).ok(),
        None => Some(value.to_owned()),
    }
}

/// An answer that says why there is none.
fn problem(id: &Value, code: i32, message: impl Into<String>, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message.into() });
    if let Some(data) = data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

/// What a request says about itself in its headers has to be what it says in its body.
fn check_headers(head: &Head, message: &Value) -> Result<(), Value> {
    let (id, method) = (&message["id"], message["method"].as_str().unwrap_or_default());
    let said = head.get("mcp-protocol-version");
    let meant = message["params"]["_meta"].get(VERSION).and_then(Value::as_str);
    if said != Some(CURRENT) && meant != Some(CURRENT) {
        // Versions before that were agreed on in a handshake.
        return match said {
            Some(version) if !protocol::versions().contains(&version) => {
                let data = json!({ "supported": protocol::versions(), "requested": version });
                Err(problem(id, UNSUPPORTED_VERSION, "Unsupported protocol version", Some(data)))
            }
            _ => Ok(()),
        };
    }
    let mismatch = |name: &str, said: Option<&str>, meant: &str| {
        let text = match said {
            Some(said) => format!("Header mismatch: {name} header value '{said}' does not match body value '{meant}'"),
            None => format!("Header mismatch: the {name} header is missing"),
        };
        Err(problem(id, HEADER_MISMATCH, text, None))
    };
    // Notifications have no room for the version.
    if said != Some(CURRENT) || (!id.is_null() && meant != Some(CURRENT)) {
        return mismatch("MCP-Protocol-Version", said, meant.unwrap_or_default());
    }
    let mut checks = vec![("Mcp-Method", "mcp-method", method)];
    let named = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(name) = named.and_then(|key| message["params"][key].as_str()) {
        checks.push(("Mcp-Name", "mcp-name", name));
    }
    for (name, key, meant) in checks {
        let said = head.get(key);
        if said.and_then(decoded).as_deref() != Some(meant) {
            return mismatch(name, said, meant);
        }
    }
    Ok(())
}

/// The status that goes with an answer. Before 2026-07-28 a request that failed was still one that arrived.
fn status(answer: &Value, is_current: bool) -> &'static str {
    match answer["error"]["code"].as_i64().unwrap_or(0) as i32 {
        UNSUPPORTED_VERSION | HEADER_MISMATCH | INVALID_REQUEST | -32700 => "400 Bad Request",
        UNKNOWN_METHOD if is_current => "404 Not Found",
        _ => "200 OK",
    }
}

/// Writes answers on one connection.
struct Pen<'a> {
    line: &'a TcpStream,
    /// Whether nothing can follow on this connection.
    ends: bool,
}

// Compute Content-Length without building a second copy of a large reply.
#[derive(Default)]
struct Length(usize);

impl Write for Length {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Pen<'_> {
    fn reply(&mut self, status: &str, headers: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
        self.headers(status, headers, body.len())?;
        self.line.write_all(body)
    }

    fn headers(&mut self, status: &str, headers: &[(&str, &str)], length: usize) -> io::Result<()> {
        let mut text = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n");
        for (name, value) in headers {
            text += &format!("{name}: {value}\r\n");
        }
        text += if self.ends { "Connection: close\r\n\r\n" } else { "\r\n" };
        self.line.write_all(text.as_bytes())
    }

    fn json(&mut self, status: &str, headers: &[(&str, &str)], body: &Value) -> io::Result<()> {
        let headers = [&[("Content-Type", "application/json"), ("Cache-Control", "no-store")], headers].concat();
        let mut length = Length::default();
        serde_json::to_writer(&mut length, body)?;
        self.headers(status, &headers, length.0)?;
        let mut output = BufWriter::new(self.line);
        serde_json::to_writer(&mut output, body)?;
        output.flush()
    }

    /// Refuses with words for a person. Nothing more is read, because nobody knows where the next request begins.
    fn refuse(&mut self, status: &str, headers: &[(&str, &str)], why: &str) -> io::Result<()> {
        self.ends = true;
        let headers = [&[("Content-Type", "text/plain; charset=utf-8")], headers].concat();
        self.reply(status, &headers, format!("{why}\n").as_bytes())
    }

    /// Begins an answer in several parts, after which the connection ends.
    fn stream(&mut self) -> io::Result<()> {
        self.ends = true;
        self.line.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\
              X-Accel-Buffering: no\r\nConnection: close\r\n\r\n",
        )
    }

    fn event(&mut self, message: &Value) -> io::Result<()> {
        let mut output = BufWriter::new(self.line);
        output.write_all(b"event: message\ndata: ")?;
        serde_json::to_writer(&mut output, message)?;
        output.write_all(b"\n\n")?;
        output.flush()
    }
}

/// Whether nobody listens on the other side any more.
fn is_gone(line: &TcpStream) -> bool {
    let _ = line.set_read_timeout(Some(Duration::from_millis(1)));
    let found = line.peek(&mut [0]);
    let _ = line.set_read_timeout(Some(PATIENCE));
    match found {
        Ok(n) => n == 0,
        Err(e) => !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted),
    }
}

impl House {
    /// Answers the requests that come over one connection, one after the other.
    fn talk(&self, number: u64, line: &TcpStream) -> io::Result<()> {
        line.set_nodelay(true)?;
        line.set_write_timeout(Some(PATIENCE))?;
        let mut input = BufReader::new(Input { line, until: Some(Instant::now() + PATIENCE) });
        let mut pen = Pen { line, ends: false };
        while !pen.ends && self.is_open.load(Ordering::SeqCst) {
            line.set_read_timeout(Some(IDLE))?;
            if input.fill_buf()?.is_empty() {
                break;
            }
            line.set_read_timeout(Some(PATIENCE))?;
            let head = match Head::read(&mut input) {
                Ok(Some(head)) => head,
                Ok(None) => break,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    return pen.refuse("400 Bad Request", &[], "This is not a request.");
                }
                Err(e) => return Err(e),
            };
            pen.ends = head.is_old || head.says("connection", "close");
            if !self.admits(&head, &mut pen)? {
                break;
            }
            if input.get_mut().until.take().is_some() {
                line.set_read_timeout(Some(PATIENCE))?;
                if let Some((_, is_known)) = lock(&self.lines).get_mut(&number) {
                    *is_known = true;
                }
            }
            self.receive(&head, &mut input, &mut pen)?;
        }
        Ok(())
    }

    /// Whether somebody may come in. Those who may not are told why.
    fn admits(&self, head: &Head, pen: &mut Pen) -> io::Result<bool> {
        if head.path.trim_end_matches('/') != PATH {
            pen.refuse("404 Not Found", &[], &format!("Agents connect to {PATH}."))?;
            return Ok(false);
        }
        if head.get("origin").is_some_and(|origin| !is_from_here(origin)) {
            pen.refuse("403 Forbidden", &[], "Pages from the web cannot use this.")?;
            return Ok(false);
        }
        let given = head.get("authorization").and_then(|value| {
            let (kind, token) = value.split_once(' ')?;
            kind.eq_ignore_ascii_case("bearer").then(|| token.trim())
        });
        if self.token.is_empty() || !given.is_some_and(|given| same(given, &self.token)) {
            let why = "This needs the token, in a header: Authorization: Bearer TOKEN";
            pen.refuse("401 Unauthorized", &[("WWW-Authenticate", "Bearer")], why)?;
            return Ok(false);
        }
        Ok(true)
    }

    fn receive(&self, head: &Head, input: &mut impl BufRead, pen: &mut Pen) -> io::Result<()> {
        let session = head.get("mcp-session-id");
        match head.method.as_str() {
            "POST" => {}
            "DELETE" => {
                let ended = session.and_then(|id| lock(&self.sessions).remove(id));
                let Some((link, _)) = ended else {
                    return pen.refuse("404 Not Found", &[], "There is no such session.");
                };
                self.server.close(&link);
                return pen.reply("204 No Content", &[], &[]);
            }
            _ => {
                let why = "This is for agents that speak the Model Context Protocol. They send POST requests.";
                return pen.refuse("405 Method Not Allowed", &[("Allow", "POST, DELETE")], why);
            }
        }
        let mut bytes = self.server.frame();
        let body = match head.body(input, &mut bytes, || {
            if head.says("expect", "100-continue") {
                pen.line.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            }
            Ok(())
        }) {
            Err(e) if e.kind() == io::ErrorKind::ResourceBusy => {
                return pen.refuse("503 Service Unavailable", &[], "Too many transfers. Try again later.");
            }
            Ok(body) => body,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                return pen.refuse("413 Content Too Large", &[], "This is too much, or not a body.");
            }
            Err(e) => return Err(e),
        };
        let Ok(message) = serde_json::from_slice::<Value>(&body) else {
            return pen.json("400 Bad Request", &[], &problem(&Value::Null, -32700, "This is not JSON.", None));
        };
        drop(body);
        if message.is_object()
            && let Err(answer) = check_headers(head, &message)
        {
            return pen.json("400 Bad Request", &[], &answer);
        }
        let is_current = head.get("mcp-protocol-version") == Some(CURRENT);
        let link = match session {
            Some(id) if !is_current => {
                let mut sessions = lock(&self.sessions);
                let Some((link, heard)) = sessions.get_mut(id) else {
                    drop(sessions);
                    let answer =
                        problem(&message["id"], INVALID_REQUEST, "The session is over. Begin a new one.", None);
                    return pen.json("404 Not Found", &[], &answer);
                };
                *heard = Instant::now();
                Some(link.clone())
            }
            _ => None,
        };
        let is_known = link.is_some();
        // Without a session, everything that was held down is let go of after the request.
        let link = link.unwrap_or_else(Link::outside);
        let begins = message["method"] == "initialize" && !is_known && !is_current;
        let result = match self.server.prepare(&link, &message, bytes) {
            Err(None) => pen.reply("202 Accepted", &[], &[]),
            Err(Some(answer)) => pen.json(status(&answer, is_current), &[], &answer),
            Ok(request) => self.answer(head, pen, &link, (request, message), is_current, begins),
        };
        if !is_known && !begins {
            self.server.close(&link);
        }
        result
    }

    /// Works on a request on a thread of its own, and tells the agent how it goes for as long as it listens.
    fn answer(
        &self,
        head: &Head,
        pen: &mut Pen,
        link: &Arc<Link>,
        (request, message): (Request, Value),
        is_current: bool,
        begins: bool,
    ) -> io::Result<()> {
        enum Word {
            Said(Value),
            Done(Value),
        }
        let streams = head.says("accept", "text/event-stream") || head.says("accept", "*/*");
        let (tell, hear) = mpsc::sync_channel(2);
        // Both the worker and the writer can outlive the other on disconnect.
        let request = Arc::new(request);
        let work = request.clone();
        let (server, worker) = (self.server.clone(), link.clone());
        thread::Builder::new().spawn(move || {
            let say = |message: Value| drop(tell.send(Word::Said(message)));
            let answer = server.run(&worker, &work, message, &say);
            // The writer still owns the permit. Release the worker's copy before
            // publishing completion so the next request can reuse the same id.
            drop(work);
            let _ = tell.send(Word::Done(answer));
        })?;
        let start = Instant::now();
        let (mut said, mut looked) = (None::<Instant>, start);
        let answer = loop {
            let word = match hear.recv_timeout(Duration::from_millis(500)) {
                Ok(Word::Done(answer)) => break answer,
                Ok(Word::Said(message)) => Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            };
            let is_due = said.map_or(start.elapsed() > LONG, |at| at.elapsed() > SIGN_OF_LIFE);
            let mut result = Ok(());
            if streams && (word.is_some() || is_due) {
                if said.is_none() {
                    result = pen.stream();
                }
                said = Some(Instant::now());
                result = result.and_then(|()| match word {
                    Some(message) => pen.event(&message),
                    None => pen.line.write_all(b": still working\n\n"),
                });
            }
            if result.is_ok() && looked.elapsed() > Duration::from_millis(400) {
                looked = Instant::now();
                if is_gone(pen.line) {
                    result = Err(io::ErrorKind::BrokenPipe.into());
                }
            }
            if result.is_err() {
                // Other requests may still be using this session.
                request.cancel();
                return result;
            }
        };
        if said.is_some() {
            return pen.event(&answer);
        }
        let mut headers = Vec::new();
        let id = uuid::Uuid::new_v4().simple().to_string();
        if begins && answer.get("result").is_some() {
            self.remember(&id, link);
            headers.push(("Mcp-Session-Id", id.as_str()));
        }
        pen.json(status(&answer, is_current), &headers, &answer)
    }

    /// Keeps an agent, and forgets the one that was silent for the longest time when there are too many.
    fn remember(&self, id: &str, link: &Arc<Link>) {
        let mut sessions = lock(&self.sessions);
        if sessions.len() >= MOST_SESSIONS {
            let oldest = sessions.iter().min_by_key(|(_, (_, heard))| *heard).map(|(id, _)| id.clone());
            if let Some((link, _)) = oldest.and_then(|id| sessions.remove(&id)) {
                self.server.close(&link);
            }
        }
        sessions.insert(id.to_owned(), (link.clone(), Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(text: &str) -> io::Result<Option<Head>> {
        Head::read(&mut text.as_bytes())
    }

    #[test]
    fn requests_are_read_as_they_come() {
        let mut bytes = Permit::default();
        let read = head("POST /mcp?x=1 HTTP/1.1\r\nHost: a\r\nCONTENT-length:  5 \r\n\r\nhello").unwrap().unwrap();
        assert_eq!((read.method.as_str(), read.path.as_str(), read.is_old), ("POST", "/mcp", false));
        assert_eq!(read.get("content-length"), Some("5"));
        assert_eq!(read.body(&mut &b"hello, more"[..], &mut bytes, || Ok(())).unwrap(), b"hello");
        assert!(read.body(&mut &b"hell"[..], &mut bytes, || Ok(())).is_err());
        assert!(head("").unwrap().is_none());
        for wrong in ["nonsense\r\n\r\n", "GET / HTTP/1.1\r\nno header\r\n\r\n", "GET / HTTP/1.1\r\nHost: a\r\n"] {
            assert!(head(wrong).is_err(), "{wrong}");
        }
        let twice = "POST / HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n";
        assert!(head(twice).is_err());
        let endless = format!("GET / HTTP/1.1\r\n{}", "x: y\r\n".repeat(20_000));
        assert!(head(&endless).is_err());

        let read = head("POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap().unwrap();
        assert_eq!(
            read.body(&mut &b"5\r\nhello\r\n3;x=y\r\n, m\r\n0\r\n\r\n"[..], &mut bytes, || Ok(())).unwrap(),
            b"hello, m"
        );
        for wrong in ["5\r\nhel", "x\r\n", "fffffffff\r\n", "2\r\nhello\r\n0\r\n\r\n"] {
            assert!(read.body(&mut wrong.as_bytes(), &mut bytes, || Ok(())).is_err(), "{wrong}");
        }
    }

    #[test]
    fn who_talks_slowly_is_not_waited_for() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut slow = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (line, _) = listener.accept().unwrap();
        thread::spawn(move || {
            while slow.write_all(b"x").is_ok() {
                thread::sleep(Duration::from_millis(20));
            }
        });
        let started = Instant::now();
        let mut input = BufReader::new(Input { line: &line, until: Some(started + Duration::from_millis(200)) });
        let error = Head::read(&mut input).unwrap_err();
        assert!(matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn only_pages_of_this_computer_are_let_in() {
        for here in ["http://localhost", "http://localhost:3000", "http://127.0.0.1:80", "http://[::1]:8080"] {
            assert!(is_from_here(here), "{here}");
        }
        for elsewhere in ["null", "", "https://example.com", "http://localhost.example.com", "http://192.168.1.2"] {
            assert!(!is_from_here(elsewhere), "{elsewhere}");
        }
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
    }

    #[test]
    fn headers_and_body_have_to_agree() {
        let with = |lines: &str| head(&format!("POST /mcp HTTP/1.1\r\n{lines}\r\n")).unwrap().unwrap();
        let meta = json!({ VERSION: CURRENT });
        let call = json!({ "id": 1, "method": "tools/call", "params": { "name": "Grüße", "_meta": meta } });
        let version = format!("MCP-Protocol-Version: {CURRENT}\r\n");
        let right = with(&format!("{version}Mcp-Method: tools/call\r\nMcp-Name: =?base64?R3LDvMOfZQ==?=\r\n"));
        assert_eq!(check_headers(&right, &call), Ok(()));
        let code = |head: &Head, message: &Value| check_headers(head, message).unwrap_err()["error"]["code"].clone();
        for wrong in [
            String::new(),
            version.clone(),
            format!("{version}Mcp-Method: tools/call\r\n"),
            format!("{version}Mcp-Method: tools/list\r\nMcp-Name: =?base64?R3LDvMOfZQ==?=\r\n"),
            format!("{version}Mcp-Method: tools/call\r\nMcp-Name: other\r\n"),
            "MCP-Protocol-Version: 2025-06-18\r\n".to_owned(),
        ] {
            assert_eq!(code(&with(&wrong), &call), HEADER_MISMATCH, "{wrong}");
        }
        // Those before it said the version, or nothing.
        let ping = json!({ "id": 1, "method": "ping" });
        assert_eq!(check_headers(&with(""), &ping), Ok(()));
        assert_eq!(check_headers(&with("MCP-Protocol-Version: 2025-06-18\r\n"), &ping), Ok(()));
        assert_eq!(code(&with("MCP-Protocol-Version: 1999-01-01\r\n"), &ping), UNSUPPORTED_VERSION);
        assert_eq!(code(&with(&version), &ping), HEADER_MISMATCH);
    }
}
