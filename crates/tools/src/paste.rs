//! Files that were copied on the host and are pasted here. The clipboard holds a list of them, and what is in them
//! comes from the host when a program asks for it.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emupilot_tools_proto::copied::CopiedFiles;
use emupilot_tools_proto::{FILE_CHUNK, FileError, GuestMessage};
use emupilot_winkit::promise::{self, PromisedFile};

use crate::session::Outbox;

/// A drive on the host may have to wake up first, or a cloud has to be asked.
const PATIENCE: Duration = Duration::from_secs(60);

type Part = Result<Vec<u8>, FileError>;

/// Reads from the host that have not been answered.
#[derive(Default)]
pub struct Fetches {
    waiting: Mutex<HashMap<u64, Sender<Part>>>,
    last: AtomicU64,
}

impl Fetches {
    pub fn finish(&self, request: u64, part: Part) {
        let waiting = self.waiting.lock().unwrap().remove(&request);
        if let Some(waiting) = waiting {
            let _ = waiting.send(part);
        }
    }

    /// The host has started over and will not answer these.
    pub fn abandon(&self) {
        self.waiting.lock().unwrap().clear();
    }

    fn fetch(&self, outbox: &Outbox, offer: u64, file: usize, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let request = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, answer) = channel();
        self.waiting.lock().unwrap().insert(request, sender);
        let length = length.min(FILE_CHUNK) as u32;
        outbox.send(GuestMessage::ClipboardFile { request, offer, file: file as u32, offset, length }, Vec::new());
        let part = answer.recv_timeout(PATIENCE);
        self.waiting.lock().unwrap().remove(&request);
        match part {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(e)) => Err(io::Error::other(format!("{e:?}"))),
            Err(_) => Err(io::ErrorKind::TimedOut.into()),
        }
    }
}

/// Puts what was copied on the host into the clipboard here.
pub fn offer(list: CopiedFiles, fetches: &Arc<Fetches>, outbox: &Arc<Outbox>) {
    let (fetches, outbox, offer) = (fetches.clone(), outbox.clone(), list.offer);
    let promised = list.files.into_iter().map(|f| PromisedFile {
        name: f.name,
        folder: f.folder,
        size: f.size,
        modified: f.modified,
    });
    let fetch = move |file, offset, length| fetches.fetch(&outbox, offer, file, offset, length);
    let _ = promise::offer(promised.collect(), Arc::new(fetch));
}
