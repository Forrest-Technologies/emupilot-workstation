//! The Hardware Inspector: a window onto what is below a guest's operating system. It shows the user the same
//! processors, memory, devices and firmware that agents reach through their hardware tools, and changes them.
//!
//! A window starts out only looking. Whatever could disturb the guest waits until the user allows changes, and
//! that includes reading device registers. QEMU can take its time to answer, so a thread of its own asks it.

mod hex;
mod paint;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::hardware::{Glance, Hardware, Kind, Region, Registers, Slot, Space, parse_address};
use emupilot_core::host::Accel;
use emupilot_core::model::Arch;
use emupilot_core::vm::{Power, Vm};
use serde_json::Value;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::{App, app, try_app};
use crate::console::notches;
use crate::dialogs::prompt;
use crate::gfx::Rect;
use crate::surface::{Surface, Target, color};
use crate::win::*;
use hex::{GLOW, Hex, ROW, access_width, first_access};

const CLASS: PCWSTR = w!("EmuPilotInspector");
const TIMER: usize = 1;
/// How often a window that shows something live looks again.
const PULSE: u32 = 400;
/// How long "Run to here" waits for the guest to come by.
const PATIENCE: Duration = Duration::from_secs(10);
/// Instructions listed from the one that is next.
const LISTING: u32 = 64;
const MOST_MATCHES: usize = 500;
/// The part of a PCI device's configuration space that every device has.
const CONFIG: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Processor,
    Memory,
    Devices,
    Firmware,
}

/// What can be clicked in the window.
#[derive(Debug, Clone, PartialEq)]
pub enum Spot {
    Page(Page),
    Lock,
    Pause,
    Step,
    Refresh,
    Cpu(u32),
    Register(String),
    /// An instruction in the listing.
    Line(u64),
    /// A place in physical memory.
    Place(u64),
    Physical,
    Virtual,
    GoTo,
    Find,
    FindNext,
    ReadDevice,
    Write,
    Discard,
    Hex,
    /// A device or a piece of firmware in the list on the left.
    Item(usize),
    Interrupt,
    Nmi,
}

impl Spot {
    /// Whether this could disturb the guest beyond pausing it.
    fn changes(&self) -> bool {
        matches!(
            self,
            Spot::Step
                | Spot::Register(_)
                | Spot::Line(_)
                | Spot::ReadDevice
                | Spot::Write
                | Spot::Interrupt
                | Spot::Nmi
        )
    }
}

struct Line {
    address: u64,
    text: String,
}

struct Bar {
    label: String,
    address: u64,
    size: u64,
}

struct Device {
    slot: Slot,
    place: String,
    name: String,
    detail: String,
    bars: Vec<Bar>,
}

/// A variable of the firmware or a table it gives to the guest.
struct Piece {
    name: String,
    detail: String,
    bytes: Vec<u8>,
}

/// What the memory on display is a part of.
struct About {
    kind: Kind,
    name: String,
    physical: u64,
}

struct State {
    page: Page,
    /// The user has allowed changes.
    unlocked: bool,
    power: Power,
    cpu: u32,
    registers: Option<Registers>,
    changed: HashMap<String, Instant>,
    code: std::result::Result<Vec<Line>, String>,
    /// Where the listing starts.
    code_at: Option<u64>,
    map: Vec<Region>,
    virtually: bool,
    /// Address of the first row of memory.
    at: u64,
    memory: Hex,
    about: Option<About>,
    matches: Vec<u64>,
    matched: usize,
    devices: Vec<Device>,
    device: usize,
    config: Hex,
    firmware: Vec<Piece>,
    piece: usize,
    content: Hex,
    /// First visible row of the list or registers on the page.
    scroll: usize,
    /// Rows of the hex view above the visible ones, where it does not follow `at`.
    skipped: usize,
    /// Something the user has asked for is going on.
    busy: Option<String>,
    looking: bool,
    /// The last look failed. The next one is up to the user.
    halted: bool,
    /// Tells answers to earlier questions apart.
    view: u64,
    message: String,
    is_problem: bool,
}

type Job = Box<dyn FnOnce(&Arc<Vm>) + Send>;

/// Where the hex view was painted, to find the byte under the pointer.
#[derive(Clone, Copy, Default)]
struct Grid {
    area: Rect,
    /// Left edges of the first byte and the first character.
    bytes: f32,
    text: f32,
    cell: f32,
    row: f32,
    base: u64,
}

pub struct Inspector {
    pub vm: Arc<Vm>,
    serial: u64,
    surface: Surface,
    state: RefCell<State>,
    jobs: Sender<Job>,
    wheel: Cell<i32>,
    grid: Cell<Grid>,
    /// Rows of the hex view that fit.
    rows: Cell<usize>,
    /// How far the list or the registers on the page can scroll.
    most: Cell<usize>,
}

fn find(serial: u64) -> Option<Rc<Inspector>> {
    try_app()?.inspectors.borrow().iter().find(|i| i.serial == serial).cloned()
}

/// Shows the window for a virtual machine, which has at most one.
pub fn open(app: &App, vm: &Arc<Vm>) {
    let known = app.inspectors.borrow().iter().find(|i| i.vm.id == vm.id).cloned();
    if let Some(known) = known {
        let hwnd = known.hwnd();
        unsafe {
            let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    let (jobs, queue) = channel::<Job>();
    let inspector = Rc::new(Inspector {
        vm: vm.clone(),
        serial: SERIAL.fetch_add(1, Ordering::Relaxed),
        surface: Surface::default(),
        state: RefCell::new(State::new(vm.power())),
        jobs,
        wheel: Cell::default(),
        grid: Cell::default(),
        rows: Cell::new(16),
        most: Cell::default(),
    });
    let Some(hwnd) = create_window(&vm.name()) else { return };
    // Ends when the window is gone and nobody can send work any more.
    let engine = vm.clone();
    std::thread::spawn(move || queue.into_iter().for_each(|job| job(&engine)));
    inspector.surface.attach(hwnd);
    app.inspectors.borrow_mut().push(inspector.clone());
    unsafe {
        SetTimer(Some(hwnd), TIMER, PULSE, None);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
    }
    inspector.look(true);
}

/// Brings the windows in line with their virtual machines.
pub fn sync(app: &App) {
    let all = app.inspectors.borrow().clone();
    for inspector in all {
        if app.vm(inspector.vm.id).is_none() {
            let _ = unsafe { DestroyWindow(inspector.hwnd()) };
        } else {
            set_text(inspector.hwnd(), &title(&inspector.vm.name()));
            inspector.follow_power();
        }
    }
}

pub fn close_all(app: &App) {
    let all = app.inspectors.borrow().clone();
    all.iter().for_each(|i| drop(unsafe { DestroyWindow(i.hwnd()) }));
}

/// Whether a window is one of these, where the shortcuts of the main window do not apply.
pub fn owns(app: &App, hwnd: HWND) -> bool {
    app.inspectors.borrow().iter().any(|i| i.hwnd() == hwnd)
}

fn title(name: &str) -> String {
    format!("{name} - Hardware Inspector")
}

fn create_window(name: &str) -> Option<HWND> {
    unsafe {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance(),
            hIcon: LoadIconW(Some(instance()), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let (style, any) = (WS_OVERLAPPEDWINDOW, CW_USEDEFAULT);
        let title = HSTRING::from(title(name));
        let none = WINDOW_EX_STYLE(0);
        let hwnd =
            CreateWindowExW(none, CLASS, &title, style, any, any, any, any, None, None, Some(instance()), None).ok()?;
        crate::form::dark_frame(hwnd);
        crate::form::color_caption(hwnd, color::BAR);
        without_ime(hwnd);
        let (k, work, r) = (dpi_scale(hwnd), monitor_info(hwnd).rcWork, window_rect(hwnd));
        let w = ((1120.0 * k) as i32).min(work.right - work.left);
        let h = ((780.0 * k) as i32).min(work.bottom - work.top);
        let (x, y) = (r.left.min(work.right - w).max(work.left), r.top.min(work.bottom - h).max(work.top));
        place(hwnd, RECT { left: x, top: y, right: x + w, bottom: y + h });
        Some(hwnd)
    }
}

impl State {
    fn new(power: Power) -> Self {
        Self {
            page: Page::Processor,
            unlocked: false,
            power,
            cpu: 0,
            registers: None,
            changed: HashMap::new(),
            code: Ok(Vec::new()),
            code_at: None,
            map: Vec::new(),
            virtually: false,
            at: 0,
            memory: Hex::default(),
            about: None,
            matches: Vec::new(),
            matched: 0,
            devices: Vec::new(),
            device: 0,
            config: Hex::default(),
            firmware: Vec::new(),
            piece: 0,
            content: Hex::default(),
            scroll: 0,
            skipped: 0,
            busy: None,
            looking: false,
            halted: false,
            view: 0,
            message: String::new(),
            is_problem: false,
        }
    }

    fn say(&mut self, message: impl Into<String>) {
        (self.message, self.is_problem) = (message.into(), false);
    }

    fn complain(&mut self, problem: impl Into<String>) {
        (self.message, self.is_problem) = (problem.into(), true);
    }

    fn is_paused(&self) -> bool {
        self.power == Power::Paused
    }

    /// Whether there is hardware to look at.
    fn is_on(&self) -> bool {
        matches!(self.power, Power::Running | Power::Paused)
    }

    fn is_ready(&self) -> bool {
        self.is_on() && self.busy.is_none()
    }

    fn may_change(&self) -> bool {
        self.unlocked && self.is_ready()
    }

    fn on_device(&self) -> bool {
        self.about.as_ref().is_some_and(|a| a.kind == Kind::Device)
    }

    /// The hex view on the page.
    fn hex(&mut self) -> Option<&mut Hex> {
        match self.page {
            Page::Processor => None,
            Page::Memory => Some(&mut self.memory),
            Page::Devices => Some(&mut self.config),
            Page::Firmware => Some(&mut self.content),
        }
    }

    /// How many edits wait to be written.
    fn staged(&self) -> usize {
        match self.page {
            Page::Memory => self.memory.staged.len(),
            Page::Devices => self.config.staged.len(),
            _ => 0,
        }
    }

    fn take_registers(&mut self, mut registers: Registers) {
        // Of these there is only a half, which looks like a number of its own.
        registers.values.retain(|(name, _)| !name.starts_with("FPR") && !name.starts_with("XMM"));
        let now = Instant::now();
        self.changed.retain(|_, since| now.duration_since(*since) < GLOW);
        if let Some(old) = &self.registers {
            for (name, value) in &registers.values {
                if old.get(name).is_some_and(|v| v != *value) {
                    self.changed.insert(name.clone(), now);
                }
            }
        }
        self.registers = Some(registers);
    }

    fn take_glance(&mut self, at: u64, glance: Result<Glance>) {
        match glance {
            Ok(glance) => {
                self.about = Some(About { kind: glance.kind, name: glance.name, physical: glance.physical });
                self.memory.show(at, glance.bytes, Instant::now());
            }
            Err(e) => {
                self.about = None;
                self.memory.show(at, Vec::new(), Instant::now());
                self.halted = true;
                self.complain(format!("{e:#}"));
            }
        }
    }

    fn take_config(&mut self, config: Option<Result<Vec<u8>>>) {
        match config {
            Some(Ok(bytes)) => self.config.show(0, bytes, Instant::now()),
            Some(Err(e)) => {
                self.config.clear();
                self.complain(format!("{e:#}"));
            }
            None => self.config.clear(),
        }
    }

    fn show_piece(&mut self, index: usize) {
        self.piece = index.min(self.firmware.len().saturating_sub(1));
        self.content.clear();
        self.content.select(0);
        if let Some(piece) = self.firmware.get(self.piece) {
            self.content.show(0, piece.bytes.clone(), Instant::now());
        }
    }

    /// Drops everything that was true about a machine that is now off.
    fn forget(&mut self) {
        // Answers that are still on their way must not match.
        let (page, view) = (self.page, self.view + 1);
        *self = Self { page, view, ..Self::new(self.power) };
    }
}

impl Inspector {
    pub fn hwnd(&self) -> HWND {
        self.surface.hwnd.get()
    }

    fn arch(&self) -> Arch {
        self.vm.status().config.arch
    }

    /// QEMU can only change registers of processors it emulates itself.
    fn is_emulated(&self) -> bool {
        self.vm.status().accel == Some(Accel::Tcg)
    }

    /// Accelerated PCs run on without a way to stop them at an instruction.
    fn can_step(&self) -> bool {
        self.is_emulated() || self.arch() == Arch::Aarch64
    }

    fn repaint(&self) {
        invalidate(self.hwnd());
    }

    // ---- Asking the engine ---------------------------------------------------------------------------

    /// Has `work` done on the window's thread, and `then` told about it here if the window is still there.
    fn ask<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Arc<Vm>) -> Result<T> + Send + 'static,
        then: impl FnOnce(&Inspector, Result<T>) + Send + 'static,
    ) {
        let serial = self.serial;
        let _ = self.jobs.send(Box::new(move |vm| {
            let result = work(vm);
            on_ui(move || {
                if let Some(inspector) = find(serial) {
                    then(&inspector, result);
                    inspector.repaint();
                }
            });
        }));
    }

    /// Like `ask`, for what the page shows. An answer that comes after the user has moved on is dropped.
    fn look_at<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Arc<Vm>) -> Result<T> + Send + 'static,
        then: impl FnOnce(&mut State, T) + Send + 'static,
    ) {
        let view = {
            let mut s = self.state.borrow_mut();
            s.looking = true;
            s.view
        };
        self.ask(work, move |i, result| {
            let mut s = i.state.borrow_mut();
            if s.view != view {
                return;
            }
            s.looking = false;
            match result {
                Ok(found) => then(&mut s, found),
                Err(e) if s.is_on() => {
                    s.halted = true;
                    s.complain(format!("{e:#}"));
                }
                // Powering off cuts off whoever is asking.
                Err(_) => {}
            }
        });
    }

    /// Does something to the machine, one thing at a time. `then` returns what to tell the user.
    fn act<T: Send + 'static>(
        &self,
        label: impl Into<String>,
        work: impl FnOnce(&Arc<Vm>) -> Result<T> + Send + 'static,
        then: impl FnOnce(&mut State, T) -> String + Send + 'static,
    ) {
        {
            let mut s = self.state.borrow_mut();
            if !s.is_ready() {
                return;
            }
            s.busy = Some(label.into());
        }
        self.repaint();
        self.ask(work, move |i, result| {
            {
                let mut s = i.state.borrow_mut();
                s.busy = None;
                s.code_at = None;
                match result {
                    Ok(value) => {
                        let text = then(&mut s, value);
                        s.say(text);
                    }
                    Err(e) => s.complain(format!("{e:#}")),
                }
            }
            i.follow_power();
            i.look_again();
        });
    }

    /// Looks because something has changed, and leaves what there is to say about that on display.
    fn look_again(&self) {
        let said = {
            let s = self.state.borrow();
            // What was read from a device stays until the user asks for something else.
            if s.page == Page::Memory && s.on_device() {
                return;
            }
            (s.message.clone(), s.is_problem)
        };
        self.look(true);
        let mut s = self.state.borrow_mut();
        (s.message, s.is_problem) = said;
    }

    /// Asks for what the page shows. `asked` is whether the user wants it, and not only the clock.
    fn look(&self, asked: bool) {
        let page = {
            let mut s = self.state.borrow_mut();
            if !s.is_on() || (s.looking && !asked) {
                return;
            }
            if asked {
                s.view += 1;
                s.halted = false;
                s.say("");
            }
            s.page
        };
        match page {
            Page::Processor => self.look_at_processor(),
            Page::Memory => self.look_at_memory(),
            Page::Devices => self.look_at_devices(),
            Page::Firmware => self.look_at_firmware(),
        }
    }

    fn look_at_processor(&self) {
        let (cpu, paused, known) = {
            let s = self.state.borrow();
            (s.cpu, s.is_paused(), s.code_at)
        };
        self.look_at(
            move |vm| {
                let hardware = vm.hardware()?;
                let registers = hardware.registers(cpu)?;
                let at = registers.position();
                // Code runs far too fast to follow. On ARM, finding it can also mean searching all of the memory.
                let code = (paused && known != Some(at)).then(|| {
                    let listing = hardware.disassemble(Space::Virtual { cpu, table: None }, at, LISTING);
                    (at, listing.map(|text| listed(&text)).map_err(|e| format!("{e:#}")))
                });
                Ok((registers, code))
            },
            |s, (registers, code)| {
                s.take_registers(registers);
                if let Some((at, code)) = code {
                    (s.code_at, s.code) = (Some(at), code);
                }
            },
        );
    }

    fn look_at_memory(&self) {
        let rows = self.rows.get().max(1);
        let (at, cpu, virtually, knows_map) = {
            let s = self.state.borrow();
            (s.at, s.cpu, s.virtually, !s.map.is_empty())
        };
        self.look_at(
            move |vm| {
                let hardware = vm.hardware()?;
                let map = if knows_map { Vec::new() } else { hardware.map(false)? };
                // The main memory is a better place to begin than address 0, where a device or nothing may be.
                let main = map.iter().filter(|r| r.kind == Kind::Ram).max_by_key(|r| r.last - r.start);
                let at = main.filter(|_| at == 0 && !virtually).map_or(at, |r| r.start);
                Ok((map, at, hardware.glance(space(virtually, cpu), at, rows * ROW)))
            },
            |s, (map, at, glance)| {
                if !map.is_empty() {
                    s.map = map;
                }
                if at != s.at {
                    s.at = at;
                    s.memory.select(at);
                }
                s.take_glance(at, glance);
            },
        );
    }

    fn look_at_devices(&self) {
        let (wanted, paused) = {
            let s = self.state.borrow();
            (s.device, s.is_paused())
        };
        self.look_at(
            move |vm| {
                let hardware = vm.hardware()?;
                let devices: Vec<Device> = hardware.pci_devices()?.iter().filter_map(described).collect();
                let shown = devices.get(wanted.min(devices.len().saturating_sub(1)));
                Ok((shown.map(|d| read_config(&hardware, d.slot, paused)), devices))
            },
            |s, (config, devices)| {
                s.device = s.device.min(devices.len().saturating_sub(1));
                s.devices = devices;
                s.take_config(config);
            },
        );
    }

    fn look_at_firmware(&self) {
        self.look_at(
            |vm| {
                let variables = vm.firmware_variables().map(|list| {
                    let pieces = list.into_iter().map(|v| Piece {
                        detail: v.meaning().unwrap_or_else(|| format!("Variable ({})", v.access())),
                        name: v.name,
                        bytes: v.data,
                    });
                    pieces.collect::<Vec<_>>()
                });
                let tables = vm.hardware()?.acpi_tables().map(|list| {
                    let pieces = list.into_iter().map(|t| Piece {
                        name: t.signature,
                        detail: format!("ACPI table, revision {}", t.revision),
                        bytes: t.content,
                    });
                    pieces.collect::<Vec<_>>()
                });
                // A PC with a BIOS has no variables, and tables only exist once the firmware has made them.
                match (variables, tables) {
                    (Err(e), Err(_)) => Err(e),
                    (variables, tables) => {
                        let mut all = tables.unwrap_or_default();
                        let mut variables = variables.unwrap_or_default();
                        variables.sort_by(|a, b| a.name.cmp(&b.name));
                        all.append(&mut variables);
                        Ok(all)
                    }
                }
            },
            |s, pieces| {
                s.firmware = pieces;
                s.show_piece(s.piece);
            },
        );
    }

    /// Looks again at what can change by itself.
    fn on_timer(&self) {
        let (live, glowing) = {
            let s = self.state.borrow();
            // Without a debugger, following virtual addresses can mean searching all of the memory.
            let steady = !s.virtually || s.is_paused() || self.is_emulated();
            let live = match s.page {
                Page::Processor => true,
                Page::Memory => !s.on_device() && steady,
                Page::Devices | Page::Firmware => false,
            };
            // One more picture than needed takes away the last trace.
            let end = Instant::now() - Duration::from_millis(PULSE as u64);
            let glowing = s.memory.is_glowing(end)
                || s.config.is_glowing(end)
                || s.changed.values().any(|t| end.saturating_duration_since(*t) < GLOW);
            (live && !s.halted && s.busy.is_none(), glowing)
        };
        if live && !unsafe { IsIconic(self.hwnd()) }.as_bool() {
            self.look(false);
        }
        if glowing {
            self.repaint();
        }
    }

    fn follow_power(&self) {
        let power = self.vm.power();
        let is_on = {
            let mut s = self.state.borrow_mut();
            if s.power == power {
                return;
            }
            s.power = power;
            (s.code_at, s.code) = (None, Ok(Vec::new()));
            if !power.is_live() || power == Power::Restarting {
                s.forget();
            }
            s.is_on()
        };
        if is_on {
            self.look_again();
        }
        self.repaint();
    }

    // ---- What the user does --------------------------------------------------------------------------

    fn show_page(&self, page: Page) {
        {
            let mut s = self.state.borrow_mut();
            (s.page, s.scroll, s.skipped) = (page, 0, 0);
        }
        self.look(true);
    }

    fn show_memory(&self, address: u64, virtually: bool) {
        {
            let mut s = self.state.borrow_mut();
            if s.virtually != virtually {
                s.memory.clear();
            }
            s.page = Page::Memory;
            s.virtually = virtually;
            s.at = address & !(ROW as u64 - 1);
            s.memory.select(address);
        }
        self.look(true);
    }

    fn run(&self, spot: Spot) {
        let (cpu, paused) = {
            let mut s = self.state.borrow_mut();
            if spot.changes() && !s.may_change() {
                if s.is_ready() && (spot != Spot::Write || s.staged() > 0) {
                    s.say("This window only looks. Choose Allow Changes first (Ctrl+L).");
                }
                drop(s);
                self.repaint();
                return;
            }
            (s.cpu, s.is_paused())
        };
        match spot {
            Spot::Page(page) => self.show_page(page),
            Spot::Lock => {
                let mut s = self.state.borrow_mut();
                s.unlocked = !s.unlocked;
                s.say("");
                if !s.unlocked {
                    s.memory.discard();
                    s.config.discard();
                }
            }
            Spot::Pause => self.act(
                if paused { "Resuming" } else { "Pausing" },
                move |vm| if paused { vm.resume() } else { vm.pause() },
                |_, ()| String::new(),
            ),
            Spot::Step => self.act(
                "Stepping",
                move |vm| vm.hardware()?.step(cpu, 1),
                move |_, at| format!("CPU {cpu} is at {at:#x}."),
            ),
            Spot::Refresh => {
                {
                    let mut s = self.state.borrow_mut();
                    s.map.clear();
                    s.code_at = None;
                }
                self.look(true);
            }
            Spot::Cpu(cpu) => {
                {
                    let mut s = self.state.borrow_mut();
                    (s.cpu, s.registers, s.code_at, s.code) = (cpu, None, None, Ok(Vec::new()));
                    s.changed.clear();
                    if s.virtually {
                        s.memory.clear();
                    }
                }
                self.look(true);
            }
            Spot::Register(name) => self.change_register(&name),
            Spot::Line(address) => self.act(
                format!("Running to {address:#x}"),
                move |vm| vm.hardware()?.run_until(&[address], &[], PATIENCE),
                move |s, stop| match stop {
                    Some(stop) => {
                        if s.cpu != stop.cpu {
                            (s.cpu, s.registers) = (stop.cpu, None);
                        }
                        format!("CPU {} stopped at {:#x}.", stop.cpu, stop.address)
                    }
                    None => format!("No processor came to {address:#x} within {} seconds.", PATIENCE.as_secs()),
                },
            ),
            Spot::Place(address) => self.show_memory(address, false),
            Spot::Physical | Spot::Virtual => self.change_space(spot == Spot::Virtual),
            Spot::GoTo => self.go_to(),
            Spot::Find => self.search(),
            Spot::FindNext => self.next_match(),
            Spot::ReadDevice => self.read_device(),
            Spot::Write => self.write(),
            Spot::Discard => {
                if let Some(hex) = self.state.borrow_mut().hex() {
                    hex.discard();
                }
            }
            Spot::Item(index) => self.pick(index),
            Spot::Interrupt => self.interrupt(),
            Spot::Nmi => self.act(
                "Sending the interrupt",
                |vm| vm.hardware()?.interrupt_everything(),
                |_, ()| "Sent a non-maskable interrupt.".into(),
            ),
            Spot::Hex => {}
        }
        self.repaint();
    }

    fn change_register(&self, name: &str) {
        let (cpu, value) = {
            let s = self.state.borrow();
            (s.cpu, s.registers.as_ref().and_then(|r| r.get(name)).unwrap_or(0))
        };
        let label = format!("New value of {name} on CPU {cpu}:");
        let check = |text: &str| parse_address(text).map(drop);
        let Some(text) = prompt(self.hwnd(), "Change Register", &label, &format!("{value:#x}"), check) else { return };
        let Ok(value) = parse_address(&text) else { return };
        self.set_register(cpu, name.to_owned(), value);
    }

    fn set_register(&self, cpu: u32, name: String, value: u64) {
        let said = format!("{name} on CPU {cpu} is now {value:#x}.");
        self.act("Changing the register", move |vm| vm.hardware()?.set_register(cpu, &name, value), move |_, ()| said);
    }

    /// Shows the same place through the eyes of a processor or of the machine, as far as it is known.
    fn change_space(&self, virtually: bool) {
        let (address, same) = {
            let s = self.state.borrow();
            let physical = s.about.as_ref().map(|a| a.physical);
            let position = s.registers.as_ref().map(Registers::position);
            (if virtually { position } else { physical }.unwrap_or(s.at), s.virtually == virtually)
        };
        if !same {
            self.show_memory(address, virtually);
        }
    }

    fn go_to(&self) {
        let (at, virtually, registers) = {
            let s = self.state.borrow();
            (s.memory.cursor, s.virtually, s.registers.clone())
        };
        // Registers hold virtual addresses.
        let find = |text: &str| {
            let named = registers.as_ref().and_then(|r| r.get(text));
            named.map_or_else(|| parse_address(text).map(|a| (a, virtually)), |value| Ok((value, true)))
        };
        let label = "Address, or the name of a register:";
        let check = |text: &str| find(text).map(drop);
        if let Some(text) = prompt(self.hwnd(), "Go to Address", label, &format!("{at:#x}"), check)
            && let Ok((address, virtually)) = find(&text)
        {
            self.show_memory(address, virtually);
        }
    }

    fn search(&self) {
        let check = |text: &str| pattern(text).map(drop);
        let label = "Text, or bytes such as 7F 45 4C 46:";
        let Some(text) = prompt(self.hwnd(), "Find in Memory", label, "", check) else { return };
        let Ok(bytes) = pattern(&text) else { return };
        self.search_for(bytes);
    }

    fn search_for(&self, bytes: Vec<u8>) {
        {
            let mut s = self.state.borrow_mut();
            if !s.is_ready() {
                return;
            }
            s.busy = Some("Searching".into());
            s.matches.clear();
        }
        self.repaint();
        self.ask(
            move |vm| vm.hardware()?.search(&bytes, 0..u64::MAX, MOST_MATCHES),
            |i, result| {
                {
                    let mut s = i.state.borrow_mut();
                    s.busy = None;
                    match result {
                        Ok(found) if found.is_empty() => return s.say("Not found in memory."),
                        Ok(found) => s.matches = found,
                        Err(e) => return s.complain(format!("{e:#}")),
                    }
                    s.matched = s.matches.len() - 1;
                }
                i.next_match();
            },
        );
    }

    fn next_match(&self) {
        let (address, text) = {
            let mut s = self.state.borrow_mut();
            if s.matches.is_empty() {
                return;
            }
            s.matched = (s.matched + 1) % s.matches.len();
            let more = if s.matches.len() == MOST_MATCHES { " or more" } else { "" };
            (s.matches[s.matched], format!("Match {} of {}{more}.", s.matched + 1, s.matches.len()))
        };
        self.show_memory(address, false);
        self.state.borrow_mut().say(text);
    }

    /// Reads the registers of the device on display, once.
    fn read_device(&self) {
        let (at, last, address) = {
            let s = self.state.borrow();
            let Some(about) = s.about.as_ref().filter(|a| a.kind == Kind::Device) else { return };
            let physical = about.physical;
            let Some(region) = s.map.iter().find(|r| r.start <= physical && physical <= r.last) else { return };
            (s.at, region.last, physical)
        };
        let room = (last - address).saturating_add(1).min((self.rows.get() * ROW) as u64) as usize;
        let length = if room < 4 { room } else { room & !3 };
        self.act(
            "Reading the device",
            move |vm| vm.hardware()?.read(Space::Physical, address, length, access_width(address, length)),
            move |s, bytes| {
                let count = bytes.len();
                s.memory.show(at, bytes, Instant::now());
                format!("Read {count} bytes of device registers once.")
            },
        );
    }

    fn write(&self) {
        let (in_memory, runs, count, on_device, slot, target) = {
            let s = self.state.borrow();
            let hex = match s.page {
                Page::Memory => &s.memory,
                Page::Devices => &s.config,
                _ => return,
            };
            let slot = s.devices.get(s.device).map(|d| d.slot);
            let in_memory = s.page == Page::Memory;
            (in_memory, hex.runs(), hex.staged.len(), in_memory && s.on_device(), slot, space(s.virtually, s.cpu))
        };
        if runs.is_empty() {
            return;
        }
        let plural = if count == 1 { "" } else { "s" };
        self.act(
            "Writing",
            move |vm| {
                let hardware = vm.hardware()?;
                let map = if in_memory { hardware.map(false)? } else { Vec::new() };
                for (address, bytes) in runs {
                    if in_memory {
                        // The edits need not be where the user is looking now.
                        let region = map.iter().find(|r| r.start <= address && address <= r.last);
                        let is_device = match target {
                            Space::Physical => region.is_some_and(|r| r.kind == Kind::Device),
                            Space::Virtual { .. } => on_device,
                        };
                        let width = if is_device { access_width(address, bytes.len()) } else { 1 };
                        hardware.write(target, address, &bytes, width)?;
                    } else {
                        write_config(&hardware, slot.context("The device is gone.")?, address, &bytes)?;
                    }
                }
                Ok(())
            },
            move |s, ()| {
                let hex = if in_memory { &mut s.memory } else { &mut s.config };
                hex.discard();
                if on_device {
                    // Only reading again would show what the device has made of it.
                    hex.clear();
                }
                format!("Wrote {count} byte{plural}.")
            },
        );
    }

    fn pick(&self, index: usize) {
        let mut s = self.state.borrow_mut();
        s.skipped = 0;
        match s.page {
            Page::Devices if index < s.devices.len() => {
                s.device = index;
                s.config.clear();
                s.config.select(0);
                drop(s);
                self.look(true);
            }
            Page::Firmware => s.show_piece(index),
            _ => {}
        }
    }

    fn interrupt(&self) {
        let label = match self.arch() {
            Arch::Aarch64 => "Shared peripheral interrupt (SPI) to raise:",
            Arch::X86_64 => "Line of the I/O APIC to raise, 0 to 23:",
        };
        let check = |text: &str| text.parse::<u32>().map(drop).context("Enter a number.");
        let Some(text) = prompt(self.hwnd(), "Raise Interrupt", label, "", check) else { return };
        let Ok(line) = text.parse::<u32>() else { return };
        self.act(
            "Raising the interrupt",
            move |vm| {
                let hardware = vm.hardware()?;
                hardware.set_interrupt(line, true)?;
                std::thread::sleep(Duration::from_millis(20));
                hardware.set_interrupt(line, false)
            },
            move |_, ()| format!("Raised and lowered interrupt line {line}."),
        );
    }

    // ---- Keyboard and mouse --------------------------------------------------------------------------

    /// Moves what is under the pointer, or the hex view without `over_list`, by rows.
    fn scroll(&self, rows: i64, over_list: bool) {
        let look = {
            let mut s = self.state.borrow_mut();
            let shifted = |v: usize, most: usize| (v as i64 + rows).clamp(0, most as i64) as usize;
            let visible = self.rows.get();
            match s.page {
                Page::Memory => {
                    let by = rows.unsigned_abs() * ROW as u64;
                    let to = if rows < 0 { s.at.saturating_sub(by) } else { s.at.saturating_add(by) };
                    s.at = to & !(ROW as u64 - 1);
                }
                Page::Processor => s.scroll = shifted(s.scroll, self.most.get()),
                Page::Devices | Page::Firmware if over_list => s.scroll = shifted(s.scroll, self.most.get()),
                Page::Devices | Page::Firmware => {
                    let count = s.hex().map_or(0, |h| h.bytes.len().div_ceil(ROW));
                    s.skipped = shifted(s.skipped, count.saturating_sub(visible));
                }
            }
            s.page == Page::Memory
        };
        if look {
            self.look(true);
        }
        self.repaint();
    }

    fn on_key(&self, key: VIRTUAL_KEY) -> bool {
        let control = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let in_memory = self.state.borrow().page == Page::Memory;
        let spot = match (control, key) {
            (true, VK_1) => Spot::Page(Page::Processor),
            (true, VK_2) => Spot::Page(Page::Memory),
            (true, VK_3) => Spot::Page(Page::Devices),
            (true, VK_4) => Spot::Page(Page::Firmware),
            (true, VK_L) => Spot::Lock,
            (true, VK_G) if in_memory => Spot::GoTo,
            (true, VK_F) if in_memory => Spot::Find,
            (false, VK_F3) if in_memory => Spot::FindNext,
            (false, VK_F5) => Spot::Refresh,
            (false, VK_F8) => Spot::Pause,
            (false, VK_F10) if self.can_step() => Spot::Step,
            (false, VK_RETURN) => Spot::Write,
            (false, VK_ESCAPE) => Spot::Discard,
            (true, _) => return false,
            _ => return self.move_cursor(key),
        };
        self.run(spot);
        true
    }

    fn move_cursor(&self, key: VIRTUAL_KEY) -> bool {
        let row = ROW as i64;
        let visible = self.rows.get().max(1) as i64;
        let by = match key {
            VK_LEFT => -1,
            VK_RIGHT => 1,
            VK_UP => -row,
            VK_DOWN => row,
            VK_PRIOR => -visible * row,
            VK_NEXT => visible * row,
            VK_BACK => {
                if let Some(hex) = self.state.borrow_mut().hex() {
                    hex.erase();
                }
                self.repaint();
                return true;
            }
            _ => return false,
        };
        let page = self.state.borrow().page;
        if page == Page::Processor {
            self.scroll(by.signum(), true);
            return true;
        }
        let rows = {
            let mut s = self.state.borrow_mut();
            let top = if page == Page::Memory { s.at / ROW as u64 } else { s.skipped as u64 };
            let Some(hex) = s.hex() else { return false };
            let Some(to) = hex.cursor.checked_add_signed(by) else { return true };
            if page != Page::Memory && hex.byte(to).is_none() {
                return true;
            }
            hex.select(to);
            let line = (to / ROW as u64) as i128 - top as i128;
            (if line < 0 { line } else { (line - visible as i128 + 1).max(0) }) as i64
        };
        if rows != 0 {
            self.scroll(rows, false);
        }
        self.repaint();
        true
    }

    fn on_character(&self, unit: usize) {
        let Some(digit) = char::from_u32(unit as u32).and_then(|c| c.to_digit(16)) else { return };
        {
            let mut s = self.state.borrow_mut();
            if !matches!(s.page, Page::Memory | Page::Devices) || !s.is_ready() {
                return;
            }
            if !s.unlocked {
                s.say("This window only looks. Choose Allow Changes first (Ctrl+L).");
            } else if let Some(hex) = s.hex() {
                hex.type_digit(digit as u8);
            }
        }
        self.repaint();
    }

    /// The address under the pointer.
    fn address_at(&self, p: POINT) -> Option<u64> {
        let g = self.grid.get();
        let (x, y) = (p.x as f32, p.y as f32 - g.area.y);
        if !g.area.contains(p) || g.cell <= 0.0 || x < g.bytes - g.cell {
            return None;
        }
        let column = if x >= g.text {
            ((x - g.text) / g.cell) as usize
        } else {
            let at = ((x - g.bytes) / g.cell + 0.5).max(0.0);
            // There is a gap in the middle.
            ((if at > 24.0 { at - 1.0 } else { at }) / 3.0) as usize
        };
        (column < ROW).then(|| g.base.saturating_add((y / g.row) as u64 * ROW as u64 + column as u64))
    }

    fn on_message(&self, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let hwnd = self.hwnd();
        match message {
            WM_PAINT => {
                self.paint();
                let _ = unsafe { ValidateRect(Some(hwnd), None) };
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => self.repaint(),
            WM_TIMER => self.on_timer(),
            WM_MOUSEMOVE => self.surface.mouse_move(point_of(l)),
            WM_MOUSELEAVE => self.surface.mouse_leave(),
            WM_LBUTTONDOWN => {
                let p = point_of(l);
                if let Some((Target::Inspect(Spot::Hex), _)) = self.surface.press(p)
                    && let Some(address) = self.address_at(p)
                    && let Some(hex) = self.state.borrow_mut().hex().filter(|h| h.byte(address).is_some())
                {
                    hex.select(address);
                }
                unsafe { SetCapture(hwnd) };
            }
            WM_LBUTTONUP => {
                let clicked = self.surface.release(point_of(l));
                let _ = unsafe { ReleaseCapture() };
                if let Some((Target::Inspect(spot), _)) = clicked {
                    self.run(spot);
                }
            }
            WM_MOUSEWHEEL => match notches(&self.wheel, high(w.0 as isize)) {
                0 => {}
                turns => {
                    let mut p = point_of(l);
                    let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p) };
                    self.scroll(-3 * turns as i64, (p.x as f32) < self.grid.get().area.x);
                }
            },
            WM_KEYDOWN if self.on_key(VIRTUAL_KEY(w.0 as u16)) => {}
            // F10 would open the menu of the window.
            WM_SYSKEYDOWN if w.0 == VK_F10.0 as usize => _ = self.on_key(VK_F10),
            WM_CHAR => self.on_character(w.0),
            WM_GETMINMAXINFO => {
                let info = unsafe { &mut *(l.0 as *mut MINMAXINFO) };
                let k = dpi_scale(hwnd);
                info.ptMinTrackSize = POINT { x: (930.0 * k) as i32, y: (600.0 * k) as i32 };
            }
            WM_DPICHANGED => place(hwnd, unsafe { *(l.0 as *const RECT) }),
            WM_DESTROY => app().inspectors.borrow_mut().retain(|i| i.serial != self.serial),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

fn space(virtually: bool, cpu: u32) -> Space {
    if virtually { Space::Virtual { cpu, table: None } } else { Space::Physical }
}

/// Splits what the disassembler says into addresses and instructions.
fn listed(text: &str) -> Vec<Line> {
    let line = |line: &str| {
        let (address, rest) = line.split_once(':')?;
        let address = u64::from_str_radix(address.trim().trim_start_matches("0x"), 16).ok()?;
        Some(Line { address, text: rest.trim().to_owned() })
    };
    text.lines().filter_map(line).collect()
}

/// What to look for: bytes when it is written as such, and text otherwise.
fn pattern(text: &str) -> Result<Vec<u8>> {
    ensure!(!text.is_empty(), "Enter what to look for.");
    let bytes = text.split_whitespace().map(|w| u8::from_str_radix(w, 16).ok().filter(|_| w.len() == 2));
    Ok(bytes.collect::<Option<Vec<u8>>>().unwrap_or_else(|| text.as_bytes().to_vec()))
}

fn read_config(hardware: &Hardware, slot: Slot, paused: bool) -> Result<Vec<u8>> {
    // Until the firmware has set up a window for it, a PC reaches this through two ports the guest uses as well.
    let has_window = || Ok::<_, anyhow::Error>(hardware.map(false)?.iter().any(|r| r.name.contains("mmcfg")));
    if hardware.arch() == Arch::X86_64 && !paused && !has_window()? {
        bail!("The guest has not set up its PCI bus yet. Pause the virtual machine to look at the device now.");
    }
    hardware.read_config(slot, 0, CONFIG)
}

fn write_config(hardware: &Hardware, slot: Slot, offset: u64, bytes: &[u8]) -> Result<()> {
    let (mut offset, mut rest) = (offset, bytes);
    while !rest.is_empty() {
        let width = first_access(offset, rest.len());
        let (now, later) = rest.split_at(width as usize);
        let value = now.iter().rev().fold(0u32, |sum, b| sum << 8 | *b as u32);
        hardware.write_config(slot, offset as u32, width, value)?;
        (offset, rest) = (offset + width as u64, later);
    }
    Ok(())
}

/// A device from QEMU's list.
fn described(device: &Value) -> Option<Device> {
    let part = |name: &str| device[name].as_u64().and_then(|n| u8::try_from(n).ok());
    let slot = Slot { bus: part("bus")?, device: part("slot")?, function: part("function")? };
    let class = device["class_info"]["class"].as_u64().unwrap_or(0);
    let name = device["class_info"]["desc"].as_str().map_or_else(|| class_name(class), str::to_owned);
    let id = |name: &str| device["id"][name].as_u64().unwrap_or(0);
    let given = device["qdev_id"].as_str().filter(|id| !id.is_empty()).map(|id| format!(", {id}")).unwrap_or_default();
    let bars = device["regions"].as_array().into_iter().flatten().filter_map(|r| {
        // One without an address is not in use.
        let address = r["address"].as_u64().filter(|a| r["type"] == "memory" && *a != 0 && *a != u64::MAX)?;
        Some(Bar { label: format!("BAR {}", r["bar"].as_u64()?), address, size: r["size"].as_u64()? })
    });
    Some(Device {
        slot,
        place: format!("{:02x}:{:02x}.{}", slot.bus, slot.device, slot.function),
        name,
        detail: format!("{:04x}:{:04x}{given}", id("vendor"), id("device")),
        bars: bars.collect(),
    })
}

fn class_name(class: u64) -> String {
    let name = match class >> 8 {
        0 => "Unclassified device",
        1 => "Storage controller",
        2 => "Network controller",
        3 => "Display controller",
        4 => "Multimedia device",
        6 => "Bridge",
        7 => "Communication controller",
        9 => "Input device",
        0xC => "Serial bus controller",
        _ => return format!("Device of class {class:04x}"),
    };
    name.into()
}

/// How much a processor may do right now: the exception level on ARM, the ring on a PC.
fn privilege(arch: Arch, registers: &Registers) -> Option<u8> {
    let after = |mark: &str| registers.text.split(mark).nth(1)?.bytes().next().filter(u8::is_ascii_digit);
    let digit = match arch {
        // `PSTATE=600003c5 -ZC- EL1h`
        Arch::Aarch64 => after(" EL"),
        Arch::X86_64 => after("CPL="),
    }?;
    Some(digit - b'0').filter(|level| *level < 4)
}

/// The flags of a processor that say most, what they mean, and whether they are set.
fn flags(arch: Arch, registers: &Registers) -> Vec<(&'static str, &'static str, bool)> {
    let (names, bits): (&[(&str, &str, u32)], _) = match arch {
        Arch::Aarch64 => (
            &[
                ("N", "Negative", 31),
                ("Z", "Zero", 30),
                ("C", "Carry", 29),
                ("V", "Overflow", 28),
                ("I", "Interrupts are masked", 7),
            ],
            registers.get("PSTATE"),
        ),
        Arch::X86_64 => (
            &[
                ("CF", "Carry", 0),
                ("ZF", "Zero", 6),
                ("SF", "Sign", 7),
                ("OF", "Overflow", 11),
                ("IF", "Interrupts are enabled", 9),
            ],
            registers.get("RFL").or_else(|| registers.get("EFL")),
        ),
    };
    let Some(bits) = bits else { return Vec::new() };
    names.iter().map(|(name, meaning, bit)| (*name, *meaning, bits >> bit & 1 == 1)).collect()
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let inspector = try_app().and_then(|a| a.inspectors.borrow().iter().find(|i| i.hwnd() == hwnd).cloned());
    let handled = inspector.and_then(|i| i.on_message(message, w, l));
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, w, l) })
}

#[cfg(test)]
impl Inspector {
    /// Presses the mouse button over something that has to be on the page.
    pub fn click(&self, spot: Spot) {
        let rect = self.surface.rect_of(&Target::Inspect(spot.clone()));
        let r = rect.unwrap_or_else(|| panic!("{spot:?} is not on the page"));
        let at = ((r.y + r.h / 2.0) as isize) << 16 | (r.x + r.w / 2.0) as isize;
        send(self.hwnd(), WM_LBUTTONDOWN, 0, at);
        send(self.hwnd(), WM_LBUTTONUP, 0, at);
    }

    pub fn offers(&self, wanted: impl Fn(&Spot) -> bool) -> usize {
        let regions = self.surface.regions.borrow();
        regions.iter().filter(|r| matches!(&r.target, Target::Inspect(spot) if wanted(spot))).count()
    }

    pub fn is_idle(&self) -> bool {
        let s = self.state.borrow();
        !s.looking && s.busy.is_none()
    }

    pub fn message(&self) -> String {
        self.state.borrow().message.clone()
    }

    pub fn register(&self, name: &str) -> Option<u64> {
        self.state.borrow().registers.as_ref()?.get(name)
    }

    pub fn listing(&self) -> Vec<u64> {
        self.state.borrow().code.iter().flatten().map(|l| l.address).collect()
    }

    pub fn show_at(&self, address: u64, virtually: bool) {
        self.show_memory(address, virtually);
    }

    /// The first address, the bytes on display, and how many are waiting to be written.
    pub fn memory(&self) -> (u64, Vec<u8>, usize) {
        let s = self.state.borrow();
        (s.memory.base, s.memory.bytes.clone(), s.memory.staged.len())
    }

    /// The kind of memory on display.
    pub fn kind(&self) -> Option<Kind> {
        self.state.borrow().about.as_ref().map(|a| a.kind)
    }

    /// A place in the registers of some device.
    pub fn some_device(&self) -> Option<u64> {
        self.state.borrow().map.iter().find(|r| r.kind == Kind::Device).map(|r| r.start)
    }

    /// The number of devices, bytes of configuration space on display, and pieces of firmware.
    pub fn counts(&self) -> (usize, usize, usize) {
        let s = self.state.borrow();
        (s.devices.len(), s.config.bytes.len(), s.firmware.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registers(text: &str, values: &[(&str, u64)]) -> Registers {
        Registers { text: text.into(), values: values.iter().map(|(n, v)| ((*n).to_owned(), *v)).collect() }
    }

    #[test]
    fn privilege_is_read_from_what_qemu_prints() {
        let arm = registers("SP=ffff800083a3bd80 PSTATE=600000c5 -ZC- EL1h  SVCR=0", &[("PSTATE", 0x6000_00C5)]);
        assert_eq!(privilege(Arch::Aarch64, &arm), Some(1));
        let set: Vec<_> = flags(Arch::Aarch64, &arm).into_iter().filter(|f| f.2).map(|f| f.0).collect();
        assert_eq!(set, ["Z", "C", "I"]);
        let pc = registers("RIP=000000007ef66af1 RFL=00000246 [---Z-P-] CPL=3 II=0", &[("RFL", 0x246)]);
        assert_eq!(privilege(Arch::X86_64, &pc), Some(3));
        let set: Vec<_> = flags(Arch::X86_64, &pc).into_iter().filter(|f| f.2).map(|f| f.0).collect();
        assert_eq!(set, ["ZF", "IF"]);
        assert_eq!(privilege(Arch::X86_64, &registers("nothing", &[])), None);
    }

    #[test]
    fn listings_become_lines() {
        let text = "0x40000000:  f9400a62  ldr x2, [x19, #0x10]\r\nCannot access memory\n0x40000004:  d503201f  nop";
        let lines = listed(text);
        assert_eq!(lines.iter().map(|l| l.address).collect::<Vec<_>>(), [0x4000_0000, 0x4000_0004]);
        assert_eq!(lines[1].text, "d503201f  nop");
    }

    #[test]
    fn patterns_are_bytes_or_text() {
        assert_eq!(pattern("7F 45 4c 46").unwrap(), b"\x7FELF");
        assert_eq!(pattern("Linux version").unwrap(), b"Linux version");
        assert_eq!(pattern("7F 454C").unwrap(), b"7F 454C");
        assert!(pattern("").is_err());
    }

    #[test]
    fn devices_come_from_the_list_of_qemu() {
        let device = described(&serde_json::json!({
            "bus": 1, "slot": 2, "function": 0, "qdev_id": "net0-dev",
            "class_info": { "class": 512, "desc": "Ethernet controller" }, "id": { "vendor": 6900, "device": 4161 },
            "regions": [
                { "bar": 0, "type": "io", "address": 49152, "size": 64 },
                { "bar": 1, "type": "memory", "address": -1, "size": 4096 },
                { "bar": 4, "type": "memory", "address": 0x80_0000_0000u64, "size": 16384 }
            ]
        }))
        .unwrap();
        assert_eq!((device.place.as_str(), device.name.as_str()), ("01:02.0", "Ethernet controller"));
        assert_eq!(device.detail, "1af4:1041, net0-dev");
        assert_eq!(device.bars.len(), 1);
        assert_eq!((device.bars[0].label.as_str(), device.bars[0].address), ("BAR 4", 0x80_0000_0000));
        assert!(described(&serde_json::json!({ "bus": 0 })).is_none());
    }
}
