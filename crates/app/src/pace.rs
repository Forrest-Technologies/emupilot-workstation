//! Keeps painting in step with the screen.
//!
//! A guest can change its picture thousands of times a second. The first change after a rest is painted at once,
//! and those that follow closely share the paint for the next refresh.

use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, Instant};

use uuid::Uuid;
use windows::Win32::Graphics::Dwm::DwmFlush;

use crate::{console, unity};

/// Changes further apart than this are painted as they come. It is a little less than a frame of the fastest
/// guests that keep a pace of their own.
const REST: Duration = Duration::from_millis(8);

struct State {
    waiting: Vec<Uuid>,
    last: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { waiting: Vec::new(), last: None });
static WORK: Condvar = Condvar::new();

/// Called from the threads that hear from QEMU.
pub fn frame_ready(id: Uuid) {
    {
        let mut state = STATE.lock().unwrap();
        if state.waiting.contains(&id) {
            return;
        }
        if !state.waiting.is_empty() || state.last.is_some_and(|last| last.elapsed() < REST) {
            state.waiting.push(id);
            start();
            WORK.notify_one();
            return;
        }
        state.last = Some(Instant::now());
    }
    show(id);
}

fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        std::thread::Builder::new().name("pace".into()).spawn(run).expect("the system refused to create a thread");
    });
}

fn run() {
    loop {
        drop(WORK.wait_while(STATE.lock().unwrap(), |state| state.waiting.is_empty()));
        // Returns when the desktop has been put together, which is the best time to begin the next picture.
        let began = Instant::now();
        if unsafe { DwmFlush() }.is_err() || began.elapsed() < Duration::from_micros(200) {
            std::thread::sleep(REST);
        }
        let ready = {
            let mut state = STATE.lock().unwrap();
            state.last = Some(Instant::now());
            std::mem::take(&mut state.waiting)
        };
        ready.into_iter().for_each(show);
    }
}

fn show(id: Uuid) {
    console::repaint(id);
    unity::repaint(id);
}
