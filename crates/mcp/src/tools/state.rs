//! What is remembered between the uses of tools.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::{Context, Result};
use emupilot_core::remote::Run;
use emupilot_core::vm::Vm;
use uuid::Uuid;

/// Finished programs whose output can still be read.
const KEPT_RUNS: usize = 30;
/// More than EmuPilot Tools remembers.
const KEPT_DESCRIPTIONS: usize = 8;

/// One agent at the screen of one virtual machine.
#[derive(Default)]
pub struct Desk {
    pub vm: Weak<Vm>,
    /// Resolution of the guest in the last picture the agent got.
    pub seen: Option<(usize, usize)>,
    /// Where the agent has put the pointer, in pixels of the guest.
    pub pointer: Option<(usize, usize)>,
    /// Buttons it holds down.
    pub buttons: u8,
    /// How far a mouse that only knows movements has to go for a pixel, as far as that is known.
    pub pull: Option<(f64, f64)>,
    /// The windows it has read, each with the last element in it. 0 stands for none.
    described: VecDeque<(u32, u64)>,
}

impl Desk {
    pub fn remember(&mut self, last_element: u32, window: u64) {
        // EmuPilot Tools counts from the beginning when it is started again.
        self.described.retain(|(last, _)| *last < last_element);
        self.described.push_back((last_element, window));
        if self.described.len() > KEPT_DESCRIPTIONS {
            self.described.pop_front();
        }
    }

    /// The window an element is in.
    pub fn window_of(&self, element: u32) -> Option<u64> {
        self.described.iter().find(|(last, _)| element <= *last).map(|(_, window)| *window)
    }
}

type SharedDesk = Arc<Mutex<Desk>>;

/// A program started for an agent.
pub struct Started {
    pub vm: Arc<Vm>,
    pub run: Arc<Run>,
    /// The first line of what the agent wrote.
    pub label: String,
    /// How far each of the two streams was read.
    pub read: Mutex<[u64; 2]>,
}

#[derive(Default)]
pub struct State {
    /// By connection and virtual machine.
    desks: Mutex<HashMap<(u64, Uuid), SharedDesk>>,
    /// Mouse and keyboard of a virtual machine are used by one agent at a time.
    hands: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    runs: Mutex<BTreeMap<u32, Arc<Started>>>,
    last_run: AtomicU32,
}

impl State {
    pub fn desk(&self, connection: u64, vm: &Arc<Vm>) -> SharedDesk {
        let mut desks = self.desks.lock().unwrap();
        let new = || Arc::new(Mutex::new(Desk { vm: Arc::downgrade(vm), ..Desk::default() }));
        desks.entry((connection, vm.id)).or_insert_with(new).clone()
    }

    pub fn hands(&self, vm: Uuid) -> Arc<Mutex<()>> {
        self.hands.lock().unwrap().entry(vm).or_default().clone()
    }

    /// Lets go of whatever an agent held when it left.
    pub fn forget(&self, connection: u64) {
        let gone: Vec<_> = self.desks.lock().unwrap().extract_if(|(c, _), _| *c == connection).collect();
        for (_, desk) in gone {
            let desk = desk.lock().unwrap_or_else(PoisonError::into_inner);
            if desk.buttons != 0
                && let Some(session) = desk.vm.upgrade().and_then(|vm| vm.session())
            {
                let (x, y) = desk.pointer.unwrap_or_default();
                session.display.pointer(x, y, 0);
            }
        }
    }

    pub fn keep(&self, vm: Arc<Vm>, run: Arc<Run>, label: &str) -> u32 {
        let id = self.last_run.fetch_add(1, Ordering::Relaxed) + 1;
        let mut runs = self.runs.lock().unwrap();
        runs.insert(id, Arc::new(Started { vm, run, label: label.into(), read: Mutex::default() }));
        let over: Vec<_> = runs.iter().filter(|(_, s)| s.run.status().is_over()).map(|(id, _)| *id).collect();
        for old in over.iter().take(over.len().saturating_sub(KEPT_RUNS)) {
            runs.remove(old);
        }
        id
    }

    pub fn run(&self, id: u32) -> Result<Arc<Started>> {
        let run = self.runs.lock().unwrap().get(&id).cloned();
        run.with_context(|| format!("There is no command {id}, or it ended a while ago."))
    }

    pub fn runs(&self) -> Vec<(u32, Arc<Started>)> {
        self.runs.lock().unwrap().iter().map(|(id, started)| (*id, started.clone())).collect()
    }
}
