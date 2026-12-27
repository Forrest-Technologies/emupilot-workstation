//! Keeps programs on the same processor as the one that follows them, for as long as that is faster.
//!
//! A program that stops for a system call wakes the tracer, and that wakes the program again. When they are on different
//! processors, each of these has to be brought back from its sleep, which takes many times longer than all the rest. On
//! one processor they just take turns. So whoever makes such a call comes to the processor of the tracer, and may go
//! where it likes again as soon as it has not made one for a moment, because then it computes or sleeps.

use std::collections::HashMap;

use crate::sys::ITIMER_REAL;

type Cpus = [u64; 16];

/// How long a moment is, in microseconds.
const TICK: i64 = 2000;
/// After so many of them, the scheduler gets the chance to choose another processor.
const TERM: u32 = 64;

pub struct Pace {
    all: Cpus,
    /// The fast ones among them.
    good: Cpus,
    here: Option<usize>,
    /// Who is on this processor, and when they made their last call.
    guests: HashMap<i32, u32>,
    /// Threads that chose their processors themselves.
    chosen: HashMap<i32, Cpus>,
    now: u32,
    ticking: bool,
}

fn has(cpus: &Cpus, cpu: usize) -> bool {
    cpus.get(cpu / 64).is_some_and(|part| part >> (cpu % 64) & 1 == 1)
}

fn one(cpu: usize) -> Cpus {
    let mut cpus = [0; 16];
    cpus[cpu / 64] = 1 << (cpu % 64);
    cpus
}

fn members(cpus: &Cpus) -> impl Iterator<Item = usize> {
    (0..16 * 64).filter(|cpu| has(cpus, *cpu))
}

fn put(thread: i32, cpus: &Cpus) -> bool {
    unsafe { libc::sched_setaffinity(thread, size_of::<Cpus>(), cpus.as_ptr().cast()) == 0 }
}

/// Phones have slow processors next to fast ones. `speed` is what the kernel says about each, if it says anything.
fn fast(all: &Cpus, speed: impl Fn(usize) -> Option<u32>) -> Cpus {
    let speeds: Vec<_> = members(all).map(|cpu| (cpu, speed(cpu).unwrap_or(1024))).collect();
    let most = speeds.iter().map(|(_, speed)| *speed).max().unwrap_or(0);
    let mut good = [0; 16];
    for (cpu, _) in speeds.iter().filter(|(_, speed)| *speed * 10 >= most * 7) {
        good[cpu / 64] |= 1 << (cpu % 64);
    }
    good
}

impl Pace {
    pub fn new() -> Self {
        let mut all = [0u64; 16];
        unsafe { libc::sched_getaffinity(0, size_of::<Cpus>(), all.as_mut_ptr().cast()) };
        extern "C" fn nothing(_: i32) {}
        unsafe {
            // Waiting has to end when the time is up, so it is not asked to continue.
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = nothing as *const () as usize;
            libc::sigaction(libc::SIGALRM, &action, std::ptr::null_mut());
        }
        let speed = |cpu| {
            let speed = std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity"));
            speed.ok()?.trim().parse().ok()
        };
        let good = fast(&all, speed);
        Self { all, good, here: None, guests: HashMap::new(), chosen: HashMap::new(), now: 0, ticking: false }
    }

    fn clock(&mut self, on: bool) {
        if self.ticking != on {
            self.ticking = on;
            let time = libc::timeval { tv_sec: 0, tv_usec: if on { TICK as _ } else { 0 } };
            let timer = libc::itimerval { it_interval: time, it_value: time };
            unsafe { libc::setitimer(ITIMER_REAL, &timer, std::ptr::null_mut()) };
        }
    }

    /// Settles on a processor, if there is a choice.
    fn settle(&mut self) -> Option<usize> {
        if self.here.is_none() {
            members(&self.all).nth(1)?;
            let now = unsafe { libc::sched_getcpu() }.max(0) as usize;
            let cpu = if has(&self.good, now) { now } else { members(&self.good).next()? };
            self.here = put(0, &one(cpu)).then_some(cpu);
        }
        self.here
    }

    /// A thread has stopped for a system call and is about to go on.
    pub fn event(&mut self, thread: i32) {
        if let Some(last) = self.guests.get_mut(&thread) {
            *last = self.now;
            return;
        }
        if self.chosen.contains_key(&thread) {
            return;
        }
        if let Some(here) = self.settle()
            && put(thread, &one(here))
        {
            self.guests.insert(thread, self.now);
            self.clock(true);
        }
    }

    pub fn born(&mut self, parent: i32, child: i32) {
        // The kernel lets them inherit where they may run.
        if self.guests.contains_key(&parent) {
            self.guests.insert(child, self.now);
        } else if let Some(cpus) = self.chosen.get(&parent) {
            self.chosen.insert(child, *cpus);
        }
    }

    pub fn gone(&mut self, thread: i32) {
        self.guests.remove(&thread);
        self.chosen.remove(&thread);
    }

    /// Another moment is over.
    pub fn tick(&mut self) {
        let leaves = self.now.is_multiple_of(TERM);
        self.guests.retain(|thread, last| {
            let stays = *last == self.now && !leaves;
            if !stays {
                put(*thread, &self.all);
            }
            stays
        });
        self.now = self.now.wrapping_add(1);
        if self.guests.is_empty() {
            if self.here.take().is_some() {
                put(0, &self.all);
            }
            self.clock(false);
        }
    }

    /// What a thread should be told about where it can run, if that is not what the kernel says.
    pub fn cpus(&self, thread: i32) -> Option<&Cpus> {
        self.guests.contains_key(&thread).then_some(&self.all)
    }

    /// A thread chooses for itself.
    pub fn choose(&mut self, thread: i32, cpus: &[u8]) {
        let mut chosen = [0u64; 16];
        for (part, bytes) in chosen.iter_mut().zip(cpus.as_chunks::<8>().0) {
            *part = u64::from_le_bytes(*bytes);
        }
        self.guests.remove(&thread);
        self.chosen.insert(thread, chosen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processors_are_counted_as_the_kernel_does() {
        let cpus = one(70);
        assert_eq!(cpus[1], 1 << 6);
        assert_eq!(members(&cpus).collect::<Vec<_>>(), [70]);
        assert!(!has(&cpus, 6) && !has(&cpus, 5000));
    }

    #[test]
    fn slow_processors_are_left_alone() {
        let mut all = [0; 16];
        all[0] = 0b1110_1111;
        // Four small ones, three large ones, one of which is not to be used, and a very large one.
        let speed = |cpu| Some([250, 250, 250, 250, 800, 800, 800, 1024][cpu]);
        assert_eq!(members(&fast(&all, speed)).collect::<Vec<_>>(), [5, 6, 7]);
        assert_eq!(fast(&all, |_| None), all);
    }
}
