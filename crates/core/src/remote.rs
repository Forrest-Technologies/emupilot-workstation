//! Working inside the guest from outside: programs, files, typing and the controls on its screen.
//!
//! EmuPilot Tools does all of it. Where only QEMU's guest agent runs, as in many Linux guests, that covers
//! programs and files.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use emupilot_tools_proto::{
    Answer, Ask, FILE_CHUNK, FileCall, FileEntry, FileError, FileReply, GuestMessage, HostMessage, KeyStroke,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::catalog::{self, Family};
use crate::display::Display;
use crate::guest::{Agent, Outbox};
use crate::keys::{self, Key};
use crate::plan::Sockets;
use crate::vm::{Session, Vm};
use crate::{base64, vm};

/// What is kept of each stream of a program that prints more than anybody reads.
const MAX_OUTPUT: usize = 8 << 20;
const PATIENCE: Duration = Duration::from_secs(30);
/// Reading the controls of a large window can take a while.
const LONG_PATIENCE: Duration = Duration::from_secs(60);
const KEY_PAUSE: Duration = Duration::from_millis(12);

type Outcome = std::result::Result<(Answer, Vec<u8>), String>;
pub type FileOutcome = std::result::Result<(FileReply, Vec<u8>), FileError>;

enum Waiting {
    Answer(Sender<Outcome>),
    Run(Arc<Run>),
}

/// Requests to EmuPilot Tools that are not finished.
#[derive(Default)]
pub struct Calls(Mutex<HashMap<u64, Waiting>>);

impl Calls {
    /// Hands back messages that are not about any request.
    pub(crate) fn take(&self, message: GuestMessage, payload: Vec<u8>) -> Option<(GuestMessage, Vec<u8>)> {
        let mut calls = self.0.lock().unwrap();
        match message {
            GuestMessage::Answer { request, result } => match calls.get(&request) {
                Some(Waiting::Answer(_)) => {
                    if let Some(Waiting::Answer(sender)) = calls.remove(&request) {
                        let _ = sender.send(result.map(|answer| (answer, payload)));
                    }
                }
                Some(Waiting::Run(run)) => match result {
                    Ok(Answer::Started { pid }) => run.update(|s| s.pid = Some(pid)),
                    Ok(_) => {}
                    Err(problem) => {
                        run.update(|s| s.problem = Some(problem));
                        calls.remove(&request);
                    }
                },
                None => {}
            },
            GuestMessage::RunOutput { request, error } => {
                if let Some(Waiting::Run(run)) = calls.get(&request) {
                    run.update(|s| s.streams[error as usize].push(&String::from_utf8_lossy(&payload)));
                }
            }
            GuestMessage::RunEnded { request, code } => {
                if let Some(Waiting::Run(run)) = calls.remove(&request) {
                    run.update(|s| s.code = Some(code));
                }
            }
            other => return Some((other, payload)),
        }
        None
    }

    /// The guest no longer answers.
    pub(crate) fn abandon(&self) {
        for (_, waiting) in self.0.lock().unwrap().drain() {
            if let Waiting::Run(run) = waiting {
                run.update(|s| s.problem = Some("The connection to the guest was lost.".into()));
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Command {
    /// A command line: for Windows starting with the program, for Linux as in a shell.
    pub line: String,
    pub folder: Option<String>,
    pub environment: Vec<(String, String)>,
    /// With all rights instead of those of the user at the screen. Always so through QEMU's guest agent.
    pub system: bool,
    pub input: Option<Vec<u8>>,
    /// More input can follow.
    pub keep_input: bool,
}

/// A program running in the guest, or one that has.
pub struct Run {
    pub line: String,
    started: Instant,
    state: Mutex<RunState>,
    changed: Condvar,
    control: Mutex<Option<Control>>,
}

enum Control {
    Tools { outbox: Arc<Outbox>, request: u64 },
    Agent(PathBuf),
}

#[derive(Default)]
struct RunState {
    pid: Option<u32>,
    streams: [Stream; 2],
    code: Option<i32>,
    problem: Option<String>,
    took: Option<Duration>,
}

#[derive(Default)]
struct Stream {
    text: String,
    /// Where `text` starts in everything that was printed.
    start: u64,
}

impl Stream {
    fn push(&mut self, more: &str) {
        self.text.push_str(more);
        if self.text.len() > MAX_OUTPUT {
            let cut = self.text.ceil_char_boundary(self.text.len() - MAX_OUTPUT / 2);
            self.text.drain(..cut);
            self.start += cut as u64;
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunStatus {
    pub pid: Option<u32>,
    /// Set once the program has ended.
    pub code: Option<i32>,
    /// Why it could not be started or followed.
    pub problem: Option<String>,
    pub took: Duration,
}

impl RunStatus {
    pub fn is_over(&self) -> bool {
        self.code.is_some() || self.problem.is_some()
    }
}

/// Part of what a program has printed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Printed {
    pub text: String,
    /// Where to go on reading.
    pub next: u64,
    /// Text before this part that is lost, because there was too much of it.
    pub lost: u64,
}

impl Run {
    fn new(line: &str) -> Arc<Self> {
        Arc::new(Self {
            line: line.to_owned(),
            started: Instant::now(),
            state: Mutex::default(),
            changed: Condvar::new(),
            control: Mutex::default(),
        })
    }

    fn update(&self, change: impl FnOnce(&mut RunState)) {
        let mut state = self.state.lock().unwrap();
        change(&mut state);
        if state.code.is_some() || state.problem.is_some() {
            state.took.get_or_insert(self.started.elapsed());
        }
        self.changed.notify_all();
    }

    pub fn status(&self) -> RunStatus {
        self.describe(&self.state.lock().unwrap())
    }

    fn describe(&self, s: &RunState) -> RunStatus {
        let took = s.took.unwrap_or_else(|| self.started.elapsed());
        RunStatus { pid: s.pid, code: s.code, problem: s.problem.clone(), took }
    }

    /// What was printed after `since`: to standard output, or to standard error.
    pub fn output(&self, error: bool, since: u64) -> Printed {
        let state = self.state.lock().unwrap();
        let stream = &state.streams[error as usize];
        let from = stream.text.ceil_char_boundary(since.saturating_sub(stream.start) as usize);
        Printed {
            text: stream.text[from..].to_owned(),
            next: stream.start + stream.text.len() as u64,
            lost: stream.start.saturating_sub(since),
        }
    }

    /// Waits until the program has ended, or `enough` is content with one of the streams.
    pub fn wait(&self, timeout: Duration, enough: impl Fn(&str) -> bool) -> RunStatus {
        let going_on = |s: &mut RunState| {
            s.code.is_none() && s.problem.is_none() && !s.streams.iter().any(|stream| enough(&stream.text))
        };
        let state = self.state.lock().unwrap();
        let (state, _) = self.changed.wait_timeout_while(state, timeout, going_on).unwrap();
        self.describe(&state)
    }

    /// Passes something on to the program's standard input.
    pub fn send(&self, bytes: &[u8], end: bool) -> Result<()> {
        if self.status().is_over() {
            bail!("The program has ended.");
        }
        match &*self.control.lock().unwrap() {
            Some(Control::Tools { outbox, request }) => send_input(outbox, *request, bytes, end),
            _ => bail!("This guest only takes input when the program starts. Install EmuPilot Tools for more."),
        }
    }

    /// Ends the program and everything it has started.
    pub fn stop(&self) -> Result<()> {
        if self.status().is_over() {
            return Ok(());
        }
        match &*self.control.lock().unwrap() {
            Some(Control::Tools { outbox, request }) => outbox.send(&HostMessage::RunStop { request: *request }, &[]),
            Some(Control::Agent(socket)) => {
                let pid = self.status().pid.context("The program has not started yet.")?;
                let arguments = json!({ "path": "/bin/kill", "arg": ["-TERM", pid.to_string()] });
                Agent(socket).call("guest-exec", arguments).map(drop)
            }
            None => Ok(()),
        }
    }
}

fn send_input(outbox: &Outbox, request: u64, bytes: &[u8], end: bool) -> Result<()> {
    let mut parts = bytes.chunks(FILE_CHUNK).peekable();
    while let Some(part) = parts.next() {
        let last = end && parts.peek().is_none();
        outbox.send_bulk(&HostMessage::RunInput { request, end: last }, part)?;
    }
    if bytes.is_empty() && end {
        outbox.send_bulk(&HostMessage::RunInput { request, end }, &[])?;
    }
    Ok(())
}

/// How the guest can be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Tools,
    Agent,
}

impl Vm {
    pub fn reach(&self) -> Result<Reach> {
        let status = self.status();
        if status.guest.tools.is_some() {
            return Ok(Reach::Tools);
        }
        let windows = catalog::guest(&status.config.guest, status.config.arch).family == Family::Windows;
        if status.guest.agent && !windows {
            return Ok(Reach::Agent);
        }
        if !status.power.is_live() {
            bail!("The virtual machine is not powered on.");
        }
        match windows {
            true => bail!("EmuPilot Tools is not running in the guest."),
            false => bail!("Neither EmuPilot Tools nor the QEMU guest agent (qemu-guest-agent) runs in the guest."),
        }
    }

    /// Asks EmuPilot Tools for something. With `system` the service answers, which has all rights but no desktop.
    pub fn ask(&self, system: bool, what: Ask, payload: &[u8], timeout: Duration) -> Result<(Answer, Vec<u8>)> {
        let (outbox, calls) = self.tools_line()?;
        let request = new_request();
        let (sender, answer) = channel();
        calls.0.lock().unwrap().insert(request, Waiting::Answer(sender));
        let message = HostMessage::Ask { request, system, what };
        // Files must not hold up anything else.
        let sent =
            if payload.len() > 4096 { outbox.send_bulk(&message, payload) } else { outbox.send(&message, payload) };
        let outcome = sent.and_then(|_| match answer.recv_timeout(timeout) {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(problem)) => Err(anyhow!("{}", vm::limited(&problem, 500))),
            Err(RecvTimeoutError::Timeout) => {
                Err(anyhow!("The guest did not answer within {} seconds.", timeout.as_secs()))
            }
            Err(RecvTimeoutError::Disconnected) => Err(anyhow!("The connection to the guest was lost.")),
        });
        calls.0.lock().unwrap().remove(&request);
        outcome
    }

    /// Starts a program in the guest. It is over at once if that fails.
    pub fn run_in_guest(&self, command: &Command) -> Result<Arc<Run>> {
        let run = Run::new(&command.line);
        if self.reach()? == Reach::Agent {
            let socket = Sockets::new(&self.env.run_dir, self.id).agent();
            *run.control.lock().unwrap() = Some(Control::Agent(socket.clone()));
            start_through_agent(&run, socket, command)?;
            return Ok(run);
        }
        let (outbox, calls) = self.tools_line()?;
        let request = new_request();
        *run.control.lock().unwrap() = Some(Control::Tools { outbox: outbox.clone(), request });
        calls.0.lock().unwrap().insert(request, Waiting::Run(run.clone()));
        let what = Ask::Run {
            command: command.line.clone(),
            folder: command.folder.clone(),
            environment: command.environment.clone(),
        };
        let sent = outbox
            .send_bulk(&HostMessage::Ask { request, system: command.system, what }, &[])
            .and_then(|_| send_input(&outbox, request, command.input.as_deref().unwrap_or(&[]), !command.keep_input));
        if let Err(e) = sent {
            calls.0.lock().unwrap().remove(&request);
            return Err(e);
        }
        Ok(run)
    }

    /// Runs a short command to its end.
    pub fn output_of(&self, command: &Command, timeout: Duration) -> Result<(i32, String, String)> {
        let run = self.run_in_guest(command)?;
        let status = run.wait(timeout, |_| false);
        match (status.problem, status.code) {
            (Some(problem), _) => bail!("{problem}"),
            (None, Some(code)) => Ok((code, run.output(false, 0).text, run.output(true, 0).text)),
            (None, None) => {
                let _ = run.stop();
                bail!("'{}' did not end within {} seconds.", command.line, timeout.as_secs())
            }
        }
    }

    /// Works on files in the guest, by their full paths there.
    pub fn guest_file(&self, system: bool, call: FileCall, payload: &[u8]) -> Result<FileOutcome> {
        if self.reach()? == Reach::Agent {
            let socket = Sockets::new(&self.env.run_dir, self.id).agent();
            return Ok(AgentFiles { vm: self, agent: Agent(&socket) }.answer(&call, payload));
        }
        match self.ask(system, Ask::File { call }, payload, LONG_PATIENCE)? {
            (Answer::File { result }, payload) => Ok(result.map(|reply| (reply, payload))),
            _ => bail!("EmuPilot Tools gave an unexpected answer. Update it in the guest."),
        }
    }

    pub fn look_at_file(&self, system: bool, path: &str) -> Result<FileEntry> {
        match self.guest_file(system, FileCall::Look { path: path.into() }, &[])? {
            Ok((FileReply::Entry { entry }, _)) => Ok(entry),
            Ok(_) => bail!("The guest gave an unexpected answer about '{path}'."),
            Err(e) => bail!("{}", explain_file(e, path)),
        }
    }

    /// Up to `length` bytes of a file in the guest.
    pub fn read_guest_file(&self, system: bool, path: &str, offset: u64, length: u64) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while (bytes.len() as u64) < length {
            let wanted = (length - bytes.len() as u64).min(FILE_CHUNK as u64) as u32;
            let call = FileCall::Read { path: path.into(), offset: offset + bytes.len() as u64, length: wanted };
            let (_, part) = self.guest_file(system, call, &[])?.map_err(|e| anyhow!("{}", explain_file(e, path)))?;
            if part.is_empty() {
                break;
            }
            bytes.extend(part);
        }
        Ok(bytes)
    }

    /// Writes a file in the guest, and the folders above it where they are missing.
    pub fn write_guest_file(&self, system: bool, path: &str, from: &mut dyn Read, append: bool) -> Result<u64> {
        let act = |call: FileCall, payload: &[u8]| -> Result<()> {
            self.guest_file(system, call, payload)?.map(drop).map_err(|e| anyhow!("{}", explain_file(e, path)))
        };
        let mut offset = 0;
        let present = append.then(|| self.look_at_file(system, path)).and_then(Result::ok);
        if let Some(entry) = present {
            offset = entry.size;
        } else {
            let create = FileCall::Create { path: path.into() };
            if let Err(FileError::NotFound) = self.guest_file(system, create.clone(), &[])? {
                let parent = path.trim_end_matches(['/', '\\']).rfind(['/', '\\']).map_or("", |i| &path[..i]);
                act(FileCall::MakeFolder { path: parent.into() }, &[])?;
            }
            act(create, &[])?;
        }
        let start = offset;
        let mut part = vec![0; FILE_CHUNK];
        loop {
            let mut n = 0;
            while n < part.len() {
                match from.read(&mut part[n..])? {
                    0 => break,
                    more => n += more,
                }
            }
            if n == 0 {
                return Ok(offset - start);
            }
            act(FileCall::Write { path: path.into(), offset }, &part[..n])?;
            offset += n as u64;
        }
    }

    /// Copies a file or a whole folder from this computer into the guest. `to` is the complete new name.
    pub fn copy_into_guest(&self, system: bool, from: &Path, to: &str, copied: &mut Copied) -> Result<()> {
        if from.is_dir() {
            self.guest_file(system, FileCall::MakeFolder { path: to.into() }, &[])?
                .map_err(|e| anyhow!("{}", explain_file(e, to)))?;
            for item in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
                let item = item?;
                // Links could lead anywhere.
                if !item.file_type()?.is_symlink() {
                    let to = join_guest(to, &item.file_name().to_string_lossy());
                    self.copy_into_guest(system, &item.path(), &to, copied)?;
                }
            }
            return Ok(());
        }
        let mut file = File::open(from).with_context(|| format!("opening {}", from.display()))?;
        copied.bytes += self.write_guest_file(system, to, &mut file, false)?;
        copied.files += 1;
        Ok(())
    }

    /// The other way round.
    pub fn copy_from_guest(&self, system: bool, from: &str, to: &Path, copied: &mut Copied) -> Result<()> {
        let entry = self.look_at_file(system, from)?;
        if entry.folder {
            std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
            for item in self.list_guest_folder(system, from)? {
                if !crate::shares::is_plain_name(&item.name) {
                    bail!("'{}' in the guest has a name that this computer cannot use.", item.name);
                }
                self.copy_from_guest(system, &join_guest(from, &item.name), &to.join(&item.name), copied)?;
            }
            return Ok(());
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = File::create(to).with_context(|| format!("creating {}", to.display()))?;
        let mut offset = 0;
        loop {
            let part = self.read_guest_file(system, from, offset, FILE_CHUNK as u64)?;
            if part.is_empty() {
                break;
            }
            file.write_all(&part)?;
            offset += part.len() as u64;
        }
        copied.bytes += offset;
        copied.files += 1;
        Ok(())
    }

    pub fn list_guest_folder(&self, system: bool, path: &str) -> Result<Vec<FileEntry>> {
        match self.guest_file(system, FileCall::List { path: path.into() }, &[])? {
            Ok((_, list)) => serde_json::from_slice(&list).context("The guest sent a damaged list."),
            Err(e) => bail!("{}", explain_file(e, path)),
        }
    }

    /// Types a text into whatever has the focus in the guest.
    pub fn type_text(&self, text: &str) -> Result<()> {
        let display = &self.live()?.display;
        let strokes = if self.status().guest.unity {
            // Without the desktop of a user nobody could type in the text, whatever the layout.
            match self.ask(false, Ask::Type { text: text.into() }, &[], LONG_PATIENCE) {
                Ok((Answer::Keys { keys }, _)) => keys,
                Ok(_) => return Ok(()),
                Err(e) => return Err(e),
            }
        } else {
            keys::us_layout(text)?
        };
        strokes.iter().for_each(|stroke| press_stroke(display, stroke));
        Ok(())
    }

    /// Presses keys together, such as `ctrl+shift+t`, and holds them for a while.
    pub fn press_keys(&self, chord: &str, hold: Duration) -> Result<()> {
        let _held = self.hold_keys(chord)?;
        std::thread::sleep(hold);
        Ok(())
    }

    /// Holds keys down until the answer is dropped.
    pub fn hold_keys(&self, chord: &str) -> Result<HeldKeys> {
        let keys = keys::chord(chord)?;
        let session = self.live()?;
        let display = &session.display;
        let held = |code: u8| keys.iter().any(|k| k.scancode == code);
        for key in &keys {
            if held(0x1D) && held(0x38) && (0x02..=0x0A).contains(&key.scancode) {
                session.tap(key.scancode);
            } else {
                display.key(key.scancode, key.extended, true);
            }
            std::thread::sleep(KEY_PAUSE);
        }
        Ok(HeldKeys { session, keys })
    }
}

pub struct HeldKeys {
    session: Arc<Session>,
    keys: Vec<Key>,
}

impl Drop for HeldKeys {
    fn drop(&mut self) {
        for key in self.keys.iter().rev() {
            self.session.display.key(key.scancode, key.extended, false);
            std::thread::sleep(KEY_PAUSE);
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Copied {
    pub files: u64,
    pub bytes: u64,
}

fn new_request() -> u64 {
    // Never used before, so that late answers to somebody else are not taken for ours.
    Uuid::new_v4().as_u128() as u64
}

fn press_stroke(display: &Display, stroke: &KeyStroke) {
    let held = [(stroke.ctrl, 0x1D), (stroke.alt, 0x38), (stroke.shift, 0x2A)];
    let held = held.into_iter().filter(|(on, _)| *on).map(|(_, code)| code);
    held.clone().for_each(|code| display.key(code, false, true));
    display.key(stroke.scancode, stroke.extended, true);
    display.key(stroke.scancode, stroke.extended, false);
    held.rev().for_each(|code| display.key(code, false, false));
    std::thread::sleep(KEY_PAUSE);
}

/// Joins a name to a folder the way the guest writes paths.
pub fn join_guest(folder: &str, name: &str) -> String {
    let separator = if folder.contains('\\') && !folder.contains('/') { '\\' } else { '/' };
    if folder.ends_with(['/', '\\']) { format!("{folder}{name}") } else { format!("{folder}{separator}{name}") }
}

pub fn explain_file(error: FileError, path: &str) -> String {
    match error {
        FileError::NotFound => format!("'{path}' does not exist in the guest."),
        FileError::Denied => format!("The guest denies access to '{path}'. Try again with system rights."),
        FileError::Exists => format!("'{path}' already exists in the guest."),
        FileError::InUse => format!("'{path}' is in use in the guest."),
        FileError::Full => "There is not enough space in the guest.".into(),
        FileError::Other => format!("The guest could not do this with '{path}'."),
    }
}

// ---- QEMU's guest agent --------------------------------------------------------------------------------

/// A word that a shell takes as it is.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn start_through_agent(run: &Arc<Run>, socket: PathBuf, command: &Command) -> Result<()> {
    let mut script = String::from("export HOME=${HOME:-/root}\n");
    for (name, value) in &command.environment {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            bail!("'{name}' is not a valid name for a variable.");
        }
        script.push_str(&format!("export {name}={}\n", quoted(value)));
    }
    if let Some(folder) = &command.folder {
        script.push_str(&format!("cd {} || exit 126\n", quoted(folder)));
    }
    script.push_str(&command.line);
    let mut arguments = json!({ "path": "/bin/sh", "arg": ["-c", script], "capture-output": true });
    if let Some(input) = &command.input {
        arguments["input-data"] = json!(base64::encode(input));
    }
    let started = Agent(&socket).call("guest-exec", arguments).context("The program could not be started")?;
    let pid = started["pid"].as_u64().context("The guest agent did not say which program it started.")?;
    run.update(|s| s.pid = Some(pid as u32));

    let run = run.clone();
    std::thread::spawn(move || {
        let mut pause = Duration::from_millis(30);
        let mut failures = 0;
        while failures < 5 {
            std::thread::sleep(pause);
            pause = (pause * 3 / 2).min(Duration::from_secs(1));
            let Ok(status) = Agent(&socket).call("guest-exec-status", json!({ "pid": pid })) else {
                failures += 1;
                continue;
            };
            failures = 0;
            if status["exited"] == true {
                let text = |key: &str| base64::decode(status[key].as_str().unwrap_or_default()).unwrap_or_default();
                run.update(|s| {
                    s.streams[0].push(&String::from_utf8_lossy(&text("out-data")));
                    s.streams[1].push(&String::from_utf8_lossy(&text("err-data")));
                    // As shells count: programs that were ended by a signal come after 128.
                    let signal = status["signal"].as_i64().map(|s| 128 + s);
                    s.code = Some(status["exitcode"].as_i64().or(signal).unwrap_or(-1) as i32);
                });
                return;
            }
        }
        run.update(|s| s.problem = Some("The connection to the guest was lost.".into()));
    });
    Ok(())
}

struct AgentFiles<'a> {
    vm: &'a Vm,
    agent: Agent<'a>,
}

impl AgentFiles<'_> {
    fn answer(&self, call: &FileCall, payload: &[u8]) -> FileOutcome {
        let done = |script: String| self.shell(&script).map(|_| (FileReply::Done, Vec::new()));
        let clear = |replace: bool, to: &str| {
            if replace {
                String::new()
            } else {
                format!("[ ! -e {0} ] || {{ echo File exists >&2; exit 1; }}; ", quoted(to))
            }
        };
        match call {
            FileCall::List { path } => {
                let path = if path.is_empty() { "/" } else { path };
                let folder = format!("{}/", path.trim_end_matches('/'));
                let script = format!(
                    "cd {} && find . -mindepth 1 -maxdepth 1 -exec stat -c '%F|%s|%Y|%n' {{}} +",
                    quoted(&folder)
                );
                let text = self.shell(&script)?;
                let mut entries: Vec<_> = text.lines().filter_map(parse_stat).collect();
                entries.sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase()));
                Ok((FileReply::Entries, serde_json::to_vec(&entries).map_err(|_| FileError::Other)?))
            }
            FileCall::Look { path } => {
                let text = self.shell(&format!("stat -L -c '%F|%s|%Y|%n' {}", quoted(path)))?;
                let entry = text.lines().next().and_then(parse_stat).ok_or(FileError::Other)?;
                Ok((FileReply::Entry { entry: FileEntry { name: path.clone(), ..entry } }, Vec::new()))
            }
            FileCall::Read { path, offset, length } => self.with_file(path, "r", *offset, |handle| {
                let arguments = json!({ "handle": handle, "count": (*length).min(FILE_CHUNK as u32) });
                let answer = self.agent.call("guest-file-read", arguments).map_err(|e| file_error(&e.to_string()))?;
                let bytes = base64::decode(answer["buf-b64"].as_str().unwrap_or_default()).ok_or(FileError::Other)?;
                Ok((FileReply::Data, bytes))
            }),
            FileCall::Write { path, offset } => self.with_file(path, "r+", *offset, |handle| {
                let arguments = json!({ "handle": handle, "buf-b64": base64::encode(payload) });
                self.agent.call("guest-file-write", arguments).map_err(|e| file_error(&e.to_string()))?;
                Ok((FileReply::Done, Vec::new()))
            }),
            FileCall::Create { path } => done(format!(": > {}", quoted(path))),
            FileCall::MakeFolder { path } => done(format!("mkdir -p {}", quoted(path))),
            FileCall::Remove { path } => done(format!("stat {0} > /dev/null && rm -rf {0}", quoted(path))),
            FileCall::Move { from, to, replace } => {
                done(format!("{}mv -f {} {}", clear(*replace, to), quoted(from), quoted(to)))
            }
            FileCall::Copy { from, to, replace } => {
                done(format!("{}cp -p {} {}", clear(*replace, to), quoted(from), quoted(to)))
            }
            FileCall::SetTimes { path, modified: Some(time), .. } => done(format!("touch -d @{time} {}", quoted(path))),
            FileCall::SetTimes { .. } => Ok((FileReply::Done, Vec::new())),
            FileCall::Space { path } => {
                let text = self.shell(&format!("df -Pk {}", quoted(path)))?;
                let numbers: Vec<u64> =
                    text.lines().nth(1).into_iter().flat_map(str::split_whitespace).flat_map(str::parse).collect();
                match numbers.as_slice() {
                    [total, _, free, ..] => Ok((FileReply::Space { free: free << 10, total: total << 10 }, Vec::new())),
                    _ => Err(FileError::Other),
                }
            }
            FileCall::Unknown => Err(FileError::Other),
        }
    }

    fn shell(&self, script: &str) -> std::result::Result<String, FileError> {
        let command = Command { line: format!("export LC_ALL=C\n{script}"), ..Command::default() };
        match self.vm.output_of(&command, PATIENCE) {
            Ok((0, output, _)) => Ok(output),
            Ok((_, _, problem)) => Err(file_error(&problem)),
            Err(_) => Err(FileError::Other),
        }
    }

    fn with_file(&self, path: &str, mode: &str, offset: u64, work: impl FnOnce(&Value) -> FileOutcome) -> FileOutcome {
        let call = |command, arguments| self.agent.call(command, arguments).map_err(|e| file_error(&e.to_string()));
        let handle = call("guest-file-open", json!({ "path": path, "mode": mode }))?;
        let result = call("guest-file-seek", json!({ "handle": handle, "offset": offset, "whence": 0 }))
            .and_then(|_| work(&handle));
        let closed = call("guest-file-close", json!({ "handle": handle }));
        closed.and(result)
    }
}

/// A line of `stat -c '%F|%s|%Y|%n'`.
fn parse_stat(line: &str) -> Option<FileEntry> {
    let mut parts = line.splitn(4, '|');
    let folder = parts.next()? == "directory";
    let size = parts.next()?.parse().ok()?;
    let modified = parts.next()?.parse().ok()?;
    let name = parts.next()?;
    let name = name.strip_prefix("./").unwrap_or(name).to_owned();
    let hidden = name.starts_with('.');
    let size = if folder { 0 } else { size };
    Some(FileEntry { name, folder, size, modified, created: modified, read_only: false, hidden })
}

fn file_error(problem: &str) -> FileError {
    let known = [
        ("No such file", FileError::NotFound),
        // Shells have their own words for a missing folder: "cannot create a/b: Directory nonexistent".
        ("nonexistent", FileError::NotFound),
        ("Not a directory", FileError::NotFound),
        ("ermission denied", FileError::Denied),
        ("Read-only file system", FileError::Denied),
        ("not permitted", FileError::Denied),
        ("xists", FileError::Exists),
        ("No space left", FileError::Full),
        ("busy", FileError::InUse),
    ];
    known.into_iter().find(|(text, _)| problem.contains(text)).map_or(FileError::Other, |(_, error)| error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_can_be_read_in_parts() {
        let run = Run::new("x");
        let calls = Calls::default();
        calls.0.lock().unwrap().insert(5, Waiting::Run(run.clone()));
        let say = |message, text: &str| assert!(calls.take(message, text.as_bytes().to_vec()).is_none());
        say(GuestMessage::Answer { request: 5, result: Ok(Answer::Started { pid: 77 }) }, "");
        say(GuestMessage::RunOutput { request: 5, error: false }, "one ");
        let first = run.output(false, 0);
        say(GuestMessage::RunOutput { request: 5, error: false }, "zwö");
        say(GuestMessage::RunOutput { request: 5, error: true }, "bad");
        assert_eq!((first.text.as_str(), run.output(false, first.next).text.as_str()), ("one ", "zwö"));
        assert!(!run.wait(Duration::ZERO, |_| false).is_over());
        assert!(!run.wait(Duration::from_secs(9), |text| text.contains("zwö")).is_over());
        say(GuestMessage::RunEnded { request: 5, code: 3 }, "");
        let status = run.wait(Duration::from_secs(9), |_| false);
        assert_eq!((status.pid, status.code), (Some(77), Some(3)));
        assert_eq!(run.output(true, 0).text, "bad");
        assert!(calls.take(GuestMessage::Pong { token: 1 }, Vec::new()).is_some());

        let mut stream = Stream::default();
        (0..MAX_OUTPUT / 1000 * 3).for_each(|_| stream.push(&"ä".repeat(500)));
        assert!(stream.text.len() <= MAX_OUTPUT && stream.start > 0);
    }

    #[test]
    fn a_lost_connection_ends_what_waits_for_it() {
        let run = Run::new("x");
        let calls = Calls::default();
        let (sender, answer) = channel();
        calls.0.lock().unwrap().extend([(1, Waiting::Run(run.clone())), (2, Waiting::Answer(sender))]);
        calls.abandon();
        assert!(run.status().problem.is_some());
        assert!(answer.recv().is_err());
    }

    #[test]
    fn reads_what_linux_says_about_files() {
        let folder = parse_stat("directory|4096|1700000000|./.config").unwrap();
        assert!(folder.folder && folder.hidden && folder.name == ".config" && folder.size == 0);
        let file = parse_stat("regular file|12|1700000000|./a|b.txt").unwrap();
        assert_eq!((file.name.as_str(), file.size, file.folder), ("a|b.txt", 12, false));
        assert_eq!(file_error("stat: cannot stat 'x': No such file or directory"), FileError::NotFound);
        assert_eq!(file_error("sh: 2: cannot create /a/b: Directory nonexistent"), FileError::NotFound);
        assert_eq!(quoted("it's"), r"'it'\''s'");
    }

    #[test]
    fn joins_paths_the_way_the_guest_writes_them() {
        assert_eq!(join_guest(r"C:\Users", "a"), r"C:\Users\a");
        assert_eq!(join_guest("C:\\", "a"), "C:\\a");
        assert_eq!(join_guest("/home", "a"), "/home/a");
        assert_eq!(join_guest("~", "a"), "~/a");
    }
}
