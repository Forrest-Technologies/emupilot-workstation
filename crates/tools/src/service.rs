//! The Windows service. It owns the port to the host, does what needs its privileges, and passes everything
//! else on to a process in the session of the user at the screen.
//!
//! That process has the user's rights and no more. The two talk through its standard input and output, so
//! there is no name another program could connect to.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::File;
use std::io::BufReader;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use emupilot_tools_proto::{
    Answer, Ask, FileCall, FileError, FileReply, GuestMessage, HostMessage, PROTOCOL, read_frame, write_frame,
};
use windows::Win32::Foundation::*;
use windows::Win32::System::Environment::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::*;
use windows::core::*;

use crate::port::{Output, Port, raw};
use crate::remote::Remote;
use crate::{dav, log, machine};

pub const NAME: PCWSTR = w!("EmuPilotTools");
const NO_SESSION: u32 = u32::MAX;
/// Windows itself stops waiting for a file after a minute.
const FILE_PATIENCE: Duration = Duration::from_secs(50);

type FileAnswer = (std::result::Result<FileReply, FileError>, Vec<u8>);

/// What this service itself does for whoever runs the VM from outside, with all its rights.
struct Desk {
    remote: Remote,
    /// Requests that nobody else may answer.
    own: Arc<Mutex<HashSet<u64>>>,
}

/// Signalled once the service has to stop.
static STOP: OnceLock<OwnedHandle> = OnceLock::new();
/// Signalled when users come or go.
static USERS: OnceLock<OwnedHandle> = OnceLock::new();

pub fn run() -> Result<()> {
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(NAME.0 as *mut u16), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
}

unsafe extern "system" fn on_control(control: u32, _event: u32, _data: *mut c_void, _context: *mut c_void) -> u32 {
    let signal = |event: &OnceLock<OwnedHandle>| event.get().map(|e| unsafe { SetEvent(raw(e)) });
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => _ = signal(&STOP),
        SERVICE_CONTROL_SESSIONCHANGE => _ = signal(&USERS),
        SERVICE_CONTROL_INTERROGATE => {}
        _ => return ERROR_CALL_NOT_IMPLEMENTED.0,
    }
    NO_ERROR.0
}

unsafe extern "system" fn service_main(_count: u32, _arguments: *mut PWSTR) {
    let event = |manual: bool| unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, manual, false, None).unwrap_or_default().0)
    };
    let _ = STOP.set(event(true));
    let _ = USERS.set(event(false));
    let Ok(service) = (unsafe { RegisterServiceCtrlHandlerExW(NAME, Some(on_control), None) }) else { return };
    let report = |state: SERVICE_STATUS_CURRENT_STATE| {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if state == SERVICE_RUNNING {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
            } else {
                0
            },
            dwWaitHint: if state == SERVICE_STOP_PENDING { 5000 } else { 0 },
            ..Default::default()
        };
        let _ = unsafe { SetServiceStatus(service, &status) };
    };
    report(SERVICE_RUNNING);
    log(&format!("EmuPilot Tools {} started", env!("CARGO_PKG_VERSION")));
    let relay = Arc::new(Relay::default());
    for work in [serve_port as fn(&Arc<Relay>), watch_addresses] {
        let relay = relay.clone();
        std::thread::spawn(move || work(&relay));
    }
    keep_session(&relay);
    report(SERVICE_STOP_PENDING);
    relay.end_session();
    log("EmuPilot Tools stopped");
    report(SERVICE_STOPPED);
}

fn stopping(within: Duration) -> bool {
    STOP.get().is_some_and(|e| unsafe { WaitForSingleObject(raw(e), within.as_millis() as u32) } == WAIT_OBJECT_0)
}

#[derive(Default)]
struct Relay {
    host: Mutex<Option<Arc<Output>>>,
    session: Mutex<Option<Session>>,
    addresses: Mutex<Vec<String>>,
    /// Calls to the host that wait for an answer.
    calls: Mutex<HashMap<u64, Sender<FileAnswer>>>,
    last_call: AtomicU64,
    /// Whether the host shares folders, and whether they get a drive letter.
    sharing: Mutex<(bool, bool)>,
    /// Where the guest finds them.
    share_port: Mutex<Option<u16>>,
    desk: OnceLock<Desk>,
}

/// The process that acts for the user at the screen.
struct Session {
    id: u32,
    process: OwnedHandle,
    input: File,
    /// Ends the process together with the service.
    _job: OwnedHandle,
}

fn serve_port(relay: &Arc<Relay>) {
    loop {
        // The driver may be installed later than Tools.
        if let Ok(mut port) = Port::open() {
            *relay.host.lock().unwrap() = Some(port.output());
            relay.greet();
            let error = loop {
                match port.next() {
                    Ok((message, payload)) => relay.on_host(message, payload),
                    Err(e) => break e,
                }
            };
            *relay.host.lock().unwrap() = None;
            relay.calls.lock().unwrap().clear();
            relay.desk().remote.stop_all();
            log(&format!("The connection to the host was reset: {error}"));
        }
        if stopping(Duration::from_secs(1)) {
            return;
        }
    }
}

fn watch_addresses(relay: &Arc<Relay>) {
    while !stopping(Duration::from_secs(2)) {
        let ips = machine::addresses();
        let changed = {
            let mut known = relay.addresses.lock().unwrap();
            let changed = *known != ips;
            known.clone_from(&ips);
            changed
        };
        if changed {
            relay.tell_host(&GuestMessage::Addresses { ips }, &[]);
        }
    }
}

/// Runs a process for whoever is signed in at the screen, for as long as the service runs.
fn keep_session(relay: &Arc<Relay>) {
    let (stop, users) = (raw(STOP.get().unwrap()), raw(USERS.get().unwrap()));
    loop {
        let wanted = unsafe { WTSGetActiveConsoleSessionId() };
        let current = relay.session.lock().unwrap().as_ref().map(|s| s.id);
        if current.is_some_and(|id| id != wanted) {
            relay.end_session();
        }
        if current != Some(wanted) && wanted != NO_SESSION {
            match start_session(relay, wanted) {
                Ok(true) => log(&format!("Started in session {wanted}")),
                Ok(false) => {}
                Err(e) => log(&format!("Could not start in session {wanted}: {e}")),
            }
        }
        // Checking now and then covers a process that ended and users who had not finished signing in.
        if unsafe { WaitForMultipleObjects(&[stop, users], false, 2000) } == WAIT_OBJECT_0 {
            return;
        }
    }
}

/// Returns `false` while nobody is signed in.
fn start_session(relay: &Arc<Relay>, id: u32) -> Result<bool> {
    let mut token = HANDLE::default();
    if unsafe { WTSQueryUserToken(id, &mut token) }.is_err() {
        return Ok(false);
    }
    // SAFETY: the token is ours to close.
    let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
    let (session, output) = launch(id, &token)?;
    *relay.session.lock().unwrap() = Some(session);
    relay.greet();

    let relay = relay.clone();
    std::thread::spawn(move || {
        let mut output = BufReader::with_capacity(64 << 10, output);
        while let Ok((message, payload)) = read_frame::<GuestMessage>(&mut output) {
            // Any program of the user could pose as our process, so it only gets to say what is its business.
            let trusted = matches!(
                message,
                GuestMessage::Hello { .. }
                    | GuestMessage::Addresses { .. }
                    | GuestMessage::Pong { .. }
                    | GuestMessage::Files { .. }
            );
            let claimed = match message {
                GuestMessage::Answer { request, .. }
                | GuestMessage::RunOutput { request, .. }
                | GuestMessage::RunEnded { request, .. } => relay.desk().own.lock().unwrap().contains(&request),
                _ => false,
            };
            if !trusted && !claimed {
                relay.tell_host(&message, &payload);
            }
        }
        let ended = relay.session.lock().unwrap().take_if(|s| s.id == id && has_ended(&s.process)).is_some();
        if ended {
            log(&format!("The process in session {id} ended"));
            relay.greet();
        }
    });
    Ok(true)
}

fn has_ended(process: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(raw(process), 2000) == WAIT_OBJECT_0 }
}

fn hibernate_answer(request: u64, hibernate: impl FnOnce() -> anyhow::Result<()>) -> GuestMessage {
    let result = hibernate().map(|_| Answer::Done).map_err(|error| format!("{error:#}"));
    GuestMessage::Answer { request, result }
}

impl Relay {
    fn tell_host(&self, message: &GuestMessage, payload: &[u8]) {
        let host = self.host.lock().unwrap().clone();
        if let Some(host) = host {
            let _ = host.send(message, payload);
        }
    }

    fn greet(&self) {
        let hello = GuestMessage::Hello {
            protocol: PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            os: machine::os_name(),
            hostname: machine::host_name(),
            unity: self.session.lock().unwrap().is_some(),
            gpu_driver: machine::has_gpu_driver(),
            hibernation: Some(machine::can_hibernate()),
        };
        self.tell_host(&hello, &[]);
        let ips = self.addresses.lock().unwrap().clone();
        self.tell_host(&GuestMessage::Addresses { ips }, &[]);
    }

    fn desk(self: &Arc<Self>) -> &Desk {
        self.desk.get_or_init(|| {
            let own = Arc::new(Mutex::new(HashSet::new()));
            let (relay, requests) = (Arc::downgrade(self), own.clone());
            let report = move |message: GuestMessage, payload: Vec<u8>| {
                let over = match message {
                    GuestMessage::Answer { result: Ok(Answer::Started { .. }), .. } => None,
                    GuestMessage::Answer { request, .. } | GuestMessage::RunEnded { request, .. } => Some(request),
                    _ => None,
                };
                if let Some(relay) = relay.upgrade() {
                    relay.tell_host(&message, &payload);
                }
                if let Some(request) = over {
                    requests.lock().unwrap().remove(&request);
                }
            };
            Desk { remote: Remote::new(Arc::new(report)), own }
        })
    }

    fn tell_session(&self, message: &HostMessage, payload: &[u8]) -> bool {
        self.session.lock().unwrap().as_mut().is_some_and(|s| write_frame(&mut s.input, message, payload).is_ok())
    }

    /// Makes the shared folders available when they are used for the first time.
    fn share_folders(self: &Arc<Self>) {
        let mut port = self.share_port.lock().unwrap();
        let (enabled, map_drive) = *self.sharing.lock().unwrap();
        if enabled && port.is_none() {
            if let Err(e) = machine::prepare_web_client() {
                log(&format!("Windows cannot open shared folders: {e}"));
            }
            match dav::serve(self.clone()) {
                Ok(p) => *port = Some(p),
                Err(e) => log(&format!("Shared folders cannot be offered: {e}")),
            }
        }
        let enabled = enabled && port.is_some();
        self.tell_session(&HostMessage::SharedFolders { enabled, map_drive, port: port.unwrap_or(0) }, &[]);
    }

    fn on_host(self: &Arc<Self>, message: HostMessage, payload: Vec<u8>) {
        match message {
            HostMessage::Hello { .. } => {
                // It has just connected and knows nothing of earlier calls.
                self.calls.lock().unwrap().clear();
                self.desk().remote.stop_all();
                self.tell_session(&message, &[]);
                self.greet();
            }
            HostMessage::Ask { request, system: true, what: Ask::Hibernate } => {
                let relay = self.clone();
                std::thread::spawn(move || {
                    relay.tell_host(&hibernate_answer(request, machine::hibernate), &[]);
                });
            }
            HostMessage::Ask { request, system: true, what } => {
                let desk = self.desk();
                desk.own.lock().unwrap().insert(request);
                if desk.remote.take(request, what, payload).is_some() {
                    desk.remote.answer(request, Err("This needs somebody who is signed in.".into()));
                }
            }
            HostMessage::RunInput { request, .. } | HostMessage::RunStop { request }
                if self.desk().remote.knows(request) =>
            {
                self.desk().remote.follow(&message, payload);
            }
            HostMessage::FilesResult { request, result } => {
                let waiting = self.calls.lock().unwrap().remove(&request);
                if let Some(waiting) = waiting {
                    let _ = waiting.send((result, payload));
                }
            }
            HostMessage::SharedFolders { enabled, map_drive, .. } => {
                *self.sharing.lock().unwrap() = (enabled, map_drive);
                let relay = self.clone();
                std::thread::spawn(move || relay.share_folders());
            }
            HostMessage::Ping { token } => self.tell_host(&GuestMessage::Pong { token }, &[]),
            HostMessage::SetTime { secs, nanos } => {
                if let Err(e) = machine::set_time(secs, nanos) {
                    log(&format!("The clock could not be set: {e}"));
                }
            }
            HostMessage::Shutdown { reboot } => {
                if let Err(e) = machine::shut_down(reboot) {
                    log(&format!("Shutting down failed: {e}"));
                }
            }
            HostMessage::Unknown => {}
            other => {
                if self.tell_session(&other, &payload) {
                    return;
                }
                let reason = "Nobody is signed in to the guest.".to_owned();
                let failure = match other {
                    HostMessage::FileStart { transfer, .. } => GuestMessage::FileFailed { transfer, reason },
                    HostMessage::Ask { request, .. } => GuestMessage::Answer { request, result: Err(reason) },
                    _ => return,
                };
                self.tell_host(&failure, &[]);
            }
        }
    }

    fn end_session(&self) {
        let session = self.session.lock().unwrap().take();
        if let Some(Session { process, input, _job, .. }) = session {
            // It ends by itself when its input does, after putting the desktop back in order.
            drop(input);
            has_ended(&process);
            self.greet();
        }
    }
}

impl dav::Host for Relay {
    fn call(&self, call: FileCall, payload: &[u8]) -> std::result::Result<(FileReply, Vec<u8>), FileError> {
        let host = self.host.lock().unwrap().clone().ok_or(FileError::Other)?;
        let request = self.last_call.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, answers) = channel();
        self.calls.lock().unwrap().insert(request, sender);
        let sent = host.send(&GuestMessage::Files { request, call }, payload).is_ok();
        // The port cannot be opened again as long as anybody holds on to it.
        drop(host);
        let answer = if sent { answers.recv_timeout(FILE_PATIENCE).ok() } else { None };
        self.calls.lock().unwrap().remove(&request);
        let (result, payload) = answer.ok_or(FileError::Other)?;
        result.map(|reply| (reply, payload))
    }
}

fn pipe() -> Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    unsafe {
        CreatePipe(&mut read, &mut write, None, 1 << 20)?;
        Ok((OwnedHandle::from_raw_handle(read.0), OwnedHandle::from_raw_handle(write.0)))
    }
}

fn launch(id: u32, token: &OwnedHandle) -> Result<(Session, File)> {
    let program = std::env::current_exe().map_err(Error::from)?;
    let mut command: Vec<u16> = format!("\"{}\" session", program.display()).encode_utf16().chain([0]).collect();
    let program = HSTRING::from(program.as_path());
    let mut desktop: Vec<u16> = r"winsta0\default".encode_utf16().chain([0]).collect();
    let (child_input, our_output) = pipe()?;
    let (our_input, child_output) = pipe()?;
    let job = new_job()?;
    unsafe {
        // Only these two handles are passed on, and nothing else the service has open.
        let inherited = [raw(&child_input), raw(&child_output)];
        for handle in inherited {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
        }
        let mut size = 0;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let attributes = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr() as *mut c_void);
        InitializeProcThreadAttributeList(Some(attributes), 1, None, &mut size)?;
        UpdateProcThreadAttribute(
            attributes,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherited.as_ptr() as *const c_void),
            size_of_val(&inherited),
            None,
            None,
        )?;
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: inherited[0],
                hStdOutput: inherited[1],
                ..Default::default()
            },
            lpAttributeList: attributes,
        };
        let mut environment = std::ptr::null_mut();
        CreateEnvironmentBlock(&mut environment, Some(raw(token)), false)?;
        let mut process = PROCESS_INFORMATION::default();
        let created = CreateProcessAsUserW(
            Some(raw(token)),
            &program,
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            Some(environment),
            None,
            &startup.StartupInfo,
            &mut process,
        );
        let _ = DestroyEnvironmentBlock(environment);
        DeleteProcThreadAttributeList(attributes);
        created?;
        let thread = OwnedHandle::from_raw_handle(process.hThread.0);
        let process = OwnedHandle::from_raw_handle(process.hProcess.0);
        let assigned = AssignProcessToJobObject(raw(&job), raw(&process));
        ResumeThread(raw(&thread));
        assigned?;
        Ok((Session { id, process, input: File::from(our_output), _job: job }, File::from(our_input)))
    }
}

fn new_job() -> Result<OwnedHandle> {
    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // Programs started from the Seamless launcher live on.
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const c_void,
            size_of_val(&limits) as u32,
        )?;
        Ok(job)
    }
}

#[cfg(test)]
mod hibernation_tests {
    use super::*;

    #[test]
    fn service_reports_guest_hibernation_refusal_to_the_waiting_request() {
        let reason = "Windows refused to hibernate";
        let answer = hibernate_answer(42, || Err(anyhow::anyhow!("{reason}")));
        assert_eq!(answer, GuestMessage::Answer { request: 42, result: Err(reason.into()) });
        assert_eq!(hibernate_answer(17, || Ok(())), GuestMessage::Answer { request: 17, result: Ok(Answer::Done) });
    }
}
