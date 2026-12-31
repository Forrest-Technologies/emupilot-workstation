//! Lets AI agents use the virtual machines, as far as the user wants that.
//!
//! Agents start `emupilot-workstation mcp`, which passes their messages on to the running app through a socket. The app
//! asks the user before something is allowed for the first time, shows what agents are doing, and lets the user
//! take over at any moment.

use std::collections::HashMap;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use emupilot_core::agents::{Agents as Rules, LOG, OLD_LOG, Permission, Right};
use emupilot_core::net::{Listener, Stream};
use emupilot_core::setup::Software;
use emupilot_core::vm::{Env, Vm};
use emupilot_mcp::relay::{Connection, relay};
use emupilot_mcp::{Caller, Host, Server, transport};
use uuid::Uuid;

use crate::app::{app, ui};
use crate::win::*;
use crate::{dialogs, launch};

/// Agents give up on a tool after a minute at the earliest.
const PATIENCE: Duration = Duration::from_secs(50);
/// What came in while the user was refusing something does not lead to another question.
const REFUSAL: Duration = Duration::from_secs(20);
/// Agents think for a while between two steps.
const PRESENCE: Duration = Duration::from_secs(45);
const LONGEST_LOG: u64 = 1 << 20;

/// What an agent does with a virtual machine.
#[derive(Debug, Clone)]
pub struct Usage {
    pub name: String,
    pub what: String,
    at: Instant,
    /// When it last changed something or used the mouse.
    acted: Option<Instant>,
    /// The user wants to be alone with it.
    pub taken: bool,
}

struct State {
    /// What the user has allowed until the app closes.
    session: Rules,
    open: Vec<Right>,
    refused: Vec<(Right, Instant)>,
    usage: HashMap<Uuid, Usage>,
}

pub struct Agents {
    env: Arc<Env>,
    me: Weak<Agents>,
    server: Mutex<Weak<Server>>,
    vms: Mutex<Vec<Arc<Vm>>>,
    state: Mutex<State>,
    answered: Condvar,
    /// Held while the user looks at a question, so that there is one at a time.
    asking: Mutex<()>,
    downloading: AtomicBool,
}

pub fn socket(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("agents.sock")
}

impl Agents {
    pub fn new(env: Arc<Env>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            env,
            me: me.clone(),
            server: Mutex::default(),
            vms: Mutex::default(),
            state: Mutex::new(State {
                session: Rules::default(),
                open: Vec::new(),
                refused: Vec::new(),
                usage: HashMap::new(),
            }),
            answered: Condvar::new(),
            asking: Mutex::default(),
            downloading: AtomicBool::new(false),
        })
    }

    /// Waits for agents from now on.
    pub fn listen(self: &Arc<Self>, socket: PathBuf, load: impl FnOnce()) {
        // Queue early connections in the socket backlog, but do not serve a
        // partial library while existing guests are being reattached.
        let _ = std::fs::create_dir_all(socket.parent().unwrap_or(Path::new(".")));
        let listener = Listener::bind(&socket);
        load();
        let Ok(listener) = listener else { return };
        let server = Server::new(self.clone());
        *self.server.lock().unwrap() = Arc::downgrade(&server);
        std::thread::spawn(move || {
            loop {
                let Ok(stream) = listener.wait() else {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                };
                transport::spawn(&server, stream.clone(), stream.clone(), move || {
                    stream.shutdown();
                });
            }
        });
    }

    /// The library has changed.
    pub fn publish(&self, vms: Vec<Arc<Vm>>) {
        *self.vms.lock().unwrap() = vms;
    }

    /// Whether an agent waits for something, or may soon want more.
    pub fn is_working(&self) -> bool {
        self.server.lock().unwrap().upgrade().is_some_and(|s| s.is_working())
    }

    /// When an agent last did something.
    pub fn last_use(&self) -> Option<Instant> {
        self.state.lock().unwrap().usage.values().map(|u| u.at).max()
    }

    /// The agent that is at work in a virtual machine, or that waits for the user to give it back.
    pub fn usage(&self, vm: Uuid) -> Option<Usage> {
        let state = self.state.lock().unwrap();
        state.usage.get(&vm).filter(|u| u.taken || u.at.elapsed() < PRESENCE).cloned()
    }

    /// Whether an agent is using mouse and keyboard, so that a pointer that merely passes by would disturb it.
    pub fn is_acting(&self, vm: Uuid) -> bool {
        let state = self.state.lock().unwrap();
        let recent = |t: Instant| t.elapsed() < Duration::from_secs(5);
        state.usage.get(&vm).is_some_and(|u| !u.taken && u.acted.is_some_and(recent))
    }

    /// Keeps agents from touching a virtual machine, or lets them continue.
    pub fn take(&self, vm: Uuid, taken: bool) {
        if let Some(usage) = self.state.lock().unwrap().usage.get_mut(&vm) {
            usage.taken = taken;
            usage.at = Instant::now();
        }
        changed();
    }

    /// The user has changed the rules, which makes earlier answers void.
    pub fn start_over(&self) {
        let mut state = self.state.lock().unwrap();
        state.session = Rules::default();
        state.refused.clear();
        drop(state);
        self.answered.notify_all();
    }

    fn rules(&self) -> Rules {
        self.env.prefs.lock().unwrap().agents.clone()
    }

    fn ask(&self, caller: &Caller, right: &Right) {
        let Some(me) = self.me.upgrade() else { return };
        let (name, right) = (caller.name.clone(), right.clone());
        on_window_thread(move || {
            let answer = {
                let _one_at_a_time = me.asking.lock().unwrap();
                // An answer to an earlier question can include this one.
                let decided = me.rules().decide(&right) != Permission::Ask
                    || me.state.lock().unwrap().session.decide(&right) == Permission::Allow;
                if decided { Answer::Decided } else { me.question(&name, &right) }
            };
            let right_again = right.clone();
            let mut state = match answer {
                Answer::Always => {
                    let _ = ui(move |app| {
                        app.change_prefs(|p| p.agents.remember(&right_again, Permission::Allow));
                    });
                    me.state.lock().unwrap()
                }
                Answer::ForNow => {
                    let mut state = me.state.lock().unwrap();
                    state.session.remember(&right, Permission::Allow);
                    state
                }
                Answer::No => {
                    let mut state = me.state.lock().unwrap();
                    state.refused.push((right.clone(), Instant::now()));
                    state
                }
                Answer::Decided => me.state.lock().unwrap(),
            };
            state.open.retain(|r| *r != right);
            drop(state);
            me.answered.notify_all();
        });
    }

    fn question(&self, name: &str, right: &Right) -> Answer {
        let vm = |id: &Uuid| {
            let vms = self.vms.lock().unwrap();
            vms.iter().find(|v| v.id == *id).map(|v| v.name()).unwrap_or_default()
        };
        let (title, detail) = match right {
            Right::Operate(id) => (
                format!("Let {name} use '{}'?", vm(id)),
                "It can see the screen, use mouse and keyboard, run programs, exchange files with the guest, and \
                 change the settings, power and snapshots of this virtual machine."
                    .to_owned(),
            ),
            Right::Hardware(id) => (
                format!("Let {name} reach below the operating system of '{}'?", vm(id)),
                "It can also read and change the processors, the memory, the devices and the firmware of this virtual \
                 machine, which nothing in the guest can prevent or notice. This computer itself stays out of its \
                 reach."
                    .to_owned(),
            ),
            Right::Delete(id) => (
                format!("Let {name} delete '{}'?", vm(id)),
                "The virtual machine is deleted with its disks and snapshots, and cannot be recovered.".to_owned(),
            ),
            Right::Create => (
                format!("Let {name} create virtual machines?"),
                "They take up space on this computer. An agent may use what it has created without asking again."
                    .to_owned(),
            ),
            Right::Files { path, write } => {
                (format!("Let {name} {} files on this computer?", if *write { "write" } else { "read" }), {
                    let what = match (write, path.is_dir()) {
                        (true, true) => "It can create, change and replace everything in this folder:",
                        (true, false) => "It can create, change and replace this:",
                        (false, true) => "It can read everything in this folder:",
                        (false, false) => "It can read this file:",
                    };
                    let path = folded(&path.display().to_string());
                    format!("{what}\n\n{path}")
                })
            }
        };
        let detail =
            format!("{detail}\n\nAn AI agent asks for this through the control interface of EmuPilot Workstation.");
        let once = matches!(right, Right::Delete(_));
        let buttons: &[&str] = if once {
            &["Delete", "Don't Allow"]
        } else {
            &["Always Allow", "Until EmuPilot Workstation Closes", "Don't Allow"]
        };
        match ask_on_top(&title, &detail, Tone::Warning, buttons, buttons.len() - 1) {
            Some(0) if once => Answer::ForNow,
            Some(0) => Answer::Always,
            Some(1) if !once => Answer::ForNow,
            _ => Answer::No,
        }
    }

    /// Keeps a record next to the virtual machine, where the user can look up what has happened.
    fn log(&self, caller: &Caller, vm: &Vm, what: &str) {
        let path = vm.folder().join(LOG);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > LONGEST_LOG) {
            let _ = std::fs::rename(&path, vm.folder().join(OLD_LOG));
        }
        let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
        let when = local_time().format(&format).unwrap_or_default();
        // One line each, whatever the agent says about itself.
        let entry = format!("{}: {what}", caller.name).replace(char::is_control, " ");
        let line = format!("{when}  {entry}\n");
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path);
        let _ = file.and_then(|mut f| f.write_all(line.as_bytes()));
    }
}

enum Answer {
    Always,
    ForNow,
    No,
    Decided,
}

/// A path in lines that a question has room for. Windows would leave out the middle of a long one, which is where
/// an agent could hide something.
fn folded(path: &str) -> String {
    const ROOM: usize = 60;
    let (mut text, mut used) = (String::new(), 0);
    for part in path.split_inclusive('\\') {
        for piece in part.chars().collect::<Vec<_>>().chunks(ROOM) {
            if used + piece.len() > ROOM {
                text.push('\n');
                used = 0;
            }
            text.extend(piece);
            used += piece.len();
        }
    }
    text
}

/// Many steps can follow each other between two repaints.
static CHANGED: AtomicBool = AtomicBool::new(false);

fn changed() {
    if !CHANGED.swap(true, Ordering::SeqCst) {
        on_ui(|| {
            CHANGED.store(false, Ordering::SeqCst);
            app().console.show_agent();
        });
    }
}

impl Host for Agents {
    fn env(&self) -> Arc<Env> {
        self.env.clone()
    }

    fn vms(&self) -> Vec<Arc<Vm>> {
        self.vms.lock().unwrap().clone()
    }

    fn add(&self, _: &Caller, file: &Path) -> Result<Arc<Vm>> {
        let file = file.to_owned();
        ui(move |app| app.adopt(&file))?
    }

    fn delete(&self, vm: &Arc<Vm>) -> Result<()> {
        vm.delete_from_disk()?;
        let vm = vm.clone();
        ui(move |app| app.remove_from_library(&vm))
    }

    fn software(&self) -> Result<Software> {
        let software = ui(|app| app.software())?;
        if !software.virtio_iso.is_file() {
            if !self.downloading.swap(true, Ordering::SeqCst) {
                let me = self.me.clone();
                on_ui(move || {
                    dialogs::download::drivers(&app(), app().hwnd.get());
                    if let Some(me) = me.upgrade() {
                        me.downloading.store(false, Ordering::SeqCst);
                    }
                });
            }
            bail!(
                "This needs the VirtIO driver disc for Windows guests, which is not on this computer yet. EmuPilot Workstation \
                 is asking the user whether to download it (850 MB). Tell them, and try again when it is there."
            );
        }
        Ok(software)
    }

    fn region(&self) -> (String, String) {
        (dialogs::new_vm::host_locale(), dialogs::new_vm::host_time_zone())
    }

    fn allow(&self, caller: &Caller, right: &Right) -> Result<()> {
        let deadline = Instant::now() + PATIENCE;
        let mut state = self.state.lock().unwrap();
        loop {
            match self.rules().decide(right) {
                Permission::Allow => return Ok(()),
                Permission::Deny => bail!(
                    "The user has decided that agents may not do that. Only they can change it, in the preferences of \
                     EmuPilot Workstation."
                ),
                Permission::Ask if state.session.decide(right) == Permission::Allow => return Ok(()),
                Permission::Ask => {}
            }
            state.refused.retain(|r| r.1.elapsed() < REFUSAL);
            if state.refused.iter().any(|r| r.0 == *right) {
                bail!("The user was asked and does not allow this. Do not try again unless they tell you to.");
            }
            if !state.open.contains(right) {
                state.open.push(right.clone());
                self.ask(caller, right);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!(
                    "EmuPilot Workstation is asking the user for permission, and they have not answered yet. Tell them what \
                     this is for, then call this again."
                );
            }
            state = self.answered.wait_timeout(state, left).unwrap().0;
        }
    }

    fn notice(&self, caller: &Caller, vm: &Arc<Vm>, what: &str, acts: bool) -> Result<()> {
        {
            let mut state = self.state.lock().unwrap();
            let known = state.usage.get(&vm.id);
            if acts && known.is_some_and(|u| u.taken) {
                bail!(
                    "The user has taken control of '{}' for now. You can look at it, but not change anything until \
                     they hand it back. Ask them, or try again later.",
                    vm.name()
                );
            }
            let now = Instant::now();
            let usage = Usage {
                name: caller.name.clone(),
                what: what.to_owned(),
                at: now,
                acted: if acts { Some(now) } else { known.and_then(|u| u.acted) },
                taken: known.is_some_and(|u| u.taken),
            };
            state.usage.insert(vm.id, usage);
        }
        self.log(caller, vm, what);
        changed();
        Ok(())
    }
}

// ---- The program an agent starts -----------------------------------------------------------------------

/// Passes messages on between standard input and output and the app, which is started when it is not running.
pub fn serve_standard_streams(data_dir: &Path) -> io::Result<()> {
    let socket = socket(data_dir);
    let connect = || {
        let stream = match Stream::connect(&socket) {
            Ok(stream) => stream,
            Err(_) => {
                // Only one cold relay starts the owner. Others can connect as
                // soon as it listens, even before the first relay releases the lock.
                std::fs::create_dir_all(data_dir)?;
                let gate = std::fs::File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(data_dir.join("mcp-start.lock"))?;
                wait_for(&socket, &gate, || {
                    use std::os::windows::io::AsRawHandle;
                    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
                    use windows::Win32::System::Threading::WaitForSingleObject;
                    let child = launch::in_background()?;
                    Ok(move || unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 0) == WAIT_OBJECT_0 })
                })?
            }
        };
        Ok(Connection { from: Box::new(stream.clone()), to: Box::new(stream) })
    };
    relay(connect, io::stdin().lock(), io::stdout())
}

fn wait_for<F: Fn() -> bool>(
    socket: &Path,
    gate: &std::fs::File,
    launch_owner: impl Fn() -> io::Result<F>,
) -> io::Result<Stream> {
    let start = Instant::now();
    let mut owner_exited: Option<F> = None;
    let mut handoff = None;
    loop {
        match Stream::connect(socket) {
            Ok(stream) => return Ok(stream),
            Err(e) if start.elapsed() > Duration::from_secs(30) => return Err(e),
            Err(_) => {
                if owner_exited.as_ref().is_some_and(|exited| exited()) {
                    // The desktop may have handed off to a different owner.
                    // Release this gate so a later client can recover a failed launch.
                    gate.unlock()?;
                    owner_exited = None;
                    handoff = Some(Instant::now());
                }
                if handoff.is_some_and(|at| at.elapsed() >= Duration::from_secs(3)) {
                    return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "Workstation exited during startup"));
                }
                if handoff.is_none() && owner_exited.is_none() {
                    match gate.try_lock() {
                        Ok(()) => {
                            if let Ok(stream) = Stream::connect(socket) {
                                return Ok(stream);
                            }
                            owner_exited = Some(launch_owner()?);
                        }
                        Err(std::fs::TryLockError::WouldBlock) => {}
                        Err(std::fs::TryLockError::Error(e)) => return Err(e),
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_relays_start_one_owner() {
        use std::sync::{Barrier, OnceLock};
        let folder = std::env::temp_dir().join(format!("ep-start-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("agent.sock");
        let gate = folder.join("start.lock");
        let ready = Barrier::new(6);
        let listener = OnceLock::new();
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    let file = std::fs::File::options().write(true).create(true).truncate(false).open(&gate).unwrap();
                    ready.wait();
                    let _connection = wait_for(&path, &file, || {
                        std::thread::sleep(Duration::from_millis(150));
                        assert!(listener.set(Listener::bind(&path)?).is_ok());
                        Ok(|| false)
                    })
                    .unwrap();
                });
            }
        });
        drop(listener.into_inner().unwrap());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn long_paths_are_shown_completely() {
        assert_eq!(folded(r"C:\a\b.iso"), r"C:\a\b.iso");
        let long = format!(r"C:\Users\{}\{}.iso", "x".repeat(50), "y".repeat(130));
        let shown = folded(&long);
        assert!(shown.lines().all(|l| l.chars().count() <= 60) && shown.lines().count() > 3, "{shown}");
        assert_eq!(shown.replace('\n', ""), long);
    }
}
