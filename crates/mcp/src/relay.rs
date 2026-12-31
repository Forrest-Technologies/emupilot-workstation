//! Connects an agent that talks over standard input and output with the application, wherever that is.
//!
//! The application comes and goes: it may not run yet, and it may be closed or updated while the agent stays. The
//! agent does not have to know. It only learns that what was being worked on at that moment has failed.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::protocol::{BUSY, INVALID_REQUEST};
use crate::transport::LONGEST_LINE;

const MOST_WAITING: usize = 32;
const SAVED_BYTES: usize = 64 << 10;

/// Both directions have the same framing limit. Drop large allocations before
/// blocking for the next message, even when that message never arrives.
fn read_frame(input: &mut impl BufRead, line: &mut Vec<u8>, limit: usize) -> io::Result<bool> {
    line.clear();
    if line.capacity() > SAVED_BYTES {
        *line = Vec::new();
    }
    let n = input.take(limit as u64).read_until(b'\n', line)?;
    if n == limit && line.last() != Some(&b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(n != 0)
}

/// Both directions of a connection to the application.
pub struct Connection {
    pub from: Box<dyn Read + Send>,
    pub to: Box<dyn Write + Send>,
}

/// As much of a message as it takes to pass it on.
#[derive(Deserialize)]
struct Envelope {
    id: Option<Value>,
    method: Option<String>,
}

struct Shared<W> {
    output: W,
    /// Requests without an answer so far, by their id as text, and the connection they went through.
    waiting: HashMap<String, u64>,
    /// The number of the connection that works.
    current: Option<u64>,
    /// The answer to a handshake the agent did not make itself.
    unasked: Option<String>,
}

impl<W: Write> Shared<W> {
    fn write(&mut self, line: &[u8]) -> io::Result<()> {
        self.output.write_all(line)?;
        self.output.flush()
    }

    fn fail(&mut self, id: Value, code: i32, message: &str) {
        let error = json!({ "code": code, "message": message });
        let line = json!({ "jsonrpc": "2.0", "id": id, "error": error });
        let _ = self.write(format!("{line}\n").as_bytes());
    }
}

/// Passes messages on until the agent closes `input`. `connect` makes a connection, and starts the application
/// first if it has to.
pub fn relay(
    mut connect: impl FnMut() -> io::Result<Connection>,
    input: impl Read,
    output: impl Write + Send + 'static,
) -> io::Result<()> {
    let shared = Shared { output, waiting: HashMap::new(), current: None, unasked: None };
    let shared = Arc::new(Mutex::new(shared));
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    let mut to: Option<Box<dyn Write + Send>> = None;
    let mut handshake: Option<Vec<u8>> = None;
    let mut number = 0;
    loop {
        if !read_frame(&mut input, &mut line, LONGEST_LINE)? {
            return Ok(());
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        if line.last() != Some(&b'\n') {
            line.push(b'\n');
        }
        let envelope = serde_json::from_slice(&line).unwrap_or(Envelope { id: None, method: None });
        let is_handshake = envelope.method.as_deref() == Some("initialize");
        let request = envelope.id.filter(|id| envelope.method.is_some() && (id.is_string() || id.is_number()));
        let key = request.as_ref().map(Value::to_string);
        if let (Some(key), Some(id)) = (&key, &request) {
            let mut shared = shared.lock().unwrap();
            if shared.waiting.contains_key(key) {
                shared.fail(id.clone(), INVALID_REQUEST, "That request id is already in use.");
                continue;
            }
            let saved: usize = shared.waiting.keys().map(String::len).sum();
            if shared.waiting.len() >= MOST_WAITING || saved + key.len() > SAVED_BYTES {
                shared.fail(id.clone(), BUSY, "Too many outstanding requests or request id bytes. Try again later.");
                continue;
            }
        }

        // The second attempt is for a connection that turns out to be gone while it is used.
        let mut problem = None;
        for _ in 0..2 {
            if to.is_none() || shared.lock().unwrap().current != Some(number) {
                number += 1;
                match open(&mut connect, &shared, number, handshake.as_deref().filter(|_| !is_handshake)) {
                    Ok(connection) => to = Some(connection),
                    Err(e) => {
                        to = None;
                        problem = Some(e);
                        break;
                    }
                }
            }
            if let Some(key) = &key {
                shared.lock().unwrap().waiting.insert(key.clone(), number);
            }
            let sent = to.as_mut().map(|to| to.write_all(&line).and_then(|()| to.flush()));
            match sent {
                Some(Ok(())) => {
                    problem = None;
                    break;
                }
                Some(Err(e)) => problem = Some(e),
                None => {}
            }
            // Whoever reads from this connection must not report the failure of what is tried again.
            if let Some(key) = &key {
                shared.lock().unwrap().waiting.remove(key);
            }
            to = None;
        }
        if is_handshake {
            // Keep replay bounded even if client capabilities were enormous.
            handshake = Some(if line.len() <= SAVED_BYTES {
                line.clone()
            } else {
                br#"{"jsonrpc":"2.0","method":"initialize","params":{}}"#.to_vec()
            });
        }
        if let (Some(problem), Some(id)) = (problem, request) {
            shared.lock().unwrap().fail(id, -32603, &format!("EmuPilot Workstation cannot be reached: {problem}"));
        }
    }
}

fn open<W: Write + Send + 'static>(
    connect: &mut impl FnMut() -> io::Result<Connection>,
    shared: &Arc<Mutex<Shared<W>>>,
    number: u64,
    handshake: Option<&[u8]>,
) -> io::Result<Box<dyn Write + Send>> {
    let Connection { from, mut to } = connect()?;
    {
        let mut shared = shared.lock().unwrap();
        shared.current = Some(number);
        shared.unasked = handshake.map(|_| "\"emupilot-workstation-again\"".to_owned());
    }
    if let Some(handshake) = handshake {
        let mut again: Value = serde_json::from_slice(handshake)?;
        again["id"] = "emupilot-workstation-again".into();
        to.write_all(format!("{again}\n").as_bytes())?;
    }
    let shared = shared.clone();
    std::thread::Builder::new().spawn(move || listen(from, &shared, number))?;
    Ok(to)
}

fn listen<W: Write>(from: impl Read, shared: &Mutex<Shared<W>>, number: u64) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    while read_frame(&mut from, &mut line, LONGEST_LINE).unwrap_or(false) && line.last() == Some(&b'\n') {
        let envelope = serde_json::from_slice(&line).unwrap_or(Envelope { id: None, method: None });
        let mut shared = shared.lock().unwrap();
        let answered = envelope.id.filter(|_| envelope.method.is_none()).map(|id| id.to_string());
        if shared.current == Some(number) && answered.is_some() && answered == shared.unasked {
            shared.unasked = None;
        } else {
            if let Some(id) = answered
                && shared.waiting.get(&id) == Some(&number)
            {
                shared.waiting.remove(&id);
            }
            if shared.write(&line).is_err() {
                break;
            }
        }
    }
    let mut shared = shared.lock().unwrap();
    if shared.current == Some(number) {
        shared.current = None;
    }
    let lost: Vec<String> = shared.waiting.iter().filter(|(_, w)| **w == number).map(|(id, _)| id.clone()).collect();
    for id in lost {
        if shared.waiting.remove(&id).is_some() {
            shared.fail(
                serde_json::from_str(&id).unwrap_or(Value::Null),
                -32603,
                "EmuPilot Workstation was closed while it worked on this. It is started again when it is needed.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{PipeReader, PipeWriter, pipe};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::*;

    /// The application's end of a connection.
    struct Side {
        from: BufReader<PipeReader>,
        to: PipeWriter,
    }

    impl Side {
        fn read(&mut self) -> Value {
            let mut line = String::new();
            self.from.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn write(&mut self, message: Value) {
            self.to.write_all(format!("{message}\n").as_bytes()).unwrap();
        }
    }

    fn start() -> (Side, Receiver<Side>) {
        let (input, to) = pipe().unwrap();
        let (from, output) = pipe().unwrap();
        let (connected, connections) = channel();
        std::thread::spawn(move || {
            let connect = || {
                let (theirs, to) = pipe()?;
                let (from, answers) = pipe()?;
                let side = Side { from: BufReader::new(theirs), to: answers };
                connected.send(side).map_err(|_| io::Error::other("it does not start"))?;
                Ok(Connection { from: Box::new(from), to: Box::new(to) })
            };
            relay(connect, input, output).unwrap();
        });
        (Side { from: BufReader::new(from), to }, connections)
    }

    #[test]
    fn an_agent_outlives_the_application() {
        let (mut agent, connections) = start();
        let next = || connections.recv_timeout(Duration::from_secs(5)).unwrap();
        agent.write(json!({ "id": 0, "method": "initialize", "params": { "clientInfo": { "name": "x" } } }));
        let mut app = next();
        assert_eq!(app.read()["method"], "initialize");
        app.write(json!({ "id": 0, "result": "hello" }));
        assert_eq!(agent.read()["result"], "hello");

        agent.write(json!({ "id": "a", "method": "slow" }));
        agent.write(json!({ "id": "b", "method": "quick" }));
        assert_eq!((app.read()["id"].clone(), app.read()["id"].clone()), ("a".into(), "b".into()));
        app.write(json!({ "method": "notifications/progress" }));
        app.write(json!({ "id": "b", "result": 1 }));
        assert_eq!(agent.read()["method"], "notifications/progress");
        assert_eq!(agent.read()["result"], 1);
        drop(app);
        let lost = agent.read();
        assert_eq!((&lost["id"], &lost["error"]["code"]), (&"a".into(), &(-32603).into()));

        // The next one gets the handshake again, and the agent does not see its answer.
        agent.write(json!({ "id": 2, "method": "ping" }));
        let mut app = next();
        let again = app.read();
        assert_eq!((&again["method"], &again["params"]["clientInfo"]["name"]), (&"initialize".into(), &"x".into()));
        app.write(json!({ "id": again["id"], "result": "hello" }));
        assert_eq!(app.read()["id"], 2);
        app.write(json!({ "id": 2, "result": "pong" }));
        assert_eq!(agent.read()["result"], "pong");
    }

    #[test]
    fn unanswered_requests_are_bounded_and_cancellation_still_passes() {
        let (mut agent, connections) = start();
        for id in 0..=MOST_WAITING {
            agent.write(json!({ "id": id, "method": "slow" }));
        }
        let mut app = connections.recv_timeout(Duration::from_secs(5)).unwrap();
        for id in 0..MOST_WAITING {
            assert_eq!(app.read()["id"], id);
        }
        let busy = agent.read();
        assert_eq!(busy["id"], MOST_WAITING);
        assert_eq!(busy["error"]["code"], BUSY);
        agent.write(json!({ "method": "notifications/cancelled", "params": { "requestId": 0 } }));
        assert_eq!(app.read()["method"], "notifications/cancelled");
        app.write(json!({ "id": 0, "result": "ended" }));
        assert_eq!(agent.read()["result"], "ended");
        agent.write(json!({ "id": 100, "method": "ping" }));
        assert_eq!(app.read()["id"], 100);
    }

    #[test]
    fn an_application_that_does_not_start_is_reported() {
        let (mut agent, connections) = start();
        drop(connections);
        agent.write(json!({ "id": 7, "method": "ping" }));
        let answer = agent.read();
        assert_eq!(answer["id"], 7);
        assert!(answer["error"]["message"].as_str().unwrap().contains("it does not start"), "{answer}");
    }
}

#[cfg(test)]
mod framing_tests {
    use super::*;

    #[test]
    fn a_peak_is_released_before_waiting_for_another_frame() {
        let mut line = Vec::new();
        let mut input = vec![b'x'; SAVED_BYTES + 1];
        input.extend_from_slice(b"\n{}\n");
        let mut input = &input[..];
        assert!(read_frame(&mut input, &mut line, LONGEST_LINE).unwrap());
        assert!(line.capacity() > SAVED_BYTES);
        assert!(read_frame(&mut input, &mut line, LONGEST_LINE).unwrap());
        assert_eq!(line, b"{}\n");
        assert!(line.capacity() <= SAVED_BYTES);
        assert!(!read_frame(&mut input, &mut line, LONGEST_LINE).unwrap());
        assert!(read_frame(&mut &b"123\n"[..], &mut line, 4).unwrap());
        assert_eq!(read_frame(&mut &b"1234\n"[..], &mut line, 4).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
