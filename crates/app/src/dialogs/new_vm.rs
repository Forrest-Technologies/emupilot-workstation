//! The Create machine wizard.

use std::path::{Path, PathBuf};

use anyhow::Result;
use emupilot_core::catalog::{self, EasyInstall, Family, Guest};
use emupilot_core::cloud::{READY, Ready};
use emupilot_core::host::tap_adapters;
use emupilot_core::iso;
use emupilot_core::library::{NewDisk, NewVm, free_name, inspect_disk};
use emupilot_core::model::{Arch, Cpu, DiskBus, Media, Network, NicModel, validate_name};
use emupilot_core::setup::{self, Account, Answers, guest_software, is_product_key};
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation};
use windows::core::HSTRING;

use super::{download, firmware_choices, path_from, with_progress};
use crate::app::{App, Cmd, DISC_FILES};
use crate::form::{CANCEL, Dlg, Event, Form, Id, OK, run};
use crate::icons::Icon;
use crate::menus::{host_disc_drives, network_summary};
use crate::shell::{media_text, memory_text, size_text};
use crate::win::*;

const BACK: Id = 3;
const TITLE: Id = 4;
const SUBTITLE: Id = 5;

const TYPICAL: Id = 10;
const CUSTOM: Id = 11;

const DISC: Id = 20;
const DRIVE: Id = 21;
const IMAGE: Id = 22;
const PATH: Id = 23;
const BROWSE: Id = 24;
const DETECTED: Id = 25;
const EASY: Id = 26;
const LATER: Id = 27;
const READY_MADE: Id = 28;
const READY_SYSTEM: Id = 29;
const SOURCES: [Id; 4] = [READY_MADE, DISC, IMAGE, LATER];

const EDITION_LABEL: Id = 30;
const EDITION: Id = 31;
const KEY_LABEL: Id = 32;
const KEY: Id = 33;
const FULL_NAME: Id = 34;
const USER: Id = 35;
const PASSWORD: Id = 36;
const CONFIRM: Id = 37;
const AUTO_LOGON: Id = 38;
const ACCOUNT_NOTE: Id = 39;
const READY_NOTE: Id = 45;

const FAMILIES: [Id; 3] = [40, 41, 42];
const VERSION: Id = 43;
const VERSION_NOTE: Id = 44;

const NAME: Id = 50;
const FOLDER: Id = 51;
const FOLDER_BROWSE: Id = 52;

const FIRMWARE: Id = 60;
const SOCKETS: Id = 61;
const CORES: Id = 62;
const MEMORY: Id = 63;
const HARDWARE_NOTE: Id = 64;

const NET_NAT: Id = 70;
const NET_BRIDGED: Id = 71;
const NET_TAP: Id = 72;
const NET_HOST: Id = 73;
const NET_NONE: Id = 74;
const NET_MODEL: Id = 75;
const NETS: [Id; 4] = [NET_NAT, NET_BRIDGED, NET_HOST, NET_NONE];

const DISK_NEW: Id = 80;
const DISK_SIZE: Id = 81;
const DISK_FULL: Id = 82;
const DISK_NOTE: Id = 83;
const DISK_EXISTING: Id = 84;
const DISK_PATH: Id = 85;
const DISK_BROWSE: Id = 86;
const DISK_NONE: Id = 87;
const DISK_BUS_LABEL: Id = 88;
const DISK_BUS: Id = 89;
const DISK_COMPRESS: Id = 90;
const DISKS: [Id; 3] = [DISK_NEW, DISK_EXISTING, DISK_NONE];

const SUMMARY: Id = 95;
const POWER_ON: Id = 96;

const SOCKET_CHOICES: [u32; 4] = [1, 2, 4, 8];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    Start = 1,
    Source,
    Account,
    System,
    Name,
    Hardware,
    Network,
    Disk,
    Finish,
}

impl Page {
    fn heading(self) -> (&'static str, &'static str) {
        match self {
            Page::Start => ("Choose a setup path", "Start with a guest profile or select hardware yourself."),
            Page::Source => ("Operating system", "Download a system, choose a disc or ISO, or attach one later."),
            Page::Account => ("Guest account", "This is used to set up the guest without any questions."),
            Page::System => ("Guest profile", "Which operating system will run in this virtual machine?"),
            Page::Name => ("Machine name and location", "What name do you want to use for this virtual machine?"),
            Page::Hardware => ("Processors and Memory", "How much of this computer should the virtual machine use?"),
            Page::Network => ("Network Type", "How should the virtual machine connect to the network?"),
            Page::Disk => ("Virtual disk", "How large do you want the virtual disk to be?"),
            Page::Finish => ("Review configuration", "Choose Finish to create the virtual machine."),
        }
    }
}

struct Wizard<'a> {
    app: &'a App,
    custom: bool,
    media: Media,
    media_label: String,
    detected: Option<&'static Guest>,
    /// The system to download, which then needs no installation.
    ready: Option<&'static Ready>,
    easy: bool,
    account: Account,
    edition: usize,
    product_key: String,
    parent: PathBuf,
    /// The location follows the name until the user picks another one.
    folder_chosen: bool,
    vm: NewVm,
    power_on: bool,
    history: Vec<Page>,
    page: Page,
    taps: Vec<String>,
    drives: Vec<String>,
}

pub fn show(app: &App) {
    let owner = app.hwnd.get();
    if let Err(e) = app.env.qemu() {
        return show_error(owner, "QEMU is needed to create virtual machines", &format!("{e:#}"));
    }
    let parent = app.prefs(|p| p.vm_folder());
    let guest = catalog::guest("windows11-arm64", Arch::HOST);
    let mut wizard = Wizard {
        app,
        custom: false,
        media: Media::None,
        media_label: String::new(),
        detected: None,
        ready: None,
        easy: true,
        account: Account { user: std::env::var("USERNAME").unwrap_or_default(), ..Default::default() },
        edition: 0,
        product_key: String::new(),
        folder_chosen: false,
        vm: NewVm::recommended(guest, "", parent.clone(), app.env.host.cpus),
        parent,
        power_on: true,
        history: Vec::new(),
        page: Page::Start,
        taps: tap_adapters(),
        drives: host_disc_drives(),
    };
    let mut created = None;
    run(owner, &form(), &mut |d, e| match e {
        Event::Click(OK) => {
            if let Err((id, problem)) = wizard.store(d) {
                d.complain(id, &problem);
            } else if wizard.page == Page::Finish {
                if let Some(file) = wizard.create(d) {
                    created = Some(file);
                    d.end(1);
                }
            } else {
                wizard.history.push(wizard.page);
                wizard.page = wizard.next();
                wizard.enter(d);
            }
            true
        }
        _ => wizard.handle(d, e),
    });
    if let Some(file) = created {
        app.open_new(&file);
        if wizard.power_on {
            app.run(Cmd::PowerOn, app.current_vm().filter(|vm| vm.file == file));
        }
    }
}

fn form() -> Form {
    const X: i16 = 14;
    const W: i16 = 292;
    let mut f = Form::new("Create machine", 320, 250);
    f.icon(6, Icon::App, 9, 6, 22)
        .text(TITLE, "", 38, 7, 270, 10)
        .text(SUBTITLE, "", 38, 20, 270, 10)
        .button(BACK, "&Back", 146, 230, 50)
        .button(OK, "&Next", 198, 230, 50)
        .button(CANCEL, "Cancel", 260, 230, 50);

    f.page(Page::Start as u16)
        .radio(TYPICAL, "Use guest &defaults", true, X, 52, 200)
        .label("Use the recommended CPU, memory and disk for this operating system.", X + 12, 64, W - 12, 9)
        .radio(CUSTOM, "Select &hardware", false, X, 84, 200)
        .label(
            "Choose the firmware, processors, memory, network and disk type, or use an existing virtual disk.",
            X + 12,
            96,
            W - 12,
            20,
        );

    f.page(Page::Source as u16)
        .radio(READY_MADE, "Download a ready-made Linux s&ystem:", true, X, 42, 200)
        .combo(READY_SYSTEM, X + 12, 54, 220)
        .text(READY_NOTE, "", X + 12, 70, W - 12, 10)
        .radio(DISC, "Installer &disc:", false, X, 88, 80)
        .combo(DRIVE, X + 12, 100, 220)
        .radio(IMAGE, "Installer disc i&mage file (ISO):", false, X, 122, 200)
        .edit(PATH, X + 12, 134, 220)
        .button(BROWSE, "B&rowse...", X + 238, 133, 52)
        .text(DETECTED, "", X + 12, 151, W - 12, 10)
        .check(EASY, "&Automate installation and add drivers and EmuPilot Tools", X + 12, 163, W - 12)
        .radio(LATER, "I will install the operating system &later.", false, X, 184, 200)
        .label("The virtual machine will be created with an empty hard disk.", X + 12, 196, W - 12, 9);

    f.page(Page::Account as u16)
        .text(EDITION_LABEL, "Version of Windows to install:", X, 48, 104, 9)
        .combo(EDITION, X + 110, 46, 182)
        .text(KEY_LABEL, "Windows product key:", X, 66, 104, 9)
        .edit(KEY, X + 110, 64, 182)
        .label("&Full name:", X, 90, 100, 9)
        .edit(FULL_NAME, X + 110, 88, 182)
        .label("&User name:", X, 108, 100, 9)
        .edit(USER, X + 110, 106, 182)
        .label("&Password:", X, 126, 100, 9)
        .password(PASSWORD, X + 110, 124, 182)
        .label("&Confirm:", X, 144, 100, 9)
        .password(CONFIRM, X + 110, 142, 182)
        .check(AUTO_LOGON, "&Log on automatically (requires no password at the guest's screen)", X, 162, W)
        .text(ACCOUNT_NOTE, "", X, 178, W, 38);

    f.page(Page::System as u16).group("Guest operating system", X, 42, W, 54);
    for (i, family) in Family::ALL.iter().enumerate() {
        f.radio(FAMILIES[i], family.label(), i == 0, X + 8, 54 + 13 * i as i16, 200);
    }
    f.label("&Version:", X, 106, 100, 9).combo(VERSION, X, 116, W).text(VERSION_NOTE, "", X, 138, W, 40);

    f.page(Page::Name as u16)
        .label("&Virtual machine name:", X, 50, W, 9)
        .edit(NAME, X, 60, W)
        .label("&Location:", X, 82, W, 9)
        .edit(FOLDER, X, 92, 232)
        .button(FOLDER_BROWSE, "B&rowse...", X + 240, 91, 52)
        .label("The default location can be changed in Edit > Preferences.", X, 112, W, 9);

    f.page(Page::Hardware as u16)
        .label("&Firmware type:", X, 50, 120, 9)
        .combo(FIRMWARE, X + 130, 48, 110)
        .label("Number of &processors:", X, 70, 120, 9)
        .combo(SOCKETS, X + 130, 68, 50)
        .label("Number of &cores per processor:", X, 88, 120, 9)
        .combo(CORES, X + 130, 86, 50)
        .label("&Memory for this virtual machine:", X, 108, 120, 9)
        .number(MEMORY, X + 130, 106, 50)
        .label("MB", X + 184, 108, 20, 9)
        .text(HARDWARE_NOTE, "", X, 130, W, 40);

    f.page(Page::Network as u16)
        .radio(NET_NAT, "Use n&etwork address translation (NAT)", true, X, 46, W)
        .label("The guest shares the connection of this computer.", X + 12, 58, W - 12, 9)
        .radio(NET_BRIDGED, "Use b&ridged networking through:", false, X, 74, 130)
        .combo(NET_TAP, X + 136, 72, 156)
        .label("The guest gets its own address on your network. This needs a TAP adapter.", X + 12, 86, W - 12, 9)
        .radio(NET_HOST, "Use &host-only networking", false, X, 102, W)
        .label("The guest can only reach this computer and other host-only guests.", X + 12, 114, W - 12, 9)
        .radio(NET_NONE, "D&o not use a network connection", false, X, 130, W)
        .label("&Adapter type:", X, 154, 60, 9)
        .combo(NET_MODEL, X + 66, 152, 180);

    f.page(Page::Disk as u16)
        .radio(DISK_NEW, "&Create a new virtual disk", true, X, 44, 200)
        .label("Maximum disk &size in GB:", X + 12, 60, 90, 9)
        .number(DISK_SIZE, X + 106, 58, 40)
        .text(DISK_NOTE, "", X + 12, 76, W - 12, 20)
        .check(DISK_FULL, "&Allocate all disk space now", X + 12, 98, 116)
        .check(DISK_COMPRESS, "&Keep the disk compressed", X + 132, 98, 116)
        .radio(DISK_EXISTING, "Use an &existing virtual disk", false, X, 118, 200)
        .edit(DISK_PATH, X + 12, 130, 220)
        .button(DISK_BROWSE, "B&rowse...", X + 238, 129, 52)
        .radio(DISK_NONE, "Do &not add a disk", false, X, 152, 200)
        .text(DISK_BUS_LABEL, "Virtual disk type:", X, 178, 76, 9)
        .combo(DISK_BUS, X + 80, 176, 80);

    f.page(Page::Finish as u16)
        .label("The virtual machine will be created with the following settings:", X, 42, W, 9)
        .memo(SUMMARY, X, 54, W, 142)
        .check(POWER_ON, "&Power on this virtual machine after creation", X, 204, W);
    f.page(None);
    f
}

type Refusal = (Id, String);

impl Wizard<'_> {
    fn next(&self) -> Page {
        match self.page {
            Page::Start => Page::Source,
            Page::Source if self.easy_install() => Page::Account,
            Page::Source if self.detected.is_some() && !self.custom => Page::Name,
            Page::Source => Page::System,
            Page::Account | Page::System => Page::Name,
            Page::Name if self.custom => Page::Hardware,
            Page::Name => Page::Disk,
            Page::Hardware => Page::Network,
            Page::Network => Page::Disk,
            Page::Disk | Page::Finish => Page::Finish,
        }
    }

    fn easy_install(&self) -> bool {
        let from_media = self.easy && self.media != Media::None;
        self.ready.is_some() || from_media && self.detected.is_some_and(|g| g.easy_install != EasyInstall::None)
    }

    /// Systems to download, those that run at full speed first.
    fn ready_made() -> Vec<&'static Ready> {
        let mut list: Vec<_> = READY.iter().collect();
        list.sort_by_key(|ready| ready.system().arch != Arch::HOST);
        list
    }

    /// Another guest brings its own recommendations, but keeps the name and place.
    fn choose_guest(&mut self, guest: &'static Guest) {
        if self.vm.guest.id != guest.id {
            let old = NewVm::recommended(guest, &self.vm.name, self.vm.folder.clone(), self.app.env.host.cpus);
            let named_by_us = Self::is_suggestion(&self.vm.name, self.vm.guest);
            self.vm = old;
            if named_by_us {
                self.vm.name.clear();
            }
        }
    }

    fn is_suggestion(name: &str, guest: &Guest) -> bool {
        name.strip_prefix(guest.name).is_some_and(|rest| rest.is_empty() || rest.starts_with(" ("))
    }

    fn enter(&mut self, d: &Dlg) {
        let (title, subtitle) = self.page.heading();
        d.set_text(TITLE, title);
        d.set_text(SUBTITLE, subtitle);
        d.enable(BACK, !self.history.is_empty());
        d.set_text(OK, if self.page == Page::Finish { "&Finish" } else { "&Next" });
        d.show_page(self.page as u16);
        let host = &self.app.env.host;
        let guest = self.vm.guest;
        match self.page {
            Page::Start => {
                d.set_radio(&[TYPICAL, CUSTOM], self.custom as usize);
                d.focus(if self.custom { CUSTOM } else { TYPICAL });
            }
            Page::Source => {
                self.detect(d);
                d.focus(if d.checked(IMAGE) { PATH } else { OK });
            }
            Page::Account => {
                let Some(guest) = self.detected else { return };
                let windows = guest.easy_install == EasyInstall::Windows;
                let editions = setup::editions(guest, &self.media_label);
                [EDITION_LABEL, EDITION].iter().for_each(|id| d.show(*id, windows));
                // Windows to try out takes no key.
                let takes_key = windows && editions.iter().any(|e| !e.1.is_empty());
                [KEY_LABEL, KEY].iter().for_each(|id| d.show(*id, takes_key));
                if windows {
                    self.edition = self.edition.min(editions.len() - 1);
                    d.fill_combo(EDITION, editions.iter().map(|e| e.0), Some(self.edition));
                    d.hint(KEY, "Optional. Windows can be activated later.");
                }
                d.set_text(FULL_NAME, &self.account.full_name);
                let user = if windows { self.account.user.clone() } else { linux_name(&self.account.user) };
                d.set_text(USER, &user);
                d.set_text(PASSWORD, &self.account.password);
                d.set_text(CONFIRM, &self.account.password);
                d.set_checked(AUTO_LOGON, self.account.auto_logon);
                d.show(AUTO_LOGON, windows);
                let note = if self.ready.is_some() {
                    "The system sets itself up with this account when it starts for the first time. The password is \
                     stored in the setup files next to the virtual machine until it shuts down after that."
                } else if windows {
                    "The password is optional. It is stored in the setup files next to the virtual machine until the \
                     installation has finished."
                } else {
                    "The password is stored in the setup files next to the virtual machine until the installation has \
                     finished. Ubuntu asks for one confirmation before it changes the disk."
                };
                d.set_text(ACCOUNT_NOTE, note);
                d.focus(if windows { EDITION } else { FULL_NAME });
            }
            Page::System => {
                let family = Family::ALL.iter().position(|f| *f == guest.family).unwrap_or(0);
                d.set_radio(&FAMILIES, family);
                self.fill_versions(d, guest);
                d.focus(VERSION);
            }
            Page::Name => {
                if self.vm.name.is_empty() {
                    self.vm.name = free_name(&self.parent, guest.name);
                }
                d.set_text(NAME, &self.vm.name);
                if !self.folder_chosen {
                    self.vm.folder = self.parent.join(&self.vm.name);
                }
                d.set_text(FOLDER, &self.vm.folder.to_string_lossy());
                d.focus(NAME);
            }
            Page::Hardware => {
                let firmware = firmware_choices(guest.arch);
                let index = firmware.iter().position(|f| f.0 == self.vm.firmware);
                d.fill_combo(FIRMWARE, firmware.iter().map(|f| f.1), index);
                d.enable(FIRMWARE, firmware.len() > 1);
                let index = SOCKET_CHOICES.iter().position(|s| *s == self.vm.cpu.sockets);
                d.fill_combo(SOCKETS, SOCKET_CHOICES.iter().map(u32::to_string), index);
                d.fill_combo(CORES, (1..=host.cpus).map(|n| n.to_string()), Some(self.vm.cpu.cores as usize - 1));
                d.set_text(MEMORY, &self.vm.memory_mib.to_string());
                let note = format!(
                    "This computer has {} processor cores and {} of memory.\nRecommended for {}: {}. Smallest that works: {}.",
                    host.cpus,
                    size_text(host.memory_mib << 20),
                    guest.name,
                    memory_text(guest.memory_mib),
                    memory_text(guest.min_memory_mib)
                );
                d.set_text(HARDWARE_NOTE, &note);
                d.focus(MEMORY);
            }
            Page::Network => {
                let kind = match &self.vm.network {
                    Some(Network::Bridged(_)) => 1,
                    Some(Network::HostOnly) => 2,
                    None => 3,
                    _ => 0,
                };
                d.set_radio(&NETS, kind);
                d.fill_combo(NET_TAP, &self.taps, (!self.taps.is_empty()).then_some(0));
                let models = NicModel::choices(guest.arch);
                let index = models.iter().position(|m| *m == self.vm.nic_model);
                d.fill_combo(NET_MODEL, models.iter().map(|m| m.label()), index);
                self.sync_network(d);
                d.focus(NETS[kind]);
            }
            Page::Disk => {
                let extra = [DISK_NEW, DISK_EXISTING, DISK_PATH, DISK_BROWSE, DISK_NONE, DISK_BUS_LABEL, DISK_BUS];
                let has_choice = |id| self.custom && (self.ready.is_none() || [DISK_BUS_LABEL, DISK_BUS].contains(&id));
                extra.iter().for_each(|id| d.show(*id, has_choice(*id)));
                // What a downloaded system does not use yet has no place in the disk file.
                d.show(DISK_FULL, self.ready.is_none());
                let kind = match &self.vm.disk {
                    NewDisk::Create { gib, preallocate } => {
                        d.set_text(DISK_SIZE, &gib.to_string());
                        d.set_checked(DISK_FULL, *preallocate && self.ready.is_none());
                        d.set_checked(DISK_COMPRESS, self.vm.compressed);
                        0
                    }
                    NewDisk::Existing(path) | NewDisk::Copy { from: path, .. } => {
                        d.set_text(DISK_PATH, &path.to_string_lossy());
                        1
                    }
                    NewDisk::None => 2,
                };
                d.set_radio(&DISKS, kind);
                let note = format!(
                    "The disk file starts small and grows as the guest stores data. Recommended for {}: {} GB.",
                    guest.name, guest.disk_gib
                );
                d.set_text(DISK_NOTE, &note);
                let buses = DiskBus::choices(guest.arch);
                let bus = buses.iter().position(|b| *b == self.vm.disk_bus);
                d.fill_combo(DISK_BUS, buses.iter().map(|b| b.label()), bus);
                self.sync_disk(d);
                d.focus(if kind == 0 { DISK_SIZE } else { DISKS[kind] });
            }
            Page::Finish => {
                d.set_text(SUMMARY, &self.summary());
                send(d.item(SUMMARY), windows::Win32::UI::Controls::EM_SETREADONLY, 1, 0);
                d.set_checked(POWER_ON, self.power_on);
                d.focus(OK);
            }
        }
    }

    /// Looks at the chosen disc and offers what fits it.
    fn detect(&mut self, d: &Dlg) {
        d.enable(READY_SYSTEM, d.checked(READY_MADE));
        let chosen = d.selected(READY_SYSTEM).map(|i| Self::ready_made()[i]);
        self.ready = chosen.filter(|_| d.checked(READY_MADE));
        let note = chosen.map_or(String::new(), |ready| {
            let speed = if ready.system().arch == Arch::HOST {
                "Nothing has to be installed."
            } else {
                "It has to be emulated on this computer, which is slow."
            };
            format!("About {} MB, from the distribution itself. {speed}", ready.megabytes)
        });
        d.set_text(READY_NOTE, &note);
        d.enable(DRIVE, d.checked(DISC));
        d.enable(PATH, d.checked(IMAGE));
        d.enable(BROWSE, d.checked(IMAGE));
        d.enable(DISC, !self.drives.is_empty());
        let label = if d.checked(IMAGE) {
            path_from(&d.text(PATH)).ok().and_then(|p| iso::volume_label(&p))
        } else if d.checked(DISC) {
            d.selected(DRIVE).and_then(|i| drive_label(&self.drives[i]))
        } else {
            None
        };
        self.detected = label.as_deref().and_then(catalog::detect);
        let empty = !d.checked(IMAGE) || d.text(PATH).trim().is_empty();
        let text = match (&label, self.detected) {
            (_, Some(guest)) if guest.arch != Arch::HOST => {
                format!("{} detected. It has to be emulated on this computer, which is slow.", guest.name)
            }
            (_, Some(guest)) => format!("{} detected.", guest.name),
            _ if empty => String::new(),
            (Some(_), None) => "The operating system on this disc is not known. You choose it in the next step.".into(),
            (None, None) => "This is not a disc image.".into(),
        };
        d.set_text(DETECTED, if d.checked(DISC) && self.detected.is_none() { "" } else { &text });
        self.media_label = label.unwrap_or_default();
        let easy = self.detected.is_some_and(|g| g.easy_install != EasyInstall::None);
        d.show(EASY, easy);
        d.set_checked(EASY, self.easy);
        self.detected = self.ready.map(Ready::system).or(self.detected);
    }

    fn fill_versions(&self, d: &Dlg, selected: &Guest) {
        let versions = self.versions(d);
        let index = versions.iter().position(|g| g.id == selected.id).unwrap_or(0);
        d.fill_combo(VERSION, versions.iter().map(|g| g.name), Some(index));
        self.describe_version(d);
    }

    /// Guests of the chosen family, those that run at full speed first.
    fn versions(&self, d: &Dlg) -> Vec<&'static Guest> {
        let family = Family::ALL[d.radio(&FAMILIES)];
        let mut list: Vec<_> = catalog::GUESTS.iter().filter(|g| g.family == family).collect();
        list.sort_by_key(|g| g.arch != Arch::HOST);
        list
    }

    fn describe_version(&self, d: &Dlg) {
        let guest = d.selected(VERSION).map(|i| self.versions(d)[i]);
        let note = match guest {
            Some(g) if g.arch != Arch::HOST => format!(
                "{} guests are emulated on this {} computer. That is many times slower than an {} guest and best kept for \
                 small or old systems.",
                g.arch.label(),
                Arch::HOST.label(),
                Arch::HOST.label()
            ),
            Some(_) if !self.app.env.host.whpx => {
                "Turn on Windows Hypervisor Platform in Windows Features to run this guest at full speed.".into()
            }
            _ => String::new(),
        };
        d.set_text(VERSION_NOTE, &note);
    }

    fn sync_network(&self, d: &Dlg) {
        d.enable(NET_BRIDGED, !self.taps.is_empty());
        d.enable(NET_TAP, d.checked(NET_BRIDGED));
        d.enable(NET_MODEL, !d.checked(NET_NONE));
    }

    fn sync_disk(&self, d: &Dlg) {
        let kind = d.radio(&DISKS);
        d.enable(DISK_SIZE, kind == 0);
        // One is to save space and the other to occupy it.
        d.enable(DISK_FULL, kind == 0 && !d.checked(DISK_COMPRESS));
        d.enable(DISK_COMPRESS, kind == 0 && !d.checked(DISK_FULL));
        [DISK_PATH, DISK_BROWSE].iter().for_each(|id| d.enable(*id, kind == 1));
        d.enable(DISK_BUS, kind != 2);
    }

    fn summary(&self) -> String {
        let vm = &self.vm;
        let disk = match &vm.disk {
            NewDisk::None => "None".into(),
            NewDisk::Create { gib, preallocate } => {
                let how = match (vm.compressed, *preallocate) {
                    (true, _) => ", compressed",
                    (_, true) => ", allocated now",
                    _ => "",
                };
                let what = self.ready.map_or(String::new(), |ready| {
                    format!(" with {}, about {} MB to download", ready.name, ready.megabytes)
                });
                format!("{gib} GB{how}{what}")
            }
            NewDisk::Existing(path) | NewDisk::Copy { from: path, .. } => path.display().to_string(),
        };
        let network = vm.network.as_ref().map_or("None".into(), network_summary);
        let mut lines = vec![
            ("Name", vm.name.clone()),
            ("Location", vm.folder.display().to_string()),
            ("Operating system", vm.guest.name.to_owned()),
            ("Hard disk", disk),
            ("Memory", memory_text(vm.memory_mib)),
            ("Processors", vm.cpu.total().to_string()),
            ("Network adapter", network),
            ("CD/DVD", media_text(&vm.media)),
        ];
        if self.easy_install() {
            lines.push(("Automated setup", format!("Yes, for the user {}", self.account.user)));
        }
        lines.iter().map(|(name, value)| format!("{name}:\t{value}")).collect::<Vec<_>>().join("\n")
    }

    fn handle(&mut self, d: &Dlg, e: Event) -> bool {
        match e {
            Event::Init => {
                d.bold(TITLE);
                send(d.item(SUMMARY), windows::Win32::UI::Controls::EM_SETTABSTOPS, 1, &74i32 as *const i32 as isize);
                let label = |letter: &String| match drive_label(letter) {
                    Some(label) => format!("{letter} {label}"),
                    None => format!("{letter} (no disc)"),
                };
                d.fill_combo(DRIVE, self.drives.iter().map(label), (!self.drives.is_empty()).then_some(0));
                let systems = Self::ready_made().into_iter().map(|ready| match ready.system().arch {
                    Arch::HOST => ready.name.to_owned(),
                    arch => format!("{} for {}", ready.name, arch.label()),
                });
                d.fill_combo(READY_SYSTEM, systems, Some(0));
                d.set_radio(&SOURCES, 2);
                self.enter(d);
            }
            Event::Click(BACK) => {
                if let Some(page) = self.history.pop() {
                    // Half-finished entries are kept where they make sense.
                    let _ = self.store(d);
                    self.page = page;
                    self.enter(d);
                }
            }
            Event::Click(READY_MADE | DISC | IMAGE | LATER) | Event::Change(READY_SYSTEM | DRIVE | PATH) => {
                self.detect(d);
            }
            Event::Click(EASY) => self.easy = d.checked(EASY),
            Event::Click(BROWSE) => {
                let start = path_from(&d.text(PATH)).ok().and_then(|p| p.parent().map(Path::to_owned));
                if let Some(path) = pick_one(d.hwnd, "Choose a Disc Image", Pick::Open(DISC_FILES), start.as_deref()) {
                    d.set_text(PATH, &path.to_string_lossy());
                    self.detect(d);
                }
            }
            Event::Click(id) if FAMILIES.contains(&id) => self.fill_versions(d, self.vm.guest),
            Event::Change(VERSION) => self.describe_version(d),
            Event::Change(NAME) if !self.folder_chosen => {
                d.set_text(FOLDER, &self.parent.join(d.text(NAME).trim()).to_string_lossy());
            }
            Event::Change(FOLDER) => self.folder_chosen = true,
            Event::Click(FOLDER_BROWSE) => {
                if let Some(folder) = pick_one(d.hwnd, "Choose a Folder", Pick::Folder, Some(&self.parent)) {
                    self.parent = folder;
                    self.folder_chosen = false;
                    d.set_text(FOLDER, &self.parent.join(d.text(NAME).trim()).to_string_lossy());
                }
            }
            Event::Click(NET_NAT | NET_BRIDGED | NET_HOST | NET_NONE) => self.sync_network(d),
            Event::Click(DISK_NEW | DISK_EXISTING | DISK_NONE | DISK_FULL | DISK_COMPRESS) => self.sync_disk(d),
            Event::Click(DISK_BROWSE) => {
                let filter = [("Virtual disks", "*.qcow2;*.vmdk;*.vhdx;*.vdi;*.raw;*.img")];
                if let Some(path) = pick_one(d.hwnd, "Choose a Virtual Disk", Pick::Open(&filter), Some(&self.parent)) {
                    d.set_text(DISK_PATH, &path.to_string_lossy());
                }
            }
            _ => return false,
        }
        true
    }

    /// Takes over what the current page says.
    fn store(&mut self, d: &Dlg) -> Result<(), Refusal> {
        let refuse = |id: Id, problem: &str| Err((id, problem.to_owned()));
        match self.page {
            Page::Start => self.custom = d.checked(CUSTOM),
            Page::Source => {
                self.easy = d.checked(EASY);
                self.media = match d.radio(&SOURCES) {
                    1 => d.selected(DRIVE).map_or(Media::None, |i| Media::HostDrive(self.drives[i].clone())),
                    2 => match path_from(&d.text(PATH)) {
                        Ok(path) if path.is_file() => Media::Image(path.to_string_lossy().into_owned()),
                        Ok(_) => return refuse(PATH, "This disc image could not be found."),
                        Err(_) => return refuse(PATH, "Choose a disc image, or install the operating system later."),
                    },
                    _ => Media::None,
                };
                if self.media == Media::None && self.ready.is_none() {
                    self.detected = None;
                }
                if let Some(guest) = self.detected {
                    self.choose_guest(guest);
                    self.vm.disk_bus = setup::recommended_bus(guest, self.easy_install());
                } else if let Media::Image(path) = &self.media
                    && let Some(name) = std::path::Path::new(path).file_name().and_then(|n| n.to_str())
                    && let Some(guest) = catalog::suggest(name)
                {
                    // Show the guest selection page and leave unattended setup off for filename hints.
                    self.choose_guest(guest);
                }
                self.vm.media = self.media.clone();
            }
            Page::Account => {
                let Some(guest) = self.detected else { return Ok(()) };
                self.account = Account {
                    full_name: d.text(FULL_NAME).trim().to_owned(),
                    user: d.text(USER).trim().to_owned(),
                    password: d.text(PASSWORD),
                    auto_logon: guest.easy_install == EasyInstall::Windows && d.checked(AUTO_LOGON),
                };
                self.edition = d.selected(EDITION).unwrap_or(0);
                self.product_key = d.text(KEY).trim().to_uppercase();
                if guest.easy_install == EasyInstall::Windows
                    && !self.product_key.is_empty()
                    && !is_product_key(&self.product_key)
                {
                    return refuse(KEY, "A product key has five groups of five letters and digits.");
                }
                if self.account.password != d.text(CONFIRM) {
                    return refuse(CONFIRM, "The passwords do not match.");
                }
                let rules = if self.ready.is_some() { EasyInstall::Ubuntu } else { guest.easy_install };
                if let Err(e) = self.account.check(rules) {
                    let id = if e.to_string().contains("password") { PASSWORD } else { USER };
                    return Err((id, e.to_string()));
                }
            }
            Page::System => {
                if let Some(index) = d.selected(VERSION) {
                    self.choose_guest(self.versions(d)[index]);
                    self.vm.media = self.media.clone();
                }
            }
            Page::Name => {
                let name = d.text(NAME).trim().to_owned();
                if let Err(e) = validate_name(&name) {
                    return Err((NAME, e.to_string()));
                }
                let folder = match path_from(&d.text(FOLDER)) {
                    Ok(folder) => folder,
                    Err(e) => return Err((FOLDER, e.to_string())),
                };
                (self.vm.name, self.vm.folder) = (name, folder);
                if self.vm.config_path().exists() {
                    return refuse(NAME, "A virtual machine with this name already exists there.");
                }
            }
            Page::Hardware => {
                let firmware = firmware_choices(self.vm.guest.arch);
                self.vm.firmware = d.selected(FIRMWARE).map_or(self.vm.firmware, |i| firmware[i].0);
                self.vm.cpu = Cpu {
                    sockets: SOCKET_CHOICES[d.selected(SOCKETS).unwrap_or(0)],
                    cores: d.selected(CORES).map_or(1, |i| i as u32 + 1),
                };
                let host = self.app.env.host.memory_mib;
                self.vm.memory_mib = match d.number(MEMORY) {
                    Some(mib) if mib > host => {
                        return Err((MEMORY, format!("This computer only has {}.", size_text(host << 20))));
                    }
                    Some(mib) if mib >= 64 && mib % 4 == 0 => mib,
                    _ => return refuse(MEMORY, "Enter a multiple of 4 MB, and at least 64 MB."),
                };
            }
            Page::Network => {
                self.vm.network = match d.radio(&NETS) {
                    0 => Some(Network::Nat),
                    1 => match d.selected(NET_TAP) {
                        Some(index) => Some(Network::Bridged(self.taps[index].clone())),
                        None => return refuse(NET_TAP, "Choose the TAP adapter to use."),
                    },
                    2 => Some(Network::HostOnly),
                    _ => None,
                };
                let models = NicModel::choices(self.vm.guest.arch);
                self.vm.nic_model = d.selected(NET_MODEL).map_or(self.vm.nic_model, |i| models[i]);
            }
            Page::Disk => {
                let buses = DiskBus::choices(self.vm.guest.arch);
                self.vm.disk_bus = d.selected(DISK_BUS).map_or(self.vm.disk_bus, |i| buses[i]);
                self.vm.compressed = d.checked(DISK_COMPRESS);
                let kind = if self.ready.is_some() { 0 } else { d.radio(&DISKS) };
                self.vm.disk = match kind {
                    0 => match d.number(DISK_SIZE).filter(|g| (1..=32 * 1024).contains(g)) {
                        Some(gib) => NewDisk::Create { gib, preallocate: d.checked(DISK_FULL) },
                        None => return refuse(DISK_SIZE, "Enter a size between 1 and 32768 GB."),
                    },
                    1 => {
                        let checked = path_from(&d.text(DISK_PATH)).and_then(|path| {
                            inspect_disk(&self.app.env.qemu()?, &path, &self.vm.folder)?;
                            Ok(path)
                        });
                        match checked {
                            Ok(path) => NewDisk::Existing(path),
                            Err(e) => return Err((DISK_PATH, format!("{e:#}"))),
                        }
                    }
                    _ => NewDisk::None,
                };
            }
            Page::Finish => self.power_on = d.checked(POWER_ON),
        }
        Ok(())
    }

    /// Returns the configuration file, or `None` when the user should have another look.
    fn create(&mut self, d: &Dlg) -> Option<PathBuf> {
        let windows = self.vm.guest.easy_install == EasyInstall::Windows;
        let easy = self.easy_install().then(|| Answers {
            account: self.account.clone(),
            edition: {
                let editions = setup::editions(self.vm.guest, &self.media_label);
                editions.get(self.edition).map_or("", |e| e.0).to_owned()
            },
            product_key: self.product_key.clone(),
            media_label: self.media_label.clone(),
            locale: host_locale(),
            time_zone: host_time_zone(),
            ssh_key: String::new(),
        });
        let mut software = None;
        if easy.is_some() && windows {
            let ready = download::drivers(self.app, d.hwnd);
            let checked = guest_software(self.vm.guest, &self.app.software()).map(|_| ());
            match checked {
                Ok(()) => software = Some(self.app.software()),
                Err(e) => {
                    let detail = format!(
                        "{}\n\nWindows can be installed without them. It then has no network until you choose VM > Install \
                         EmuPilot Tools.",
                        if ready { format!("{e:#}") } else { "The drivers were not downloaded.".into() }
                    );
                    let buttons = ["Continue Without Them", "Go Back"];
                    let title = "Drivers and EmuPilot Tools are not available";
                    if ask(d.hwnd, title, &detail, Tone::Warning, &buttons, 1) != Some(0) {
                        return None;
                    }
                }
            }
        }
        let (mut vm, env) = (self.vm.clone(), self.app.env.clone());
        if let (Some(ready), NewDisk::Create { gib, .. }) = (self.ready, &self.vm.disk) {
            vm.disk = NewDisk::Copy { from: download::system(self.app, d.hwnd, ready)?, min_gib: *gib };
        }
        let work = move |_: &super::Progress| setup::build(vm, &env.qemu()?, easy.as_ref(), software.as_ref());
        match with_progress(d.hwnd, "Creating the virtual machine", false, work) {
            Some(Ok(file)) => Some(file),
            Some(Err(e)) => {
                show_error(d.hwnd, "The virtual machine could not be created", &format!("{e:#}"));
                None
            }
            None => None,
        }
    }
}

fn linux_name(user: &str) -> String {
    let name: String =
        user.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    name.trim_start_matches(|c: char| !c.is_ascii_lowercase()).chars().take(32).collect()
}

fn drive_label(letter: &str) -> Option<String> {
    let mut name = [0u16; 64];
    let root = HSTRING::from(format!("{letter}\\"));
    unsafe { GetVolumeInformationW(&root, Some(&mut name), None, None, None, None) }.ok()?;
    Some(until_zero(&name)).filter(|n| !n.is_empty())
}

fn until_zero(units: &[u16]) -> String {
    String::from_utf16_lossy(units.split(|c| *c == 0).next().unwrap_or(&[]))
}

/// Such as `en-CA`.
pub fn host_locale() -> String {
    let mut name = [0u16; 85];
    unsafe { GetUserDefaultLocaleName(&mut name) };
    let name = until_zero(&name);
    // Setup knows language-region pairs; anything longer, such as `en-US-u-ca-japanese`, would stop it.
    name.split('-').take(2).collect::<Vec<_>>().join("-")
}

/// Such as `Eastern Standard Time`, whatever the season.
pub fn host_time_zone() -> String {
    let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
    unsafe { GetDynamicTimeZoneInformation(&mut zone) };
    until_zero(&zone.TimeZoneKeyName)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_names_are_derived_from_windows_ones() {
        assert_eq!(linux_name("Jane.Doe"), "janedoe");
        assert_eq!(linux_name("9 Lives"), "lives");
    }

    #[test]
    fn suggested_names_are_recognized() {
        let guest = catalog::guest("alpine-arm64", Arch::Aarch64);
        assert!(Wizard::is_suggestion("Alpine Linux ARM64", guest));
        assert!(Wizard::is_suggestion("Alpine Linux ARM64 (2)", guest));
        assert!(!Wizard::is_suggestion("Alpine Linux ARM64 router", guest));
    }

    #[test]
    fn regional_settings_have_the_expected_form() {
        let locale = host_locale();
        assert!(locale.len() >= 2 && locale.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{locale}");
        assert!(!host_time_zone().is_empty());
    }
}
