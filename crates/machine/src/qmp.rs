//! QEMU Machine Protocol client: one JSON object per line over a [`Stream`].

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::net::Stream;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct QmpEvent {
    pub name: String,
    pub data: Value,
}

// Even a monitor that never sends a newline must not grow a String indefinitely.
fn read_message(reader: &mut impl BufRead, line: &mut String, limit: u64) -> io::Result<usize> {
    line.clear();
    let count = reader.take(limit + 1).read_line(line)?;
    if count as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "QEMU monitor message too large"));
    }
    Ok(count)
}

// A reconnect can receive the previous display's disconnect event before
// the new greeting. Discard stale events without extending the byte budget.
fn read_greeting(reader: &mut impl BufRead) -> Result<()> {
    let mut line = String::new();
    let mut remaining = 1 << 20;
    for _ in 0..=8 {
        let count = read_message(reader, &mut line, remaining).context("waiting for the QEMU monitor greeting")?;
        remaining -= count as u64;
        let greeting: Value = serde_json::from_str(&line).context("QEMU monitor sent an invalid greeting")?;
        if greeting.get("QMP").is_some() {
            return Ok(());
        }
        if !greeting["event"].is_string() {
            bail!("QEMU monitor sent an unexpected greeting: {}", line.trim());
        }
    }
    bail!("Too many events before the QEMU monitor greeting")
}

type Pending = Arc<Mutex<HashMap<u64, Sender<Result<Value>>>>>;

pub struct Qmp {
    writer: Mutex<Stream>,
    #[cfg(target_os = "macos")]
    resume: Mutex<()>,
    pending: Pending,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
}

impl Qmp {
    /// Connects and negotiates. `on_event` runs on the reader thread and must not call back into the
    /// client; `None` is delivered once when the connection ends.
    pub fn connect(path: &Path, on_event: impl Fn(Option<QmpEvent>) + Send + 'static) -> Result<Arc<Self>> {
        let stream = Stream::connect(path).with_context(|| format!("connecting to {}", path.display()))?;
        Self::greet(stream, on_event)
    }

    fn greet(stream: Stream, on_event: impl Fn(Option<QmpEvent>) + Send + 'static) -> Result<Arc<Self>> {
        let mut reader = BufReader::new(stream.clone());

        // The greeting is read under a deadline: a socket that accepts but never speaks belongs to a
        // monitor that already has another client.
        reader.get_ref().set_read_timeout(Some(Duration::from_secs(10)))?;
        read_greeting(&mut reader)?;
        reader.get_ref().set_read_timeout(None)?;

        let pending = Pending::default();
        let closed = Arc::new(AtomicBool::new(false));
        let client = Arc::new(Self {
            writer: Mutex::new(stream),
            #[cfg(target_os = "macos")]
            resume: Mutex::new(()),
            pending: pending.clone(),
            next_id: AtomicU64::new(1),
            closed: closed.clone(),
        });

        std::thread::Builder::new().name("qmp-reader".into()).spawn(move || {
            let mut line = String::new();
            loop {
                match read_message(&mut reader, &mut line, 32 << 20) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Ok(mut message) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(name) = message.get("event").and_then(Value::as_str).map(str::to_owned) {
                    let data = message.get_mut("data").map(Value::take).unwrap_or(Value::Null);
                    on_event(Some(QmpEvent { name, data }));
                } else if let Some(id) = message.get("id").and_then(Value::as_u64)
                    && let Some(reply) = pending.lock().unwrap().remove(&id)
                {
                    let _ = reply.send(decode_reply(message));
                }
            }
            closed.store(true, Ordering::SeqCst);
            pending.lock().unwrap().clear();
            on_event(None);
        })?;

        client.execute("qmp_capabilities", Value::Null)?;
        Ok(client)
    }

    /// Retries [`Qmp::connect`] until QEMU has created its monitor socket.
    pub fn connect_retry(
        path: &Path,
        timeout: Duration,
        still_alive: impl Fn() -> bool,
        on_event: impl Fn(Option<QmpEvent>) + Send + Clone + 'static,
    ) -> Result<Arc<Self>> {
        let deadline = Instant::now() + timeout;
        loop {
            if path.exists() {
                match Stream::connect(path) {
                    // QEMU takes one client at a time, and macOS refuses a second one instead of letting it wait.
                    Ok(stream) => return Self::greet(stream, on_event),
                    Err(_) if Instant::now() < deadline => {}
                    Err(e) => return Err(e).context("connecting to the QEMU monitor"),
                }
            }
            if !still_alive() {
                bail!("QEMU exited before its monitor became available");
            }
            if Instant::now() >= deadline {
                bail!("QEMU did not open its monitor within {} seconds", timeout.as_secs());
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn execute(&self, command: &str, arguments: Value) -> Result<Value> {
        self.execute_for(command, arguments, DEFAULT_TIMEOUT)
    }

    /// Keep a concurrent client from resuming between the status check and the register dump.
    #[cfg(target_os = "macos")]
    pub fn paused_monitor(&self, arguments: Value) -> Result<Value> {
        let _guard = self.resume.lock().unwrap();
        if self.execute("query-status", Value::Null)?["status"] != "paused" {
            bail!("Pause the ARM64 VM to inspect registers with Hypervisor.framework.");
        }
        self.execute("human-monitor-command", arguments)
    }

    pub fn execute_for(&self, command: &str, arguments: Value, timeout: Duration) -> Result<Value> {
        #[cfg(target_os = "macos")]
        let _guard = (command == "cont").then(|| self.resume.lock().unwrap());
        if self.is_closed() {
            bail!("the virtual machine's monitor connection is closed");
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut request = json!({ "execute": command, "id": id });
        if !arguments.is_null() {
            request["arguments"] = arguments;
        }
        let (tx, rx) = channel();
        self.pending.lock().unwrap().insert(id, tx);

        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(b'\n');
        let sent = self.writer.lock().unwrap().write_all(&bytes);
        if let Err(e) = sent {
            self.pending.lock().unwrap().remove(&id);
            return Err(e).context("writing to the QEMU monitor");
        }
        match rx.recv_timeout(timeout) {
            Ok(reply) => reply.with_context(|| format!("QEMU rejected '{command}'")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                if self.is_closed() {
                    bail!("the virtual machine exited while running '{command}'")
                }
                bail!("QEMU did not answer '{command}' within {} seconds", timeout.as_secs())
            }
        }
    }

    pub fn close(&self) {
        self.writer.lock().unwrap().shutdown();
    }
}

impl Drop for Qmp {
    fn drop(&mut self) {
        self.close();
    }
}

/// A negative reply is distinct from losing the connection after sending a command.
#[derive(Debug)]
pub struct Rejected(String);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejected {}

fn decode_reply(mut message: Value) -> Result<Value> {
    if let Some(error) = message.get("error") {
        let text = error.get("desc").and_then(Value::as_str).unwrap_or("unknown error");
        return Err(Rejected(text.to_owned()).into());
    }
    Ok(message.get_mut("return").map(Value::take).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn hvf_register_inspection_requires_pause_and_excludes_resume() -> Result<()> {
        let (client, mut server) = Stream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(5)))?;
        server.write_all(b"{\"QMP\":{}}\n")?;
        let mut reader = BufReader::new(server.clone());
        let mut receive = |name: &str| -> Result<Value> {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let message: Value = serde_json::from_str(&line)?;
            assert_eq!(message["execute"], name);
            Ok(message["id"].clone())
        };
        let mut reply = |id: Value, result: Value| writeln!(server, "{}", json!({"id": id, "return": result}));
        let connect = std::thread::spawn(move || Qmp::greet(client, |_| {}));
        reply(receive("qmp_capabilities")?, json!({}))?;
        let qmp = connect.join().unwrap()?;
        let inspect = || {
            let qmp = qmp.clone();
            std::thread::spawn(move || qmp.paused_monitor(json!({"command-line": "info registers"})))
        };
        let running = inspect();
        reply(receive("query-status")?, json!({"status": "running"}))?;
        assert!(running.join().unwrap().unwrap_err().to_string().contains("Pause the ARM64 VM"));
        let paused = inspect();
        let status = receive("query-status")?;
        assert!(qmp.resume.try_lock().is_err());
        let resuming = qmp.clone();
        let resume = std::thread::spawn(move || resuming.execute("cont", Value::Null));
        reply(status, json!({"status": "paused"}))?;
        let registers = receive("human-monitor-command")?;
        assert!(qmp.resume.try_lock().is_err());
        reply(registers, json!("CPU#0"))?;
        assert_eq!(paused.join().unwrap()?, "CPU#0");
        reply(receive("cont")?, json!({}))?;
        resume.join().unwrap()?;
        qmp.close();
        Ok(())
    }

    #[test]
    fn reconnect_accepts_a_late_display_event_before_the_greeting() {
        let event = "{\"event\":\"VNC_DISCONNECTED\"}\n";
        let input = format!("{event}{{\"QMP\":{{}}}}\nnext\n");
        let mut stream = input.as_bytes();
        read_greeting(&mut stream).unwrap();
        assert_eq!(stream, b"next\n");
        assert!(read_greeting(&mut event.repeat(9).as_bytes()).is_err());
        assert!(read_greeting(&mut b"{\"return\":{}}\n".as_slice()).is_err());
    }

    #[test]
    fn monitor_reader_bounds_unterminated_messages_and_preserves_framing() {
        let mut stream = b"123\n45\n67890".as_slice();
        let mut line = String::new();
        assert_eq!(read_message(&mut stream, &mut line, 4).unwrap(), 4);
        assert_eq!(read_message(&mut stream, &mut line, 4).unwrap(), 3);
        assert_eq!(line, "45\n");
        assert_eq!(read_message(&mut stream, &mut line, 4).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn only_an_explicit_monitor_error_proves_a_command_was_rejected() {
        let error = decode_reply(json!({"error": {"desc": "paused"}})).context("cont").unwrap_err();
        assert!(error.is::<Rejected>());
        assert_eq!(error.root_cause().to_string(), "paused");
        assert!(!anyhow::Error::from(io::Error::from(io::ErrorKind::BrokenPipe)).is::<Rejected>());
    }
}
