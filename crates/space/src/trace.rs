//! Follows the programs of a space from one system call to the next.

use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    os::fd::RawFd,
    rc::Rc,
};

use anyhow::{Context, Result};

use crate::{
    calls::{Pending, Step},
    filter,
    load::{Program, Stub, load},
    pace::Pace,
    pty,
    space::Entry,
    sys::{self, Errno, Regs, trace},
    tree::Tree,
    users::User,
};

/// What runs, and as whom.
pub struct Setup {
    /// Where, and as whom.
    pub entry: Entry,
    /// Finds the way into another space by its name, for a user if one is given.
    pub spaces: Spaces,
    /// Programs in the background go on when the first one has ended.
    pub linger: bool,
    /// Gets the result of the first program as text, once it has ended.
    pub report: Option<RawFd>,
    /// The first program gets the terminal for itself, as after a login.
    pub terminal: bool,
    /// The program and its arguments. Empty for the shell of the user.
    pub words: Vec<Vec<u8>>,
}

pub type Spaces = Box<dyn Fn(&str, Option<&str>) -> Result<Entry>>;

/// What is known about a thread of the space.
pub(crate) struct Thread {
    pub process: i32,
    pub user: User,
    /// The files it sees.
    pub tree: Rc<Tree>,
    /// The path of its program in the space.
    pub program: Rc<[u8]>,
    /// The system call whose result matters.
    pub pending: Option<Pending>,
    /// What it asked to run.
    pub start: Option<Box<Program>>,
    /// What it is loading right now. The files have to stay open for that long.
    pub loading: Option<Box<Program>>,
    /// Files that were opened up for a call of root, with the modes they had.
    pub pried: Vec<(CString, u32)>,
    pub tried: bool,
    /// Where its program keeps memory for the texts that the kernel should read instead.
    pub desk: Option<u64>,
    /// The part of that memory that is in use for its system call.
    pub slot: Option<u32>,
}

pub struct Tracer {
    pub(crate) spaces: Spaces,
    pub(crate) helper: CString,
    /// User and group of the app.
    pub(crate) me: (u32, u32),
    pub(crate) threads: HashMap<i32, Thread>,
    /// New threads that stopped before whoever started them told about it.
    early: HashSet<i32>,
    stub: Stub,
    /// Sockets whose names had to be written in another way, by what the kernel knows them as.
    pub(crate) sockets: HashMap<Vec<u8>, Vec<u8>>,
    /// Ports that only a real root may use, and which ones are used instead.
    pub(crate) ports: HashMap<u16, u16>,
    pub(crate) first_free_port: u16,
    pub(crate) next_file: RawFd,
    /// Kernels before 4.8 ask the filter first, and then stop at the beginning of the call.
    filter_first: bool,
    /// Which parts of the memory for texts are in use. Threads can share memory in many ways, so the parts are given
    /// out to all of them together.
    pub(crate) desks: u64,
    pub(crate) pace: Pace,
}

/// The process that a thread belongs to.
fn process_of(thread: i32) -> Option<i32> {
    let status = std::fs::read_to_string(format!("/proc/{thread}/status")).ok()?;
    status.lines().find_map(|l| l.strip_prefix("Tgid:"))?.trim().parse().ok()
}

/// Tells the result of a program to whoever waits for it, once.
pub fn tell(report: RawFd, code: i32) {
    let text = code.to_string();
    unsafe {
        libc::write(report, text.as_ptr().cast(), text.len());
        libc::close(report);
    }
}

/// A result as shells know it.
pub fn code(status: i32) -> i32 {
    if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) }
}

/// Whether a kernel with this name, such as `4.4.302-perf`, comes before a version.
fn is_older(kernel: &str, version: (u32, u32)) -> bool {
    let mut parts = kernel.split(|c: char| !c.is_ascii_digit()).map_while(|part| part.parse().ok());
    parts.next().zip(parts.next()).is_some_and(|kernel| kernel < version)
}

/// Finds a program in the folders for programs, as a shell does.
pub(crate) fn search(tree: &Tree, name: &[u8], env: &[Vec<u8>]) -> Option<Vec<u8>> {
    if name.contains(&b'/') {
        return Some(name.to_vec());
    }
    let path = env.iter().find_map(|e| e.strip_prefix(b"PATH=")).unwrap_or(b"/usr/bin:/bin");
    let mut all = path.split(|b| *b == b':').map(|folder| [folder, b"/", name].concat());
    let runs = |path: &Vec<u8>| {
        let place = tree.find(path, true).ok();
        place.and_then(|p| sys::stat(&p.c_host(), true).ok()).is_some_and(|s| !s.is_folder() && s.mode & 0o111 != 0)
    };
    all.find(|path| !name.is_empty() && runs(path))
}

impl Tracer {
    /// Runs the first program and all it starts. Returns its result once nothing is left that has to go on.
    pub fn run(setup: Setup) -> Result<i32> {
        let Setup { entry, spaces, linger, report, terminal, words } = setup;
        let words = entry.command(&words);
        // Somebody waits until this is closed, which no other program may put off.
        if let Some(report) = report {
            unsafe { libc::fcntl(report, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        // Every process begins as another one of this one.
        let helper = std::env::current_exe()?.canonicalize()?;
        let ports = std::fs::read_to_string("/proc/sys/net/ipv4/ip_unprivileged_port_start").ok();
        let mut tracer = Self {
            spaces,
            helper: sys::c(crate::tree::bytes(&helper)),
            me: unsafe { (libc::getuid(), libc::getgid()) },
            threads: HashMap::new(),
            early: HashSet::new(),
            stub: Stub::find()?,
            sockets: HashMap::new(),
            ports: HashMap::new(),
            first_free_port: ports.and_then(|p| p.trim().parse().ok()).unwrap_or(1024),
            next_file: 500,
            filter_first: is_older(&sys::kernel(), (4, 8)),
            desks: 0,
            pace: Pace::new(),
        };
        sys::survive_forbidden_calls();
        let missing = || format!("There is no program '{}' in this space.", String::from_utf8_lossy(&words[0]));
        let path = search(&entry.tree, &words[0], &entry.env).with_context(missing)?;
        let main = launch(&path, &words, &entry.env, &entry.folder, terminal)?;
        let thread = Thread {
            process: main,
            user: entry.user.clone(),
            tree: entry.tree.clone(),
            program: Rc::from(&b"/"[..]),
            pending: None,
            start: None,
            loading: None,
            pried: Vec::new(),
            tried: false,
            desk: None,
            slot: None,
        };
        tracer.threads.insert(main, thread);
        let mut result = None;
        loop {
            let (thread, status) = match trace::wait(-1) {
                Ok(news) => news,
                Err(libc::EINTR) => {
                    tracer.pace.tick();
                    continue;
                }
                // Nobody is left.
                Err(_) => break,
            };
            if !libc::WIFSTOPPED(status) {
                tracer.release(thread);
                tracer.threads.remove(&thread);
                tracer.pace.gone(thread);
                tracer.early.remove(&thread);
                if thread == main && result.is_none() {
                    result = Some(code(status));
                    report.inspect(|report| tell(*report, code(status)));
                    if !linger {
                        // The kernel ends the others together with this process.
                        break;
                    }
                    // Whoever reads what the first program writes should not have to wait for the others.
                    pty::let_go();
                }
            } else if !tracer.threads.contains_key(&thread) {
                tracer.early.insert(thread);
            } else {
                // Whoever was killed in the meantime cannot be asked anything, and the loop hears of that next.
                let _ = tracer.stopped(thread, status >> 8 & 0xff, status >> 16);
            }
        }
        result.context("The program was lost")
    }

    fn stopped(&mut self, thread: i32, signal: i32, event: i32) -> Result<(), Errno> {
        use trace::event::*;
        match event {
            SECCOMP => self.entered(thread),
            FORK | VFORK | CLONE => {
                let child = trace::message(thread)?;
                self.adopt(thread, child, event == CLONE)?;
                trace::resume(trace::CONT, thread, 0)
            }
            EXEC => self.started(thread),
            // It stays stopped, as with Ctrl+Z, until somebody lets it continue.
            STOP if matches!(signal, libc::SIGSTOP | libc::SIGTSTP | libc::SIGTTIN | libc::SIGTTOU) => {
                trace::resume(trace::LISTEN, thread, 0)
            }
            0 if signal == libc::SIGTRAP | 0x80 => self.left(thread),
            0 if signal == libc::SIGSYS && trace::is_forbidden(thread)? => self.forbidden(thread),
            0 => trace::resume(trace::CONT, thread, signal),
            _ => trace::resume(trace::CONT, thread, 0),
        }
    }

    fn adopt(&mut self, whose: i32, child: i32, may_be_thread: bool) -> Result<(), Errno> {
        let process = if may_be_thread { process_of(child).unwrap_or(child) } else { child };
        let parent = self.threads.get(&whose).ok_or(libc::ESRCH)?;
        let thread = Thread {
            process,
            user: parent.user.clone(),
            tree: parent.tree.clone(),
            program: parent.program.clone(),
            pending: None,
            start: None,
            loading: None,
            pried: Vec::new(),
            tried: false,
            desk: parent.desk,
            slot: None,
        };
        self.threads.insert(child, thread);
        self.pace.born(whose, child);
        if self.early.remove(&child) {
            let _ = trace::resume(trace::CONT, child, 0);
        }
        Ok(())
    }

    /// The kernel has read what was written for it.
    fn release(&mut self, thread: i32) {
        if let Some(slot) = self.threads.get_mut(&thread).and_then(|t| t.slot.take()) {
            self.desks &= !(1 << slot);
        }
    }

    /// A thread is about to make a system call.
    fn entered(&mut self, thread: i32) -> Result<(), Errno> {
        self.pace.event(thread);
        let mut regs = trace::regs(thread)?;
        let before = regs;
        match self.enter(thread, &mut regs).unwrap_or_else(|e| Step::Done(-i64::from(e))) {
            Step::Go => trace::resume(trace::CONT, thread, 0),
            Step::Done(result) => {
                trace::skip_call(thread)?;
                self.finish(thread, before, result)
            }
            Step::Then(after, paths) => {
                if regs != before {
                    trace::set_regs(thread, &regs)?;
                }
                if let Some(state) = self.threads.get_mut(&thread) {
                    state.pending = Some(Pending { twice: self.filter_first, before, after, paths });
                }
                trace::resume(trace::SYSCALL, thread, 0)
            }
        }
    }

    /// Programs expect all registers but the first to survive a system call.
    fn finish(&self, thread: i32, before: Regs, result: i64) -> Result<(), Errno> {
        let mut regs = before;
        regs.x[0] = result as u64;
        trace::set_regs(thread, &regs)?;
        trace::resume(trace::CONT, thread, 0)
    }

    /// A system call that was changed has ended.
    fn left(&mut self, thread: i32) -> Result<(), Errno> {
        let pending = self.threads.get_mut(&thread).and_then(|t| t.pending.as_mut());
        if pending.is_some_and(|p| std::mem::take(&mut p.twice)) {
            return trace::resume(trace::SYSCALL, thread, 0);
        }
        self.release(thread);
        let Some(pending) = self.threads.get_mut(&thread).and_then(|t| t.pending.take()) else {
            return trace::resume(trace::CONT, thread, 0);
        };
        let before = pending.before;
        let result = trace::regs(thread)?.x[0] as i64;
        match self.leave(thread, pending, result) {
            Some(result) => self.finish(thread, before, result),
            None => {
                // Once more, from the instruction that made the call.
                let again = Regs { pc: before.pc - 4, ..before };
                trace::set_regs(thread, &again)?;
                trace::resume(trace::CONT, thread, 0)
            }
        }
    }

    /// Android does not let apps make this call at all.
    fn forbidden(&mut self, thread: i32) -> Result<(), Errno> {
        let mut regs = trace::regs(thread)?;
        let before = regs;
        let call = regs.call();
        if call == libc::SYS_accept {
            // The newer one does the same and is allowed.
            regs.x[8] = libc::SYS_accept4 as u64;
            regs.x[3] = 0;
            regs.pc -= 4;
            trace::set_regs(thread, &regs)?;
            return trace::resume(trace::CONT, thread, 0);
        }
        let result = match self.enter(thread, &mut regs) {
            Ok(Step::Done(result)) => result,
            Err(e) => -i64::from(e),
            // Those are for administrators, and programs know what it means when they are refused.
            _ if matches!(call, libc::SYS_mount | libc::SYS_umount2 | libc::SYS_pivot_root | libc::SYS_sethostname) => {
                -i64::from(libc::EPERM)
            }
            // Programs then use what older kernels have.
            _ => -i64::from(libc::ENOSYS),
        };
        self.release(thread);
        self.finish(thread, before, result)
    }

    /// The kernel has started the helper. Nothing of it has run yet.
    fn started(&mut self, thread: i32) -> Result<(), Errno> {
        // When not the first thread of a process does this, it takes over the number of the first.
        let former = trace::message(thread)?;
        self.release(former);
        self.release(thread);
        let mut state = self.threads.remove(&former).ok_or(libc::ESRCH)?;
        state.pending = None;
        state.process = thread;
        let program = state.start.take();
        if let Some(program) = &program {
            state.program = Rc::from(&program.path[..]);
            state.user = program.user.clone();
            state.tree = program.tree.clone();
        }
        state.desk = None;
        self.threads.insert(thread, state);
        let Some(program) = program else { return trace::resume(trace::CONT, thread, 0) };
        match load(thread, &self.stub, &program) {
            Ok(desk) => {
                let state = self.threads.get_mut(&thread).ok_or(libc::ESRCH)?;
                (state.desk, state.loading) = (Some(desk), Some(program));
            }
            Err(error) => self.fail(thread, &program.path, error),
        }
        trace::resume(trace::CONT, thread, 0)
    }

    /// There is no way back for a program that could not be loaded, as nothing is left of the one before.
    pub(crate) fn fail(&self, thread: i32, path: &[u8], error: Errno) {
        let why = std::io::Error::from_raw_os_error(error);
        eprint!("emupilot: {} cannot be loaded: {why}\r\n", String::from_utf8_lossy(path));
        unsafe { libc::kill(thread, libc::SIGKILL) };
    }
}

/// Starts the first process. It waits until it is followed, and then does everything as a part of the space.
fn launch(path: &[u8], words: &[Vec<u8>], env: &[Vec<u8>], folder: &[u8], terminal: bool) -> Result<i32> {
    let texts = |all: &[Vec<u8>]| all.iter().map(|w| sys::c(w.clone())).collect::<Vec<_>>();
    let pointers = |all: &[CString]| all.iter().map(|w| w.as_ptr()).chain([std::ptr::null()]).collect::<Vec<_>>();
    let (path, folder, words, env) = (sys::c(path), sys::c(folder), texts(words), texts(env));
    let (words, env) = (pointers(&words), pointers(&env));
    let mut gate = [0; 2];
    // Keys such as Ctrl+C are for the programs of the space, and not for the one that watches over them.
    const KEYS: [i32; 6] =
        [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU, libc::SIGHUP];
    unsafe {
        sys::check(libc::pipe2(gate.as_mut_ptr(), libc::O_CLOEXEC)).map_err(std::io::Error::from_raw_os_error)?;
        for signal in KEYS {
            libc::signal(signal, libc::SIG_IGN);
        }
        let child = libc::fork();
        if child == 0 {
            // From here on, nothing may need memory from the allocator.
            for signal in KEYS.into_iter().chain([libc::SIGSYS, libc::SIGPIPE]) {
                libc::signal(signal, libc::SIG_DFL);
            }
            // Android starts apps with one that hides every new file from the other users of the space.
            libc::umask(0o022);
            let mut go = 0u8;
            let ready = libc::read(gate[0], (&raw mut go).cast(), 1) == 1 && (!terminal || pty::own().is_ok());
            if ready && filter::install().is_ok() {
                libc::chdir(c"/".as_ptr());
                libc::chdir(folder.as_ptr());
                libc::execve(path.as_ptr(), words.as_ptr(), env.as_ptr());
            }
            let error = sys::errno();
            let why = libc::strerror(error);
            for part in [c"emupilot: The first program cannot start: ".as_ptr(), why, c"\r\n".as_ptr()] {
                libc::write(2, part.cast(), libc::strlen(part));
            }
            libc::_exit(if error == libc::ENOENT { 127 } else { 126 });
        }
        libc::close(gate[0]);
        let followed = if child < 0 { Err(sys::errno()) } else { trace::seize(child) };
        if let Err(error) = followed {
            libc::close(gate[1]);
            return Err(std::io::Error::from_raw_os_error(error)).context("The programs of the space cannot be followed");
        }
        libc::write(gate[1], b"x".as_ptr().cast(), 1);
        libc::close(gate[1]);
        Ok(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_kernels_are_known_by_their_names() {
        assert!(is_older("4.4.302-perf+", (4, 8)));
        assert!(!is_older("4.14.186", (4, 8)));
        assert!(!is_older("6.18.58.1-microsoft-standard-WSL2", (4, 8)));
        assert!(!is_older("", (4, 8)));
    }
}
