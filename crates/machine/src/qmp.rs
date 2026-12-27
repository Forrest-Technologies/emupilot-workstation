//! QEMU Machine Protocol client: one JSON object per line over a [`Stream`].

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::net::Stream;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct QmpEvent {
    pub name: String,
    pub data: Value,
}

type Pending = Arc<Mutex<HashMap<u64, Sender<Result<Value>>>>>;

pub struct Qmp {
    writer: Mutex<Stream>,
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
        let mut line = String::new();
        reader.read_line(&mut line).context("waiting for the QEMU monitor greeting")?;
        let greeting: Value = serde_json::from_str(&line).context("QEMU monitor sent an invalid greeting")?;
        if greeting.get("QMP").is_none() {
            bail!("QEMU monitor sent an unexpected greeting: {}", line.trim());
        }
        reader.get_ref().set_read_timeout(None)?;

        let pending = Pending::default();
        let closed = Arc::new(AtomicBool::new(false));
        let client = Arc::new(Self {
            writer: Mutex::new(stream),
            pending: pending.clone(),
            next_id: AtomicU64::new(1),
            closed: closed.clone(),
        });

        std::thread::Builder::new().name("qmp-reader".into()).spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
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

    pub fn execute_for(&self, command: &str, arguments: Value, timeout: Duration) -> Result<Value> {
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

fn decode_reply(mut message: Value) -> Result<Value> {
    if let Some(error) = message.get("error") {
        let text = error.get("desc").and_then(Value::as_str).unwrap_or("unknown error");
        return Err(anyhow!("{text}"));
    }
    Ok(message.get_mut("return").map(Value::take).unwrap_or(Value::Null))
}
