//! Recordings of what the emulated hardware does: events inside QEMU, and packets on the network.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use super::Hardware;
use super::tap::Tap;

/// A busy guest fills disks quickly, so recordings end by themselves at this size.
const LIMIT: u64 = 512 << 20;
/// What QEMU can write to its log besides events. The later ones exist only for emulated processors.
const LOG_ITEMS: [&str; 11] =
    ["guest_errors", "unimp", "invalid_mem", "mmu", "int", "cpu_reset", "in_asm", "exec", "nochain", "cpu", "pcall"];
/// A place for QEMU's log where nothing is kept.
const NOWHERE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
const EVENTS: &str = "events";
const PACKETS: &str = "packets";

#[derive(Debug, Clone, Serialize)]
pub struct Recording {
    pub file: PathBuf,
    pub bytes: u64,
    /// It ended because it had become too large.
    pub full: bool,
}

struct Running {
    file: PathBuf,
    ended: Arc<Ended>,
}

struct Ended {
    done: AtomicBool,
    full: AtomicBool,
    /// Commands that end it.
    commands: Vec<(&'static str, Value)>,
}

#[derive(Default)]
pub struct Recordings(Mutex<HashMap<&'static str, Running>>);

impl Hardware {
    /// Events whose name matches a pattern such as `pci_nvme_*`, and whether they are being recorded.
    pub fn trace_events(&self, pattern: &str) -> Result<Vec<(String, bool)>> {
        let events = self.session.qmp.execute("trace-event-get-state", json!({ "name": pattern }))?;
        let events = events.as_array().into_iter().flatten().filter(|e| e["state"] != "unavailable");
        Ok(events.map(|e| (e["name"].as_str().unwrap_or_default().to_owned(), e["state"] == "enabled")).collect())
    }

    /// Records events, and `items` of QEMU's log, until [`Hardware::stop_events`].
    pub fn record_events(&self, patterns: &[String], items: &[String]) -> Result<PathBuf> {
        ensure!(!patterns.is_empty() || !items.is_empty(), "Name the events or log items to record.");
        if let Some(unknown) = items.iter().find(|i| !LOG_ITEMS.contains(&i.as_str())) {
            bail!("'{unknown}' is not one of the log items: {}.", LOG_ITEMS.join(", "));
        }
        for pattern in patterns {
            // Everything at once records the recording.
            ensure!(pattern.len() > 2, "Choose a narrower pattern than '{pattern}'.");
            ensure!(!self.trace_events(pattern)?.is_empty(), "No event matches '{pattern}'.");
        }
        self.log_to(self.new_capture("events", "log")?, patterns, items, true)
    }

    /// Hands an event to whoever reads it, until [`Hardware::stop_events`].
    pub(super) fn tap_event(&self, event: &str) -> Result<Tap> {
        let tap = Tap::open(self.new_capture("code", "pipe")?).context("making a pipe for what QEMU says")?;
        self.log_to(tap.path.clone(), &[event.to_owned()], &[], false)?;
        Ok(tap)
    }

    fn log_to(&self, file: PathBuf, patterns: &[String], items: &[String], is_kept: bool) -> Result<PathBuf> {
        let switch = |on: bool| {
            let set = move |name| json!({ "name": name, "enable": on, "ignore-unavailable": true });
            patterns.iter().map(move |p| ("trace-event-set-state", set(p)))
        };
        let monitor = |line: String| ("human-monitor-command", json!({ "command-line": line }));
        let path = file.to_string_lossy().replace('\\', "/");
        let mut start = vec![monitor(format!("logfile \"{path}\""))];
        if !items.is_empty() {
            start.push(monitor(format!("log {}", items.join(","))));
        }
        start.extend(switch(true));
        // Events go to the log even without log items, so QEMU would keep the file open.
        let end =
            switch(false).chain([monitor("log none".into()), monitor(format!("logfile \"{NOWHERE}\""))]).collect();
        self.record(EVENTS, file, start, end, is_kept)
    }

    pub fn stop_events(&self) -> Result<Recording> {
        self.end(EVENTS)
    }

    /// Records the packets of a network adapter until [`Hardware::stop_packets`], in the format of Wireshark.
    pub fn record_packets(&self, nic: &str) -> Result<PathBuf> {
        let nics = self.vm.status().config.nics;
        ensure!(nics.iter().any(|n| n.id == nic), "This machine has no network adapter named '{nic}'.");
        let file = self.new_capture("packets", "pcap")?;
        let path = file.to_string_lossy().replace('\\', "/");
        let object = json!({ "qom-type": "filter-dump", "id": PACKETS, "netdev": nic, "file": path });
        let end = vec![("object-del", json!({ "id": PACKETS }))];
        self.record(PACKETS, file, vec![("object-add", object)], end, true)
    }

    pub fn stop_packets(&self) -> Result<Recording> {
        self.end(PACKETS)
    }

    fn new_capture(&self, name: &str, extension: &str) -> Result<PathBuf> {
        let folder = self.vm.capture_folder()?;
        let path = |n| folder.join(format!("{name}-{n}.{extension}"));
        Ok((1..).map(path).find(|p| !p.exists()).unwrap())
    }

    fn record(
        &self,
        kind: &'static str,
        file: PathBuf,
        start: Vec<(&'static str, Value)>,
        commands: Vec<(&'static str, Value)>,
        is_kept: bool,
    ) -> Result<PathBuf> {
        let mut recordings = self.session.bench.recordings.0.lock().unwrap();
        if let Some(running) = recordings.get(kind) {
            bail!("The {kind} are being recorded already, to {}. Stop that first.", running.file.display());
        }
        let qmp = self.session.qmp.clone();
        let ended = Arc::new(Ended { done: AtomicBool::new(false), full: AtomicBool::new(false), commands });
        for (command, arguments) in start {
            if let Err(e) = qmp.execute(command, arguments) {
                for (command, arguments) in &ended.commands {
                    let _ = qmp.execute(command, arguments.clone());
                }
                return Err(e);
            }
        }
        recordings.insert(kind, Running { file: file.clone(), ended: ended.clone() });
        if !is_kept {
            return Ok(file);
        }
        let (watched, size_of) = (ended, file.clone());
        std::thread::spawn(move || {
            while !watched.done.load(Ordering::SeqCst) && !qmp.is_closed() {
                std::thread::sleep(Duration::from_millis(300));
                if std::fs::metadata(&size_of).is_ok_and(|m| m.len() > LIMIT)
                    && !watched.done.swap(true, Ordering::SeqCst)
                {
                    watched.full.store(true, Ordering::SeqCst);
                    for (command, arguments) in &watched.commands {
                        let _ = qmp.execute(command, arguments.clone());
                    }
                }
            }
        });
        Ok(file)
    }

    fn end(&self, kind: &'static str) -> Result<Recording> {
        let running = self.session.bench.recordings.0.lock().unwrap().remove(kind);
        let running = running.with_context(|| format!("No {kind} are being recorded."))?;
        if !running.ended.done.swap(true, Ordering::SeqCst) {
            for (command, arguments) in &running.ended.commands {
                self.session.qmp.execute(command, arguments.clone())?;
            }
        }
        let bytes = std::fs::metadata(&running.file).map(|m| m.len()).unwrap_or(0);
        Ok(Recording { file: running.file, bytes, full: running.ended.full.load(Ordering::SeqCst) })
    }
}
