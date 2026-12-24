//! Links to software running inside the guest: QEMU's guest agent and EmuPilot Tools.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use emupilot_tools_proto::{GuestMessage, HostMessage, read_frame, write_frame};
use serde_json::{Value, json};

use crate::net::Stream;

/// QEMU guest agent, which many Linux distributions preinstall.
///
/// The agent answers one client at a time and may not be running at all, so every exchange opens its own
/// connection, synchronizes, and gives up quickly.
pub struct Agent<'a>(pub &'a Path);

impl Agent<'_> {
    pub fn call(&self, command: &str, arguments: Value) -> Result<Value> {
        let stream = Stream::connect(self.0)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut writer = stream.clone();
        let mut reader = BufReader::new(stream);

        // The 0xFF byte makes the agent drop any half-parsed input, and makes it prefix its answer the same
        // way, so whatever a previous client left behind is skipped.
        let token = uuid::Uuid::new_v4().as_u128() as u32;
        writer.write_all(&[0xFF])?;
        writeln!(writer, "{}", json!({ "execute": "guest-sync-delimited", "arguments": { "id": token } }))?;
        loop {
            read_past_marker(&mut reader)?;
            if read_reply(&mut reader)?.get("return").and_then(Value::as_u64) == Some(token as u64) {
                break;
            }
        }
        let mut request = json!({ "execute": command });
        if !arguments.is_null() {
            request["arguments"] = arguments;
        }
        writeln!(writer, "{request}")?;
        let reply = read_reply(&mut reader)?;
        if let Some(error) = reply.pointer("/error/desc").and_then(Value::as_str) {
            bail!("the guest agent refused '{command}': {error}");
        }
        Ok(reply.get("return").cloned().unwrap_or(Value::Null))
    }

    /// For commands that take the guest down and therefore never answer.
    pub fn send(&self, command: &str, arguments: Value) -> Result<()> {
        self.call("guest-ping", Value::Null).context("the guest agent is not responding")?;
        let mut stream = Stream::connect(self.0)?;
        writeln!(stream, "{}", json!({ "execute": command, "arguments": arguments }))?;
        Ok(())
    }

    pub fn addresses(&self) -> Result<Vec<String>> {
        Ok(parse_addresses(&self.call("guest-network-get-interfaces", Value::Null)?))
    }
}

fn read_past_marker(reader: &mut impl BufRead) -> Result<()> {
    let mut skipped = Vec::new();
    reader.take(1 << 20).read_until(0xFF, &mut skipped)?;
    if skipped.last() != Some(&0xFF) {
        bail!("the guest agent is not responding");
    }
    Ok(())
}

fn read_reply(reader: &mut impl BufRead) -> Result<Value> {
    let mut line = Vec::new();
    reader.take(8 << 20).read_until(b'\n', &mut line)?;
    serde_json::from_slice(&line).context("the guest agent sent an invalid answer")
}

fn parse_addresses(interfaces: &Value) -> Vec<String> {
    let mut found = Vec::new();
    for interface in interfaces.as_array().into_iter().flatten() {
        for address in interface.get("ip-addresses").and_then(Value::as_array).into_iter().flatten() {
            if let Some(ip) = address.get("ip-address").and_then(Value::as_str) {
                found.push(ip.to_owned());
            }
        }
    }
    rank_addresses(found)
}

/// Useful addresses first: IPv4, then global IPv6. Loopback and link-local are dropped.
pub fn rank_addresses(addresses: Vec<String>) -> Vec<String> {
    use std::net::IpAddr;
    let mut parsed: Vec<IpAddr> = addresses
        .iter()
        .filter_map(|a| a.split('%').next()?.parse().ok())
        .filter(|ip: &IpAddr| match ip {
            IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified(),
            IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unicast_link_local() && !v6.is_unspecified(),
        })
        .collect();
    parsed.sort_by_key(IpAddr::is_ipv6);
    parsed.dedup();
    parsed.iter().map(IpAddr::to_string).collect()
}

/// Connection to EmuPilot Tools. Dropping it frees the port for a new connection.
pub struct ToolsLink {
    stream: Stream,
    outbox: Arc<Outbox>,
}

impl ToolsLink {
    /// `on_message` runs on the reader thread; `None` is delivered once when the link ends.
    pub fn connect(
        path: &Path,
        mut on_message: impl FnMut(Option<(GuestMessage, Vec<u8>)>, &Arc<Outbox>) + Send + 'static,
    ) -> Result<Self> {
        let stream = Stream::connect(path)?;
        let mut reader = BufReader::with_capacity(64 << 10, stream.clone());
        let outbox = Arc::new(Outbox::default());
        let replies = outbox.clone();
        std::thread::Builder::new().name("tools-reader".into()).spawn(move || {
            while let Ok(frame) = read_frame::<GuestMessage>(&mut reader) {
                on_message(Some(frame), &replies);
            }
            on_message(None, &replies);
        })?;
        let (mut writer, frames) = (stream.clone(), outbox.clone());
        std::thread::Builder::new().name("tools-writer".into()).spawn(move || {
            while let Some(frame) = frames.next() {
                if writer.write_all(&frame).is_err() {
                    break;
                }
            }
            frames.close();
        })?;
        Ok(Self { stream, outbox })
    }

    pub fn outbox(&self) -> Arc<Outbox> {
        self.outbox.clone()
    }
}

impl Drop for ToolsLink {
    fn drop(&mut self) {
        self.outbox.close();
        self.stream.shutdown();
    }
}

/// Frames on their way to the guest. A guest that stops reading must never hold up the user interface, and
/// a large file must not delay a click, so bulk data waits behind everything else.
#[derive(Default)]
pub struct Outbox {
    state: Mutex<Queues>,
    changed: Condvar,
}

#[derive(Default)]
struct Queues {
    urgent: VecDeque<Vec<u8>>,
    bulk: VecDeque<Vec<u8>>,
    closed: bool,
}

const MAX_URGENT: usize = 256;
const MAX_BULK: usize = 4;

impl Outbox {
    /// Queues a message without waiting.
    pub fn send(&self, message: &HostMessage, payload: &[u8]) -> Result<()> {
        let frame = encode(message, payload)?;
        let mut q = self.state.lock().unwrap();
        if q.closed {
            bail!("EmuPilot Tools has disconnected.");
        }
        if q.urgent.len() >= MAX_URGENT {
            bail!("EmuPilot Tools is not responding.");
        }
        q.urgent.push_back(frame);
        self.changed.notify_all();
        Ok(())
    }

    /// Queues part of a file, waiting for the guest to catch up.
    pub fn send_bulk(&self, message: &HostMessage, payload: &[u8]) -> Result<()> {
        let frame = encode(message, payload)?;
        let q = self.state.lock().unwrap();
        let mut q = self.changed.wait_while(q, |q| !q.closed && q.bulk.len() >= MAX_BULK).unwrap();
        if q.closed {
            bail!("EmuPilot Tools disconnected before everything was copied.");
        }
        q.bulk.push_back(frame);
        self.changed.notify_all();
        Ok(())
    }

    fn next(&self) -> Option<Vec<u8>> {
        let q = self.state.lock().unwrap();
        let mut q = self.changed.wait_while(q, |q| !q.closed && q.urgent.is_empty() && q.bulk.is_empty()).unwrap();
        if q.closed {
            return None;
        }
        let frame = q.urgent.pop_front().or_else(|| q.bulk.pop_front());
        self.changed.notify_all();
        frame
    }

    fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.changed.notify_all();
    }
}

fn encode(message: &HostMessage, payload: &[u8]) -> Result<Vec<u8>> {
    let mut frame = Vec::new();
    write_frame(&mut frame, message, payload)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Listener;

    #[test]
    fn picks_routable_addresses_ipv4_first() {
        let interfaces = json!([
            { "name": "lo", "ip-addresses": [{ "ip-address": "127.0.0.1" }, { "ip-address": "::1" }] },
            { "name": "eth0", "ip-addresses": [
                { "ip-address": "fe80::1" }, { "ip-address": "fd00::5" }, { "ip-address": "192.168.80.128" }] },
            { "name": "down" }
        ]);
        assert_eq!(parse_addresses(&interfaces), ["192.168.80.128", "fd00::5"]);
    }

    #[test]
    fn agent_skips_leftovers_from_an_earlier_client() {
        let path = std::env::temp_dir().join(format!("emupilot-qga-{}.sock", std::process::id()));
        let listener = Listener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let stream = listener.accept(Duration::from_secs(5)).unwrap();
            let mut out = stream.clone();
            let mut input = BufReader::new(stream);
            let mut line = Vec::new();
            input.read_until(b'\n', &mut line).unwrap();
            let sync: Value = serde_json::from_slice(&line[1..]).unwrap();
            let id = &sync["arguments"]["id"];
            out.write_all(b"{\"return\": \"stale\"}\n\xFF{\"return\": 1}\n\xFF").unwrap();
            writeln!(out, "{}", json!({ "return": id })).unwrap();
            line.clear();
            input.read_until(b'\n', &mut line).unwrap();
            writeln!(out, "{}", json!({ "return": { "hello": true } })).unwrap();
        });
        assert_eq!(Agent(&path).call("guest-info", Value::Null).unwrap(), json!({ "hello": true }));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_stalled_guest_blocks_files_but_not_the_interface() {
        let outbox = Arc::new(Outbox::default());
        for _ in 0..MAX_BULK {
            outbox.send_bulk(&HostMessage::FileData { transfer: 1 }, b"x").unwrap();
        }
        let waiting = {
            let outbox = outbox.clone();
            std::thread::spawn(move || outbox.send_bulk(&HostMessage::FileEnd { transfer: 1 }, b""))
        };
        for _ in 0..MAX_URGENT {
            outbox.send(&HostMessage::ListApps, b"").unwrap();
        }
        assert!(outbox.send(&HostMessage::ListApps, b"").is_err());
        // A click overtakes the file.
        let first = outbox.next().unwrap();
        assert_eq!(read_frame::<HostMessage>(&mut first.as_slice()).unwrap().0, HostMessage::ListApps);
        assert!(!waiting.is_finished());
        outbox.close();
        assert!(waiting.join().unwrap().is_err());
        assert!(outbox.next().is_none());
    }
}
