//! Machine configuration: the Hardware tab has a page per device, the Options tab one per subject.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use emupilot_core::agents::{Grant, Permission};
use emupilot_core::catalog::{self, Guest, Usb};
use emupilot_core::host::{Accel, tap_adapters};
use emupilot_core::image::delete_file;
use emupilot_core::library::{inspect_disk, relative_to, same_path};
use emupilot_core::model::*;
use emupilot_core::shares::is_plain_name;
use emupilot_core::vm::Vm;

use super::networks::check_segment;
use super::{firmware_choices, path_from, prompt, with_vm};
use crate::app::{App, image_files};
use crate::form::{Dlg, Event, Form, Id, OK, run};
use crate::icons::Icon;
use crate::menus::{self, file_name, host_disc_drives, network_summary, numbered};
use crate::shell::{media_text, memory_text, size_text};
use crate::win::*;

const TABS: Id = 10;
const HARDWARE: Id = 11;
const OPTIONS: Id = 12;
const ADD: Id = 13;
const REMOVE: Id = 14;
const LOCKED: Id = 15;

const M_SIZE: Id = 20;
const M_SLIDER: Id = 21;
const M_HINT: Id = 22;

const C_SOCKETS: Id = 30;
const C_CORES: Id = 31;
const C_TOTAL: Id = 32;
const C_ENGINE: Id = 33;
const C_HINT: Id = 34;

const D_FILE: Id = 40;
const D_SIZE: Id = 41;
const D_BUS: Id = 42;
const D_INDEPENDENT: Id = 43;
const D_EXPAND: Id = 44;
const D_COMPACT: Id = 45;
const D_HINT: Id = 46;
const D_COMPRESS: Id = 47;

const O_CONNECT: Id = 50;
const O_EMPTY: Id = 51;
const O_DRIVE: Id = 52;
const O_LETTER: Id = 53;
const O_ISO: Id = 54;
const O_PATH: Id = 55;
const O_BROWSE: Id = 56;

const N_CONNECT: Id = 60;
const N_NAT: Id = 61;
const N_BRIDGED: Id = 62;
const N_TAP: Id = 63;
const N_HOST: Id = 64;
const N_LAN: Id = 65;
const N_SEGMENT: Id = 66;
const N_MODEL: Id = 67;
const N_MAC: Id = 68;
const N_GENERATE: Id = 69;
const N_FORWARD: Id = 70;
const N_HINT: Id = 71;
const N_KINDS: [Id; 4] = [N_NAT, N_BRIDGED, N_HOST, N_LAN];

const V_ADAPTER: Id = 80;
const V_WIDTH: Id = 81;
const V_HEIGHT: Id = 82;

const S_FILE: Id = 90;
const S_PATH: Id = 91;
const S_BROWSE: Id = 92;
const S_TCP: Id = 93;
const S_PORT: Id = 94;

const G_NAME: Id = 100;
const G_GUEST: Id = 101;
const G_FOLDER: Id = 102;
const G_ARCH: Id = 103;

const P_FULL: Id = 110;
const P_CLOSE: Id = 111;
const P_AFTER: Id = 112;

const A_ENABLED: Id = 120;
const A_INTERVAL: Id = 121;
const A_KEEP: Id = 122;

const I_COPY: Id = 130;
const I_FIT: Id = 131;
const I_TOOLS: Id = 132;
const I_SCALE: Id = 133;

const F_OFF: Id = 150;
const F_ON: Id = 151;
const F_DRIVE: Id = 152;
const F_LIST: Id = 153;
const F_ADD: Id = 154;
const F_REMOVE: Id = 155;
const F_EDIT: Id = 156;

const X_FIRMWARE: Id = 140;
const X_ARGUMENTS: Id = 141;
const X_OLD_PC: Id = 142;

const R_OPERATE: Id = 160;
const R_HARDWARE: Id = 161;
const R_DELETE: Id = 162;
const R_HINT: Id = 163;

const T_USB: Id = 170;
const T_SOUND: Id = 171;

const ENGINES: [(AccelChoice, &str); 3] = [
    (AccelChoice::Auto, "Automatic"),
    (AccelChoice::Hardware, "Hardware acceleration only"),
    (AccelChoice::Emulated, "Software emulation"),
];
const AFTER: [(OnPowerOff, &str); 3] = [
    (OnPowerOff::Nothing, "Just power off"),
    (OnPowerOff::RevertToSnapshot, "Revert to the current snapshot"),
    (OnPowerOff::TakeSnapshot, "Take a new snapshot"),
];
const INTERVALS: [(u32, &str); 5] =
    [(30, "Half-hourly"), (60, "Hourly"), (24 * 60, "Daily"), (7 * 24 * 60, "Weekly"), (30 * 24 * 60, "Monthly")];

#[derive(Debug, Clone, PartialEq)]
enum Page {
    Memory,
    Cpu,
    Disk(String),
    Optical(String),
    Nic(String),
    Usb,
    Sound,
    Display,
    Serial(String),
    General,
    Power,
    Shares,
    AutoProtect,
    Integration,
    Agents,
    Advanced,
}

impl Page {
    fn number(&self) -> u16 {
        match self {
            Page::Memory => 1,
            Page::Cpu => 2,
            Page::Disk(_) => 3,
            Page::Optical(_) => 4,
            Page::Nic(_) => 5,
            Page::Usb => 6,
            Page::Sound => 7,
            Page::Display => 8,
            Page::Serial(_) => 9,
            Page::General => 11,
            Page::Power => 12,
            Page::AutoProtect => 13,
            Page::Integration => 14,
            Page::Advanced => 15,
            Page::Shares => 16,
            Page::Agents => 17,
        }
    }
}

const OPTION_PAGES: [Page; 7] =
    [Page::General, Page::Power, Page::Shares, Page::AutoProtect, Page::Integration, Page::Agents, Page::Advanced];

/// What stops the page from being left, and the control that is wrong.
type Refusal = (Id, String);

struct Editor<'a> {
    app: &'a App,
    vm: &'a Arc<Vm>,
    /// Changed freely and only applied on OK.
    config: VmConfig,
    editable: bool,
    hardware: Vec<Page>,
    current: Page,
    /// Virtual and actual size of each disk file.
    sizes: HashMap<String, Option<(u64, u64)>>,
    segments: Vec<String>,
    taps: Vec<String>,
    drives: Vec<String>,
    /// Disks made while the dialog was open, deleted again on Cancel.
    created: Vec<String>,
    /// Disks to delete after OK.
    doomed: Vec<String>,
    /// What agents may do with this machine, kept with the preferences.
    grant: Grant,
}

/// `device` names the page to start with, as the summary page does.
pub fn show(app: &App, vm: &Arc<Vm>, device: Option<String>) {
    let status = vm.status();
    let mut editor = Editor {
        app,
        vm,
        editable: status.power.is_editable() && !status.is_busy(),
        config: status.config,
        hardware: Vec::new(),
        current: Page::Memory,
        sizes: HashMap::new(),
        segments: app.prefs(|p| p.networks.segments.clone()),
        taps: tap_adapters(),
        drives: host_disc_drives(),
        created: Vec::new(),
        doomed: Vec::new(),
        grant: app.prefs(|p| p.agents.machines.get(&vm.id).cloned()).unwrap_or_default(),
    };
    editor.list_hardware();
    if let Some(device) = device {
        let named = |p: &Page| match p {
            Page::Memory => device == "memory",
            Page::Cpu => device == "cpu",
            Page::Usb => device == "usb",
            Page::Sound => device == "sound",
            Page::Display => device == "display",
            Page::Disk(id) | Page::Optical(id) | Page::Nic(id) | Page::Serial(id) => *id == device,
            _ => false,
        };
        if let Some(page) = editor.hardware.iter().find(|p| named(p)) {
            editor.current = page.clone();
        }
    }
    let code = run(app.hwnd.get(), &form(editor.editable), &mut |d, e| editor.handle(d, e));
    editor.finish(code == 1);
}

fn form(editable: bool) -> Form {
    const X: i16 = 192;
    const W: i16 = 200;
    let mut f = Form::new("Machine configuration", 400, 276);
    f.tabs(TABS, 6, 6, 178, 15)
        .list(HARDWARE, 6, 26, 178, 192)
        .list(OPTIONS, 6, 26, 178, 192)
        .button(ADD, "&Add...", 6, 224, 56)
        .button(REMOVE, "&Remove", 66, 224, 56);
    if !editable {
        let text = "Power off the virtual machine to change its hardware. Discs, network connections and options can be \
                    changed at any time.";
        f.text(LOCKED, text, X, 224, W, 20);
    }

    f.page(1)
        .label("Specify the amount of memory for this virtual machine. It must be a multiple of 4 MB.", X, 26, W, 20)
        .label("&Memory for this virtual machine:", X, 54, 112, 9)
        .number(M_SIZE, X + 116, 52, 46)
        .label("MB", X + 166, 54, 20, 9)
        .slider(M_SLIDER, X - 4, 72, W + 4)
        .text(M_HINT, "", X, 96, W, 60);

    f.page(2)
        .group("Processors", X, 24, W, 66)
        .label("Number of &processors:", X + 8, 38, 110, 9)
        .combo(C_SOCKETS, X + 124, 36, 68)
        .label("Number of &cores per processor:", X + 8, 56, 114, 9)
        .combo(C_CORES, X + 124, 54, 68)
        .label("Total processor cores:", X + 8, 74, 110, 9)
        .text(C_TOTAL, "", X + 124, 74, 70, 9)
        .group("Virtualization engine", X, 96, W, 76)
        .label("Pre&ferred mode:", X + 8, 110, 60, 9)
        .combo(C_ENGINE, X + 72, 108, 120)
        .text(C_HINT, "", X + 8, 128, W - 16, 40);

    f.page(3)
        .group("Disk file", X, 24, W, 30)
        .read_only(D_FILE, X + 8, 36, W - 16)
        .group("Capacity", X, 60, W, 58)
        .text(D_SIZE, "", X + 8, 72, W - 16, 20)
        .button(D_EXPAND, "&Expand...", X + 8, 98, 60)
        .button(D_COMPACT, "&Compact", X + 72, 98, 60)
        .button(D_COMPRESS, "C&ompress", X + 136, 98, 56)
        .group("Advanced", X, 124, W, 92)
        .label("Virtual device &type:", X + 8, 137, 76, 9)
        .combo(D_BUS, X + 88, 135, 104)
        .check(D_INDEPENDENT, "&Independent (left out of snapshots)", X + 8, 154, W - 16)
        .text(D_HINT, "", X + 8, 170, W - 16, 42);

    f.page(4)
        .group("Device status", X, 24, W, 30)
        .check(O_CONNECT, if editable { "Connect at &power on" } else { "&Connected" }, X + 8, 37, W - 16)
        .group("Connection", X, 60, W, 92)
        .radio(O_EMPTY, "&Empty drive", true, X + 8, 73, W - 16)
        .radio(O_DRIVE, "Use p&hysical drive:", false, X + 8, 89, 80)
        .combo(O_LETTER, X + 92, 87, 60)
        .radio(O_ISO, "Use &ISO image file:", false, X + 8, 107, W - 16)
        .edit(O_PATH, X + 18, 119, 116)
        .button(O_BROWSE, "&Browse...", X + 140, 118, 52);

    f.page(5)
        .group("Device status", X, 24, W, 28)
        .check(N_CONNECT, if editable { "Connect at &power on" } else { "&Connected" }, X + 8, 36, W - 16)
        .group("Network connection", X, 56, W, 84)
        .radio(N_NAT, "&NAT (shared connection)", true, X + 8, 68, 130)
        .button(N_FORWARD, "Port &Forwarding...", X + 124, 66, 70)
        .radio(N_HOST, "&Host-only (private network with this computer)", false, X + 8, 84, W - 16)
        .radio(N_BRIDGED, "&Bridged through:", false, X + 8, 101, 70)
        .combo(N_TAP, X + 84, 99, 108)
        .radio(N_LAN, "&LAN segment:", false, X + 8, 119, 70)
        .combo_edit(N_SEGMENT, X + 84, 117, 108)
        .group("Adapter", X, 144, W, 46)
        .label("&Type:", X + 8, 157, 40, 9)
        .combo(N_MODEL, X + 52, 155, 140)
        .label("&MAC address:", X + 8, 174, 44, 9)
        .edit(N_MAC, X + 52, 172, 84)
        .button(N_GENERATE, "&Generate", X + 140, 171, 52)
        .text(N_HINT, "", X, 194, W, 26);

    f.page(6).text(T_USB, "", X, 28, W, 90).page(7).text(T_SOUND, "", X, 28, W, 90);

    f.page(8)
        .label("&Graphics adapter:", X, 28, 64, 9)
        .combo(V_ADAPTER, X + 66, 26, 134)
        .label("&Resolution:", X, 48, 64, 9)
        .number(V_WIDTH, X + 66, 46, 34)
        .label("x", X + 104, 48, 6, 9)
        .number(V_HEIGHT, X + 112, 46, 34)
        .label(
            "This is the resolution at power on. The guest follows the size of the window once it has a driver for the \
             VirtIO GPU, which Automated setup and EmuPilot Tools add to Windows. Linux has it built in.",
            X,
            68,
            W,
            60,
        );

    f.page(9)
        .group("Connection", X, 24, W, 82)
        .radio(S_TCP, "Accept a &terminal on TCP port:", true, X + 8, 38, 120)
        .number(S_PORT, X + 132, 36, 40)
        .radio(S_FILE, "Write &output to file:", false, X + 8, 58, 120)
        .edit(S_PATH, X + 18, 70, 116)
        .button(S_BROWSE, "&Browse...", X + 140, 69, 52)
        .label(
            "Connect a terminal such as PuTTY to 127.0.0.1 with the connection type Raw or Telnet. Other computers cannot \
             reach the port.",
            X,
            114,
            W,
            40,
        );

    f.page(11)
        .label("Virtual machine &name:", X, 28, W, 9)
        .edit(G_NAME, X, 38, W)
        .label("&Guest operating system:", X, 60, W, 9)
        .combo(G_GUEST, X, 70, W)
        .text(G_ARCH, "", X, 88, W, 20)
        .label("Working folder:", X, 114, W, 9)
        .read_only(G_FOLDER, X, 124, W);

    f.page(12)
        .check(P_FULL, "Enter &full screen after powering on", X, 28, W)
        .check(P_CLOSE, "Close the &tab after powering off", X, 44, W)
        .label("When powering &off:", X, 64, 70, 9)
        .combo(P_AFTER, X + 74, 62, 126);

    f.page(13)
        .label("The scheduler takes snapshots at a regular interval while the virtual machine is on.", X, 28, W, 20)
        .check(A_ENABLED, "&Enable scheduled snapshots", X, 54, W)
        .label("&Interval:", X, 74, 60, 9)
        .combo(A_INTERVAL, X + 100, 72, 100)
        .label("Maximum number to &keep:", X, 92, 96, 9)
        .number(A_KEEP, X + 100, 90, 30)
        .label(
            "The oldest scheduled snapshot is deleted when there are more. Your own snapshots are never touched.",
            X,
            112,
            W,
            30,
        );

    f.page(14)
        .check(I_COPY, "Share the &clipboard with the guest", X, 28, W)
        .check(I_FIT, "&Fit the guest's desktop to the window", X, 44, W)
        .check(I_SCALE, "Give the guest the same display s&caling as this computer", X, 60, W)
        .text(I_TOOLS, "", X, 82, W, 60);

    f.page(15)
        .label("&Firmware:", X, 28, 60, 9)
        .combo(X_FIRMWARE, X + 66, 26, 134)
        .label("Most guests do not start any more after a change of firmware.", X, 44, W, 9)
        .check(X_OLD_PC, "&Older PC (Intel 440FX with IDE, for old and hobby systems)", X, 58, W)
        .label("&Additional QEMU arguments, one per line:", X, 76, W, 9)
        .memo(X_ARGUMENTS, X, 86, W, 86)
        .label("Wrong arguments keep the virtual machine from starting.", X, 176, W, 9);

    f.page(16)
        .group("Folder sharing", X, 24, W, 82)
        .label(
            "Shared folders open your files to every program in the guest. Only enable them for a guest that you trust with \
             them.",
            X + 8,
            36,
            W - 16,
            26,
        )
        .radio(F_OFF, "&Disabled", true, X + 8, 64, 60)
        .radio(F_ON, "&Enabled", false, X + 8, 77, 60)
        .check(F_DRIVE, "&Map as a network drive in the guest", X + 18, 90, W - 26)
        .label("&Folders:", X, 112, W, 9)
        .list(F_LIST, X, 122, W, 60)
        .button(F_ADD, "&Add...", X, 186, 62)
        .button(F_REMOVE, "Remo&ve", X + 69, 186, 62)
        .button(F_EDIT, "&Properties", X + 138, 186, 62)
        .label("Needs a Windows guest with EmuPilot Tools.", X, 206, W, 9);

    f.page(17)
        .label("What AI agents may do with this virtual machine:", X, 28, W, 9)
        .label("&Use and change it:", X, 46, 90, 9)
        .combo(R_OPERATE, X + 92, 44, 108)
        .label("Reach its &hardware:", X, 64, 90, 9)
        .combo(R_HARDWARE, X + 92, 62, 108)
        .label("&Delete it:", X, 82, 90, 9)
        .combo(R_DELETE, X + 92, 80, 108)
        .text(R_HINT, "", X, 102, W, 100);

    f.page(None).ok_cancel("OK");
    f
}

/// The least memory a machine can have.
fn least_memory(arch: Arch) -> u64 {
    if arch == Arch::Aarch64 { 64 } else { 4 }
}

/// Sizes the memory slider steps through.
fn memory_steps(arch: Arch, max: u64) -> Vec<u64> {
    let least = least_memory(arch).max(16);
    let steps = (4..).flat_map(|n| [1u64 << n, 3 << (n - 1)]).skip_while(|s| *s < least);
    steps.take_while(|s| *s <= max.max(128)).collect()
}

const PERMISSIONS: [Option<Permission>; 4] =
    [None, Some(Permission::Allow), Some(Permission::Ask), Some(Permission::Deny)];

/// Numbers to offer, always including the current one.
fn counts(offered: impl Iterator<Item = u32>, current: u32) -> Vec<u32> {
    let mut list: Vec<u32> = offered.chain([current]).collect();
    list.sort_unstable();
    list.dedup();
    list
}

impl Editor<'_> {
    fn guest(&self) -> &'static Guest {
        catalog::guest(&self.config.guest, self.config.arch)
    }

    fn list_hardware(&mut self) {
        let c = &self.config;
        let mut pages = vec![Page::Memory, Page::Cpu];
        pages.extend(c.disks.iter().map(|d| Page::Disk(d.id.clone())));
        pages.extend(c.drives.iter().map(|d| Page::Optical(d.id.clone())));
        pages.extend(c.nics.iter().map(|d| Page::Nic(d.id.clone())));
        pages.extend(c.usb.then_some(Page::Usb));
        pages.extend(c.sound.then_some(Page::Sound));
        pages.extend(c.serial_ports.iter().map(|d| Page::Serial(d.id.clone())));
        pages.push(Page::Display);
        self.hardware = pages;
    }

    fn size_of(&mut self, file: &str) -> Option<(u64, u64)> {
        let vm = self.vm;
        let read = || vm.disk_info(file).ok().map(|i| (i.virtual_size, i.actual_size));
        *self.sizes.entry(file.to_owned()).or_insert_with(read)
    }

    /// Icon, name and summary for the list.
    fn row(&mut self, page: &Page) -> (Icon, String, String) {
        let c = self.config.clone();
        let c = &c;
        match page {
            Page::Memory => (Icon::Memory, "Memory".into(), memory_text(c.memory_mib)),
            Page::Cpu => (Icon::Cpu, "Processors".into(), c.cpu.total().to_string()),
            Page::Disk(id) => {
                let index = c.disks.iter().position(|d| d.id == *id).unwrap_or(0);
                let size = c.disks.get(index).and_then(|d| self.size_of(&d.file));
                let name = c.disks.get(index).map_or("", |d| d.bus.label());
                (
                    Icon::Disk,
                    format!("{} ({name})", numbered("Hard Disk", index)),
                    size.map_or("Missing".into(), |s| size_text(s.0)),
                )
            }
            Page::Optical(id) => menus::drives(c)
                .find(|(.., drive)| drive.id == *id)
                .map(|(icon, name, drive)| (icon, name, media_text(&drive.media)))
                .unwrap_or((Icon::Cd, String::new(), String::new())),
            Page::Nic(id) => {
                let index = c.nics.iter().position(|d| d.id == *id).unwrap_or(0);
                let text = c.nics.get(index).map_or(String::new(), |n| network_summary(&n.network));
                (Icon::Network, numbered("Network Adapter", index), text)
            }
            Page::Usb => (Icon::Usb, "USB Controller".into(), "Present".into()),
            Page::Sound => {
                let card = if c.is_old_pc() { "Sound Blaster 16, AC'97" } else { "Intel HD Audio" };
                (Icon::Sound, "Sound Card".into(), card.into())
            }
            Page::Display => (Icon::Display, "Display".into(), format!("{} x {}", c.display.width, c.display.height)),
            Page::Serial(id) => {
                let index = c.serial_ports.iter().position(|d| d.id == *id).unwrap_or(0);
                let text = match c.serial_ports.get(index).map(|p| &p.target) {
                    Some(SerialTarget::File(path)) => file_name(path),
                    Some(SerialTarget::Tcp(port)) => format!("TCP port {port}"),
                    None => String::new(),
                };
                (Icon::Serial, numbered("Serial Port", index), text)
            }
            Page::General => (Icon::Computer, "General".into(), c.name.clone()),
            Page::Power => (Icon::Play, "Power".into(), String::new()),
            Page::AutoProtect => {
                let protect = &c.options.auto_protect;
                let every = INTERVALS.iter().find(|i| i.0 == protect.interval_minutes).map_or("Enabled", |i| i.1);
                (Icon::Snapshot, "Schedule".into(), if protect.enabled { every.into() } else { "Disabled".into() })
            }
            Page::Shares => {
                let text = match c.options.shared_folders.active().count() {
                    0 => "Disabled".into(),
                    1 => "1 folder".into(),
                    n => format!("{n} folders"),
                };
                (Icon::SharedFolder, "Shared Folders".into(), text)
            }
            Page::Integration => (Icon::Tools, "Guest Integration".into(), String::new()),
            Page::Agents => {
                let agents = self.app.prefs(|p| p.agents.clone());
                let permission =
                    if agents.enabled { self.grant.operate.unwrap_or(agents.operate) } else { Permission::Deny };
                (Icon::Agent, "AI Agents".into(), permission.label().into())
            }
            Page::Advanced => {
                let firmware = firmware_choices(c.arch).iter().find(|f| f.0 == c.firmware).map_or("", |f| f.1);
                (Icon::Settings, "Advanced".into(), firmware.into())
            }
        }
    }

    fn on_options(&self) -> bool {
        self.current.number() > 10
    }

    fn list(&self) -> (Id, Vec<Page>) {
        if self.on_options() { (OPTIONS, OPTION_PAGES.to_vec()) } else { (HARDWARE, self.hardware.clone()) }
    }

    fn fill(&mut self, d: &Dlg, id: Id, pages: &[Page]) {
        let rows: Vec<_> = pages.iter().map(|p| self.row(p)).map(|(i, n, s)| (Some(i), vec![n, s])).collect();
        d.fill_list(id, &rows);
    }

    /// Shows the current page and selects its line.
    fn enter(&mut self, d: &Dlg) {
        let options = self.on_options();
        d.select(TABS, options as usize);
        d.show(HARDWARE, !options);
        d.show(OPTIONS, options);
        d.show(ADD, !options);
        d.show(REMOVE, !options);
        let (list, pages) = self.list();
        if let Some(index) = pages.iter().position(|p| *p == self.current)
            && d.selected(list) != Some(index)
        {
            d.select(list, index);
        }
        let removable = matches!(
            self.current,
            Page::Disk(_) | Page::Optical(_) | Page::Nic(_) | Page::Serial(_) | Page::Usb | Page::Sound
        );
        d.enable(ADD, self.editable);
        d.enable(REMOVE, self.editable && removable);
        self.load(d);
        d.show_page(self.current.number());
        // A page shows all of its controls, but floppy drives of this computer cannot be used.
        let floppy = matches!(&self.current, Page::Optical(id) if self.is_floppy(id));
        if floppy {
            d.show(O_DRIVE, false);
            d.show(O_LETTER, false);
        }
    }

    /// Goes to another page unless the current one has a problem.
    fn go_to(&mut self, d: &Dlg, page: Page) {
        if let Err((id, problem)) = self.store(d) {
            let (list, pages) = self.list();
            d.select(TABS, self.on_options() as usize);
            if let Some(index) = pages.iter().position(|p| *p == self.current) {
                d.select(list, index);
            }
            d.complain(id, &problem);
            return;
        }
        self.current = page;
        self.enter(d);
    }

    fn update_row(&mut self, d: &Dlg) {
        let (list, pages) = self.list();
        let current = self.current.clone();
        if let Some(index) = pages.iter().position(|p| *p == current) {
            let (_, name, summary) = self.row(&current);
            d.set_cell(list, index, 0, &name);
            d.set_cell(list, index, 1, &summary);
        }
    }

    /// Copies the configuration to the controls of the current page.
    fn load(&mut self, d: &Dlg) {
        let c = self.config.clone();
        let guest = self.guest();
        let host = &self.app.env.host;
        let lock = |ids: &[Id]| ids.iter().for_each(|id| d.enable(*id, self.editable));
        match &self.current.clone() {
            Page::Memory => {
                lock(&[M_SIZE, M_SLIDER]);
                d.set_text(M_SIZE, &c.memory_mib.to_string());
                self.sync_memory(d);
                let hint = format!(
                    "Recommended for {}: {}\nSmallest that works: {}\nLargest that leaves this computer room to work: {}",
                    guest.name,
                    memory_text(guest.memory_mib),
                    memory_text(guest.min_memory_mib),
                    memory_text(host.max_guest_memory_mib() / 1024 * 1024)
                );
                d.set_text(M_HINT, &hint);
            }
            Page::Cpu => {
                lock(&[C_SOCKETS, C_CORES, C_ENGINE]);
                let sockets = counts([1, 2, 4, 8].into_iter(), c.cpu.sockets);
                let cores = counts(1..=host.cpus, c.cpu.cores);
                let index = |list: &[u32], value| list.iter().position(|n| *n == value);
                d.fill_combo(C_SOCKETS, sockets.iter().map(u32::to_string), index(&sockets, c.cpu.sockets));
                d.fill_combo(C_CORES, cores.iter().map(u32::to_string), index(&cores, c.cpu.cores));
                d.fill_combo(C_ENGINE, ENGINES.iter().map(|e| e.1), ENGINES.iter().position(|e| e.0 == c.accel));
                self.sync_cpu(d);
            }
            Page::Disk(id) => {
                let Some(disk) = c.disks.iter().find(|x| x.id == *id) else { return };
                let snapshots = !c.snapshots.is_empty();
                let saved = self.vm.status().config.disks.iter().any(|x| x.id == *id && x.file == disk.file);
                lock(&[D_BUS]);
                d.enable(D_INDEPENDENT, self.editable && !snapshots);
                d.enable(D_EXPAND, self.editable && saved && !snapshots);
                d.enable(D_COMPACT, self.editable && saved && !snapshots);
                let shared = disk.compressed.is_some() && disk.own_compressed().is_none();
                d.enable(D_COMPRESS, self.editable && saved && !snapshots && !shared);
                d.set_text(D_COMPRESS, if disk.compressed.is_some() { "Dec&ompress" } else { "C&ompress" });
                d.set_text(D_FILE, disk.compressed.as_deref().unwrap_or(&disk.file));
                let size = self.size_of(&disk.file);
                let size = size.map_or("The disk file could not be read.".into(), |(maximum, current)| {
                    format!("Maximum size: {}\nCurrent size: {}", size_text(maximum), size_text(current))
                });
                d.set_text(D_SIZE, &size);
                let buses = DiskBus::choices(c.arch);
                d.fill_combo(D_BUS, buses.iter().map(|b| b.label()), buses.iter().position(|b| *b == disk.bus));
                d.set_checked(D_INDEPENDENT, disk.independent);
                let hint = if snapshots {
                    "The disk is part of a snapshot. Delete the snapshots to expand, compact or compress it."
                } else if disk.compressed.is_some() {
                    "The disk stays compressed while the virtual machine runs. Changes are compressed when it is \
                     powered off."
                } else {
                    "Guests can only start from a device type they have a driver for. Windows has none for VirtIO and SCSI \
                     until EmuPilot Tools is installed."
                };
                d.set_text(D_HINT, hint);
            }
            Page::Optical(id) => {
                let Some(cd) = c.drives.iter().find(|x| x.id == *id) else { return };
                d.set_checked(O_CONNECT, cd.connect_at_power_on);
                let letter = match &cd.media {
                    Media::HostDrive(letter) => Some(letter.clone()),
                    _ => None,
                };
                if let Some(letter) = letter.as_ref().filter(|l| !self.drives.contains(l)) {
                    self.drives.push(letter.clone());
                }
                let index = letter.and_then(|l| self.drives.iter().position(|x| *x == l));
                d.fill_combo(O_LETTER, &self.drives, index.or((!self.drives.is_empty()).then_some(0)));
                d.set_text(O_PATH, if let Media::Image(path) = &cd.media { path } else { "" });
                let kind = match &cd.media {
                    Media::None => 0,
                    Media::HostDrive(_) => 1,
                    Media::Image(_) => 2,
                };
                d.set_radio(&[O_EMPTY, O_DRIVE, O_ISO], kind);
                let floppy = cd.kind == DriveKind::Floppy;
                d.set_text(O_ISO, if floppy { "Use &floppy image file:" } else { "Use &ISO image file:" });
                self.sync_optical(d);
            }
            Page::Nic(id) => {
                let Some(nic) = c.nics.iter().find(|x| x.id == *id) else { return };
                lock(&N_KINDS);
                lock(&[N_MODEL, N_MAC, N_GENERATE]);
                d.set_checked(N_CONNECT, nic.connect_at_power_on);
                let kind = match &nic.network {
                    Network::Nat => 0,
                    Network::Bridged(_) => 1,
                    Network::HostOnly => 2,
                    Network::LanSegment(_) => 3,
                };
                d.set_radio(&N_KINDS, kind);
                let tap = if let Network::Bridged(name) = &nic.network { Some(name.clone()) } else { None };
                if let Some(tap) = tap.as_ref().filter(|t| !t.is_empty() && !self.taps.contains(t)) {
                    self.taps.push(tap.clone());
                }
                let index = tap.and_then(|t| self.taps.iter().position(|x| *x == t));
                d.fill_combo(N_TAP, &self.taps, index.or((!self.taps.is_empty()).then_some(0)));
                d.fill_combo(N_SEGMENT, &self.segments, None);
                if let Network::LanSegment(name) = &nic.network {
                    d.set_text(N_SEGMENT, name);
                }
                let models = NicModel::choices(c.arch);
                d.fill_combo(N_MODEL, models.iter().map(|m| m.label()), models.iter().position(|m| *m == nic.model));
                d.set_text(N_MAC, &nic.mac);
                self.sync_nic(d);
            }
            Page::Usb => {
                let kind = if guest.usb == Usb::Three { "A USB 3 controller" } else { "USB 1.1 and 2 controllers" };
                let text = format!(
                    "{kind} with a tablet, which lets the pointer move between this computer and the guest without \
                     capturing it.\n\nRemove it for guests that have no driver for it. They get a PS/2 mouse instead."
                );
                d.set_text(T_USB, &text);
            }
            Page::Sound => {
                let card = if c.is_old_pc() {
                    "AC'97 and Sound Blaster 16 (port 220, IRQ 5, DMA 1 and 5)."
                } else {
                    "Intel HD Audio."
                };
                let text = format!(
                    "{card} The guest plays through the default sound device of this computer.\n\nThe microphone is not \
                     passed on to the guest."
                );
                d.set_text(T_SOUND, &text);
            }
            Page::Display => {
                lock(&[V_ADAPTER, V_WIDTH, V_HEIGHT]);
                let adapters = Adapter::choices(c.arch);
                let index = adapters.iter().position(|a| *a == c.display.adapter);
                d.fill_combo(V_ADAPTER, adapters.iter().map(|a| a.label()), index);
                d.set_text(V_WIDTH, &c.display.width.to_string());
                d.set_text(V_HEIGHT, &c.display.height.to_string());
            }
            Page::Serial(id) => {
                let Some(port) = c.serial_ports.iter().find(|x| x.id == *id) else { return };
                lock(&[S_FILE, S_TCP]);
                let (file, tcp) = match &port.target {
                    SerialTarget::File(path) => (path.as_str(), 4555),
                    SerialTarget::Tcp(port) => ("", *port),
                };
                d.set_radio(&[S_TCP, S_FILE], matches!(port.target, SerialTarget::File(_)) as usize);
                d.set_text(S_PATH, file);
                d.set_text(S_PORT, &tcp.to_string());
                self.sync_serial(d);
            }
            Page::General => {
                lock(&[G_GUEST]);
                d.set_text(G_NAME, &c.name);
                let guests = self.guests();
                let index = guests.iter().position(|g| g.id == guest.id);
                d.fill_combo(G_GUEST, guests.iter().map(|g| g.name), index);
                let text =
                    format!("This is an {} virtual machine. The architecture cannot be changed.", c.arch.label());
                d.set_text(G_ARCH, &text);
                d.set_text(G_FOLDER, &self.vm.folder().to_string_lossy());
            }
            Page::Power => {
                d.set_checked(P_FULL, c.options.full_screen_on_power_on);
                d.set_checked(P_CLOSE, c.options.close_tab_on_power_off);
                let index = AFTER.iter().position(|a| a.0 == c.options.on_power_off);
                d.fill_combo(P_AFTER, AFTER.iter().map(|a| a.1), index);
            }
            Page::AutoProtect => {
                let protect = &c.options.auto_protect;
                d.set_checked(A_ENABLED, protect.enabled);
                let index = INTERVALS.iter().position(|i| i.0 == protect.interval_minutes).unwrap_or(2);
                d.fill_combo(A_INTERVAL, INTERVALS.iter().map(|i| i.1), Some(index));
                d.set_text(A_KEEP, &protect.keep.to_string());
                [A_INTERVAL, A_KEEP].iter().for_each(|id| d.enable(*id, protect.enabled));
            }
            Page::Shares => {
                let shared = &c.options.shared_folders;
                d.set_radio(&[F_OFF, F_ON], shared.enabled as usize);
                d.set_checked(F_DRIVE, shared.map_drive);
                fill_shares(d, &shared.folders, None);
                self.sync_shares(d);
            }
            Page::Integration => {
                d.set_checked(I_COPY, c.options.copy_paste);
                d.set_checked(I_FIT, c.options.autofit_guest);
                d.set_checked(I_SCALE, c.options.match_scaling);
                let text = match self.vm.status().guest.tools {
                    Some(version) => format!("EmuPilot Tools {version} is running in the guest."),
                    None => "EmuPilot Tools is not running in the guest. The clipboard, copied files and Seamless need it. Choose \
                             VM > Install EmuPilot Tools while the virtual machine is on."
                        .into(),
                };
                d.set_text(I_TOOLS, &text);
            }
            Page::Agents => {
                let agents = self.app.prefs(|p| p.agents.clone());
                let rights = [
                    (R_OPERATE, self.grant.operate, agents.operate),
                    (R_HARDWARE, self.grant.hardware, agents.hardware),
                    (R_DELETE, self.grant.delete, agents.delete),
                ];
                for (id, own, general) in rights {
                    let names = PERMISSIONS.map(|p| match p {
                        Some(permission) => permission.label().to_owned(),
                        None => format!("As in Preferences ({})", general.label()),
                    });
                    d.fill_combo(id, names, PERMISSIONS.iter().position(|p| *p == own));
                    d.enable(id, agents.enabled);
                }
                let hint = if agents.enabled {
                    "Hardware is everything below the operating system: processors, memory, devices and firmware of the \
                     virtual machine. It never means this computer.\n\nMachines that agents may not use are not even \
                     visible to them. An agent may do everything with the machines it has made itself, except reach their \
                     hardware."
                } else {
                    "Agents are not allowed to use any virtual machine. Choose Edit > Preferences to change that."
                };
                d.set_text(R_HINT, hint);
            }
            Page::Advanced => {
                lock(&[X_FIRMWARE]);
                d.set_checked(X_OLD_PC, c.is_old_pc());
                // An IDE disk decides that already.
                let ide = c.disks.iter().any(|disk| disk.bus == DiskBus::Ide);
                d.enable(X_OLD_PC, self.editable && c.arch == Arch::X86_64 && !ide);
                let choices = firmware_choices(c.arch);
                let index = choices.iter().position(|f| f.0 == c.firmware);
                d.fill_combo(X_FIRMWARE, choices.iter().map(|f| f.1), index);
                d.set_text(X_ARGUMENTS, &c.options.extra_args.join("\n"));
            }
        }
    }

    fn guests(&self) -> Vec<&'static Guest> {
        catalog::GUESTS.iter().filter(|g| g.arch == self.config.arch).collect()
    }

    fn sync_memory(&self, d: &Dlg) {
        let steps = memory_steps(self.config.arch, self.app.env.host.max_guest_memory_mib());
        let index = steps.iter().rposition(|s| *s <= self.config.memory_mib).unwrap_or(0);
        d.set_slider(M_SLIDER, 0, steps.len() as u32 - 1, index as u32);
    }

    fn sync_cpu(&self, d: &Dlg) {
        let (c, host) = (&self.config, &self.app.env.host);
        let total = c.cpu.total();
        let excess = if total > host.cpus { format!(" (this computer has {})", host.cpus) } else { String::new() };
        d.set_text(C_TOTAL, &format!("{total}{excess}"));
        let hint = match self.app.env.qemu().and_then(|q| host.resolve_accel(c.accel, c.arch, &q)) {
            Ok(Accel::Whpx) => "Hardware acceleration is fast. If QEMU cannot save the guest's memory, Suspend and full snapshots require software emulation.".to_owned(),
            Ok(_) if c.arch != Arch::HOST => format!(
                "{} programs are translated for this {} computer, which is many times slower than hardware acceleration.",
                c.arch.label(),
                Arch::HOST.label()
            ),
            Ok(_) if c.accel == AccelChoice::Emulated => {
                "Software emulation is slower and supports Suspend and full snapshots. Hardware acceleration can turn these off.".into()
            }
            Ok(_) => "Hardware acceleration is not available, so the guest is emulated and slow. Turn on Windows \
                      Hypervisor Platform in Windows Features."
                .into(),
            Err(e) => format!("{e:#}"),
        };
        d.set_text(C_HINT, &hint);
    }

    fn is_floppy(&self, drive: &str) -> bool {
        self.config.drives.iter().any(|d| d.id == drive && d.kind == DriveKind::Floppy)
    }

    fn sync_optical(&self, d: &Dlg) {
        d.enable(O_DRIVE, !self.drives.is_empty());
        d.enable(O_LETTER, d.checked(O_DRIVE));
        d.enable(O_PATH, d.checked(O_ISO));
        d.enable(O_BROWSE, d.checked(O_ISO));
        d.enable(O_CONNECT, !d.checked(O_EMPTY));
    }

    fn sync_nic(&self, d: &Dlg) {
        d.enable(N_BRIDGED, self.editable && !self.taps.is_empty());
        d.enable(N_TAP, self.editable && d.checked(N_BRIDGED));
        d.enable(N_SEGMENT, self.editable && d.checked(N_LAN));
        d.enable(N_FORWARD, self.editable && d.checked(N_NAT));
        let hint = if self.taps.is_empty() {
            "Install a TAP adapter, then bridge it with your network adapter in Network Connections."
        } else {
            "Bridge the TAP adapter with your network adapter in Network Connections."
        };
        d.set_text(N_HINT, hint);
    }

    fn sync_serial(&self, d: &Dlg) {
        d.enable(S_PORT, self.editable && d.checked(S_TCP));
        d.enable(S_PATH, self.editable && d.checked(S_FILE));
        d.enable(S_BROWSE, self.editable && d.checked(S_FILE));
    }

    /// Copies the current page back into the configuration.
    fn store(&mut self, d: &Dlg) -> Result<(), Refusal> {
        let refuse = |id: Id, problem: &str| Err((id, problem.to_owned()));
        let host = &self.app.env.host;
        let guests = self.guests();
        let c = &mut self.config;
        match &self.current {
            Page::Memory => match d.number(M_SIZE) {
                Some(mib) if mib < least_memory(c.arch) || mib % 4 != 0 => {
                    let least = least_memory(c.arch);
                    return Err((M_SIZE, format!("Enter a multiple of 4 MB, and at least {least} MB.")));
                }
                Some(mib) if mib > host.memory_mib && mib != c.memory_mib => {
                    let problem = format!("This computer only has {}.", size_text(host.memory_mib << 20));
                    return Err((M_SIZE, problem));
                }
                Some(mib) => c.memory_mib = mib,
                None => return refuse(M_SIZE, "Enter the amount of memory in MB."),
            },
            Page::Cpu => {
                let sockets = counts([1, 2, 4, 8].into_iter(), c.cpu.sockets);
                let cores = counts(1..=host.cpus, c.cpu.cores);
                if let (Some(s), Some(n)) = (d.selected(C_SOCKETS), d.selected(C_CORES)) {
                    c.cpu = Cpu { sockets: sockets[s], cores: cores[n] };
                }
                c.accel = ENGINES[d.selected(C_ENGINE).unwrap_or(0)].0;
            }
            Page::Disk(id) => {
                if let Some(disk) = c.disks.iter_mut().find(|x| x.id == *id) {
                    disk.bus = d.selected(D_BUS).map_or(disk.bus, |i| DiskBus::choices(c.arch)[i]);
                    disk.independent = d.checked(D_INDEPENDENT);
                }
            }
            Page::Optical(id) => {
                let Some(cd) = c.drives.iter_mut().find(|x| x.id == *id) else { return Ok(()) };
                cd.media = match d.radio(&[O_EMPTY, O_DRIVE, O_ISO]) {
                    0 => Media::None,
                    1 => d.selected(O_LETTER).map_or(Media::None, |i| Media::HostDrive(self.drives[i].clone())),
                    _ => {
                        let text = d.text(O_PATH);
                        match path_from(&text) {
                            // An image on a drive that is away right now does not have to be chosen again.
                            _ if cd.media == Media::Image(text.clone()) => Media::Image(text),
                            Ok(path) if path.is_file() => Media::Image(path.to_string_lossy().into_owned()),
                            Ok(_) => return refuse(O_PATH, "This image could not be found."),
                            Err(_) => return refuse(O_PATH, "Choose an image file."),
                        }
                    }
                };
                cd.connect_at_power_on = d.checked(O_CONNECT);
            }
            Page::Nic(id) => {
                let Some(nic) = c.nics.iter_mut().find(|x| x.id == *id) else { return Ok(()) };
                nic.connect_at_power_on = d.checked(N_CONNECT);
                nic.model = d.selected(N_MODEL).map_or(nic.model, |i| NicModel::choices(c.arch)[i]);
                let mac = d.text(N_MAC).trim().replace('-', ":").to_lowercase();
                if !is_valid_mac(&mac) {
                    return refuse(N_MAC, "Enter a unicast MAC address such as 52:54:00:12:34:56.");
                }
                nic.mac = mac;
                nic.network = match d.radio(&N_KINDS) {
                    0 => Network::Nat,
                    1 => match d.selected(N_TAP) {
                        Some(index) => Network::Bridged(self.taps[index].clone()),
                        None => return refuse(N_TAP, "Choose the TAP adapter to use."),
                    },
                    2 => Network::HostOnly,
                    _ => {
                        let typed = || d.text(N_SEGMENT).trim().to_owned();
                        let name = d.selected(N_SEGMENT).map_or_else(typed, |i| self.segments[i].clone());
                        let known = self.segments.iter().find(|s| s.eq_ignore_ascii_case(&name)).cloned();
                        if known.is_none()
                            && let Err(e) = check_segment(&name, &[])
                        {
                            return Err((N_SEGMENT, e.to_string()));
                        }
                        Network::LanSegment(known.unwrap_or(name))
                    }
                };
            }
            Page::Usb | Page::Sound => {}
            Page::Display => {
                c.display.adapter = d.selected(V_ADAPTER).map_or(c.display.adapter, |i| Adapter::choices(c.arch)[i]);
                match d.number(V_WIDTH).filter(|w| (320..=7680).contains(w)) {
                    Some(width) => c.display.width = width as u32,
                    None => return refuse(V_WIDTH, "Enter a width between 320 and 7680."),
                }
                match d.number(V_HEIGHT).filter(|h| (200..=4320).contains(h)) {
                    Some(height) => c.display.height = height as u32,
                    None => return refuse(V_HEIGHT, "Enter a height between 200 and 4320."),
                }
            }
            Page::Serial(id) => {
                let others: Vec<u16> = c
                    .serial_ports
                    .iter()
                    .filter(|p| p.id != *id)
                    .filter_map(|p| match p.target {
                        SerialTarget::Tcp(port) => Some(port),
                        _ => None,
                    })
                    .collect();
                let Some(port) = c.serial_ports.iter_mut().find(|x| x.id == *id) else { return Ok(()) };
                port.target = if d.checked(S_TCP) {
                    match d.number(S_PORT).and_then(|p| u16::try_from(p).ok()).filter(|p| *p >= 1024) {
                        Some(number) if others.contains(&number) => {
                            return refuse(S_PORT, "Another serial port already uses this number.");
                        }
                        Some(number) => SerialTarget::Tcp(number),
                        None => return refuse(S_PORT, "Enter a port between 1024 and 65535."),
                    }
                } else {
                    match path_from(&d.text(S_PATH)) {
                        Ok(path) if path.parent().is_some_and(|p| p.is_dir()) => {
                            SerialTarget::File(path.to_string_lossy().into_owned())
                        }
                        _ => return refuse(S_PATH, "Enter the complete path of a file in an existing folder."),
                    }
                };
            }
            Page::General => {
                let name = d.text(G_NAME).trim().to_owned();
                if let Err(e) = validate_name(&name) {
                    return Err((G_NAME, e.to_string()));
                }
                c.name = name;
                if let Some(index) = d.selected(G_GUEST) {
                    c.guest = guests[index].id.into();
                }
            }
            Page::Power => {
                c.options.full_screen_on_power_on = d.checked(P_FULL);
                c.options.close_tab_on_power_off = d.checked(P_CLOSE);
                c.options.on_power_off = AFTER[d.selected(P_AFTER).unwrap_or(0)].0;
            }
            Page::AutoProtect => {
                let protect = &mut c.options.auto_protect;
                protect.enabled = d.checked(A_ENABLED);
                protect.interval_minutes = d.selected(A_INTERVAL).map_or(protect.interval_minutes, |i| INTERVALS[i].0);
                match d.number(A_KEEP).filter(|n| (1..=100).contains(n)) {
                    Some(keep) => protect.keep = keep as u32,
                    None => return refuse(A_KEEP, "Keep between 1 and 100 snapshots."),
                }
            }
            Page::Shares => {
                c.options.shared_folders.enabled = d.checked(F_ON);
                c.options.shared_folders.map_drive = d.checked(F_DRIVE);
            }
            Page::Integration => {
                c.options.copy_paste = d.checked(I_COPY);
                c.options.autofit_guest = d.checked(I_FIT);
                c.options.match_scaling = d.checked(I_SCALE);
            }
            Page::Agents => {
                let chosen = |id: Id| d.selected(id).and_then(|i| PERMISSIONS[i]);
                self.grant =
                    Grant { operate: chosen(R_OPERATE), hardware: chosen(R_HARDWARE), delete: chosen(R_DELETE) };
            }
            Page::Advanced => {
                c.firmware = d.selected(X_FIRMWARE).map_or(c.firmware, |i| firmware_choices(c.arch)[i].0);
                c.options.board.old_pc = d.checked(X_OLD_PC);
                let lines = d.text(X_ARGUMENTS);
                c.options.extra_args =
                    lines.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
            }
        }
        Ok(())
    }

    fn handle(&mut self, d: &Dlg, e: Event) -> bool {
        match e {
            Event::Init => {
                d.add_tabs(TABS, &["Hardware", "Options"]);
                d.set_columns(HARDWARE, &[("Device", 88), ("Summary", 86)]);
                d.set_columns(OPTIONS, &[("Settings", 88), ("Summary", 86)]);
                d.set_columns(F_LIST, &[("Name", 58), ("Folder", 92), ("State", 46)]);
                let hardware = self.hardware.clone();
                self.fill(d, HARDWARE, &hardware);
                self.fill(d, OPTIONS, &OPTION_PAGES);
                self.enter(d);
                d.focus(HARDWARE);
            }
            Event::Change(TABS) => {
                let page = match d.selected(TABS) {
                    Some(1) => OPTION_PAGES[d.selected(OPTIONS).unwrap_or(0)].clone(),
                    _ => self.hardware[d.selected(HARDWARE).unwrap_or(0)].clone(),
                };
                if page != self.current {
                    self.go_to(d, page);
                }
            }
            Event::Change(HARDWARE | OPTIONS) => {
                let (list, pages) = self.list();
                if let Some(page) = d.selected(list).map(|i| pages[i].clone())
                    && page != self.current
                {
                    self.go_to(d, page);
                }
            }
            Event::Change(M_SLIDER) => {
                let steps = memory_steps(self.config.arch, self.app.env.host.max_guest_memory_mib());
                d.set_text(M_SIZE, &steps[(d.slider(M_SLIDER) as usize).min(steps.len() - 1)].to_string());
                self.changed(d);
            }
            Event::Change(M_SIZE) => {
                self.changed(d);
                self.sync_memory(d);
            }
            Event::Change(C_SOCKETS | C_CORES | C_ENGINE) => {
                self.changed(d);
                self.sync_cpu(d);
            }
            Event::Click(O_EMPTY | O_DRIVE | O_ISO) => {
                if e != Event::Click(O_EMPTY) {
                    d.set_checked(O_CONNECT, true);
                }
                self.sync_optical(d);
                self.changed(d);
            }
            Event::Click(O_BROWSE) => {
                let start = path_from(&d.text(O_PATH)).ok().and_then(|p| p.parent().map(|p| p.to_owned()));
                let (title, files) = image_files(matches!(&self.current, Page::Optical(id) if self.is_floppy(id)));
                if let Some(path) = pick_one(d.hwnd, title, Pick::Open(files), start.as_deref()) {
                    d.set_text(O_PATH, &path.to_string_lossy());
                    self.changed(d);
                }
            }
            Event::Click(N_NAT | N_BRIDGED | N_HOST | N_LAN) => {
                self.sync_nic(d);
                self.changed(d);
            }
            Event::Click(N_GENERATE) => {
                d.set_text(N_MAC, &random_mac());
                self.changed(d);
            }
            Event::Click(N_FORWARD) => {
                if let Page::Nic(id) = &self.current
                    && let Some(nic) = self.config.nics.iter_mut().find(|n| n.id == *id)
                {
                    port_forwards(d, &mut nic.forwards);
                }
            }
            Event::Click(S_TCP | S_FILE) => {
                self.sync_serial(d);
                self.changed(d);
            }
            Event::Click(S_BROWSE) => {
                let kind = Pick::Save { name: "serial.txt", filter: ("Text file", "*.txt"), extension: "txt" };
                if let Some(path) = pick_one(d.hwnd, "Write Serial Output To", kind, Some(self.vm.folder())) {
                    d.set_text(S_PATH, &path.to_string_lossy());
                    self.changed(d);
                }
            }
            Event::Click(A_ENABLED) => {
                [A_INTERVAL, A_KEEP].iter().for_each(|id| d.enable(*id, d.checked(A_ENABLED)));
                self.changed(d);
            }
            Event::Click(F_OFF | F_ON) => {
                self.sync_shares(d);
                self.changed(d);
            }
            Event::Change(F_LIST) => self.sync_shares(d),
            Event::Click(F_ADD) => {
                let new = SharedFolder { name: String::new(), path: String::new(), read_only: false, enabled: true };
                let folders = &mut self.config.options.shared_folders.folders;
                if let Some(folder) = edit_share(d, new, folders) {
                    folders.push(folder);
                    fill_shares(d, folders, Some(folders.len() - 1));
                    // Whoever adds a folder wants it to be there.
                    d.set_radio(&[F_OFF, F_ON], 1);
                }
                self.sync_shares(d);
                self.changed(d);
            }
            Event::Click(F_EDIT) | Event::Open(F_LIST) => {
                let Some(index) = d.selected(F_LIST) else { return true };
                let folders = &mut self.config.options.shared_folders.folders;
                let old = folders.remove(index);
                let new = edit_share(d, old.clone(), folders).unwrap_or(old);
                folders.insert(index, new);
                fill_shares(d, folders, Some(index));
                self.sync_shares(d);
                self.changed(d);
            }
            Event::Click(F_REMOVE) => {
                if let Some(index) = d.selected(F_LIST) {
                    let folders = &mut self.config.options.shared_folders.folders;
                    folders.remove(index);
                    fill_shares(d, folders, None);
                    self.sync_shares(d);
                    self.changed(d);
                }
            }
            Event::Click(D_EXPAND) => self.expand(d),
            Event::Click(D_COMPACT) => self.compact(d),
            Event::Click(D_COMPRESS) => self.compress(d),
            Event::Click(ADD) => self.add(d),
            Event::Click(REMOVE) => self.remove(d),
            Event::Click(OK) => {
                if let Err((id, problem)) = self.store(d) {
                    d.complain(id, &problem);
                    return true;
                }
                let problems = self.config.problems();
                if !problems.is_empty() {
                    show_error(d.hwnd, "These settings do not work together", &problems.join("\n"));
                    return true;
                }
                return false;
            }
            Event::Change(_) | Event::Click(_) => self.changed(d),
            _ => return false,
        }
        true
    }

    fn sync_shares(&self, d: &Dlg) {
        d.enable(F_DRIVE, d.checked(F_ON));
        [F_REMOVE, F_EDIT].iter().for_each(|id| d.enable(*id, d.selected(F_LIST).is_some()));
    }

    /// Something on the page changed. Problems are only pointed out when leaving the page.
    fn changed(&mut self, d: &Dlg) {
        if self.store(d).is_ok() {
            self.update_row(d);
        }
    }

    // ---- Devices -------------------------------------------------------------------------------------

    fn expand(&mut self, d: &Dlg) {
        let Page::Disk(id) = self.current.clone() else { return };
        let Some(file) = self.config.disks.iter().find(|x| x.id == id).map(|x| x.file.clone()) else { return };
        let gib = self.size_of(&file).map_or(0, |s| s.0 >> 30);
        let check = |text: &str| match text.parse::<u64>() {
            Ok(new) if new > gib && new <= 32 * 1024 => Ok(()),
            _ => anyhow::bail!("Enter a size larger than {gib} GB."),
        };
        let label = "New &maximum size in GB:";
        let Some(size) = prompt(d.hwnd, "Expand Virtual Disk", label, &(gib + 20).to_string(), check) else { return };
        let bytes = size.parse::<u64>().unwrap_or(0) << 30;
        match with_vm(d.hwnd, self.vm, "Expanding disk", move |vm| vm.expand_disk(&id, bytes)) {
            Ok(()) => {
                let detail = "The guest sees a larger disk, but its partitions keep their size. Extend them inside the guest, \
                              for example with Disk Management.";
                ask(d.hwnd, "The disk was expanded", detail, Tone::Info, &["OK"], 0);
            }
            Err(e) => show_error(d.hwnd, "The disk could not be expanded", &format!("{e:#}")),
        }
        self.sizes.remove(&file);
        self.update_row(d);
        self.load(d);
    }

    fn compact(&mut self, d: &Dlg) {
        let Page::Disk(id) = self.current.clone() else { return };
        let Some(file) = self.config.disks.iter().find(|x| x.id == id).map(|x| x.file.clone()) else { return };
        let before = self.size_of(&file).map_or(0, |s| s.1);
        match with_vm(d.hwnd, self.vm, "Compacting disk", move |vm| vm.compact_disk(&id)) {
            Ok(()) => {
                self.sizes.remove(&file);
                let after = self.size_of(&file).map_or(0, |s| s.1);
                let title = match before.saturating_sub(after) {
                    saved if saved >= 1 << 20 => format!("{} were freed", size_text(saved)),
                    _ => "There was no unused space to free".into(),
                };
                ask(d.hwnd, &title, "", Tone::Info, &["OK"], 0);
            }
            Err(e) => show_error(d.hwnd, "The disk could not be compacted", &format!("{e:#}")),
        }
        self.load(d);
    }

    fn compress(&mut self, d: &Dlg) {
        let Page::Disk(id) = self.current.clone() else { return };
        let Some(disk) = self.config.disks.iter().find(|x| x.id == id).cloned() else { return };
        let before = self.size_of(&disk.file).map_or(0, |s| s.1);
        let back = disk.compressed.is_some();
        let (title, failure) = match back {
            true => ("Decompressing disk", "The disk could not be decompressed"),
            false => ("Compressing disk", "The disk could not be compressed"),
        };
        let work = move |vm: &Arc<Vm>| if back { vm.decompress_disk(&id) } else { vm.compress_disk(&id) };
        let result = with_vm(d.hwnd, self.vm, title, work);
        // The disk is in other files now, also for the settings that are saved with OK.
        if let Some(new) = self.vm.status().config.disks.into_iter().find(|x| x.id == disk.id)
            && let Some(old) = self.config.disks.iter_mut().find(|x| x.id == disk.id)
        {
            (old.file, old.compressed) = (new.file, new.compressed);
        }
        self.sizes.clear();
        match result {
            Ok(()) if !back => {
                let file = self.config.disks.iter().find(|x| x.id == disk.id).map(|x| x.file.clone());
                let after = file.and_then(|f| self.size_of(&f)).map_or(0, |s| s.1);
                let title = format!("The disk takes {} instead of {}", size_text(after), size_text(before));
                let kept = "The original file is outside of the virtual machine's folder and was not deleted.";
                let detail = if Path::new(&disk.file).is_absolute() { kept } else { "" };
                ask(d.hwnd, &title, detail, Tone::Info, &["OK"], 0);
            }
            Ok(()) => {}
            Err(e) => show_error(d.hwnd, failure, &format!("{e:#}")),
        }
        self.update_row(d);
        self.load(d);
    }

    fn add(&mut self, d: &Dlg) {
        if let Err((id, problem)) = self.store(d) {
            return d.complain(id, &problem);
        }
        let c = &mut self.config;
        let mut types = vec![(Icon::Disk, "Hard Disk"), (Icon::Cd, "CD/DVD Drive"), (Icon::Network, "Network Adapter")];
        types.extend((!c.usb).then_some((Icon::Usb, "USB Controller")));
        types.extend((!c.sound).then_some((Icon::Sound, "Sound Card")));
        types.push((Icon::Serial, "Serial Port"));
        let floppies = c.drives.iter().filter(|d| d.kind == DriveKind::Floppy).count();
        if c.arch == Arch::X86_64 && floppies < 2 {
            types.insert(2, (Icon::Floppy, "Floppy Drive"));
        }
        let Some(chosen) = choose_type(d, &types) else { return };
        self.current = match types[chosen].0 {
            Icon::Disk => match self.new_disk(d) {
                Some(id) => Page::Disk(id),
                None => return,
            },
            Icon::Cd => {
                let id = c.free_id("cd");
                c.drives.push(MediaDrive::disc(&id, Media::None));
                Page::Optical(id)
            }
            Icon::Floppy => {
                let id = c.free_id("floppy");
                c.drives.push(MediaDrive::floppy(&id, Media::None));
                Page::Optical(id)
            }
            Icon::Network => {
                let id = c.free_id("net");
                c.nics.push(Nic {
                    id: id.clone(),
                    network: Network::Nat,
                    model: catalog::guest(&c.guest, c.arch).nic,
                    mac: random_mac(),
                    connect_at_power_on: true,
                    forwards: Vec::new(),
                });
                Page::Nic(id)
            }
            Icon::Usb => {
                c.usb = true;
                Page::Usb
            }
            Icon::Sound => {
                c.sound = true;
                Page::Sound
            }
            _ => {
                let id = c.free_id("serial");
                let used = |port: u16| c.serial_ports.iter().any(|p| p.target == SerialTarget::Tcp(port));
                let port = (4555..).find(|p| !used(*p)).unwrap_or(4555);
                c.serial_ports.push(SerialPort { id: id.clone(), target: SerialTarget::Tcp(port) });
                Page::Serial(id)
            }
        };
        self.relist(d);
    }

    fn relist(&mut self, d: &Dlg) {
        self.list_hardware();
        let hardware = self.hardware.clone();
        self.fill(d, HARDWARE, &hardware);
        self.enter(d);
    }

    fn remove(&mut self, d: &Dlg) {
        let c = &mut self.config;
        match &self.current {
            Page::Disk(id) => {
                let Some(disk) = c.disks.iter().find(|x| x.id == *id).cloned() else { return };
                let own = !Path::new(&disk.file).is_absolute();
                if self.created.contains(&disk.file) {
                    self.doomed.push(disk.file.clone());
                } else if own && c.snapshots.is_empty() {
                    let detail = format!("'{}' is only deleted when you confirm the settings with OK.", disk.file);
                    let buttons = ["Keep the File", "Delete the File", "Cancel"];
                    match ask(d.hwnd, "Keep the file of this virtual disk?", &detail, Tone::Warning, &buttons, 0) {
                        Some(0) => {}
                        Some(1) => {
                            self.doomed.push(disk.file.clone());
                            self.doomed.extend(disk.own_compressed().map(str::to_owned));
                        }
                        _ => return,
                    }
                }
                c.disks.retain(|x| x.id != *id);
            }
            Page::Optical(id) => c.drives.retain(|x| x.id != *id),
            Page::Nic(id) => c.nics.retain(|x| x.id != *id),
            Page::Serial(id) => c.serial_ports.retain(|x| x.id != *id),
            Page::Usb => c.usb = false,
            Page::Sound => c.sound = false,
            _ => return,
        }
        let index = self.hardware.iter().position(|p| *p == self.current).unwrap_or(1);
        self.list_hardware();
        self.current = self.hardware[index.min(self.hardware.len() - 1)].clone();
        self.relist(d);
    }

    /// Asks for a new or existing disk, adds it and returns its identifier.
    fn new_disk(&mut self, d: &Dlg) -> Option<String> {
        const NEW: Id = 10;
        const SIZE: Id = 11;
        const FULL: Id = 12;
        const EXISTING: Id = 13;
        const PATH: Id = 14;
        const BROWSE: Id = 15;
        const BUS: Id = 16;
        let guest = self.guest();
        let mut form = Form::new("Add Hard Disk", 270, 156);
        form.radio(NEW, "&Create a new virtual disk", true, 8, 8, 200)
            .label("&Maximum size in GB:", 20, 24, 76, 9)
            .number(SIZE, 98, 22, 40)
            .check(FULL, "&Allocate all disk space now", 20, 40, 200)
            .radio(EXISTING, "Use an &existing virtual disk", false, 8, 60, 200)
            .edit(PATH, 20, 74, 184)
            .button(BROWSE, "&Browse...", 210, 73, 52)
            .label("Virtual device &type:", 8, 100, 76, 9)
            .combo(BUS, 98, 98, 80)
            .ok_cancel("Add");
        let mut added = None;
        run(d.hwnd, &form, &mut |n, e| {
            let sync = || {
                let new = n.checked(NEW);
                [SIZE, FULL].iter().for_each(|id| n.enable(*id, new));
                [PATH, BROWSE].iter().for_each(|id| n.enable(*id, !new));
            };
            match e {
                Event::Init => {
                    n.set_radio(&[NEW, EXISTING], 0);
                    n.set_text(SIZE, &guest.disk_gib.to_string());
                    let buses = DiskBus::choices(guest.arch);
                    let bus = buses.iter().position(|b| *b == guest.disk_bus);
                    n.fill_combo(BUS, buses.iter().map(|b| b.label()), bus);
                    sync();
                    n.focus(SIZE);
                }
                Event::Click(NEW | EXISTING) => sync(),
                Event::Click(BROWSE) => {
                    let filter = [("Virtual disks", "*.qcow2;*.vmdk;*.vhdx;*.vdi;*.raw;*.img")];
                    let start = Some(self.vm.folder());
                    if let Some(path) = pick_one(n.hwnd, "Choose a Virtual Disk", Pick::Open(&filter), start) {
                        n.set_text(PATH, &path.to_string_lossy());
                    }
                }
                Event::Click(OK) => {
                    let bus = DiskBus::choices(guest.arch)[n.selected(BUS).unwrap_or(0)];
                    let file = if n.checked(NEW) {
                        let Some(gib) = n.number(SIZE).filter(|g| (1..=32 * 1024).contains(g)) else {
                            n.complain(SIZE, "Enter a size between 1 and 32768 GB.");
                            return true;
                        };
                        let full = n.checked(FULL);
                        match with_vm(n.hwnd, self.vm, "Creating disk", move |vm| vm.create_disk(gib, full)) {
                            Ok(file) => {
                                self.created.push(file.clone());
                                file
                            }
                            Err(e) => {
                                show_error(n.hwnd, "The disk could not be created", &format!("{e:#}"));
                                return true;
                            }
                        }
                    } else {
                        let checked = path_from(&n.text(PATH)).and_then(|path| {
                            inspect_disk(&self.app.env.qemu()?, &path, self.vm.folder())?;
                            Ok(path)
                        });
                        let path = match checked {
                            Ok(path) => path,
                            Err(e) => {
                                n.complain(PATH, &format!("{e:#}"));
                                return true;
                            }
                        };
                        let folder = self.vm.folder();
                        if self.config.disks.iter().any(|x| same_path(&folder.join(&x.file), &path)) {
                            n.complain(PATH, "This disk is already part of the virtual machine.");
                            return true;
                        }
                        relative_to(folder, &path)
                    };
                    let id = self.config.free_id("disk");
                    self.config.disks.push(Disk { id: id.clone(), file, bus, independent: false, compressed: None });
                    added = Some(id);
                    return false;
                }
                _ => return false,
            }
            true
        });
        added
    }

    // ---- Result --------------------------------------------------------------------------------------

    fn finish(self, accepted: bool) {
        let folder = self.vm.folder().to_owned();
        if !accepted {
            self.created.iter().for_each(|f| drop(std::fs::remove_file(folder.join(f))));
            return;
        }
        let used: Vec<String> = self
            .config
            .nics
            .iter()
            .filter_map(|n| match &n.network {
                Network::LanSegment(name) if !self.segments.contains(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        if !used.is_empty() {
            self.app.change_prefs(|p| {
                p.networks.segments.extend(used);
                p.networks.segments.dedup();
            });
        }
        let id = self.vm.id;
        if self.grant != self.app.prefs(|p| p.agents.machines.get(&id).cloned()).unwrap_or_default() {
            self.app.change_prefs(|p| match self.grant.clone() {
                grant if grant == Grant::default() => drop(p.agents.machines.remove(&id)),
                grant => drop(p.agents.machines.insert(id, grant)),
            });
            self.app.agents.start_over();
        }
        let (new, editable, created, mut doomed) = (self.config, self.editable, self.created, self.doomed);
        // A disk can be removed and then added again.
        doomed.retain(|f| !new.disks.iter().any(|d| same_path(&folder.join(&d.file), &folder.join(f))));
        self.app.task(self.vm, "The settings could not be saved", move |vm| {
            if editable {
                let result = vm.edit(true, |c| {
                    // Everything else in the file belongs to the engine.
                    c.name = new.name;
                    c.guest = new.guest;
                    c.firmware = new.firmware;
                    c.accel = new.accel;
                    c.cpu = new.cpu;
                    c.memory_mib = new.memory_mib;
                    c.disks = new.disks;
                    c.drives = new.drives;
                    c.nics = new.nics;
                    c.display = new.display;
                    c.sound = new.sound;
                    c.usb = new.usb;
                    c.serial_ports = new.serial_ports;
                    c.options = new.options;
                });
                let unwanted = if result.is_ok() { &doomed } else { &created };
                unwanted.iter().for_each(|f| drop(delete_file(&folder.join(f))));
                return result;
            }
            let old = vm.status().config;
            for cd in new.drives {
                if !old.drives.contains(&cd) {
                    vm.set_media(&cd.id, cd.media, cd.connect_at_power_on)?;
                }
            }
            for nic in new.nics {
                let was = old.nics.iter().find(|n| n.id == nic.id).map(|n| n.connect_at_power_on);
                if was.is_some_and(|was| was != nic.connect_at_power_on) {
                    vm.set_nic_connected(&nic.id, nic.connect_at_power_on)?;
                }
            }
            vm.edit(false, |c| {
                c.name = new.name;
                c.options = new.options;
            })
        });
    }
}

fn choose_type(d: &Dlg, types: &[(Icon, &str)]) -> Option<usize> {
    const LIST: Id = 10;
    let mut form = Form::new("Add Hardware", 200, 150);
    form.label("What type of &hardware do you want to add?", 8, 8, 184, 9)
        .list(LIST, 8, 20, 184, 102)
        .ok_cancel("Next");
    let mut chosen = None;
    run(d.hwnd, &form, &mut |n, e| match e {
        Event::Init => {
            n.set_columns(LIST, &[("Hardware type", 160)]);
            let rows: Vec<_> = types.iter().map(|(icon, name)| (Some(*icon), vec![name.to_string()])).collect();
            n.fill_list(LIST, &rows);
            n.select(LIST, 0);
            n.focus(LIST);
            true
        }
        Event::Click(OK) | Event::Open(LIST) => {
            chosen = n.selected(LIST);
            n.end(1);
            true
        }
        _ => false,
    });
    chosen
}

// ---- Port forwarding -----------------------------------------------------------------------------------

fn fill_shares(d: &Dlg, folders: &[SharedFolder], selected: Option<usize>) {
    let row = |f: &SharedFolder| {
        let state = match (f.enabled, f.read_only) {
            (false, _) => "Off",
            (true, true) => "Read-only",
            (true, false) => "On",
        };
        (None, vec![f.name.clone(), f.path.clone(), state.into()])
    };
    d.fill_list(F_LIST, &folders.iter().map(row).collect::<Vec<_>>());
    if let Some(index) = selected {
        d.select(F_LIST, index);
    }
}

/// What a folder is called in the guest unless the user has a better idea.
fn share_name(folder: &Path, others: &[SharedFolder]) -> String {
    let name = match folder.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => format!("Drive {}", folder.to_string_lossy().chars().next().unwrap_or('C')),
    };
    let taken = |name: &str| others.iter().any(|o| o.name.eq_ignore_ascii_case(name));
    let numbered = (2..).map(|n| format!("{name} {n}"));
    [name.clone()].into_iter().chain(numbered).find(|n| !taken(n)).unwrap_or(name)
}

fn edit_share(d: &Dlg, folder: SharedFolder, others: &[SharedFolder]) -> Option<SharedFolder> {
    const PATH: Id = 10;
    const BROWSE: Id = 11;
    const NAME: Id = 12;
    const ENABLED: Id = 13;
    const READ_ONLY: Id = 14;
    let mut form = Form::new("Shared Folder Properties", 260, 108);
    form.label("&Folder on this computer:", 8, 8, 200, 9)
        .edit(PATH, 8, 18, 186)
        .button(BROWSE, "&Browse...", 200, 17, 52)
        .label("&Name in the guest:", 8, 38, 70, 9)
        .edit(NAME, 82, 36, 112)
        .check(ENABLED, "&Share this folder", 8, 56, 200)
        .check(READ_ONLY, "&Read-only: the guest cannot change anything in it", 8, 70, 240)
        .ok_cancel("OK");
    let mut result = None;
    run(d.hwnd, &form, &mut |n, e| {
        match e {
            Event::Init => {
                n.set_text(PATH, &folder.path);
                n.set_text(NAME, &folder.name);
                n.set_checked(ENABLED, folder.enabled);
                n.set_checked(READ_ONLY, folder.read_only);
                n.focus(PATH);
            }
            Event::Click(BROWSE) => {
                let start = path_from(&n.text(PATH)).ok();
                if let Some(path) = pick_one(n.hwnd, "Share a Folder", Pick::Folder, start.as_deref()) {
                    n.set_text(PATH, &path.to_string_lossy());
                    if n.text(NAME).trim().is_empty() {
                        n.set_text(NAME, &share_name(&path, others));
                    }
                }
            }
            Event::Click(OK) => {
                let path = match path_from(&n.text(PATH)) {
                    Ok(path) if path.is_dir() => path,
                    // A drive that is not there right now does not stand in the way of other changes.
                    Ok(path) if path == Path::new(&folder.path) => path,
                    _ => {
                        n.complain(PATH, "Choose a folder that exists.");
                        return true;
                    }
                };
                let name = match n.text(NAME).trim() {
                    "" => share_name(&path, others),
                    name => name.to_owned(),
                };
                if !is_plain_name(&name) {
                    n.complain(NAME, r#"Enter a name without \ / : * ? " < > | and without a dot at the end."#);
                    return true;
                }
                if others.iter().any(|o| o.name.eq_ignore_ascii_case(&name)) {
                    n.complain(NAME, "Another shared folder has this name.");
                    return true;
                }
                let path = path.to_string_lossy().into_owned();
                let (enabled, read_only) = (n.checked(ENABLED), n.checked(READ_ONLY));
                result = Some(SharedFolder { name, path, read_only, enabled });
                return false;
            }
            _ => return false,
        }
        true
    });
    result
}

fn port_forwards(d: &Dlg, forwards: &mut Vec<PortForward>) {
    const LIST: Id = 10;
    const ADD: Id = 11;
    const EDIT: Id = 12;
    const REMOVE: Id = 13;
    let mut list = forwards.clone();
    let mut form = Form::new("Port Forwarding", 330, 170);
    form.label("Connections to these ports of this computer are passed on to the guest.", 8, 8, 314, 9)
        .list(LIST, 8, 22, 254, 120)
        .button(ADD, "&Add...", 268, 22, 54)
        .button(EDIT, "&Edit...", 268, 40, 54)
        .button(REMOVE, "&Remove", 268, 58, 54)
        .ok_cancel("OK");
    let code = run(d.hwnd, &form, &mut |n, e| {
        let sync = || [EDIT, REMOVE].iter().for_each(|id| n.enable(*id, n.selected(LIST).is_some()));
        let fill = |list: &[PortForward]| {
            let row = |f: &PortForward| {
                let from = if f.host_ip.is_empty() { "This computer" } else { "Any computer" };
                let kind = if f.udp { "UDP" } else { "TCP" };
                vec![f.host_port.to_string(), kind.into(), f.guest_port.to_string(), from.into(), f.description.clone()]
            };
            n.fill_list(LIST, &list.iter().map(|f| (None, row(f))).collect::<Vec<_>>());
            sync();
        };
        match e {
            Event::Init => {
                let columns =
                    [("Host port", 40), ("Type", 26), ("Guest port", 42), ("Accept from", 54), ("Description", 88)];
                n.set_columns(LIST, &columns);
                fill(&list);
                n.focus(LIST);
            }
            Event::Change(LIST) => sync(),
            Event::Click(ADD) => {
                let new = PortForward {
                    udp: false,
                    host_ip: String::new(),
                    host_port: 0,
                    guest_port: 0,
                    description: String::new(),
                };
                if let Some(forward) = edit_forward(n, new, &list) {
                    list.push(forward);
                    fill(&list);
                }
            }
            Event::Click(EDIT) | Event::Open(LIST) => {
                let Some(index) = n.selected(LIST) else { return true };
                let old = list.remove(index);
                let new = edit_forward(n, old.clone(), &list).unwrap_or(old);
                list.insert(index, new);
                fill(&list);
            }
            Event::Click(REMOVE) => {
                if let Some(index) = n.selected(LIST) {
                    list.remove(index);
                    fill(&list);
                }
            }
            _ => return false,
        }
        true
    });
    if code == 1 {
        *forwards = list;
    }
}

fn edit_forward(d: &Dlg, forward: PortForward, others: &[PortForward]) -> Option<PortForward> {
    const HOST: Id = 10;
    const KIND: Id = 11;
    const GUEST: Id = 12;
    const TEXT: Id = 13;
    const OPEN: Id = 14;
    let mut form = Form::new("Port Forward", 220, 112);
    form.label("&Host port:", 8, 10, 50, 9)
        .number(HOST, 62, 8, 44)
        .combo(KIND, 114, 8, 44)
        .label("&Guest port:", 8, 28, 50, 9)
        .number(GUEST, 62, 26, 44)
        .label("&Description:", 8, 46, 50, 9)
        .edit(TEXT, 62, 44, 150)
        .check(OPEN, "&Accept connections from other computers", 62, 64, 154)
        .ok_cancel("OK");
    let mut result = None;
    run(d.hwnd, &form, &mut |n, e| {
        match e {
            Event::Init => {
                n.fill_combo(KIND, ["TCP", "UDP"], Some(forward.udp as usize));
                let text = |port: u16| if port == 0 { String::new() } else { port.to_string() };
                n.set_text(HOST, &text(forward.host_port));
                n.set_text(GUEST, &text(forward.guest_port));
                n.set_text(TEXT, &forward.description);
                n.set_checked(OPEN, !forward.host_ip.is_empty());
                n.focus(HOST);
            }
            Event::Click(OK) => {
                let port = |id| n.number(id).and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0);
                let udp = n.selected(KIND) == Some(1);
                let (Some(host_port), guest_port) = (port(HOST), port(GUEST)) else {
                    n.complain(HOST, "Enter a port between 1 and 65535.");
                    return true;
                };
                if others.iter().any(|o| o.host_port == host_port && o.udp == udp) {
                    n.complain(HOST, "This port is already forwarded.");
                    return true;
                }
                let Some(guest_port) = guest_port else {
                    n.complain(GUEST, "Enter a port between 1 and 65535.");
                    return true;
                };
                let host_ip = match n.checked(OPEN) {
                    false => String::new(),
                    true if forward.host_ip.is_empty() => "0.0.0.0".into(),
                    true => forward.host_ip.clone(),
                };
                let description = n.text(TEXT).trim().to_owned();
                result = Some(PortForward { udp, host_ip, host_port, guest_port, description });
                return false;
            }
            _ => return false,
        }
        true
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_slider_offers_round_sizes() {
        let steps = memory_steps(Arch::Aarch64, 8192);
        assert_eq!(steps, [64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536, 2048, 3072, 4096, 6144, 8192]);
        assert_eq!(memory_steps(Arch::X86_64, 10), [16, 24, 32, 48, 64, 96, 128]);
    }

    #[test]
    fn unusual_counts_stay_available() {
        assert_eq!(counts([1, 2, 4].into_iter(), 3), [1, 2, 3, 4]);
        assert_eq!(counts([1, 2, 4].into_iter(), 2), [1, 2, 4]);
    }
}
