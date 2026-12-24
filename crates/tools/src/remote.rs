//! Remote control for whoever runs this VM from outside: programs, files and typing.
//!
//! The service and the process in the user's session both have one of these, and each can do what its account
//! may do and no more.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emupilot_tools_proto::disk;
use emupilot_tools_proto::{Answer, Ask, FileCall, FileEntry, FileReply, GuestMessage, HostMessage, KeyStroke};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::Security::TOKEN_QUERY;
use windows::Win32::Storage::FileSystem::GetLogicalDrives;
use windows::Win32::System::Environment::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::*;

use crate::port::raw;
use crate::tracker;

/// Programs a program leaves behind can hold on to its output for as long as they like.
const LAST_WORDS: Duration = Duration::from_millis(500);
const MAX_RUNS: usize = 64;

/// Passes a message on to the host, and waits while the host is behind.
pub type Report = Arc<dyn Fn(GuestMessage, Vec<u8>) + Send + Sync>;
type Outcome = std::result::Result<(Answer, Vec<u8>), String>;

struct Run {
    /// Gone once there is nothing more to read for the program.
    input: Option<Sender<Vec<u8>>>,
    job: Arc<OwnedHandle>,
}

#[derive(Clone)]
pub struct Remote {
    report: Report,
    runs: Arc<Mutex<HashMap<u64, Run>>>,
}

impl Remote {
    pub fn new(report: Report) -> Self {
        Self { report, runs: Arc::default() }
    }

    pub fn answer(&self, request: u64, outcome: Outcome) {
        let (result, payload) = match outcome {
            Ok((answer, payload)) => (Ok(answer), payload),
            Err(problem) => (Err(problem), Vec::new()),
        };
        (self.report)(GuestMessage::Answer { request, result }, payload);
    }

    /// Whether the program was started here.
    pub fn knows(&self, request: u64) -> bool {
        self.runs.lock().unwrap().contains_key(&request)
    }

    /// The host has connected again, and nobody waits for these any more.
    pub fn stop_all(&self) {
        self.runs.lock().unwrap().values().for_each(|run| end(&run.job));
    }

    /// Follows up on a program that was started before.
    pub fn follow(&self, message: &HostMessage, payload: Vec<u8>) {
        let mut runs = self.runs.lock().unwrap();
        match message {
            HostMessage::RunInput { request, end } => {
                let Some(run) = runs.get_mut(request) else { return };
                if let Some(input) = &run.input
                    && !payload.is_empty()
                {
                    let _ = input.send(payload);
                }
                if *end {
                    run.input = None;
                }
            }
            HostMessage::RunStop { request } => {
                if let Some(run) = runs.get(request) {
                    end(&run.job);
                }
            }
            _ => {}
        }
    }

    /// Answers everything that does not need a desktop. The rest comes back.
    pub fn take(&self, request: u64, what: Ask, payload: Vec<u8>) -> Option<Ask> {
        match what {
            Ask::Run { command, folder, environment } => {
                if let Err(e) = self.run(request, &command, folder, environment) {
                    self.answer(request, Err(e));
                }
            }
            Ask::File { call } => {
                let remote = self.clone();
                std::thread::spawn(move || {
                    let (result, payload) = match file(&call, &payload) {
                        Ok((reply, payload)) => (Ok(reply), payload),
                        Err(problem) => (Err(problem), Vec::new()),
                    };
                    remote.answer(request, Ok((Answer::File { result }, payload)));
                });
            }
            other => return Some(other),
        }
        None
    }

    fn run(
        &self,
        request: u64,
        line: &str,
        folder: Option<String>,
        environment: Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        let (program, arguments) = split(line).ok_or("The command is empty.")?;
        if self.runs.lock().unwrap().len() >= MAX_RUNS {
            return Err("Too many programs are running.".into());
        }
        let mut command = Command::new(program);
        // What was installed a minute ago is only on the path of a fresh environment.
        if let Some(fresh) = fresh_environment() {
            command.env_clear().envs(fresh);
        }
        let folder = folder.filter(|f| !f.is_empty()).map(|f| resolve(&f)).or_else(home);
        if let Some(folder) = &folder {
            if !folder.is_dir() {
                return Err(format!("The folder '{}' does not exist.", folder.display()));
            }
            command.current_dir(folder);
        }
        let job = Arc::new(job().map_err(|e| e.message())?);
        let mut child = command
            .raw_arg(arguments)
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW.0 | CREATE_NEW_PROCESS_GROUP.0)
            .spawn()
            .map_err(|e| format!("'{program}' could not be started: {e}"))?;
        // A program that has ended already cannot be assigned, and does not need to be.
        let _ = unsafe { AssignProcessToJobObject(raw(&job), HANDLE(child.as_raw_handle())) };

        let (input, lines) = channel::<Vec<u8>>();
        let mut stdin = child.stdin.take();
        std::thread::spawn(move || {
            while let Ok(bytes) = lines.recv() {
                let gone = stdin.as_mut().is_none_or(|s| s.write_all(&bytes).and_then(|_| s.flush()).is_err());
                if gone {
                    break;
                }
            }
        });
        self.runs.lock().unwrap().insert(request, Run { input: Some(input), job });
        self.answer(request, Ok((Answer::Started { pid: child.id() }, Vec::new())));

        let over = Arc::new(AtomicBool::new(false));
        let (done, finished) = channel();
        let pipes: [(bool, Option<Box<dyn Read + Send>>); 2] = [
            (false, child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>)),
            (true, child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)),
        ];
        for (error, pipe) in pipes {
            let (Some(mut pipe), report) = (pipe, self.report.clone()) else { continue };
            let (over, done) = (over.clone(), done.clone());
            std::thread::spawn(move || {
                let mut decoder = Decoder::default();
                let mut bytes = vec![0; 32 << 10];
                loop {
                    let n = pipe.read(&mut bytes).unwrap_or(0);
                    let text = if n == 0 { decoder.rest() } else { decoder.next(&bytes[..n]) };
                    if over.load(Ordering::SeqCst) {
                        break;
                    }
                    if !text.is_empty() {
                        report(GuestMessage::RunOutput { request, error }, text.into_bytes());
                    }
                    if n == 0 {
                        break;
                    }
                }
                let _ = done.send(());
            });
        }
        drop(done);
        let remote = self.clone();
        std::thread::spawn(move || {
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
            for _ in 0..2 {
                let _ = finished.recv_timeout(LAST_WORDS);
            }
            over.store(true, Ordering::SeqCst);
            remote.runs.lock().unwrap().remove(&request);
            (remote.report)(GuestMessage::RunEnded { request, code }, Vec::new());
        });
        Ok(())
    }
}

fn job() -> Result<OwnedHandle> {
    // SAFETY: the handle is new and has no other owner.
    unsafe { Ok(OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0)) }
}

fn end(job: &OwnedHandle) {
    let _ = unsafe { TerminateJobObject(raw(job), 1) };
}

/// The program, without quotes, and everything after it as it is.
fn split(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let (program, rest) = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?,
        None => line.split_at(line.find(char::is_whitespace).unwrap_or(line.len())),
    };
    (!program.is_empty()).then_some((program, rest.trim_start()))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from).filter(|p| p.is_dir())
}

/// Understands `%TEMP%` and `~`.
pub fn resolve(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(['/', '\\']))
        && let Some(home) = home()
    {
        return home.join(rest.trim_start_matches(['/', '\\']));
    }
    let source = HSTRING::from(path);
    let mut text = vec![0u16; 4096];
    let n = unsafe { ExpandEnvironmentStringsW(&source, Some(&mut text)) } as usize;
    if n == 0 || n > text.len() { path.into() } else { String::from_utf16_lossy(&text[..n - 1]).into() }
}

fn file(call: &FileCall, payload: &[u8]) -> disk::Answer {
    if let FileCall::List { path } = call
        && path.is_empty()
    {
        let drives = unsafe { GetLogicalDrives() };
        let present = (0..26u8).filter(|i| drives & 1 << i != 0).map(|i| FileEntry {
            name: format!("{}:\\", (b'A' + i) as char),
            folder: true,
            size: 0,
            modified: 0,
            created: 0,
            read_only: false,
            hidden: false,
        });
        let list = serde_json::to_vec(&present.collect::<Vec<_>>()).unwrap_or_default();
        return Ok((FileReply::Entries, list));
    }
    disk::answer(call, payload, resolve)
}

/// The variables a program would get if it was started now from the Start menu.
fn fresh_environment() -> Option<Vec<(String, String)>> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let token = OwnedHandle::from_raw_handle(token.0);
        let mut block = std::ptr::null_mut();
        CreateEnvironmentBlock(&mut block, Some(raw(&token)), false).ok()?;
        let mut variables = Vec::new();
        let mut at = block as *const u16;
        while *at != 0 {
            let text = PCWSTR(at);
            at = at.add(text.len() + 1);
            // Names can start with an equals sign.
            let text = String::from_utf16_lossy(text.as_wide());
            if let Some(split) = text.char_indices().skip(1).find(|(_, c)| *c == '=') {
                variables.push((text[..split.0].to_owned(), text[split.0 + 1..].to_owned()));
            }
        }
        let _ = DestroyEnvironmentBlock(block);
        Some(variables)
    }
}

/// Makes UTF-8 of what console programs write, which can be UTF-8, UTF-16 or the old code page.
#[derive(Default)]
struct Decoder(Vec<u8>);

impl Decoder {
    fn next(&mut self, bytes: &[u8]) -> String {
        self.0.extend_from_slice(bytes);
        let b = &self.0;
        if b.len() >= 4 && b[1] == 0 && b[3] == 0 {
            let whole = b.len() & !1;
            let units: Vec<u16> = b[..whole].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            self.0.drain(..whole);
            return String::from_utf16_lossy(&units);
        }
        let valid = match std::str::from_utf8(b) {
            Ok(text) => text.len(),
            // The rest of this character is still to come.
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return from_code_page(&std::mem::take(&mut self.0)),
        };
        let rest = self.0.split_off(valid);
        String::from_utf8(std::mem::replace(&mut self.0, rest)).unwrap_or_default()
    }

    fn rest(&mut self) -> String {
        from_code_page(&std::mem::take(&mut self.0))
    }
}

fn from_code_page(bytes: &[u8]) -> String {
    let mut units = vec![0u16; bytes.len()];
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut units)) };
    String::from_utf16_lossy(&units[..n.max(0) as usize])
}

// ---- Typing --------------------------------------------------------------------------------------------

/// Windows silently drops typed text that is meant for a program with more rights.
fn may_type() -> bool {
    if !tracker::on_ordinary_desktop() {
        return false;
    }
    unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut id));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else { return false };
        let process = OwnedHandle::from_raw_handle(process.0);
        let mut token = HANDLE::default();
        let open = OpenProcessToken(raw(&process), TOKEN_QUERY, &mut token).is_ok();
        if open {
            let _ = CloseHandle(token);
        }
        open
    }
}

pub fn type_text(text: &str) -> std::result::Result<Answer, String> {
    let text = text.replace("\r\n", "\n");
    if !may_type() {
        return Ok(Answer::Keys { keys: strokes(&text)? });
    }
    let key = |vk: VIRTUAL_KEY, unit: u16, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: unit, dwFlags: flags, ..Default::default() } },
    };
    let mut inputs = Vec::new();
    for c in text.chars() {
        let special = match c {
            '\n' => Some(VK_RETURN),
            '\t' => Some(VK_TAB),
            '\u{8}' => Some(VK_BACK),
            _ => None,
        };
        if let Some(vk) = special {
            let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
            inputs.extend([key(vk, scan, KEYBD_EVENT_FLAGS(0)), key(vk, scan, KEYEVENTF_KEYUP)]);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            let nothing = VIRTUAL_KEY(0);
            inputs.push(key(nothing, *unit, KEYEVENTF_UNICODE));
            inputs.push(key(nothing, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
    }
    // Some programs lose characters that arrive all at once.
    for part in inputs.chunks(32) {
        if unsafe { SendInput(part, size_of::<INPUT>() as i32) } as usize != part.len() {
            return Err("Windows did not accept the text.".into());
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    Ok(Answer::Done)
}

/// Which keys make up `text` on the keyboard layout in use.
fn strokes(text: &str) -> std::result::Result<Vec<KeyStroke>, String> {
    let layout = unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        GetKeyboardLayout(thread)
    };
    let stroke = |c: char| {
        let (key, held) = match c {
            '\n' => (VK_RETURN.0 as u32, 0),
            '\t' => (VK_TAB.0 as u32, 0),
            '\u{8}' => (VK_BACK.0 as u32, 0),
            _ => {
                let unit = u16::try_from(c as u32).ok()?;
                let found = unsafe { VkKeyScanExW(unit, layout) } as u16;
                (found != u16::MAX).then_some((found as u32 & 0xFF, found >> 8))?
            }
        };
        let code = unsafe { MapVirtualKeyExW(key, MAPVK_VK_TO_VSC_EX, Some(layout)) };
        (code != 0).then_some(KeyStroke {
            scancode: code as u8,
            extended: code >> 8 == 0xE0,
            shift: held & 1 != 0,
            ctrl: held & 2 != 0,
            alt: held & 4 != 0,
        })
    };
    text.chars().map(|c| stroke(c).ok_or_else(|| format!("The guest's keyboard has no key for '{c}'."))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    fn remote() -> (Remote, Receiver<(GuestMessage, Vec<u8>)>) {
        let (sender, messages) = channel();
        let sender = Mutex::new(sender);
        (Remote::new(Arc::new(move |m, p| _ = sender.lock().unwrap().send((m, p)))), messages)
    }

    fn ended(messages: &Receiver<(GuestMessage, Vec<u8>)>) -> (String, String, i32) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        loop {
            match messages.recv_timeout(Duration::from_secs(20)).unwrap() {
                (GuestMessage::RunOutput { error, .. }, text) => if error { &mut err } else { &mut out }.extend(text),
                (GuestMessage::RunEnded { code, .. }, _) => {
                    return (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap(), code);
                }
                (GuestMessage::Answer { result, .. }, _) => assert!(result.is_ok(), "{result:?}"),
                other => panic!("{other:?}"),
            }
        }
    }

    fn start(remote: &Remote, request: u64, command: &str) {
        let environment = vec![("EMUPILOT_TEST".to_owned(), "yes".to_owned())];
        let run = Ask::Run { command: command.into(), folder: Some("%SystemRoot%".into()), environment };
        assert!(remote.take(request, run, Vec::new()).is_none());
    }

    #[test]
    fn runs_programs() {
        let (remote, messages) = remote();
        start(&remote, 1, r#"cmd /d /c "echo %EMUPILOT_TEST% %CD%&echo bad 1>&2&exit 3""#);
        let (out, err, code) = ended(&messages);
        assert_eq!(code, 3);
        assert!(out.to_lowercase().starts_with("yes c:\\windows"), "{out}");
        assert_eq!(err.trim(), "bad");

        start(&remote, 2, "findstr x");
        remote.follow(&HostMessage::RunInput { request: 2, end: true }, b"one\r\nxylophone\r\n".to_vec());
        assert_eq!(ended(&messages).0.trim(), "xylophone");

        start(&remote, 3, "cmd /d /c ping -n 60 127.0.0.1");
        while !matches!(messages.recv().unwrap().0, GuestMessage::RunOutput { .. }) {}
        remote.follow(&HostMessage::RunStop { request: 3 }, Vec::new());
        assert_eq!(ended(&messages).2, 1);
        assert!(!remote.knows(3));

        start(&remote, 4, "no-such-program");
        let (answer, _) = messages.recv().unwrap();
        assert!(matches!(answer, GuestMessage::Answer { request: 4, result: Err(_) }), "{answer:?}");
    }

    #[test]
    fn splits_command_lines() {
        assert_eq!(split(r#""C:\Program Files\a.exe" -x "y z""#), Some((r"C:\Program Files\a.exe", r#"-x "y z""#)));
        assert_eq!(split("  cmd /c dir"), Some(("cmd", "/c dir")));
        assert_eq!(split("notepad"), Some(("notepad", "")));
        assert_eq!(split("  "), None);
    }

    #[test]
    fn understands_what_programs_write() {
        let mut d = Decoder::default();
        let text = "Größe 🙂".as_bytes();
        let parts: String = text.chunks(3).map(|c| d.next(c)).collect();
        assert_eq!(parts + &d.rest(), "Größe 🙂");
        let wide: Vec<u8> = "wide".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(Decoder::default().next(&wide), "wide");
        assert!(Decoder::default().next(b"Gr\x94\xE1e").starts_with("Gr"));
    }

    #[test]
    fn finds_folders() {
        assert_eq!(resolve(r"%SystemRoot%\x"), PathBuf::from(std::env::var("SystemRoot").unwrap()).join("x"));
        assert_eq!(resolve("~/a.txt"), home().unwrap().join("a.txt"));
        assert_eq!(resolve("~a"), PathBuf::from("~a"));
        let (reply, list) = file(&FileCall::List { path: String::new() }, &[]).unwrap();
        let drives: Vec<FileEntry> = serde_json::from_slice(&list).unwrap();
        assert!(reply == FileReply::Entries && drives.iter().any(|d| d.name == "C:\\"));
    }

    /// Only looks at the layout, and presses nothing.
    #[test]
    fn knows_the_keys_for_a_text() {
        let keys = strokes("a A\n").unwrap();
        assert_eq!(keys.len(), 4);
        assert!(!keys[0].shift && keys[2].shift && keys[0].scancode == keys[2].scancode);
        assert_eq!(keys[3].scancode, 0x1C);
        assert!(strokes("漢").is_err());
    }
}
