//! Messages over a pair of streams, one on each line, as programs exchange them over standard input and output.

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::protocol::{Link, Permit, Server};

/// Enough for a file of 64 MB in Base64, including the newline.
pub(crate) const LONGEST_LINE: usize = 96 << 20;
const MOST_STREAMS: usize = 16;

/// Reserve before growing. A fresh vector per frame releases peak capacity before
/// the next blocking read. Never interpret the tail of an oversized line as JSON.
fn read_line(input: &mut impl BufRead, bytes: &mut Permit) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            return Ok(line);
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let n = end.map_or(chunk.len(), |i| i + 1);
        let length = line.len() + n;
        if length > LONGEST_LINE || (length == LONGEST_LINE && end.is_none()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if length > line.capacity() {
            let capacity = length.max(line.capacity() * 2).min(LONGEST_LINE);
            bytes.reserve(capacity)?;
            line.reserve_exact(capacity - line.len());
        }
        line.extend_from_slice(&chunk[..n]);
        input.consume(n);
        if end.is_some() {
            return Ok(line);
        }
    }
}

/// Serves one agent until it closes `input`.
pub fn serve(server: &Arc<Server>, input: impl Read, output: impl Write + Send + 'static) {
    let Some(stream) = Permit::one(&server.streams, MOST_STREAMS) else { return };
    serve_inner(server, input, output, stream);
}

/// Reserve capacity before allocating a thread stack. Dropping a rejected
/// connection closes its handles without blocking the listener.
pub fn spawn(
    server: &Arc<Server>,
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
    disconnect: impl FnOnce() + Send + 'static,
) {
    let Some(stream) = Permit::one(&server.streams, MOST_STREAMS) else { return };
    let server = server.clone();
    let _ = std::thread::Builder::new().name("MCP client".into()).spawn(move || {
        serve_inner(&server, input, output, stream);
        disconnect();
    });
}

fn serve_inner(server: &Arc<Server>, input: impl Read, output: impl Write + Send + 'static, _stream: Permit) {
    let output = Mutex::new(BufWriter::new(output));
    let send = Arc::new(move |message: Value| {
        let mut output = output.lock().unwrap();
        if serde_json::to_writer(&mut *output, &message).is_ok() {
            let _ = output.write_all(b"\n").and_then(|()| output.flush());
        }
    });
    let link = {
        let send = send.clone();
        Link::new(move |message| send(message))
    };
    let mut input = BufReader::new(input);
    loop {
        let mut bytes = server.frame();
        let Ok(line) = read_line(&mut input, &mut bytes) else { break };
        if line.is_empty() {
            break;
        }
        let text = line.trim_ascii();
        if text.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(text) else {
            let error = json!({ "code": -32700, "message": "This is not JSON." });
            send(json!({ "jsonrpc": "2.0", "id": null, "error": error }));
            continue;
        };
        drop(line);
        match server.prepare(&link, &message, bytes) {
            Err(Some(answer)) => send(answer),
            Err(None) => {}
            Ok(request) => {
                let (server, worker, send) = (server.clone(), link.clone(), send.clone());
                if std::thread::Builder::new()
                    .spawn(move || {
                        send(server.run(&worker, &request, message, &*send));
                    })
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    server.close(&link);
}
