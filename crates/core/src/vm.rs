//! A virtual machine and everything that can be done to it.
//!
//! Every public operation blocks, so callers run them on worker threads. Operations on one VM are
//! serialized by `Vm::operation`; the state mutex is only held for short reads and writes, which keeps the
//! user interface responsive while something slow runs.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use emupilot_tools_proto::{Answer, Ask, GuestMessage, HostMessage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::catalog::{self, Family};
use crate::display::{Display, DisplayEvent, Route};
use crate::guest::{Agent, Outbox, ToolsLink, rank_addresses};
use crate::hardware::Bench;
#[cfg(windows)]
use crate::host::CREATE_NO_WINDOW;
use crate::host::{Accel, Host, Qemu};
use crate::image::{ImageInfo, Images, compressed_base};
use crate::model::{
    Adapter, Disk, DriveKind, Media, Network, Nic, SavedState, VmConfig, ascii_only, file_stem_for, write_atomic,
};
use crate::net::{Listener, Stream};
use crate::packed;
use crate::plan::{self, PlanInput, Sockets};
use crate::prefs::Prefs;
use crate::process::Process;
use crate::qmp::{Qmp, QmpEvent};
use crate::remote::Calls;
use crate::resources::Reservation;
use crate::settings::{self, Template};
use crate::shares::{Desk, Pasted};
use crate::snapshot::{Captured, Snapshots};
use crate::transfer::Offers;

#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// Names of the hot-plugged setup drive inside QEMU.
const DRIVE: &str = "setup-drive";
const DRIVE_DEVICE: &str = "setup-drive-dev";
const GAME_MOUSE: &str = "game-mouse";
/// How often addresses are read from QEMU's guest agent.
const AGENT_POLL: Duration = Duration::from_secs(15);
const MEMORY_STALL: Duration = Duration::from_secs(30);
const MEMORY_BANDWIDTH: u64 = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Off,
    Suspended,
    Starting,
    Running,
    Paused,
    Suspending,
    /// The guest restarts, for which QEMU has to start over. See [`plan::restarts_in_place`].
    Restarting,
}

impl Power {
    pub fn label(self) -> &'static str {
        match self {
            Power::Off => "Powered off",
            Power::Suspended => "Suspended",
            Power::Starting => "Powering on",
            Power::Running => "Powered on",
            Power::Paused => "Paused",
            Power::Suspending => "Suspending",
            Power::Restarting => "Restarting",
        }
    }

    pub fn is_live(self) -> bool {
        matches!(self, Power::Running | Power::Paused | Power::Suspending | Power::Restarting)
    }

    /// The hardware can only be edited when nothing depends on it.
    pub fn is_editable(self) -> bool {
        self == Power::Off
    }
}

pub enum Event {
    /// Power, configuration, activity or tools changed.
    Changed(Uuid),
    Display(Uuid, DisplayEvent),
    Tools(Uuid, GuestMessage, Vec<u8>),
    /// The VM stopped. `true` when a requested power-off should apply the configured power-off actions.
    PoweredOff(Uuid, bool),
    DiskGrowth(Uuid, String),
    Problem {
        vm: Uuid,
        title: String,
        detail: String,
    },
}

/// Services shared by all VMs.
pub struct Env {
    pub host: Host,
    /// Sockets and run records; short, because socket paths are limited to 107 bytes.
    pub run_dir: PathBuf,
    /// Executable started with `--lan-switch <socket>` for LAN segments.
    #[cfg(windows)]
    pub switch_exe: PathBuf,
    pub prefs: Mutex<Prefs>,
    pub sink: Box<dyn Fn(Event) + Send + Sync>,
}

impl Env {
    pub fn qemu(&self) -> Result<Qemu> {
        let configured = self.prefs.lock().unwrap().qemu_dir.clone();
        Qemu::locate(configured.as_deref())
    }

    /// Where images are kept that were downloaded.
    pub fn images(&self) -> PathBuf {
        self.run_dir.parent().unwrap_or(&self.run_dir).join("images")
    }

    fn ensure_switch(&self, segment: &str) -> Result<()> {
        #[cfg(unix)]
        std::fs::create_dir_all(&self.run_dir)?;
        let socket = plan::lan_socket(&self.run_dir, segment);
        if Stream::connect(&socket).is_ok() {
            return Ok(());
        }
        #[cfg(windows)]
        Command::new(&self.switch_exe)
            .arg("--lan-switch")
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .with_context(|| format!("starting the switch for LAN segment '{segment}'"))?;
        #[cfg(unix)]
        std::thread::Builder::new().name("LAN switch".into()).spawn(move || {
            let _ = crate::lan::serve(&socket);
        })?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub label: String,
    pub percent: Option<f32>,
    /// Whatever else the user wants to do ends this and goes first.
    pub gives_way: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GuestInfo {
    /// Version of EmuPilot Tools, once it has connected.
    pub tools: Option<String>,
    /// None when the connected Tools version does not advertise hibernation.
    pub hibernation: Option<bool>,
    pub unity: bool,
    pub os: String,
    pub hostname: String,
    pub addresses: Vec<String>,
    /// QEMU's guest agent is running.
    pub agent: bool,
}

/// Everything the user interface needs to draw a VM.
#[derive(Clone)]
pub struct Status {
    pub config: VmConfig,
    pub power: Power,
    pub activity: Option<Activity>,
    pub guest: GuestInfo,
    pub accel: Option<Accel>,
    /// Why this session cannot be suspended or have its memory saved in a snapshot.
    pub state_blocker: Option<String>,
    pub game_mouse: bool,
}

impl Status {
    /// Something is going on that others have to wait for.
    pub fn is_busy(&self) -> bool {
        self.activity.as_ref().is_some_and(|a| !a.gives_way)
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
struct ProcessIdentity {
    pid: u32,
    created: u64,
}

struct MemoryProgress {
    transferred: u64,
    since: Instant,
}

impl MemoryProgress {
    fn new(now: Instant) -> Self {
        Self { transferred: 0, since: now }
    }

    fn stalled(&mut self, bytes: Option<u64>, now: Instant) -> bool {
        if let Some(bytes) = bytes
            && bytes > self.transferred
        {
            self.transferred = bytes;
            self.since = now;
        }
        now.duration_since(self.since) >= MEMORY_STALL
    }
}

struct Hibernation {
    intent: PathBuf,
    owner: ProcessIdentity,
    requested: Mutex<bool>,
    completed: AtomicBool,
}

impl Hibernation {
    fn load(intent: PathBuf, owner: ProcessIdentity) -> Self {
        let requested = Self::recorded_owner(&intent).map_or(true, |recorded| recorded == Some(owner));
        Self { intent, owner, requested: Mutex::new(requested), completed: AtomicBool::new(false) }
    }

    fn recorded_owner(intent: &Path) -> Result<Option<ProcessIdentity>> {
        match std::fs::read(intent) {
            Ok(record) => Ok(Some(serde_json::from_slice(&record)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn disk_is_protected(intent: &Path) -> bool {
        Self::recorded_owner(intent).map_or(true, |recorded| recorded.is_some())
    }

    fn record(&self) -> Result<()> {
        write_atomic(&self.intent, &serde_json::to_vec(&self.owner)?)
            .context("Could not record the guest's hibernation request")
    }

    fn begin(&self) -> Result<()> {
        let mut requested = self.requested.lock().unwrap();
        if *requested {
            bail!("The guest's earlier hibernation request is still unconfirmed.");
        }
        // This must survive an app restart before Tools can receive the request.
        self.record()?;
        *requested = true;
        Ok(())
    }

    fn resolve(&self, replied: bool) {
        // A lost connection or timeout says nothing about whether the guest wrote its hibernation image.
        if !replied {
            return;
        }
        let mut requested = self.requested.lock().unwrap();
        if !self.completed()
            && Self::recorded_owner(&self.intent)
                .is_ok_and(|owner| owner != Some(self.owner) || std::fs::remove_file(&self.intent).is_ok())
        {
            *requested = false;
        }
    }

    fn disk_suspend(&self) {
        let mut requested = self.requested.lock().unwrap();
        if !*requested && self.record().is_ok() {
            *requested = true;
        }
        self.completed.store(true, Ordering::SeqCst);
    }

    fn guest_shutdown(&self, reason: &str) {
        // Some firmware reports the S4 power-down as a plain guest shutdown.
        if reason == "guest-shutdown" {
            let requested = self.requested.lock().unwrap();
            if *requested {
                self.completed.store(true, Ordering::SeqCst);
            }
        }
    }

    fn completed(&self) -> bool {
        self.completed.load(Ordering::SeqCst)
    }

    fn preserve_disk(&self) -> bool {
        self.completed() || *self.requested.lock().unwrap() || Self::disk_is_protected(&self.intent)
    }

    fn booted(&self) {
        let _requested = self.requested.lock().unwrap();
        if Self::recorded_owner(&self.intent).is_ok_and(|record| record.is_some_and(|owner| owner != self.owner)) {
            let _ = std::fs::remove_file(&self.intent);
        }
    }
}

pub struct Session {
    pub qmp: Arc<Qmp>,
    pub display: Display,
    pub accel: Accel,
    pub(crate) bench: Bench,
    process: Process,
    tools: Mutex<Option<(ToolsLink, Arc<Calls>)>>,
    /// What the user has copied for it.
    pub(crate) offers: Offers,
    game_mouse: AtomicBool,
    /// The exit that follows was asked for.
    expected_exit: AtomicBool,
    hibernation: Hibernation,
    /// The app lets go of the VM, which keeps running.
    detached: AtomicBool,
    wake_watcher: std::sync::mpsc::Sender<Option<QmpEvent>>,
}

impl Session {
    #[cfg(unix)]
    pub fn serial(&self) -> Result<(std::process::ChildStdin, std::process::ChildStdout)> {
        self.process.serial()
    }
    pub(crate) fn pid(&self) -> u32 {
        self.process.pid
    }

    /// Presses and releases a key behind the display server's back. It keeps Ctrl+Alt+1 to 9 for itself.
    pub fn tap(self: &Arc<Self>, scancode: u8) {
        let session = self.clone();
        std::thread::spawn(move || {
            for down in [true, false] {
                let key = json!({ "down": down, "key": { "type": "number", "data": scancode } });
                let _ = session.qmp.execute("input-send-event", json!({ "events": [{ "type": "key", "data": key }] }));
            }
        });
    }
}

struct State {
    config: VmConfig,
    power: Power,
    session: Option<Arc<Session>>,
    activity: Option<Activity>,
    guest: GuestInfo,
    state_blocker: Option<String>,
    /// Somebody wants the VM off while it is restarting.
    stop_restarting: bool,
}

pub struct Vm {
    pub id: Uuid,
    pub file: PathBuf,
    pub(crate) env: Arc<Env>,
    state: Mutex<State>,
    operation: Mutex<()>,
    /// Tells an operation that gives way to end.
    pub(crate) interrupted: Arc<AtomicBool>,
    /// How many operations wait for one that gives way.
    waiting: AtomicUsize,
    /// What is known about the system in the guest, which stays when it restarts.
    pub(crate) knowledge: crate::hardware::atlas::Knowledge,
}

/// How a machine starts that was made for Android, where the app brings a kernel with it.
pub const WAY_TO_START: &str = "emupilotMobileBoot";

/// Whether it is that kernel, which starts without firmware.
#[cfg(unix)]
fn starts_kernel(config: &VmConfig) -> bool {
    config.unknown.get(WAY_TO_START).is_some_and(|way| *way == 0)
}

#[derive(Serialize, Deserialize)]
struct RunRecord {
    pid: u32,
    created: u64,
    whpx: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accelerator: Option<String>,
}

impl Vm {
    pub fn open(env: Arc<Env>, file: &Path) -> Result<Arc<Self>> {
        let config = VmConfig::load(file)?;
        let power = if config.saved_state.is_some() { Power::Suspended } else { Power::Off };
        Ok(Arc::new(Self {
            id: config.id,
            file: file.to_owned(),
            env,
            state: Mutex::new(State {
                config,
                power,
                session: None,
                activity: None,
                guest: GuestInfo::default(),
                state_blocker: None,
                stop_restarting: false,
            }),
            operation: Mutex::new(()),
            interrupted: Arc::default(),
            waiting: AtomicUsize::new(0),
            knowledge: Default::default(),
        }))
    }

    pub fn folder(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new("."))
    }

    fn stem(&self) -> String {
        file_stem_for(&self.file.file_stem().unwrap_or_default().to_string_lossy())
    }

    /// The file of the firmware settings, which exists once the machine was started with UEFI.
    pub fn nvram_file(&self) -> String {
        let names = self.nvram_names();
        let found = names.iter().find(|name| self.folder().join(name).exists());
        found.unwrap_or(&names[0]).clone()
    }

    /// The name for new firmware settings, and the one that they have if the machine comes from another system or an
    /// earlier version.
    pub(crate) fn nvram_names(&self) -> [String; 2] {
        let name = self.file.file_stem().unwrap_or_default().to_string_lossy();
        let other = if cfg!(windows) { name.into_owned() } else { ascii_only(&name) };
        [self.stem(), other].map(|stem| format!("{stem}.nvram"))
    }

    pub fn log_file(&self) -> PathBuf {
        self.folder().join(&self.log_names()[0])
    }

    /// The log, and the one of the time before.
    pub(crate) fn log_names(&self) -> [String; 2] {
        // There, all machines that were made in the app share a folder.
        let start = if cfg!(target_os = "android") { self.stem() } else { "emupilot-workstation".into() };
        [format!("{start}.log"), format!("{start}-previous.log")]
    }

    pub fn status(&self) -> Status {
        let s = self.lock();
        Status {
            config: s.config.clone(),
            power: s.power,
            activity: s.activity.clone(),
            guest: s.guest.clone(),
            accel: s.session.as_ref().map(|r| r.accel),
            state_blocker: s.state_blocker.clone(),
            game_mouse: s.session.as_ref().is_some_and(|r| r.game_mouse.load(Ordering::Relaxed)),
        }
    }

    /// Inspector metadata without cloning the disk list, devices and guest details.
    pub fn processor_info(&self) -> (crate::model::Arch, u32, Option<Accel>) {
        let s = self.lock();
        (s.config.arch, s.config.cpu.total(), s.session.as_ref().map(|r| r.accel))
    }

    pub fn power(&self) -> Power {
        self.lock().power
    }

    pub fn name(&self) -> String {
        self.lock().config.name.clone()
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.lock().session.clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub(crate) fn live(&self) -> Result<Arc<Session>> {
        let state = self.lock();
        state.session.clone().ok_or_else(|| match state.power {
            Power::Restarting => anyhow!("The virtual machine is restarting."),
            _ => anyhow!("The virtual machine is not powered on."),
        })
    }

    fn changed(&self) {
        (self.env.sink)(Event::Changed(self.id));
    }

    /// Takes note of the state the processors are in after something else than this VM changed it.
    pub(crate) fn notice_pause(&self, paused: bool) {
        let mut state = self.lock();
        let power = if paused { Power::Paused } else { Power::Running };
        if state.power != power && matches!(state.power, Power::Running | Power::Paused) {
            state.power = power;
            drop(state);
            self.changed();
        }
    }

    fn set_power(&self, power: Power) {
        self.lock().power = power;
        self.changed();
    }

    /// Takes the operation lock, failing rather than queueing behind something slow.
    pub(crate) fn begin(&self, label: &str) -> Result<Operation<'_>> {
        self.begin_as(label, false)
    }

    /// The same for something that `gives_way` to the next operation, which sets [`Vm::interrupted`]. In return,
    /// it waits for its turn.
    pub(crate) fn begin_as(&self, label: &str, gives_way: bool) -> Result<Operation<'_>> {
        let guard = if gives_way { self.operation.lock().unwrap() } else { self.take_turn()? };
        #[cfg(windows)]
        if matches!(self.power(), Power::Off | Power::Suspended) {
            self.check_offline_owner()?;
        }
        self.interrupted.store(false, Ordering::SeqCst);
        // Somebody else may have been waiting for longer.
        if gives_way && self.waiting.load(Ordering::SeqCst) > 0 {
            self.interrupted.store(true, Ordering::SeqCst);
        }
        self.lock().activity = Some(Activity { label: label.to_owned(), percent: None, gives_way });
        self.changed();
        Ok(Operation { vm: self, _guard: guard })
    }

    fn take_turn(&self) -> Result<MutexGuard<'_, ()>> {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if let Ok(guard) = self.operation.try_lock() {
                return Ok(guard);
            }
            // Whoever has its turn needs this lock to end.
            let current = self.lock().activity.clone();
            match current {
                Some(current) if !current.gives_way => {
                    bail!("Another operation is in progress: {}.", current.label)
                }
                Some(_) => {
                    self.waiting.fetch_add(1, Ordering::SeqCst);
                    self.interrupted.store(true, Ordering::SeqCst);
                    let guard = self.operation.lock().unwrap();
                    self.waiting.fetch_sub(1, Ordering::SeqCst);
                    return Ok(guard);
                }
                // It is just beginning or ending.
                None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                None => bail!("Another operation is in progress."),
            }
        }
    }

    pub(crate) fn report_progress(&self, percent: f32) {
        let mut state = self.lock();
        let Some(activity) = &mut state.activity else { return };
        if activity.percent.is_none_or(|p| (percent - p).abs() >= 1.0) {
            activity.percent = Some(percent);
            drop(state);
            self.changed();
        }
    }

    pub(crate) fn save_config(&self, config: &VmConfig) -> Result<()> {
        config.save(&self.file)?;
        self.lock().config = config.clone();
        self.changed();
        Ok(())
    }

    /// Applies an edit and saves it. Hardware edits require the VM to be off.
    pub fn edit(&self, hardware: bool, change: impl FnOnce(&mut VmConfig)) -> Result<()> {
        let _operation = self.begin("Saving settings")?;
        let mut config = self.lock().config.clone();
        if hardware && !self.power().is_editable() {
            bail!("The virtual machine must be powered off to change its hardware.");
        }
        change(&mut config);
        let problems = config.problems();
        if !problems.is_empty() {
            bail!("{}", problems.join("\n"));
        }
        self.save_config(&config)
    }

    pub fn disk_info(&self, file: &str) -> Result<ImageInfo> {
        let qemu = self.env.qemu()?;
        let mut info = Images { qemu: &qemu, folder: self.folder() }.info(file)?;
        info.actual_size += self.compressed_size(info.backing_filename.as_deref());
        Ok(info)
    }

    pub fn expand_disk(&self, disk: &str, bytes: u64) -> Result<()> {
        let _operation = self.begin("Expanding disk")?;
        let config = self.lock().config.clone();
        if !self.power().is_editable() {
            bail!("The virtual machine must be powered off to expand a disk.");
        }
        if !config.snapshots.is_empty() {
            bail!("A disk cannot be expanded while the virtual machine has snapshots. Delete them first.");
        }
        let disk = config.disks.iter().find(|d| d.id == disk).context("The disk no longer exists.")?;
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        if bytes <= images.info(&disk.file)?.virtual_size {
            bail!("The new size must be larger than the current size.");
        }
        images.resize(&disk.file, bytes)
    }

    // ---- Power ---------------------------------------------------------------------------------------

    /// Starts the VM, or resumes it when it is suspended.
    pub fn power_on(self: &Arc<Self>, enter_firmware: bool) -> Result<()> {
        let startable = || match self.power() {
            power @ (Power::Off | Power::Suspended) => Ok(power),
            _ => bail!("The virtual machine is already powered on."),
        };
        let _operation = self.begin(if startable()? == Power::Suspended { "Resuming" } else { "Powering on" })?;
        // Somebody else may have started it while this waited for its turn.
        startable()?;
        self.correct()?;
        self.set_power(Power::Starting);
        let result = self.launch(enter_firmware);
        if result.is_err() {
            let mut state = self.lock();
            if state.session.is_none() {
                state.power = if state.config.saved_state.is_some() { Power::Suspended } else { Power::Off };
            }
            drop(state);
            self.changed();
        }
        result
    }

    fn launch(self: &Arc<Self>, enter_firmware: bool) -> Result<()> {
        let mut config = self.lock().config.clone();
        let problems = config.problems();
        if !problems.is_empty() {
            bail!("{}", problems.join("\n"));
        }
        // Two processes writing to the same disks would destroy them, and QEMU does not lock files on Windows.
        if let Some((process, _)) = self.running_process() {
            bail!(
                "The virtual machine is already running (process {}). Restart EmuPilot Workstation to reconnect.",
                process.pid
            );
        }
        let qemu = self.env.qemu()?;
        let accel = self.env.host.resolve_config_accel(&config, &qemu)?;
        let binary = qemu.system_binary(config.arch);
        if !binary.is_file() {
            bail!("This QEMU installation cannot run {} guests. {} is missing.", config.arch.label(), binary.display());
        }
        self.check_files(&config)?;
        let packed = config.disks.iter().filter(|d| self.compressed_base(d).is_some()).count();
        let reservation = Reservation::start(&self.env.host, &self.env.run_dir, &config, accel, packed)?;
        if packed != 0 {
            packed::server::ensure(self.folder())?;
        }
        #[cfg(unix)]
        let persistent_config = config.clone();
        #[cfg(unix)]
        if starts_kernel(&config) {
            config.firmware = crate::model::Firmware::Bios;
            // It may be next to the machine, or where the firmware is.
            let file = |name: &str| match self.folder().join(name).is_file() {
                true => name.to_owned(),
                false => qemu.share(name).to_string_lossy().into_owned(),
            };
            let words = "modules=loop,squashfs,sd-mod,usb-storage console=tty0 console=ttyAMA0,115200";
            let (kernel, initrd) = (file("vmlinuz-lts"), file("initramfs-lts"));
            let all = ["-kernel", &kernel, "-initrd", &initrd, "-append", words];
            config.options.extra_args.extend(all.map(String::from));
        }
        let nvram = self.prepare_nvram(&config, &qemu)?;
        for nic in &config.nics {
            if let Network::LanSegment(segment) = &nic.network {
                self.env.ensure_switch(segment)?;
            }
        }

        std::fs::create_dir_all(&self.env.run_dir)?;
        let sockets = Sockets::new(&self.env.run_dir, self.id);
        sockets.remove_all();
        let networks = self.env.prefs.lock().unwrap().networks.clone();
        let mut arguments = plan::command_line(&PlanInput {
            config: &config,
            qemu: &qemu,
            accel,
            sockets: &sockets,
            run_dir: &self.env.run_dir,
            networks: &networks,
            audio: crate::host::audio(&binary),
            nvram: nvram.as_deref(),
            seed: config.setup_volume.as_deref().filter(|f| self.folder().join(f).exists()),
            restore: config.saved_state.is_some(),
            enter_firmware,
        });

        #[cfg(unix)]
        let mut config = persistent_config;
        // Keep disks quiescent until the run record, monitor and network links are ready.
        let leave_paused = config.options.extra_args.iter().any(|a| a == "-S");
        if !leave_paused {
            arguments.push("-S".into());
        }
        let log = self.start_log(&binary, &arguments)?;
        #[cfg(windows)]
        let child = Command::new(&binary)
            .args(&arguments)
            .current_dir(self.folder())
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(
                CREATE_NO_WINDOW
                    | CREATE_NEW_PROCESS_GROUP
                    | windows::Win32::System::Threading::BELOW_NORMAL_PRIORITY_CLASS.0,
            )
            .spawn()
            .with_context(|| format!("starting {}", binary.display()))?;
        #[cfg(unix)]
        let child = {
            let mut command = Command::new(&binary);
            #[cfg(target_os = "android")]
            command.arg("-L").arg(qemu.share(""));
            command
                .args(&arguments)
                .args(["-serial", "stdio"])
                .current_dir(self.folder())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(log);
            crate::host::spawn(command).context("Starting local QEMU")?
        };
        let process = Process::from_child(child);
        let record = RunRecord {
            pid: process.pid,
            created: process.created(),
            whpx: accel == Accel::Whpx,
            accelerator: memory_engine(accel),
        };
        let recorded = serde_json::to_vec(&record)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| write_atomic(&self.record_file(), &bytes));
        if let Err(error) = recorded {
            process.kill();
            self.forget_run(&sockets);
            return Err(error);
        }
        if let Err(error) = reservation.commit(&process) {
            process.kill();
            self.forget_run(&sockets);
            return Err(error);
        }

        let session = match self.attach(process, accel, &sockets) {
            Ok(session) => session,
            Err((process, error)) => {
                // Let QEMU finish writing its explanation before reading it.
                if !process.wait(Duration::from_millis(500)) {
                    process.kill();
                }
                Reservation::exited(self.id, &process);
                self.forget_run(&sockets);
                return Err(match self.log_errors() {
                    Some(reason) => anyhow!("{reason}"),
                    None => error,
                });
            }
        };

        let mut initialize = || -> Result<()> {
            let saved = config.saved_state.take();
            if let Some(state) = &saved {
                self.restore_memory(&session, &sockets, &state.file)
                    .context("The suspended state could not be restored")?;
            }
            for nic in config.nics.iter().filter(|n| !n.connect_at_power_on) {
                set_link(&session.qmp, nic, false)?;
            }
            if saved.is_some() {
                self.save_config(&config)?;
            }
            // Once cont is sent the guest may have modified its disks. Never
            // automatically replay the image on an ambiguous transport failure.
            if (!leave_paused || saved.is_some())
                && let Err(error) = session.qmp.execute("cont", Value::Null)
            {
                if let Some(state) = saved {
                    if error.is::<crate::qmp::Rejected>() {
                        config.saved_state = Some(state);
                        self.save_config(&config).context("Could not restore the saved memory reference")?;
                    } else {
                        return Err(
                            error.context(format!("Could not confirm resume. Retained memory image '{}'.", state.file))
                        );
                    }
                }
                return Err(error);
            }
            if let Some(state) = saved
                && !state.shared
            {
                let _ = std::fs::remove_file(self.folder().join(&state.file));
            }
            Ok(())
        };
        if let Err(error) = initialize() {
            session.expected_exit.store(true, Ordering::SeqCst);
            session.process.kill();
            let _ = self.wait_until_stopped(Duration::from_secs(20));
            return Err(error);
        }
        if !leave_paused {
            session.hibernation.booted();
        }
        if config.setup_volume.is_some() && catalog::guest(&config.guest, config.arch).family == Family::Windows {
            self.confirm_disc_boot();
        }
        Ok(())
    }

    /// Windows discs only start when a key is pressed within a few seconds, which would stall Automated setup. When
    /// that is depends on how fast this computer is, so it goes on until a system is being loaded from any drive.
    fn confirm_disc_boot(self: &Arc<Self>) {
        const LONGEST: Duration = Duration::from_secs(15 * 60);
        /// Firmware and the question itself are far smaller than a system.
        const LOADING: u64 = 16 << 20;
        let (vm, end) = (Arc::downgrade(self), Instant::now() + LONGEST);
        std::thread::spawn(move || {
            while Instant::now() < end {
                std::thread::sleep(Duration::from_secs(1));
                let Some(vm) = vm.upgrade().filter(|vm| vm.power().is_live()) else { break };
                if vm.most_read().is_ok_and(|bytes| bytes > LOADING) {
                    break;
                }
                // One that does not get through is no reason to give up.
                let _ = vm.send_keys(&["spc"]);
            }
        });
    }

    /// How much the guest has read from the drive that it has read the most from.
    fn most_read(&self) -> Result<u64> {
        let all = self.live()?.qmp.execute("query-blockstats", Value::Null)?;
        let read = |drive: &Value| drive["stats"]["rd_bytes"].as_u64();
        Ok(all.as_array().into_iter().flatten().filter_map(read).max().unwrap_or(0))
    }

    /// What a raw disk holds may look like an overlay, but is up to the guest.
    fn compressed_base(&self, disk: &Disk) -> Option<Option<PathBuf>> {
        if plan::image_format(disk) == "qcow2" { compressed_base(self.folder(), &disk.file) } else { None }
    }

    fn check_files(&self, config: &VmConfig) -> Result<()> {
        for disk in &config.disks {
            if !self.folder().join(&disk.file).is_file() {
                bail!("The virtual disk '{}' could not be found.", self.folder().join(&disk.file).display());
            }
            let missing = disk.compressed.as_ref().is_some_and(|c| !self.folder().join(c).is_file());
            if missing || self.compressed_base(disk) == Some(None) {
                bail!(
                    "The compressed disk that '{}' belongs to could not be found, or there is more than one copy of it \
                     in the folder.",
                    disk.file
                );
            }
        }
        for file in config.options.board.files() {
            if !self.folder().join(file).is_file() {
                bail!("The file '{}' for the virtual machine's board is missing.", self.folder().join(file).display());
            }
        }
        for cd in config.drives.iter().filter(|c| c.connect_at_power_on) {
            if let Media::Image(path) = &cd.media
                && !Path::new(path).is_file()
            {
                bail!(
                    "The disc image '{path}' could not be found. Choose another one in the virtual machine's settings."
                );
            }
        }
        Ok(())
    }

    fn prepare_nvram(&self, config: &VmConfig, qemu: &Qemu) -> Result<Option<String>> {
        let Some(template) = settings::template(config, qemu) else { return Ok(None) };
        let (found, [name, _]) = (self.nvram_file(), self.nvram_names());
        if found != name {
            std::fs::rename(self.folder().join(found), self.folder().join(&name))
                .context("renaming the firmware settings file")?;
        }
        if !self.folder().join(&name).exists() {
            let create = |from: &Path| {
                Images { qemu, folder: self.folder() }.convert(&from.to_string_lossy(), &name, "qcow2", "", &|_| {})
            };
            match template {
                Template::File(file) => create(&file),
                Template::Blank(bytes) => {
                    let file = self.folder().join(format!("{name}.blank"));
                    let created = std::fs::write(&file, bytes).map_err(Into::into).and_then(|()| create(&file));
                    let _ = std::fs::remove_file(&file);
                    created
                }
            }
            .context("creating the firmware settings file")?;
        }
        Ok(Some(name))
    }

    /// Connects to a QEMU process and starts watching it.
    fn attach(
        self: &Arc<Self>,
        process: Process,
        accel: Accel,
        sockets: &Sockets,
    ) -> std::result::Result<Arc<Session>, (Process, anyhow::Error)> {
        let (tx, events) = channel();
        let wake_watcher = tx.clone();
        let connect = || -> Result<(Arc<Qmp>, Display)> {
            let forward = move |event| {
                let _ = tx.send(event);
            };
            let qmp = Qmp::connect_retry(&sockets.monitor(), Duration::from_secs(30), || process.is_alive(), forward)?;
            let vm = Arc::downgrade(self);
            let route = Route {
                qmp: &qmp,
                process: process.pid,
                vnc: &sockets.display(),
                shared_memory: plan::shares_screen(&self.lock().config),
            };
            let display = Display::connect(&route, move |event| {
                if let Some(vm) = vm.upgrade() {
                    (vm.env.sink)(Event::Display(vm.id, event));
                }
            })?;
            Ok((qmp, display))
        };
        let (qmp, display) = match connect() {
            Ok(parts) => parts,
            Err(e) => return Err((process, e)),
        };
        if let Some(reason) = &display.detour
            && let Ok(mut log) = File::options().append(true).open(self.log_file())
        {
            let _ = writeln!(log, "The screen is not shared, which makes it slower: {reason}");
        }
        let paused = qmp.execute("query-status", Value::Null).is_ok_and(|s| s["status"] == "paused");
        let blocker = qmp.execute("query-migrate", Value::Null).ok().and_then(|m| {
            let reasons: Vec<_> = m.get("blocked-reasons")?.as_array()?.iter().filter_map(Value::as_str).collect();
            (!reasons.is_empty()).then(|| reasons.join("; "))
        });

        let devices = qmp.execute("qom-list", json!({ "path": "/machine/peripheral" })).unwrap_or_default();
        let game_mouse = devices.as_array().is_some_and(|d| d.iter().any(|d| d["name"] == GAME_MOUSE));

        let hibernation = Hibernation::load(
            self.hibernation_file(),
            ProcessIdentity { pid: process.pid, created: process.created() },
        );
        let session = Arc::new(Session {
            qmp,
            display,
            accel,
            bench: Bench::default(),
            process,
            tools: Mutex::new(None),
            offers: Offers::default(),
            game_mouse: AtomicBool::new(game_mouse),
            expected_exit: AtomicBool::new(false),
            hibernation,
            detached: AtomicBool::new(false),
            wake_watcher,
        });
        {
            let mut state = self.lock();
            let (vm, watched, sockets) = (self.clone(), session.clone(), sockets.clone());
            if let Err(error) =
                std::thread::Builder::new().name("vm-watch".into()).spawn(move || vm.watch(watched, &sockets, events))
            {
                let session = Arc::into_inner(session).expect("session was never published");
                return Err((session.process, error.into()));
            }
            state.session = Some(session.clone());
            state.power = if paused { Power::Paused } else { Power::Running };
            state.state_blocker = blocker;
            state.guest = GuestInfo::default();
        }
        self.changed();

        Ok(session)
    }

    fn watch(self: Arc<Self>, watched: Arc<Session>, sockets: &Sockets, events: Receiver<Option<QmpEvent>>) {
        let session = &watched;
        let mut next_poll = Instant::now();
        let mut disk_check = Instant::now();
        let mut threshold = 1u64 << 30;
        let mut guest_asked = false;
        let mut restart = false;
        loop {
            match events.recv_timeout(Duration::from_secs(5)) {
                Ok(Some(event)) => match event.name.as_str() {
                    // A debugger pauses and continues all the time and says how it ended.
                    "STOP" | "RESUME" if session.bench.is_debugging() => {}
                    "STOP" if self.power() == Power::Running => self.set_power(Power::Paused),
                    "RESUME" if self.power() == Power::Paused => {
                        self.set_power(Power::Running);
                        self.sync_clock();
                    }
                    "SUSPEND_DISK" => session.hibernation.disk_suspend(),
                    "RESET" => session.hibernation.resolve(true),
                    "SHUTDOWN" => {
                        guest_asked = event.data["guest"] == true;
                        let reason = event.data["reason"].as_str().unwrap_or_default();
                        restart = reason.ends_with("-reset");
                        if guest_asked {
                            session.hibernation.guest_shutdown(reason);
                        }
                    }
                    "VSERPORT_CHANGE" => {
                        let open = event.data["open"] == true;
                        match event.data["id"].as_str() {
                            Some("tools-port") => self.connect_tools(session, sockets, open),
                            Some("qga-port") => {
                                self.lock().guest.agent = open;
                                next_poll = Instant::now() + Duration::from_secs(1);
                                self.changed();
                            }
                            _ => {}
                        }
                    }
                    "BLOCK_IO_ERROR" if event.data["action"] == "stop" => (self.env.sink)(Event::Problem {
                        vm: self.id,
                        title: "The virtual machine was paused because of a disk error".into(),
                        detail: format!(
                            "{} on drive '{}'. Check for free disk space, then resume.",
                            event.data["reason"].as_str().unwrap_or("Input/output error"),
                            event.data["device"].as_str().unwrap_or("unknown")
                        ),
                    }),
                    _ => {}
                },
                Err(RecvTimeoutError::Timeout) => {}
                Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
            }
            if Instant::now() >= disk_check {
                disk_check = Instant::now() + Duration::from_secs(60);
                let config = self.lock().config.clone();
                let bytes = crate::compress::overlay_bytes(self.folder(), &config);
                if let Some(message) =
                    crate::compress::growth_notice(bytes, &mut threshold, !config.snapshots.is_empty())
                {
                    (self.env.sink)(Event::DiskGrowth(self.id, format!("{}: {message}", config.name)));
                }
            }
            if Instant::now() >= next_poll && self.lock().guest.agent {
                next_poll = Instant::now() + AGENT_POLL;
                if let Ok(addresses) = Agent(&sockets.agent()).addresses() {
                    self.set_addresses(addresses);
                }
            }
        }

        if session.detached.load(Ordering::SeqCst) {
            let id = self.id;
            let process = Process::reopen(session.process.pid, session.process.created());
            let detached = Reservation::detached(id, &session.process);
            if process.is_none() {
                Reservation::exited(id, &session.process);
            }
            {
                let mut state = self.lock();
                state.session = None;
                state.power = Power::Off;
            }
            // Release the display, monitor and VM while still owning the child.
            // On Unix dropping its last handle would otherwise kill it.
            drop(watched);
            drop(self);
            if let Some(process) = process {
                while detached.strong_count() != 0 {
                    if process.wait(Duration::from_millis(250)) {
                        Reservation::exited(id, &process);
                        break;
                    }
                }
            }
            return;
        }
        if !session.process.wait(Duration::from_secs(15)) {
            session.process.kill();
        }
        Reservation::exited(self.id, &session.process);
        if restart && !session.expected_exit.load(Ordering::SeqCst) {
            self.start_over(session, sockets);
        } else {
            self.finish(session, sockets, guest_asked);
        }
    }

    /// Puts a new QEMU in the place of one that ended because the guest restarts.
    fn start_over(self: &Arc<Self>, session: &Session, sockets: &Sockets) {
        *session.tools.lock().unwrap() = None;
        let drive = std::fs::read(self.drive_file()).ok();
        self.forget_run(sockets);
        let mut state = self.lock();
        let installed = state.guest.tools.is_some().then(|| state.config.setup_volume.take()).flatten();
        let config = state.config.clone();
        state.power = Power::Restarting;
        state.session = None;
        state.state_blocker = None;
        state.guest = GuestInfo::default();
        state.stop_restarting = false;
        drop(state);
        if let Some(volume) = installed {
            self.forget_setup(&config, &volume);
        }
        self.changed();

        let stopped = || self.lock().stop_restarting;
        // Whatever was going on has just lost its QEMU and is about to give up.
        let operation = loop {
            match self.operation.try_lock() {
                Ok(guard) => break Some(guard),
                Err(_) if stopped() => break None,
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let result = if operation.is_some() && !stopped() { Some(self.launch(false)) } else { None };
        drop(operation);
        match result {
            Some(Ok(())) if stopped() => drop(self.power_off()),
            Some(Ok(())) => {
                // Both were there before, and the guest expects them to be there again.
                if session.game_mouse.load(Ordering::Relaxed) {
                    let _ = self.set_game_mouse(true);
                }
                if let Some(image) = drive {
                    let _ = self.insert_drive(&image);
                }
            }
            failed => {
                let mut state = self.lock();
                if state.session.is_none() {
                    state.power = Power::Off;
                }
                drop(state);
                self.changed();
                (self.env.sink)(Event::PoweredOff(self.id, failed.is_none()));
                if let Some(Err(e)) = failed {
                    (self.env.sink)(Event::Problem {
                        vm: self.id,
                        title: format!("'{}' could not restart", config.name),
                        detail: format!("{e:#}"),
                    });
                }
                self.store_changes_quietly();
            }
        }
    }

    /// The volume can hold the account password, so it goes as soon as it has served its purpose.
    fn forget_setup(&self, config: &VmConfig, volume: &str) {
        let _ = std::fs::remove_file(self.folder().join(volume));
        let _ = config.save(&self.file);
    }

    fn finish(&self, session: &Session, sockets: &Sockets, guest_asked: bool) {
        *session.tools.lock().unwrap() = None;
        self.forget_run(sockets);
        let preserve_disk = session.hibernation.preserve_disk();
        let asked = guest_asked || session.hibernation.completed() || session.expected_exit.load(Ordering::SeqCst);
        let code = session.process.exit_code();

        let mut state = self.lock();
        let suspended = state.config.saved_state.is_some();
        state.power = if suspended { Power::Suspended } else { Power::Off };
        state.session = None;
        state.state_blocker = None;
        state.guest = GuestInfo::default();
        let finished_setup = guest_asked.then(|| state.config.setup_volume.take()).flatten();
        let config = state.config.clone();
        drop(state);

        if let Some(volume) = finished_setup {
            self.forget_setup(&config, &volume);
        }
        self.changed();
        (self.env.sink)(Event::PoweredOff(self.id, asked && !preserve_disk));
        if !asked && code != 0 {
            (self.env.sink)(Event::Problem {
                vm: self.id,
                title: format!("'{}' stopped unexpectedly", config.name),
                detail: self.log_errors().unwrap_or_else(|| format!("QEMU exited with code {code:#x}.")),
            });
        }
        if !suspended && !preserve_disk {
            self.store_changes_quietly();
        }
    }

    fn record_file(&self) -> PathBuf {
        self.env.run_dir.join(format!("{}.json", self.id.simple()))
    }

    fn hibernation_file(&self) -> PathBuf {
        self.env.run_dir.join(format!("{}.hibernate", self.id.simple()))
    }

    fn run_record(&self) -> Option<RunRecord> {
        serde_json::from_slice(&std::fs::read(self.record_file()).ok()?).ok()
    }

    fn forget_run(&self, sockets: &Sockets) {
        let _ = std::fs::remove_file(self.record_file());
        let _ = std::fs::remove_file(self.drive_file());
        sockets.remove_all();
    }

    /// Opening the control handle needs more rights than checking identity.
    /// Do not delete the sockets or change disks if the owner cannot be excluded.
    #[cfg(windows)]
    fn check_offline_owner(&self) -> Result<()> {
        if let Some(record) = self.run_record() {
            anyhow::ensure!(
                !Process::still_running(record.pid, record.created).context("Cannot verify the previous VM process")?,
                "The virtual machine is already running (process {}). Restart EmuPilot Workstation to reconnect.",
                record.pid
            );
        }
        Ok(())
    }

    /// The process of an earlier run that is still alive.
    pub(crate) fn running_process(&self) -> Option<(Process, Accel)> {
        let record = self.run_record()?;
        let accel = match record.accelerator.as_deref() {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Some("kvm") => Accel::Kvm,
            #[cfg(target_os = "macos")]
            Some("hvf") => Accel::Hvf,
            _ if record.whpx => Accel::Whpx,
            _ => Accel::Tcg,
        };
        Some((Process::reopen(record.pid, record.created)?, accel))
    }

    /// Lets go of a running VM without stopping it. [`Vm::reattach`] picks it up again.
    pub fn detach(&self) {
        if let Some(session) = self.session() {
            session.detached.store(true, Ordering::SeqCst);
            session.qmp.close();
            // Windows can leave the monitor reader blocked in recv after shutdown.
            // A deliberate detach must wake the watcher independently of socket EOF.
            let _ = session.wake_watcher.send(None);
            drop(session);
            let _ = self.wait_until_stopped(Duration::from_secs(5));
        }
    }

    /// Picks up a VM that kept running while the app was closed.
    pub fn reattach(self: &Arc<Self>) {
        let sockets = Sockets::new(&self.env.run_dir, self.id);
        let Some((process, accel)) = self.running_process() else {
            #[cfg(windows)]
            if let Err(error) = self.check_offline_owner() {
                (self.env.sink)(Event::Problem {
                    vm: self.id,
                    title: format!("Could not reconnect to '{}'", self.name()),
                    detail: format!("{error:#}"),
                });
                return;
            }
            self.forget_run(&sockets);
            // A successful next boot releases the preserved disk. Opening the library alone must leave it intact.
            if !Hibernation::disk_is_protected(&self.hibernation_file()) {
                let vm = self.clone();
                std::thread::spawn(move || vm.store_changes_quietly());
            }
            return;
        };
        let config = self.lock().config.clone();
        if let Err(error) = Reservation::reconnect(&self.env.run_dir, &config, accel, &process) {
            (self.env.sink)(Event::Problem {
                vm: self.id,
                title: format!("Could not account for resources of '{}'", self.name()),
                detail: error.to_string(),
            });
        }
        match self.attach(process, accel, &sockets) {
            Ok(session) => {
                Reservation::attached(self.id, &session.process);
                let ports = [("tools-port", true), ("qga-port", false)];
                for (id, tools) in ports {
                    if port_is_open(&session.qmp, id) {
                        if tools {
                            self.connect_tools(&session, &sockets, true);
                        } else {
                            self.lock().guest.agent = true;
                        }
                    }
                }
            }
            Err((_, e)) => (self.env.sink)(Event::Problem {
                vm: self.id,
                title: format!("Could not reconnect to '{}'", self.name()),
                detail: format!("{e:#}"),
            }),
        }
    }

    /// Cuts the power.
    pub fn power_off(&self) -> Result<()> {
        {
            let mut state = self.lock();
            if state.power == Power::Restarting {
                state.stop_restarting = true;
                drop(state);
                return self.wait_until_stopped(Duration::from_secs(40));
            }
        }
        let session = self.live()?;
        self.stop_session(&session)
    }

    fn stop_session(&self, session: &Session) -> Result<()> {
        session.expected_exit.store(true, Ordering::SeqCst);
        let _ = session.qmp.execute_for("quit", Value::Null, Duration::from_secs(3));
        if !session.process.wait(Duration::from_secs(5)) {
            session.process.kill();
        }
        self.wait_until_stopped(Duration::from_secs(20))
    }

    fn wait_until_stopped(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let stopped = |state: &State| state.session.is_none() && state.power != Power::Restarting;
        while !stopped(&self.lock()) {
            if Instant::now() > deadline {
                bail!("The virtual machine did not stop.");
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(())
    }

    /// Asks the guest to shut down or restart, using the best channel it offers.
    pub fn shut_down_guest(&self, reboot: bool) -> Result<()> {
        let session = self.live()?;
        if self.power() == Power::Paused {
            session.qmp.execute("cont", Value::Null)?;
        }
        if self.send_tools(&HostMessage::Shutdown { reboot }, &[]).is_ok() {
            return Ok(());
        }
        if self.lock().guest.agent {
            let mode = if reboot { "reboot" } else { "powerdown" };
            let sockets = Sockets::new(&self.env.run_dir, self.id);
            if Agent(&sockets.agent()).send("guest-shutdown", json!({ "mode": mode })).is_ok() {
                return Ok(());
            }
        }
        if reboot {
            bail!("Restarting the guest needs EmuPilot Tools or the QEMU guest agent. Use Reset instead.");
        }
        session.qmp.execute("system_powerdown", Value::Null)?;
        Ok(())
    }

    pub fn reset(&self) -> Result<()> {
        let session = self.live()?;
        let paused = self.power() == Power::Paused;
        session.qmp.execute("system_reset", Value::Null)?;
        if paused {
            // Not needed when QEMU ends in order to start over, and then there may be nobody left to tell.
            let _ = session.qmp.execute("cont", Value::Null);
        }
        Ok(())
    }

    pub fn pause(&self) -> Result<()> {
        self.live()?.qmp.execute("stop", Value::Null)?;
        Ok(())
    }

    pub fn resume(&self) -> Result<()> {
        self.live()?.qmp.execute("cont", Value::Null)?;
        Ok(())
    }

    /// Asks Tools to hibernate Windows onto its own disk. Power On boots from that disk normally.
    pub fn hibernate_guest(&self) -> Result<()> {
        let _operation = self.begin("Hibernating the guest")?;
        let session = self.live()?;
        let status = self.status();
        if status.power != Power::Running {
            bail!("Resume the guest before hibernating it.");
        }
        if let Some(reason) = hibernate_blocker(&status.guest) {
            bail!("{reason}");
        }
        session.hibernation.begin()?;
        let pending = match self.start_ask(true, Ask::Hibernate, &[]) {
            Ok(pending) => pending,
            Err(error) => {
                session.hibernation.resolve(true);
                return Err(error);
            }
        };
        // Windows may return only after waking. A completed guest power-down is the success signal.
        let answer = pending.wait(Duration::from_secs(180));
        session.hibernation.resolve(matches!(&answer, Ok(Err(_))));
        if !session.hibernation.completed() && session.process.wait(Duration::from_millis(250)) {
            self.wait_until_stopped(Duration::from_secs(30))?;
        }
        if session.hibernation.completed() {
            return self.wait_until_stopped(Duration::from_secs(30));
        }
        match answer.context("Hibernation could not be confirmed. The guest may still be hibernating")? {
            Err(problem) => bail!("{problem}"),
            Ok((Answer::Done, _)) => bail!("The guest returned without hibernating. Check the guest's Power Options."),
            Ok(_) => bail!("EmuPilot Tools gave an unexpected answer. Update it in the guest."),
        }
    }

    /// Saves memory to disk and stops the VM.
    pub fn suspend(&self) -> Result<()> {
        let session = self.live()?;
        let _operation = self.begin("Suspending")?;
        let blocker = self.lock().state_blocker.clone();
        if let Some(blocker) = blocker {
            bail!("{}", explain_blocker(&blocker));
        }
        let was = self.power();
        let file = format!("{}.vmss", self.stem());
        self.set_power(Power::Suspending);
        let result = (|| -> Result<()> {
            // The next process starts from the saved configuration, which does not include this drive.
            self.unplug_extras()?;
            session.qmp.execute("stop", Value::Null)?;
            self.save_memory(&session, &file)?;
            let mut config = self.lock().config.clone();
            config.saved_state =
                Some(SavedState { file: file.clone(), shared: false, accelerator: memory_engine(session.accel) });
            self.save_config(&config)
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(self.folder().join(&file));
            if was == Power::Running
                && let Err(resume) = session.qmp.execute_for("cont", Value::Null, Duration::from_secs(3))
            {
                self.set_power(Power::Paused);
                return Err(e.context(format!("Suspend failed and QEMU could not resume the guest: {resume:#}")));
            }
            self.set_power(was);
            return Err(e.context("The virtual machine could not be suspended"));
        }
        self.stop_session(&session).context("Memory was saved, but QEMU did not stop")
    }

    /// Writes the memory of a stopped VM to `file`. QEMU on Windows can only migrate to a socket, so this
    /// end receives the stream and stores it.
    fn save_memory(&self, session: &Session, file: &str) -> Result<()> {
        let sockets = Sockets::new(&self.env.run_dir, self.id);
        let listener = Listener::bind(&sockets.state())?;
        let target = self.folder().join(file);
        let partial = self.folder().join(format!("{file}.partial"));
        let (stop_tx, stop_rx) = channel::<Option<u64>>();
        let writer = {
            let partial = partial.clone();
            std::thread::spawn(move || -> Result<()> {
                let mut stream = listener.accept(Duration::from_secs(20))?;
                stream.set_read_timeout(Some(Duration::from_millis(100)))?;
                let mut out = io::BufWriter::with_capacity(1 << 20, File::create(&partial)?);
                let mut buffer = vec![0u8; 256 << 10];
                let mut written = 0u64;
                let mut expected = None;
                let mut last_byte = Instant::now();
                loop {
                    if expected.is_none() {
                        match stop_rx.try_recv() {
                            Ok(Some(size)) => {
                                expected = Some(size);
                                last_byte = Instant::now();
                            }
                            Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
                            Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        }
                    }
                    match io::Read::read(&mut stream, &mut buffer) {
                        Ok(0) => break,
                        Ok(n) => {
                            out.write_all(&buffer[..n])?;
                            written += n as u64;
                            last_byte = Instant::now();
                        }
                        Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                            // QEMU may leave the socket open. Drain any extra device data after the reported RAM size.
                            if expected.is_some_and(|size| written >= size) {
                                break;
                            }
                            if last_byte.elapsed() >= MEMORY_STALL {
                                bail!("The virtual machine stopped sending memory data.");
                            }
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                let size = match expected {
                    Some(size) => size,
                    None => match stop_rx.recv_timeout(MEMORY_STALL) {
                        Ok(Some(size)) => size,
                        Ok(None) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                        Err(RecvTimeoutError::Timeout) => bail!("QEMU did not report the final memory size."),
                    },
                };
                if written < size {
                    bail!("QEMU sent {written} bytes of memory, but reported {size}.");
                }
                out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
                Ok(())
            })
        };

        let mut started = false;
        let mut run = || -> Result<u64> {
            let caps = json!({ "max-bandwidth": MEMORY_BANDWIDTH });
            session.qmp.execute_for("migrate-set-parameters", caps, Duration::from_secs(3))?;
            let uri = format!("unix:{}", sockets.state().to_string_lossy().replace('\\', "/"));
            started = true;
            session.qmp.execute_for("migrate", json!({ "uri": uri }), Duration::from_secs(3))?;
            let mut transfer = MemoryProgress::new(Instant::now());
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let progress = session.qmp.execute_for("query-migrate", Value::Null, Duration::from_secs(3))?;
                let ram = &progress["ram"];
                let bytes = ram["transferred"].as_u64();
                match progress["status"].as_str() {
                    Some("completed") => return bytes.context("no transfer size"),
                    Some("failed" | "cancelled") => {
                        bail!("{}", progress["error-desc"].as_str().unwrap_or("QEMU could not save the memory"))
                    }
                    _ => {}
                }
                if transfer.stalled(bytes, Instant::now()) {
                    bail!("QEMU made no progress saving memory for {} seconds.", MEMORY_STALL.as_secs());
                }
                if writer.is_finished() {
                    bail!("The memory file could not be written.");
                }
                let total = ram["total"].as_f64().unwrap_or(0.0);
                if total > 0.0
                    && let Some(remaining) = ram["remaining"].as_f64()
                {
                    self.report_progress(((1.0 - remaining / total) * 100.0) as f32);
                }
            }
        };
        let outcome = run();
        let _ = stop_tx.send(outcome.as_ref().ok().copied());
        if outcome.is_err() {
            // If QEMU failed before it connected, wake the writer out of accept.
            let _ = Stream::connect(&sockets.state());
            if started {
                let _ = session.qmp.execute_for("migrate_cancel", Value::Null, Duration::from_secs(3));
            }
        }
        let written = writer.join().map_err(|_| anyhow!("the memory writer failed")).and_then(|result| result);
        let _ = std::fs::remove_file(sockets.state());
        let result = outcome.and(written).and_then(|_| Ok(std::fs::rename(&partial, &target)?));
        if result.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        result
    }

    fn restore_memory(&self, session: &Session, sockets: &Sockets, file: &str) -> Result<()> {
        let path = self.folder().join(file);
        let mut source = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
        let total = source.metadata()?.len().max(1);
        let mut stream = Stream::connect(&sockets.state())?;
        let mut buffer = vec![0u8; 1 << 20];
        let mut sent = 0u64;
        loop {
            let n = io::Read::read(&mut source, &mut buffer)?;
            if n == 0 {
                break;
            }
            // A short write means QEMU rejected the stream; its log has the reason.
            if stream.write_all(&buffer[..n]).is_err() {
                break;
            }
            sent += n as u64;
            self.report_progress(sent as f32 / total as f32 * 100.0);
        }
        drop(stream);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let status = session
                .qmp
                .execute("query-migrate", Value::Null)
                .map_err(|e| self.log_errors().map_or(e, |reason| anyhow!("{reason}")))?;
            match status["status"].as_str() {
                Some("completed") => return Ok(()),
                Some("failed" | "cancelled") => bail!(
                    "QEMU could not restore the memory image: {}",
                    status["error-desc"].as_str().unwrap_or("migration failed")
                ),
                _ => {}
            }
            if Instant::now() > deadline {
                bail!("QEMU did not finish loading the memory image");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    // ---- Snapshots -----------------------------------------------------------------------------------

    fn with_snapshots(&self, f: impl FnOnce(&Snapshots, &mut VmConfig) -> Result<()>) -> Result<()> {
        let qemu = self.env.qemu()?;
        let images = Images { qemu: &qemu, folder: self.folder() };
        let session = self.session();
        let save = |config: &VmConfig| self.save_config(config);
        let progress = |percent| self.report_progress(percent);
        let snapshots =
            Snapshots { images: &images, live: session.as_ref().map(|s| &*s.qmp), save: &save, progress: &progress };
        let mut config = self.lock().config.clone();
        let result = f(&snapshots, &mut config);
        // A live snapshot can succeed and then fail to save; memory must match the files QEMU is using.
        if self.lock().config != config {
            self.lock().config = config;
            self.changed();
        }
        result
    }

    /// Takes a snapshot of a VM in any state. A running VM is held still while its disks are switched over.
    pub fn take_snapshot(&self, name: &str, description: &str, auto: bool) -> Result<()> {
        let _operation = self.begin("Taking snapshot")?;
        self.correct()?;
        if self.power() == Power::Suspended {
            bail!("Resume or power off the virtual machine before taking a snapshot.");
        }
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let session = self.session();
        let resume = self.power() == Power::Running;
        if let Some(session) = &session {
            self.unplug_extras()?;
            session.qmp.execute("stop", Value::Null)?;
        }
        let capture = || -> Result<Captured> {
            let mut captured = Captured::default();
            let nvram = self.nvram_file();
            if self.folder().join(&nvram).exists() {
                let copy = format!("{}-{tag}.nvram", self.stem());
                std::fs::copy(self.folder().join(&nvram), self.folder().join(&copy))?;
                captured.nvram = Some(copy);
            }
            if let Some(session) = &session
                && self.lock().state_blocker.is_none()
            {
                let file = format!("{}-{tag}.vmsn", self.stem());
                self.save_memory(session, &file)?;
                captured.memory = Some(file);
                captured.accelerator = memory_engine(session.accel);
            }
            Ok(captured)
        };
        let result = capture().and_then(|captured| {
            let files: Vec<_> = captured.nvram.iter().chain(&captured.memory).cloned().collect();
            let result = self.with_snapshots(|s, c| s.take(c, name, description, auto, captured).map(|_| ()));
            // Only clean up when nothing refers to the files.
            if result.is_err() && !self.lock().config.snapshots.items.iter().any(|s| s.nvram.as_ref() == files.first())
            {
                files.iter().for_each(|f| drop(std::fs::remove_file(self.folder().join(f))));
            }
            result
        });
        if let Some(session) = session
            && resume
        {
            session.qmp.execute("cont", Value::Null)?;
        }
        result
    }

    // Check before stopping the guest, then again under the operation lock.
    // Reverting replaces writable disk layers, so a launch-time error is too late.
    fn check_snapshot_engine(&self, id: Uuid) -> Result<()> {
        let target = {
            let state = self.lock();
            let point = state.config.snapshots.get(id)?;
            let Some(file) = &point.memory else { return Ok(()) };
            anyhow::ensure!(
                crate::model::is_own_file(file)
                    && self.folder().join(file).symlink_metadata().is_ok_and(|m| m.is_file()),
                "The snapshot's saved memory is unavailable."
            );
            let mut target = (*point.config).clone();
            target.saved_state =
                Some(SavedState { file: file.clone(), shared: true, accelerator: point.accelerator.clone() });
            target
        };
        let qemu = self.env.qemu()?;
        anyhow::ensure!(qemu.system_binary(target.arch).is_file(), "QEMU for this snapshot is missing.");
        self.env.host.resolve_config_accel(&target, &qemu)?;
        Ok(())
    }

    /// Discards the current state and returns to a snapshot, powering the VM off first if needed.
    pub fn go_to_snapshot(self: &Arc<Self>, id: Uuid) -> Result<()> {
        self.check_snapshot_engine(id)?;
        if self.session().is_some() {
            self.power_off()?;
        }
        let restored_running = {
            let _operation = self.begin("Reverting to snapshot")?;
            self.check_snapshot_engine(id)?;
            let nvram = self.nvram_file();
            self.with_snapshots(|s, c| s.go_to(c, id, Some(&nvram)))?;
            let mut state = self.lock();
            let suspended = state.config.saved_state.is_some();
            state.power = if suspended { Power::Suspended } else { Power::Off };
            suspended
        };
        self.changed();
        // A snapshot that captured memory continues from that moment.
        if restored_running { self.power_on(false) } else { Ok(()) }
    }

    pub fn delete_snapshot(self: &Arc<Self>, id: Uuid) -> Result<()> {
        let operation = self.begin("Deleting snapshot")?;
        self.with_snapshots(|s, c| s.delete(c, id))?;
        drop(operation);
        // This may have been the last one that kept changes from being compressed. Nobody has to wait for that.
        let vm = self.clone();
        std::thread::spawn(move || vm.store_changes_quietly());
        Ok(())
    }

    pub fn rename_snapshot(&self, id: Uuid, name: &str, description: &str) -> Result<()> {
        if name.trim().is_empty() {
            bail!("Enter a name for the snapshot.");
        }
        self.edit(false, |c| {
            if let Some(s) = c.snapshots.items.iter_mut().find(|s| s.id == id) {
                s.name = name.trim().to_owned();
                s.description = description.to_owned();
            }
        })
    }

    /// Takes the scheduled snapshot when one is due and drops the oldest beyond the limit.
    pub fn auto_protect(self: &Arc<Self>) -> Result<()> {
        let config = self.lock().config.clone();
        let policy = &config.options.auto_protect;
        if !policy.enabled || self.power() != Power::Running {
            return Ok(());
        }
        let now = time::OffsetDateTime::now_utc();
        let latest = config.snapshots.items.iter().filter(|s| s.auto).map(|s| s.created).max();
        if latest.is_some_and(|t| now - t < time::Duration::minutes(policy.interval_minutes as i64)) {
            return Ok(());
        }
        let local = now.to_offset(time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC));
        let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]");
        self.take_snapshot(&format!("Scheduled {}", local.format(&format)?), "", true)?;
        let config = self.lock().config.clone();
        let mut autos: Vec<_> = config.snapshots.items.iter().filter(|s| s.auto).collect();
        autos.sort_by_key(|s| s.created);
        let excess = autos.len().saturating_sub(policy.keep.max(1) as usize);
        autos[..excess].iter().try_for_each(|s| self.delete_snapshot(s.id))
    }

    // ---- Devices while running -----------------------------------------------------------------------

    /// Inserts or ejects a disc or floppy, remembering the choice.
    pub fn set_media(&self, drive: &str, media: Media, connected: bool) -> Result<()> {
        let floppy = self.lock().config.drives.iter().any(|d| d.id == drive && d.kind == DriveKind::Floppy);
        if let Some(session) = self.session() {
            // The twin is gone once Windows runs, so only the drive itself has to follow.
            let (device, twin) = (plan::drive_device(drive), plan::cdrom_twin(drive));
            let filename = match &media {
                _ if !connected => None,
                Media::None => None,
                Media::Image(path) => Some(path.replace('\\', "/")),
                Media::HostDrive(letter) => Some(plan::host_drive(letter)),
            };
            match filename {
                Some(filename) => {
                    let protected =
                        !floppy || std::fs::metadata(&filename).is_ok_and(|file| file.permissions().readonly());
                    let mode = if protected { "read-only" } else { "read-write" };
                    let mut args = json!({
                        "id": device, "filename": filename, "format": "raw", "force": true, "read-only-mode": mode
                    });
                    let insert = |args| session.qmp.execute("blockdev-change-medium", args);
                    let what = if floppy { "floppy" } else { "disc" };
                    insert(args.clone()).with_context(|| format!("The {what} could not be inserted"))?;
                    args["id"] = json!(twin);
                    let _ = insert(args);
                }
                None => {
                    session.qmp.execute("eject", json!({ "id": device, "force": true }))?;
                    let _ = session.qmp.execute("eject", json!({ "id": twin, "force": true }));
                }
            }
        }
        self.edit(false, |c| {
            if let Some(cd) = c.drives.iter_mut().find(|cd| cd.id == drive) {
                cd.media = media;
                cd.connect_at_power_on = connected;
            }
        })
    }

    pub fn set_nic_connected(&self, id: &str, connected: bool) -> Result<()> {
        let nic =
            self.lock().config.nics.iter().find(|n| n.id == id).cloned().context("The adapter no longer exists.")?;
        if let Some(session) = self.session() {
            set_link(&session.qmp, &nic, connected)?;
        }
        self.edit(false, |c| c.nics.iter_mut().filter(|n| n.id == id).for_each(|n| n.connect_at_power_on = connected))
    }

    fn drive_file(&self) -> PathBuf {
        self.env.run_dir.join(format!("{}.img", self.id.simple()))
    }

    /// Plugs a USB drive holding `image` into the running guest, for installing EmuPilot Tools.
    pub fn insert_drive(&self, image: &[u8]) -> Result<()> {
        let session = self.live()?;
        if !self.lock().config.usb {
            bail!("The virtual machine needs a USB controller. Add one in its settings.");
        }
        self.eject_drive()?;
        let file = self.drive_file();
        std::fs::write(&file, image)?;
        let filename = file.to_string_lossy().replace('\\', "/");
        let node = json!({ "driver": "raw", "node-name": DRIVE, "file": { "driver": "file", "filename": filename } });
        session.qmp.execute("blockdev-add", node)?;
        let bus = plan::drive_port(&self.lock().config);
        let device =
            json!({ "driver": "usb-storage", "id": DRIVE_DEVICE, "bus": bus, "drive": DRIVE, "removable": true });
        session.qmp.execute("device_add", device)?;
        Ok(())
    }

    /// Unplugs the drive again. Nothing happens when there is none.
    pub fn eject_drive(&self) -> Result<()> {
        let session = self.live()?;
        let nodes = session.qmp.execute("query-named-block-nodes", json!({ "flat": true }))?;
        if nodes.as_array().is_some_and(|n| n.iter().any(|n| n["node-name"] == DRIVE)) {
            let _ = session.qmp.execute("device_del", json!({ "id": DRIVE_DEVICE }));
            // The node can only go once the guest has let go of the device.
            let deadline = Instant::now() + Duration::from_secs(5);
            while let Err(e) = session.qmp.execute("blockdev-del", json!({ "node-name": DRIVE })) {
                if Instant::now() > deadline {
                    return Err(e.context("The setup drive could not be removed"));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let _ = std::fs::remove_file(self.drive_file());
        Ok(())
    }

    /// Saved states can only be loaded into a VM that has the same devices, and it starts without these.
    fn unplug_extras(&self) -> Result<()> {
        self.set_game_mouse(false)?;
        self.unplug_twins();
        self.eject_drive()
    }

    /// See [`plan::cdrom_twin`].
    fn unplug_twins(&self) {
        let Some(session) = self.session() else { return };
        let twins: Vec<_> = self.lock().config.drives.iter().map(|cd| plan::cdrom_twin(&cd.id)).collect();
        for twin in twins {
            // Most guests have none.
            let _ = session.qmp.execute("device_del", json!({ "id": twin }));
        }
    }

    /// Games want to know how the mouse moves, not where it points. While the guest has this second mouse, it
    /// is the one that is used.
    pub fn set_game_mouse(&self, on: bool) -> Result<()> {
        let session = self.live()?;
        if session.game_mouse.load(Ordering::Relaxed) == on {
            return Ok(());
        }
        if on && !self.lock().config.usb {
            bail!("The virtual machine needs a USB controller. Add one in its settings.");
        }
        if on {
            let bus = plan::input_port(&self.lock().config);
            let device = json!({ "driver": "usb-mouse", "id": GAME_MOUSE, "bus": bus });
            session.qmp.execute("device_add", device)?;
        } else {
            session.qmp.execute("device_del", json!({ "id": GAME_MOUSE }))?;
        }
        session.game_mouse.store(on, Ordering::Relaxed);
        self.changed();
        Ok(())
    }

    /// Clicks a button on the side of the mouse, which the display connection has no words for.
    pub fn click_side_button(&self, forward: bool) -> Result<()> {
        let session = self.live()?;
        for down in [true, false] {
            let button = json!({ "button": if forward { "extra" } else { "side" }, "down": down });
            session.qmp.execute("input-send-event", json!({ "events": [{ "type": "btn", "data": button }] }))?;
        }
        Ok(())
    }

    pub fn screenshot(&self, target: &Path) -> Result<()> {
        let filename = target.to_string_lossy().replace('\\', "/");
        self.live()?.qmp.execute("screendump", json!({ "filename": filename, "format": "png" }))?;
        Ok(())
    }

    /// Presses the keys together, by QEMU key code.
    pub fn send_keys(&self, keys: &[&str]) -> Result<()> {
        let keys: Vec<_> = keys.iter().map(|k| json!({ "type": "qcode", "data": k })).collect();
        self.live()?.qmp.execute("send-key", json!({ "keys": keys }))?;
        Ok(())
    }

    // ---- Tools ---------------------------------------------------------------------------------------

    fn connect_tools(self: &Arc<Self>, session: &Arc<Session>, sockets: &Sockets, open: bool) {
        // Always start from a fresh connection: a restarted guest agent may have died mid-message.
        *session.tools.lock().unwrap() = None;
        {
            let mut state = self.lock();
            state.guest.tools = None;
            state.guest.hibernation = None;
            state.guest.unity = false;
        }
        let vm = Arc::downgrade(self);
        let calls = Arc::new(Calls::default());
        let waiting = calls.clone();
        let link = open.then(|| {
            let mut desk = None;
            ToolsLink::connect(&sockets.tools(), move |message, outbox| match message {
                Some((GuestMessage::Files { request, call }, payload)) => {
                    desk.get_or_insert_with(|| Desk::open(vm.clone(), outbox.clone())).take(request, call, payload);
                }
                Some((GuestMessage::ClipboardFile { request, offer, file, offset, length }, _)) => {
                    let desk = desk.get_or_insert_with(|| Desk::open(vm.clone(), outbox.clone()));
                    desk.paste(request, Pasted { offer, file, offset, length });
                }
                Some((message, payload)) => {
                    if let Some((message, payload)) = waiting.take(message, payload)
                        && let Some(vm) = vm.upgrade()
                    {
                        vm.on_tools(message, payload);
                    }
                }
                None => {
                    waiting.abandon();
                    desk = None;
                }
            })
        });
        if let Some(Ok(link)) = link {
            let hello = HostMessage::Hello {
                protocol: emupilot_tools_proto::PROTOCOL,
                version: env!("CARGO_PKG_VERSION").into(),
            };
            let outbox = link.outbox();
            let _ = outbox.send(&hello, &[]);
            *session.tools.lock().unwrap() = Some((link, calls));
            self.sync_clock();
        }
        self.changed();
    }

    /// The guest's clock stands still while the VM is paused and while this computer sleeps.
    pub fn sync_clock(&self) {
        let now = time::OffsetDateTime::now_utc();
        let message = HostMessage::SetTime { secs: now.unix_timestamp(), nanos: now.nanosecond() };
        if self.send_tools(&message, &[]).is_ok() || !self.lock().guest.agent {
            return;
        }
        let socket = Sockets::new(&self.env.run_dir, self.id).agent();
        // The agent can take seconds to answer.
        std::thread::spawn(move || {
            let time = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
            let _ = Agent(&socket).call("guest-set-time", json!({ "time": time }));
        });
    }

    fn on_tools(&self, message: GuestMessage, payload: Vec<u8>) {
        match &message {
            GuestMessage::Hello { version, os, hostname, unity, gpu_driver, hibernation, .. } => {
                let mut state = self.lock();
                if *gpu_driver && state.config.display.adapter == Adapter::Auto {
                    // Windows on ARM installs on a basic framebuffer. Now it can drive the real GPU, which the
                    // VM gets the next time it powers on.
                    state.config.display.adapter = Adapter::Virtio;
                    let _ = state.config.save(&self.file);
                }
                state.guest.tools = Some(limited(version, 40));
                state.guest.hibernation = *hibernation;
                state.guest.os = limited(os, 120);
                state.guest.hostname = limited(hostname, 120);
                state.guest.unity = *unity;
                drop(state);
                self.unplug_twins();
                self.changed();
            }
            GuestMessage::Addresses { ips } => self.set_addresses(rank_addresses(ips.clone())),
            _ => {}
        }
        (self.env.sink)(Event::Tools(self.id, message, payload));
    }

    fn set_addresses(&self, addresses: Vec<String>) {
        let mut state = self.lock();
        if state.guest.addresses != addresses {
            state.guest.addresses = addresses;
            drop(state);
            self.changed();
        }
    }

    pub(crate) fn tools_line(&self) -> Result<(Arc<Outbox>, Arc<Calls>)> {
        let session = self.live()?;
        let tools = session.tools.lock().unwrap();
        let (link, calls) = tools.as_ref().context("EmuPilot Tools is not running in the guest.")?;
        Ok((link.outbox(), calls.clone()))
    }

    /// Never waits for the guest.
    pub fn send_tools(&self, message: &HostMessage, payload: &[u8]) -> Result<()> {
        self.tools_line()?.0.send(message, payload)
    }

    // ---- Log -----------------------------------------------------------------------------------------

    fn start_log(&self, binary: &Path, arguments: &[String]) -> Result<File> {
        let path = self.log_file();
        if path.exists() {
            let _ = std::fs::rename(&path, self.folder().join(&self.log_names()[1]));
        }
        let mut log = File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        let quoted: Vec<_> =
            arguments.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect();
        writeln!(
            log,
            "EmuPilot Workstation {}\n\"{}\" {}\n",
            env!("CARGO_PKG_VERSION"),
            binary.display(),
            quoted.join(" ")
        )?;
        Ok(log)
    }

    /// What QEMU complained about in this run, without its program-name prefix.
    fn log_errors(&self) -> Option<String> {
        let text = std::fs::read(self.log_file()).ok()?;
        errors_in_log(&String::from_utf8_lossy(&text))
    }
}

/// Clears the activity and wakes the interface when an operation ends, however it ends.
pub(crate) struct Operation<'a> {
    vm: &'a Vm,
    _guard: MutexGuard<'a, ()>,
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.vm.lock().activity = None;
        self.vm.changed();
    }
}

fn set_link(qmp: &Qmp, nic: &Nic, up: bool) -> Result<()> {
    qmp.execute("set_link", json!({ "name": format!("{}-dev", nic.id), "up": up }))?;
    Ok(())
}

fn port_is_open(qmp: &Qmp, id: &str) -> bool {
    // The port's state is only visible in the monitor's device tree.
    let Ok(tree) = qmp.execute("human-monitor-command", json!({ "command-line": "info qtree" })) else { return false };
    let text = tree.as_str().unwrap_or_default();
    guest_port_open(text, id)
}

fn guest_port_open(tree: &str, id: &str) -> bool {
    tree.split_once(&format!("id \"{id}\"")).is_some_and(|(_, rest)| {
        rest.lines().take_while(|line| !line.trim_start().starts_with("dev:")).any(|line| line.contains("guest on"))
    })
}

pub fn hibernate_blocker(guest: &GuestInfo) -> Option<&'static str> {
    match (&guest.tools, guest.hibernation) {
        (None, _) => Some("Install EmuPilot Tools in a guest that supports hibernation to use that option."),
        (Some(_), None) => Some("Update EmuPilot Tools in the guest to use hibernation."),
        (Some(_), Some(false)) => Some("This guest cannot hibernate. Check hibernation in the guest's Power Options."),
        (Some(_), Some(true)) => None,
    }
}

pub fn explain_blocker(blocker: &str) -> String {
    if blocker.contains("WHPX") {
        "QEMU cannot save the memory of hardware accelerated virtual machines on this computer yet. Use Pause or \
         Shut Down Guest. To save memory to disk next time, shut down the guest, choose Software emulation in \
         Settings > Processors, and power it on again."
            .into()
    } else {
        format!("The memory of this virtual machine cannot be saved: {blocker}. Use Pause or Shut Down Guest.")
    }
}

fn errors_in_log(log: &str) -> Option<String> {
    let mut seen = BTreeMap::new();
    for (order, line) in log.lines().skip(2).enumerate() {
        // QEMU starts its complaints with its own path: C:\q\qemu-system-x86_64.exe: or /usr/bin/qemu-img:
        let Some((program, message)) = line.split_once(": ") else { continue };
        if !program.rsplit(['/', '\\']).next().is_some_and(|name| name.starts_with("qemu-")) {
            continue;
        }
        let lower = message.to_lowercase();
        if !lower.starts_with("warning") && !lower.starts_with("info") && !message.trim().is_empty() {
            seen.entry(message.trim().to_owned()).or_insert(order);
        }
    }
    let mut lines: Vec<_> = seen.into_iter().collect();
    lines.sort_by_key(|(_, order)| *order);
    let text: Vec<_> = lines.into_iter().take(6).map(|(line, _)| line).collect();
    (!text.is_empty()).then(|| text.join("\n"))
}

pub(crate) fn limited(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn memory_engine(accel: Accel) -> Option<String> {
    match accel {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Accel::Kvm => Some("kvm".into()),
        #[cfg(target_os = "macos")]
        Accel::Hvf => Some("hvf".into()),
        Accel::Tcg => Some("tcg".into()),
        Accel::Whpx => Some("whpx".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_guest_port_has_its_own_open_state() {
        let tree = "dev: virtserialport, id \"tools-port\"\n  port 2, guest off, host on\n  \
                    dev: virtserialport, id \"qga-port\"\n  port 1, guest on, host off\n";
        assert!(!guest_port_open(tree, "tools-port"));
        assert!(guest_port_open(tree, "qga-port"));
        assert!(!guest_port_open(tree, "other"));
    }

    #[test]
    fn memory_migration_deadline_uses_real_progress() {
        let started = Instant::now();
        let mut migration = MemoryProgress::new(started);
        let almost_stalled = MEMORY_STALL - Duration::from_secs(1);
        assert!(!migration.stalled(None, started + almost_stalled));
        assert!(!migration.stalled(Some(1024), started + almost_stalled));
        assert!(!migration.stalled(Some(1024), started + MEMORY_STALL));
        assert!(migration.stalled(Some(1024), started + almost_stalled + MEMORY_STALL));
    }

    fn test_hibernation() -> Hibernation {
        let file = std::env::temp_dir().join(format!("emupilot-{}.hibernate", Uuid::new_v4()));
        Hibernation::load(file, ProcessIdentity { pid: 1, created: 1 })
    }

    #[test]
    fn late_firmware_shutdown_remains_hibernation_after_tools_disconnects() {
        let state = test_hibernation();
        state.begin().unwrap();
        state.resolve(false);
        let reattached = Hibernation::load(state.intent.clone(), state.owner);
        assert!(reattached.begin().is_err());
        reattached.guest_shutdown("guest-shutdown");
        assert!(reattached.completed());
        reattached.resolve(true);
        assert!(reattached.intent.exists());
        let next_boot = Hibernation::load(reattached.intent.clone(), ProcessIdentity { pid: 2, created: 2 });
        next_boot.booted();
        assert!(!next_boot.intent.exists());
    }

    #[test]
    fn unrelated_guest_shutdown_after_refusal_uses_the_power_off_policy() {
        let ordinary = test_hibernation();
        ordinary.guest_shutdown("guest-shutdown");
        assert!(!ordinary.completed());

        let refused = test_hibernation();
        refused.begin().unwrap();
        refused.resolve(true);
        let reattached = Hibernation::load(refused.intent.clone(), refused.owner);
        reattached.guest_shutdown("guest-shutdown");
        assert!(!reattached.completed());
        assert!(reattached.begin().is_ok());
        reattached.resolve(true);
    }

    fn running_hibernation_test_vm(
        case: &str,
        sink: impl Fn(Event) + Send + Sync + 'static,
    ) -> Option<(PathBuf, Arc<Vm>)> {
        use crate::library::{NewDisk, NewVm};
        use crate::model::AccelChoice;

        let Ok(qemu) = Qemu::locate(None) else {
            eprintln!("skipped: QEMU is not installed");
            return None;
        };
        let dir = std::env::temp_dir().join(format!("ft-hib-{case}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("run")).unwrap();
        let env = Arc::new(Env {
            #[cfg(windows)]
            host: Host::probe(),
            #[cfg(unix)]
            host: Host,
            run_dir: dir.join("run"),
            #[cfg(windows)]
            switch_exe: PathBuf::from("unused"),
            prefs: Mutex::new(Prefs::default()),
            sink: Box::new(sink),
        });
        let guest = catalog::GUESTS.iter().find(|g| g.id == "other-arm64").unwrap();
        let mut spec = NewVm::recommended(guest, "test", dir.join("vm"), 1);
        spec.memory_mib = 512;
        spec.disk = NewDisk::Create { gib: 1, preallocate: false };
        let path = spec.create(&qemu).unwrap();
        let mut config = VmConfig::load(&path).unwrap();
        config.accel = AccelChoice::Emulated;
        config.save(&path).unwrap();
        let vm = Vm::open(env, &path).unwrap();
        vm.power_on(false).unwrap();
        Some((dir, vm))
    }

    #[test]
    fn hibernation_intent_survives_reattachment_to_the_same_qemu_process() {
        let (events, stopped) = channel();
        let Some((dir, vm)) = running_hibernation_test_vm("attach", move |event| {
            if let Event::PoweredOff(_, apply_policy) = event {
                let _ = events.send(apply_policy);
            }
        }) else {
            return;
        };
        let session = vm.session().unwrap();
        session.hibernation.begin().unwrap();
        session.hibernation.resolve(false);
        let marker = session.hibernation.intent.clone();
        assert!(marker.is_file());
        let unrelated = Hibernation::load(
            marker.clone(),
            ProcessIdentity { pid: session.process.pid, created: session.process.created().wrapping_add(1) },
        );
        unrelated.guest_shutdown("guest-shutdown");
        assert!(!unrelated.completed());

        vm.detach();
        let reopened = Vm::open(vm.env.clone(), &vm.file).unwrap();
        reopened.reattach();
        let resumed = reopened.session().unwrap();
        assert_eq!(resumed.process.pid, session.process.pid);
        assert_eq!(resumed.hibernation.intent, marker);
        assert!(resumed.hibernation.preserve_disk());
        // A monitor that reattached late may miss the firmware's shutdown notification entirely.
        reopened.power_off().unwrap();
        assert!(!stopped.recv_timeout(Duration::from_secs(5)).unwrap(), "hibernation must skip power-off actions");
        assert!(marker.is_file());
        reopened.reattach();
        reopened.reattach();
        assert!(marker.is_file(), "opening a powered-off VM must preserve the hibernation disk");
        reopened.power_on(false).unwrap();
        assert!(!marker.exists(), "a successful new boot releases the disk");
        reopened.power_off().unwrap();
        drop(resumed);
        drop(session);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn guest_refusal_leaves_the_qemu_session_running() {
        use emupilot_tools_proto::{PROTOCOL, read_frame, write_frame};
        let Some((dir, vm)) = running_hibernation_test_vm("refuse", |_| {}) else {
            return;
        };
        let session = vm.session().unwrap();

        let sockets = Sockets::new(&dir, vm.id);
        let listener = Listener::bind(&sockets.tools()).unwrap();
        vm.connect_tools(&session, &sockets, true);
        let mut peer = listener.accept(Duration::from_secs(5)).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write_frame(
            &mut peer,
            &GuestMessage::Hello {
                protocol: PROTOCOL,
                version: "test".into(),
                os: "Windows".into(),
                hostname: "Guest".into(),
                unity: false,
                gpu_driver: false,
                hibernation: Some(true),
            },
            &[],
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while vm.status().guest.hibernation != Some(true) {
            assert!(Instant::now() < deadline, "Tools did not connect");
            std::thread::sleep(Duration::from_millis(10));
        }
        let send_refusal = std::thread::spawn(move || {
            loop {
                let (message, payload) = read_frame::<HostMessage>(&mut peer).unwrap();
                if let HostMessage::Ask { request, system, what: Ask::Hibernate } = message {
                    assert!(system && payload.is_empty());
                    write_frame(
                        &mut peer,
                        &GuestMessage::Answer { request, result: Err("Windows refused to hibernate.".into()) },
                        &[],
                    )
                    .unwrap();
                    return peer;
                }
            }
        });
        let outcome = vm.hibernate_guest();
        let peer = send_refusal.join().unwrap();
        let power = vm.power();
        let still_running = vm.session().is_some_and(|running| Arc::ptr_eq(&running, &session));
        let saved_state = vm.status().config.saved_state;
        vm.power_off().unwrap();
        drop(peer);
        drop(listener);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(outcome.unwrap_err().to_string(), "Windows refused to hibernate.");
        assert_eq!(power, Power::Running);
        assert!(still_running && saved_state.is_none());
    }

    #[test]
    fn log_errors_skip_the_command_line_and_warnings() {
        let log = "EmuPilot Workstation 0.1.0\n\"C:\\qemu-system-aarch64.exe\" -x\n\n\
                   C:\\q\\qemu-system-aarch64.exe: warning: nope\n\
                   C:\\q\\qemu-system-aarch64.exe: -drive x: Could not open 'a'\n\
                   C:\\q\\qemu-system-aarch64.exe: -drive x: Could not open 'a'\nnoise\n";
        assert_eq!(errors_in_log(log).as_deref(), Some("-drive x: Could not open 'a'"));
        assert_eq!(errors_in_log("a\nb.exe: x\n"), None);
    }

    #[test]
    fn log_errors_are_found_on_every_system() {
        let log = "EmuPilot Workstation 0.1.0\n\"/usr/bin/qemu-system-x86_64\" -x\n\n\
                   /usr/bin/qemu-system-x86_64: -machine q35: unsupported machine type\n\
                   /opt/homebrew/bin/qemu-img: warning: slow\n\
                   note: other: not qemu\n";
        assert_eq!(errors_in_log(log).as_deref(), Some("-machine q35: unsupported machine type"));
    }
}
