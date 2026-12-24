//! Messages over a pair of streams, one on each line, as programs exchange them over standard input and output.

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::protocol::{Link, Server};

/// Enough for a file of 64 MB in Base64.
const LONGEST_LINE: u64 = 96 << 20;
/// What one agent can have going on at the same time.
const MOST_REQUESTS: usize = 64;

/// Serves one agent until it closes `input`.
pub fn serve(server: &Arc<Server>, input: impl Read, output: impl Write + Send + 'static) {
    let output = Arc::new(Mutex::new(output));
    let send = move |message: Value| {
        let mut line = message.to_string();
        line.push('\n');
        let mut output = output.lock().unwrap();
        // Nobody is left to tell when this fails, and reading will fail as well.
        let _ = output.write_all(line.as_bytes()).and_then(|()| output.flush());
    };
    let send = Arc::new(send);
    let link = {
        let send = send.clone();
        Link::new(move |message| send(message))
    };
    let active = Arc::new(AtomicUsize::new(0));
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.by_ref().take(LONGEST_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.last() != Some(&b'\n') && line.len() as u64 == LONGEST_LINE => break,
            Ok(_) => {}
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
        // Notifications are about requests that came before them, and take no time.
        if message.get("id").is_none() || active.load(Ordering::SeqCst) >= MOST_REQUESTS {
            if let Some(answer) = server.answer(&link, &message) {
                send(answer);
            }
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let (server, link, send, active) = (server.clone(), link.clone(), send.clone(), active.clone());
        std::thread::spawn(move || {
            if let Some(answer) = server.answer(&link, &message) {
                send(answer);
            }
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
    server.close(&link);
}
