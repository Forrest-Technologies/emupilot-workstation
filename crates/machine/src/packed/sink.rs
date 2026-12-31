//! Receives a disk from `qemu-img convert` and compresses it on the way.
//!
//! This is how every format that QEMU can read becomes a compressed disk without a temporary copy.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

use super::nbd::Export;
use super::writer::Writer;
use super::{BLOCK, Image};

/// Contents that stay where the new data does not replace them.
pub struct Below {
    pub image: Image,
    /// Parts of the disk that are replaced, in order. They hold zeros until something is written to them.
    pub replaced: Vec<Range<u64>>,
}

pub struct Sink {
    writer: Mutex<Option<Writer>>,
    size: u64,
    below: Option<Below>,
    /// Set by somebody who needs the disk for something else.
    cancelled: Arc<AtomicBool>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Blocks of which only a part has arrived.
    open: BTreeMap<u64, Vec<u8>>,
    /// Blocks before this one are complete.
    complete: u64,
    /// Blocks that change without being written, because they only lose data.
    pending: BTreeSet<u64>,
    problem: Option<String>,
}

impl Sink {
    pub fn new(writer: Writer, below: Option<Below>, cancelled: Arc<AtomicBool>) -> Self {
        let blocks = |r: &Range<u64>| r.start / BLOCK as u64..r.end.div_ceil(BLOCK as u64);
        let pending = below.iter().flat_map(|b| &b.replaced).flat_map(blocks).collect();
        let state = Mutex::new(State { pending, ..Default::default() });
        Self { size: writer.size(), writer: Mutex::new(Some(writer)), below, cancelled, state }
    }

    /// What the block holds before anything is written to it.
    fn initial(&self, block: u64) -> io::Result<Vec<u8>> {
        let mut data = vec![0; BLOCK];
        let Some(below) = &self.below else { return Ok(data) };
        let start = block * BLOCK as u64;
        let end = start + BLOCK as u64;
        let first = below.replaced.partition_point(|r| r.end <= start);
        let replaced = || below.replaced[first..].iter().take_while(|r| r.start < end);
        if replaced().next().is_some_and(|r| r.start <= start && r.end >= end) {
            return Ok(data);
        }
        below.image.read_block(block, &mut data)?;
        for r in replaced() {
            data[(r.start.max(start) - start) as usize..(r.end.min(end) - start) as usize].fill(0);
        }
        Ok(data)
    }

    fn put(&self, block: u64, data: Vec<u8>) -> io::Result<()> {
        match &*self.writer.lock().unwrap() {
            Some(writer) => writer.put(block, data),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn accept(&self, state: &mut State, offset: u64, data: &[u8]) -> io::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        let first = offset / BLOCK as u64;
        if first < state.complete {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the data did not arrive in order"));
        }
        // Whatever comes next lies behind this, so earlier blocks will not change any more.
        let later = state.open.split_off(&first);
        for (block, data) in std::mem::replace(&mut state.open, later) {
            self.put(block, data)?;
        }
        state.complete = first;

        let (mut block, mut within, mut rest) = (first, (offset % BLOCK as u64) as usize, data);
        while !rest.is_empty() {
            let (part, more) = rest.split_at(rest.len().min(BLOCK - within));
            state.pending.remove(&block);
            if part.len() == BLOCK {
                state.open.remove(&block);
                self.put(block, part.to_vec())?;
                state.complete = block + 1;
            } else {
                let buffer = match state.open.entry(block) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => e.insert(self.initial(block)?),
                };
                buffer[within..within + part.len()].copy_from_slice(part);
            }
            (block, within, rest) = (block + 1, 0, more);
        }
        Ok(())
    }

    /// The first thing that went wrong here, which QEMU only reports as an input/output error.
    pub fn problem(&self) -> Option<String> {
        self.state.lock().unwrap().problem.clone()
    }

    /// Ends without a result. Nothing writes to the file any more afterwards.
    pub fn abandon(&self) {
        let writer = self.writer.lock().unwrap().take();
        drop(writer);
    }

    /// Makes everything that arrived the current contents of the disk.
    pub fn finish(&self) -> Result<()> {
        anyhow::ensure!(!self.cancelled.load(Ordering::Relaxed), "cancelled");
        let mut state = self.state.lock().unwrap();
        for (block, data) in std::mem::take(&mut state.open) {
            self.put(block, data)?;
        }
        for block in std::mem::take(&mut state.pending) {
            if self.cancelled.load(Ordering::Relaxed) {
                anyhow::bail!("cancelled");
            }
            self.put(block, self.initial(block)?)?;
        }
        anyhow::ensure!(!self.cancelled.load(Ordering::Relaxed), "cancelled");
        self.writer.lock().unwrap().take().context("the disk is already complete")?.commit()
    }
}

impl Export for Sink {
    fn size(&self) -> u64 {
        self.size
    }

    /// `qemu-img` looks at the start of its target to find out about the alignment it needs.
    fn read(&self, _offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        buffer.fill(0);
        Ok(())
    }

    fn is_writable(&self) -> bool {
        true
    }

    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let result = self.accept(&mut state, offset, data);
        if let Err(e) = &result {
            state.problem.get_or_insert_with(|| e.to_string());
        }
        result
    }
}
