//! Turns a [`VmConfig`] into a QEMU command line. Pure, so every mapping is unit tested.

use std::path::{Path, PathBuf};

use crate::catalog::{self, Family, Usb};
use crate::host::{Accel, Qemu};
use crate::model::{
    Adapter, Arch, Disk, DiskBus, DriveKind, Firmware, Media, Network, NicModel, SerialTarget, VmConfig,
};
use crate::prefs::{Networks, Subnet};

/// Socket files for one VM. The directory is short because `sockaddr_un` holds 107 bytes.
#[derive(Debug, Clone)]
pub struct Sockets {
    dir: PathBuf,
    key: String,
}

impl Sockets {
    pub fn new(dir: &Path, id: uuid::Uuid) -> Self {
        Self { dir: dir.to_owned(), key: id.simple().to_string()[..12].to_owned() }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{}.{name}", self.key))
    }

    pub fn monitor(&self) -> PathBuf {
        self.path("qmp")
    }

    pub fn display(&self) -> PathBuf {
        self.path("vnc")
    }

    /// QEMU's own guest agent, preinstalled by many Linux distributions.
    pub fn agent(&self) -> PathBuf {
        self.path("qga")
    }

    /// EmuPilot Tools.
    pub fn tools(&self) -> PathBuf {
        self.path("ftt")
    }

    pub fn state(&self) -> PathBuf {
        self.path("mig")
    }

    /// Reads and writes device registers, via the hardware monitor.
    pub fn probe(&self) -> PathBuf {
        self.path("probe")
    }

    /// QEMU's server for debuggers.
    pub fn debugger(&self) -> PathBuf {
        self.path("gdb")
    }

    pub fn remove_all(&self) {
        let channels = [self.monitor(), self.display(), self.agent(), self.tools(), self.state()];
        for path in channels.into_iter().chain([self.probe(), self.debugger()]) {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub fn lan_socket(dir: &Path, segment: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(segment.to_lowercase().as_bytes());
    dir.join(format!("lan-{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3]))
}

pub struct PlanInput<'a> {
    pub config: &'a VmConfig,
    pub qemu: &'a Qemu,
    pub accel: Accel,
    pub sockets: &'a Sockets,
    pub run_dir: &'a Path,
    pub networks: &'a Networks,
    /// Where sound goes, see [`crate::host::audio`].
    pub audio: &'a str,
    /// NVRAM image, relative to the VM folder.
    pub nvram: Option<&'a str>,
    /// Unattended-setup volume to attach as a removable drive.
    pub seed: Option<&'a str>,
    /// Wait for saved state on [`Sockets::state`] instead of booting.
    pub restore: bool,
    pub enter_firmware: bool,
}

/// Device id QMP uses to change the medium of a drive.
pub fn drive_device(id: &str) -> String {
    format!("{id}-dev")
}

/// The second face of a drive in Windows on ARM. The firmware cannot start from SATA discs, and Windows Setup
/// has no driver for the VirtIO controller the firmware can start from. So the disc is in both: the firmware
/// only sees this one, and Windows Setup only the other. Installed drivers make both visible, which is why this
/// one is unplugged once Windows runs.
pub fn cdrom_twin(id: &str) -> String {
    format!("{id}-boot-dev")
}

fn is_windows_on_arm(config: &VmConfig) -> bool {
    config.arch == Arch::Aarch64 && catalog::guest(&config.guest, config.arch).family == Family::Windows
}

/// Systems without a driver for the USB 3 controller get the two that came before it.
fn has_old_usb(config: &VmConfig) -> bool {
    config.arch == Arch::X86_64 && catalog::guest(&config.guest, config.arch).usb != Usb::Three
}

/// Where USB mice and keyboards are plugged in.
pub fn input_port(config: &VmConfig) -> &'static str {
    if has_old_usb(config) { "uhci.0" } else { "xhci.0" }
}

/// Where USB drives are plugged in. QEMU loses the end of a transfer now and then when a fast guest uses its
/// USB 3 controller (dev-storage.c reports the data before it is ready for the status). Windows waits ten
/// seconds each time. The USB 2 controller is slower but has no such gap.
pub fn drive_port(config: &VmConfig) -> &'static str {
    if is_windows_on_arm(config) || has_old_usb(config) { "ehci.0" } else { "xhci.0" }
}

/// QEMU's translation cache is in addition to guest RAM. Keep it small for small guests.
pub fn translation_cache_mib(memory_mib: u64) -> u64 {
    (memory_mib / 8).clamp(64, if cfg!(target_os = "android") { 128 } else { 512 })
}

/// Whether QEMU can restart the guest without starting over itself. On ARM it cannot under WHPX (seen with
/// 11.1.0): processors other than the one that asked keep their old state or keep running, and Windows hangs.
pub fn restarts_in_place(accel: Accel, arch: Arch) -> bool {
    !(accel == Accel::Whpx && arch == Arch::Aarch64)
}

pub fn effective_adapter(config: &VmConfig) -> Adapter {
    match config.display.adapter {
        Adapter::Auto => catalog::guest(&config.guest, config.arch).adapter,
        chosen => chosen,
    }
}

/// Commas separate QEMU suboptions; a literal comma is written twice.
fn esc(value: &str) -> String {
    value.replace(',', ",,")
}

fn path_arg(path: &Path) -> String {
    file_arg(&path.to_string_lossy())
}

fn file_arg(file: &str) -> String {
    #[cfg(windows)]
    return esc(&file.replace('\\', "/"));
    #[cfg(unix)]
    esc(file)
}

struct Args(Vec<String>);

impl Args {
    fn add(&mut self, flag: &str, value: impl Into<String>) {
        self.0.push(flag.to_owned());
        self.0.push(value.into());
    }

    fn device(&mut self, value: impl Into<String>) {
        self.add("-device", value);
    }
}

pub fn command_line(input: &PlanInput) -> Vec<String> {
    let c = input.config;
    let guest = catalog::guest(&c.guest, c.arch);
    let arm = c.arch == Arch::Aarch64;
    let windows = guest.family == Family::Windows;
    let old_pc = c.is_old_pc();
    let mut a = Args(vec!["-nodefaults".into(), "-no-user-config".into()]);

    a.add("-name", format!("guest={},debug-threads=on", esc(&c.name)));
    a.add("-uuid", c.id.to_string());
    let all_levels = c.options.board.all_levels && input.accel == Accel::Tcg;
    let machine = match (c.arch, c.firmware) {
        (Arch::Aarch64, _) if all_levels => "virt,gic-version=3,virtualization=on,secure=on",
        (Arch::Aarch64, _) => "virt,gic-version=3",
        (Arch::X86_64, _) if old_pc => "pc,vmport=off",
        (Arch::X86_64, Firmware::UefiSecure) => "q35,smm=on,vmport=off",
        (Arch::X86_64, _) => "q35,vmport=off",
    };
    // Old and small systems beep.
    let speaker = if c.sound && c.arch == Arch::X86_64 { ",pcspk-audiodev=snd0" } else { "" };
    a.add("-M", format!("{machine}{speaker}"));
    let tcg = format!("tcg,thread=multi,tb-size={}", translation_cache_mib(c.memory_mib));
    a.add(
        "-accel",
        match input.accel {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Accel::Kvm => "kvm",
            #[cfg(target_os = "macos")]
            Accel::Hvf => "hvf",
            Accel::Whpx => "whpx",
            Accel::Tcg => &tcg,
        },
    );
    a.add(
        "-cpu",
        match (input.accel, c.arch) {
            (Accel::Tcg, _) if guest.processor.is_some() => guest.processor.unwrap(),
            // Architected pointer authentication is very slow to emulate.
            (Accel::Tcg, Arch::Aarch64) => "max,pauth-impdef=on",
            // Several operating systems mishandle 5-level paging on emulated CPUs.
            (Accel::Tcg, Arch::X86_64) => "max,la57=off",
            _ => "host",
        },
    );
    a.add("-smp", format!("{},sockets={},cores={},threads=1", c.cpu.total(), c.cpu.sockets, c.cpu.cores));
    a.add("-m", format!("{}M", c.memory_mib));
    a.add(
        "-rtc",
        match (windows, arm) {
            (true, true) => "base=localtime",
            (true, false) => "base=localtime,driftfix=slew",
            _ if guest.old_pc => "base=localtime",
            _ => "base=utc",
        },
    );

    if !restarts_in_place(input.accel, c.arch) {
        a.0.push("-no-reboot".into());
    }
    firmware(&mut a, input);
    board(&mut a, c);
    if input.enter_firmware {
        a.add("-boot", "menu=on,splash-time=5000");
    }

    let usb_drives = (input.seed.is_some() && windows) || c.disks.iter().any(|d| d.bus == DiskBus::Usb);
    let inputs = input_port(c);
    if c.usb || usb_drives || c.nics.iter().any(|n| n.model == NicModel::UsbNet) {
        a.device(if inputs == "xhci.0" { "qemu-xhci,id=xhci,p2=15,p3=15" } else { "piix3-usb-uhci,id=uhci" });
    }
    if (c.usb || usb_drives) && drive_port(c) == "ehci.0" {
        a.device("usb-ehci,id=ehci");
    }
    if c.usb {
        // Older systems find the keyboard that every PC has without a driver, already while they are installed.
        if inputs == "xhci.0" {
            a.device("usb-kbd,bus=xhci.0");
        }
        a.device(format!("usb-tablet,bus={inputs}"));
    }

    storage(&mut a, input);
    network(&mut a, input);
    display(&mut a, input);

    if c.sound {
        a.add("-audiodev", format!("{},id=snd0", input.audio));
        if old_pc {
            a.device("AC97,audiodev=snd0");
            a.device("sb16,audiodev=snd0");
        } else {
            a.device("intel-hda,id=hda0");
            a.device("hda-duplex,bus=hda0.0,audiodev=snd0");
        }
    }
    for port in &c.serial_ports {
        let backend = match &port.target {
            SerialTarget::File(path) => format!("file,id={},path={},append=on", port.id, file_arg(path)),
            SerialTarget::Tcp(number) => {
                format!("socket,id={},host=127.0.0.1,port={number},server=on,wait=off,telnet=on", port.id)
            }
        };
        a.add("-chardev", backend);
        // Reaches the board's own UART on ARM and COM1..4 on x86.
        a.add("-serial", format!("chardev:{}", port.id));
    }

    // Neither agent exists for systems this old, and Windows would ask for drivers.
    if !guest.old_pc {
        a.device("virtio-serial-pci,id=ports");
        let mut port = |id: &str, socket: &Path, name: &str| {
            a.add("-chardev", format!("socket,id={id},path={},server=on,wait=off", path_arg(socket)));
            a.device(format!("virtserialport,bus=ports.0,chardev={id},id={id}-port,name={name}"));
        };
        port("qga", &input.sockets.agent(), "org.qemu.guest_agent.0");
        port("tools", &input.sockets.tools(), emupilot_tools_proto::PORT_NAME);
        if !windows {
            a.device("virtio-rng-pci");
        }
    }

    a.add("-qmp", format!("unix:{},server=on,wait=off", path_arg(&input.sockets.monitor())));
    if input.restore {
        a.add("-incoming", format!("unix:{}", path_arg(&input.sockets.state())));
    }
    a.0.extend(c.options.extra_args.iter().cloned());
    a.0
}

fn board(a: &mut Args, c: &VmConfig) {
    let board = &c.options.board;
    if !board.identity.is_empty() {
        // The rest of the structure would be lost otherwise.
        let fields = board.identity.iter().map(|(field, value)| format!(",{field}={}", esc(value)));
        a.add("-smbios", format!("type=1,uuid={}{}", c.id, fields.collect::<String>()));
    }
    for table in &board.acpi_tables {
        a.add("-acpitable", format!("file={}", file_arg(table)));
    }
    for (name, file) in &board.config_files {
        a.add("-fw_cfg", format!("name={},file={}", esc(name), file_arg(file)));
    }
}

fn firmware(a: &mut Args, input: &PlanInput) {
    if let (Some(own), Firmware::Bios) = (&input.config.options.board.firmware, input.config.firmware) {
        return a.add("-bios", own);
    }
    let code = match (input.config.arch, input.config.firmware) {
        (_, Firmware::Bios) => return,
        (Arch::Aarch64, _) => "edk2-aarch64-code.fd",
        (Arch::X86_64, Firmware::Uefi) => "edk2-x86_64-code.fd",
        (Arch::X86_64, Firmware::UefiSecure) => {
            a.add("-global", "driver=cfi.pflash01,property=secure,value=on");
            "edk2-x86_64-secure-code.fd"
        }
    };
    let code = match &input.config.options.board.firmware {
        Some(own) => file_arg(own),
        None => path_arg(&input.qemu.share(code)),
    };
    a.add("-drive", format!("if=pflash,unit=0,format=raw,readonly=on,file={code}"));
    if let Some(nvram) = input.nvram {
        a.add("-drive", format!("if=pflash,unit=1,format=qcow2,file={}", file_arg(nvram)));
    }
}

fn storage(a: &mut Args, input: &PlanInput) {
    let c = input.config;
    // Suspended guests are resumed without the twins, see `cdrom_twin`.
    let twins = is_windows_on_arm(c) && !input.restore;
    let old_pc = c.is_old_pc();
    let sata_discs = (c.arch == Arch::X86_64 && !old_pc) || is_windows_on_arm(c);
    let discs = c.drives.iter().any(|d| d.kind == DriveKind::Disc);
    if c.disks.iter().any(|d| d.bus == DiskBus::Sata) || (discs && sata_discs) {
        a.device("ich9-ahci,id=sata");
    }
    if c.disks.iter().any(|d| d.bus == DiskBus::Scsi) || (discs && c.arch == Arch::Aarch64) {
        a.device("virtio-scsi-pci,id=scsi");
    }
    if c.disks.iter().any(|d| d.bus == DiskBus::Virtio) {
        // Disk work off the main loop keeps the screen and input smooth, and is faster too.
        a.add("-object", "iothread,id=disks");
    }

    let mut boot = 1;
    let mut sata = 0;
    // Both channels of the old PC, each with room for two. Disks come first, and discs start on the second
    // channel, which is where systems expect them.
    let mut ide = vec![(0, 0), (0, 1), (1, 0), (1, 1)];
    for disk in &c.disks {
        let id = &disk.id;
        a.add(
            "-drive",
            format!("if=none,id={id},format={},file={},discard=unmap", image_format(disk), file_arg(&disk.file)),
        );
        let tail = format!("drive={id},serial={}{id},bootindex={boot}", &c.id.simple().to_string()[..8]);
        a.device(match disk.bus {
            DiskBus::Nvme => format!("nvme,{tail}"),
            DiskBus::Virtio => format!("virtio-blk-pci,iothread=disks,{tail}"),
            DiskBus::Scsi => format!("scsi-hd,bus=scsi.0,{tail}"),
            DiskBus::Usb => format!("usb-storage,bus={},{tail}", drive_port(c)),
            DiskBus::Sata => {
                sata += 1;
                format!("ide-hd,bus=sata.{},{tail}", sata - 1)
            }
            DiskBus::Ide => {
                let (channel, unit) = if ide.is_empty() { (1, 1) } else { ide.remove(0) };
                format!("ide-hd,bus=ide.{channel},unit={unit},{tail}")
            }
        });
        boot += 1;
    }

    let mut floppies = 0;
    for cd in &c.drives {
        let id = &cd.id;
        let file = match &cd.media {
            _ if !cd.connect_at_power_on => String::new(),
            Media::None => String::new(),
            // Said outright, because a file that claims to be another format could refer to any file here.
            Media::Image(path) => format!(",format=raw,file={}", file_arg(path)),
            Media::HostDrive(letter) => format!(",format=raw,file={}", host_drive(letter)),
        };
        if cd.kind == DriveKind::Floppy {
            if floppies == 0 {
                if !old_pc {
                    a.device("isa-fdc");
                }
                a.add("-global", "isa-fdc.bootindexA=0");
            }
            a.add("-drive", format!("if=none,id={id}{file}"));
            a.device(format!("floppy,unit={floppies},drive={id},id={}", drive_device(id)));
            floppies += 1;
            continue;
        }
        a.add("-drive", format!("if=none,id={id},media=cdrom,readonly=on{file}"));
        let device = drive_device(id);
        if sata_discs {
            let order = if is_windows_on_arm(c) { String::new() } else { format!(",bootindex={boot}") };
            a.device(format!("ide-cd,bus=sata.{sata},drive={id},id={device}{order}"));
            sata += 1;
        } else if old_pc {
            let second = ide.iter().position(|(channel, _)| *channel == 1).unwrap_or(0);
            let (channel, unit) = if ide.is_empty() { (1, 1) } else { ide.remove(second) };
            a.device(format!("ide-cd,bus=ide.{channel},unit={unit},drive={id},id={device},bootindex={boot}"));
        } else {
            a.device(format!("scsi-cd,bus=scsi.0,drive={id},id={device},bootindex={boot}"));
        }
        if twins {
            a.add("-drive", format!("if=none,id={id}-boot,media=cdrom,readonly=on{file}"));
            a.device(format!("scsi-cd,bus=scsi.0,drive={id}-boot,id={},bootindex={boot}", cdrom_twin(id)));
        }
        boot += 1;
    }

    if let Some(seed) = input.seed {
        a.add("-drive", format!("if=none,id=seed,format=raw,file={}", file_arg(seed)));
        // Windows Setup has no driver for VirtIO, and the kernels made for clouds have none for USB.
        a.device(match catalog::guest(&c.guest, c.arch).family {
            Family::Windows => format!("usb-storage,bus={},drive=seed,removable=on", drive_port(c)),
            _ => "virtio-blk-pci,drive=seed".to_owned(),
        });
    }
}

/// `D:` as the raw device path QEMU opens optical drives through.
pub fn host_drive(letter: &str) -> String {
    format!("//./{}", letter.trim_end_matches(['\\', '/']))
}

pub fn image_format(disk: &Disk) -> &'static str {
    match Path::new(&disk.file).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("raw" | "img") => "raw",
        Some("vmdk") => "vmdk",
        Some("vhdx") => "vhdx",
        Some("vdi") => "vdi",
        _ => "qcow2",
    }
}

fn network(a: &mut Args, input: &PlanInput) {
    let usb_net = format!("usb-net,bus={}", input_port(input.config));
    let first = 1 + input.config.disks.len() + input.config.drives.len();
    let mut nics: Vec<_> = (first..).zip(&input.config.nics).collect();
    // QEMU takes the adapter on the ISA bus for a second one of another if it comes after an NE2000 for PCI, and
    // does not start then. Each keeps its place in the order to boot from.
    nics.sort_by_key(|(_, nic)| !nic.model.is_isa());
    for (boot, nic) in nics {
        let id = &nic.id;
        let user = |net: &Subnet, restrict: bool| {
            let mut s = format!("user,id={id},net={},dhcpstart={}", net.cidr(), net.dhcp_start());
            if restrict {
                s.push_str(",restrict=on");
            }
            for f in &nic.forwards {
                let ip = if f.host_ip.is_empty() { "127.0.0.1" } else { &f.host_ip };
                let protocol = if f.udp { "udp" } else { "tcp" };
                s.push_str(&format!(",hostfwd={protocol}:{ip}:{}-:{}", f.host_port, f.guest_port));
            }
            s
        };
        a.add(
            "-netdev",
            match &nic.network {
                Network::Nat => user(&input.networks.nat, false),
                Network::HostOnly => user(&input.networks.host_only, true),
                #[cfg(target_os = "macos")]
                Network::Bridged(name)
                    if name.starts_with("en") && name.len() > 2 && name[2..].bytes().all(|b| b.is_ascii_digit()) =>
                {
                    format!("vmnet-bridged,id={id},ifname={name}")
                }
                Network::Bridged(tap) => {
                    let scripts = if cfg!(target_os = "linux") { ",script=no,downscript=no" } else { "" };
                    format!("tap,id={id},ifname={}{scripts}", esc(tap))
                }
                Network::LanSegment(name) => format!(
                    "stream,id={id},server=off,reconnect-ms=1000,addr.type=unix,addr.path={}",
                    path_arg(&lan_socket(input.run_dir, name))
                ),
            },
        );
        let (device, extra) = match nic.model {
            NicModel::UsbNet => (usb_net.as_str(), String::new()),
            // Nothing tells a system where a device on this bus is, so it is where drivers look first.
            model if model.is_isa() => (
                model.device(),
                format!(",iobase={:#x},irq={},bootindex={boot}", NicModel::ISA_PORT, NicModel::ISA_IRQ),
            ),
            model => (model.device(), format!(",bootindex={boot}")),
        };
        a.device(format!("{device},netdev={id},mac={},id={id}-dev{extra}", nic.mac));
    }
}

/// Whether the display adapter draws into memory that QEMU can share with us.
pub fn shares_screen(c: &VmConfig) -> bool {
    cfg!(windows) && effective_adapter(c) == Adapter::Virtio
}

fn display(a: &mut Args, input: &PlanInput) {
    let c = input.config;
    let size = format!("xres={},yres={}", c.display.width, c.display.height);
    a.device(match (effective_adapter(c), c.arch) {
        (Adapter::Ramfb, _) => "ramfb".to_owned(),
        (Adapter::Vga, _) => format!("VGA,vgamem_mb=64,{size}"),
        (Adapter::VmwareSvga, _) => "vmware-svga,vgamem_mb=64".to_owned(),
        (Adapter::Cirrus, _) => "cirrus-vga".to_owned(),
        (_, Arch::Aarch64) => format!("virtio-gpu-pci,{size}"),
        (_, Arch::X86_64) => format!("virtio-vga,{size}"),
    });
    a.add("-display", if shares_screen(c) { "dbus,p2p=yes" } else { "none" });
    a.add("-vnc", format!("unix:{}", path_arg(&input.sockets.display())));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaDrive, PortForward, SerialPort, fixtures::sample};

    fn plan_with(config: &VmConfig, accel: Accel, tweak: impl FnOnce(&mut PlanInput)) -> String {
        let qemu = Qemu { dir: PathBuf::from(r"C:/Program Files/qemu"), version: (11, 1, 0) };
        let sockets = Sockets::new(Path::new(r"C:/run"), config.id);
        let networks = Networks::default();
        let mut input = PlanInput {
            config,
            qemu: &qemu,
            accel,
            sockets: &sockets,
            run_dir: Path::new(r"C:/run"),
            networks: &networks,
            audio: "dsound",
            nvram: Some("nvram.qcow2"),
            seed: None,
            restore: false,
            enter_firmware: false,
        };
        tweak(&mut input);
        command_line(&input).join(" ")
    }

    fn plan(config: &VmConfig, accel: Accel) -> String {
        plan_with(config, accel, |_| {})
    }

    fn assert_has(line: &str, needle: &str) {
        assert!(line.contains(needle), "missing {needle:?} in\n{line}");
    }

    #[test]
    fn accelerated_arm_linux() {
        let mut c = sample();
        c.disks[0].bus = DiskBus::Virtio;
        let line = plan(&c, Accel::Whpx);
        assert_has(&line, "-M virt,gic-version=3 -accel whpx -cpu host -smp 4,sockets=1,cores=4,threads=1 -m 4096M");
        let share = if cfg!(windows) { "share" } else { "../share/qemu" };
        assert_has(&line, &format!("readonly=on,file=C:/Program Files/qemu/{share}/edk2-aarch64-code.fd"));
        assert_has(&line, "if=pflash,unit=1,format=qcow2,file=nvram.qcow2");
        assert_has(&line, "-object iothread,id=disks");
        assert_has(&line, "virtio-blk-pci,iothread=disks,drive=disk0,serial=00000000disk0,bootindex=1");
        assert_has(&line, "virtio-scsi-pci,id=scsi");
        assert_has(&line, "scsi-cd,bus=scsi.0,drive=cd0,id=cd0-dev,bootindex=2");
        assert_has(&line, "virtio-gpu-pci,xres=1280,yres=800");
        let backend = if cfg!(windows) { "dbus,p2p=yes" } else { "none" };
        assert_has(&line, &format!("-display {backend} -vnc unix:C:/run/000000000000.vnc"));
        assert_has(&line, "chardev=tools,id=tools-port,name=com.forresttechnologies.tools.0");
        assert!(!line.contains("ahci") && !line.contains("ehci") && !line.contains("cd0-boot"));
    }

    #[test]
    fn emulated_x86_with_secure_boot() {
        let mut c = sample();
        c.arch = Arch::X86_64;
        c.guest = "windows11-x64".into();
        c.firmware = Firmware::UefiSecure;
        c.disks[0].bus = DiskBus::Sata;
        let line = plan(&c, Accel::Tcg);
        assert_has(&line, "-M q35,smm=on,vmport=off,pcspk-audiodev=snd0 -accel tcg,thread=multi");
        assert_has(&line, "edk2-x86_64-secure-code.fd");
        assert_has(&line, "ide-hd,bus=sata.0,drive=disk0");
        assert_has(&line, "ide-cd,bus=sata.1,drive=cd0");
        assert_has(&line, "VGA,vgamem_mb=64");
        assert_has(&line, "base=localtime,driftfix=slew");
    }

    #[test]
    fn windows_on_arm_boots_with_a_linear_framebuffer() {
        let mut c = sample();
        c.guest = "windows11-arm64".into();
        let line = plan(&c, Accel::Whpx);
        assert_has(&line, "-device ramfb");
        assert_has(&line, "-rtc base=localtime -");
        assert_has(&line, "nvme,drive=disk0");
        assert!(!line.contains("iothread"));
    }

    #[test]
    fn windows_on_arm_gets_discs_for_the_firmware_and_for_setup() {
        let mut c = sample();
        c.guest = "windows11-arm64".into();
        c.drives[0].media = Media::Image("C:/w.iso".into());
        let line = plan_with(&c, Accel::Whpx, |i| i.seed = Some("seed.img"));
        assert_has(&line, "-drive if=none,id=cd0,media=cdrom,readonly=on,format=raw,file=C:/w.iso");
        assert_has(&line, "ide-cd,bus=sata.0,drive=cd0,id=cd0-dev -");
        assert_has(&line, "-drive if=none,id=cd0-boot,media=cdrom,readonly=on,format=raw,file=C:/w.iso");
        assert_has(&line, "scsi-cd,bus=scsi.0,drive=cd0-boot,id=cd0-boot-dev,bootindex=2");
        assert_has(&line, "usb-storage,bus=ehci.0,drive=seed");
        assert!(!plan_with(&c, Accel::Tcg, |i| i.restore = true).contains("cd0-boot"));
    }

    #[test]
    fn commas_in_names_and_paths_cannot_inject_options() {
        let mut c = sample();
        c.name = "a,process=evil".into();
        c.disks[0].file = "a,readonly=on.qcow2".into();
        let line = plan(&c, Accel::Whpx);
        assert_has(&line, "guest=a,,process=evil,debug-threads=on");
        assert_has(&line, "file=a,,readonly=on.qcow2,discard=unmap");
    }

    #[test]
    fn networks_map_to_backends() {
        let forward = |udp, host_ip: &str, host_port, guest_port| PortForward {
            udp,
            host_ip: host_ip.into(),
            host_port,
            guest_port,
            description: String::new(),
        };
        let mut c = sample();
        c.nics[0].forwards = vec![forward(false, "", 2222, 22), forward(true, "0.0.0.0", 53, 53)];
        let line = plan(&c, Accel::Whpx);
        assert_has(&line, "hostfwd=tcp:127.0.0.1:2222-:22,hostfwd=udp:0.0.0.0:53-:53");
        c.nics[0].network = Network::HostOnly;
        assert_has(&plan(&c, Accel::Whpx), ",restrict=on");
        c.nics[0].network = Network::Bridged("My TAP".into());
        assert_has(&plan(&c, Accel::Whpx), "tap,id=net0,ifname=My TAP");
        c.nics[0].network = Network::Bridged("en0".into());
        let backend = if cfg!(target_os = "macos") { "vmnet-bridged" } else { "tap" };
        assert_has(&plan(&c, Accel::Whpx), &format!("{backend},id=net0,ifname=en0"));
        c.nics[0].network = Network::LanSegment("Lab".into());
        assert_has(
            &plan(&c, Accel::Whpx),
            "stream,id=net0,server=off,reconnect-ms=1000,addr.type=unix,addr.path=C:/run/lan-",
        );
    }

    #[test]
    fn every_adapter_is_a_device_of_qemu() {
        let mut c = sample();
        c.arch = Arch::X86_64;
        for (model, device) in [
            (NicModel::Virtio, "virtio-net-pci,netdev=net0,mac="),
            (NicModel::Igb, "igb,netdev=net0,mac="),
            (NicModel::I82545em, "e1000-82545em,netdev=net0,mac="),
            (NicModel::I82559er, "i82559er,netdev=net0,mac="),
            (NicModel::Tulip, "tulip,netdev=net0,mac="),
            (NicModel::Ne2kPci, "ne2k_pci,netdev=net0,mac="),
            (NicModel::Ne2kIsa, "ne2k_isa,netdev=net0,mac="),
        ] {
            c.nics[0].model = model;
            assert_has(&plan(&c, Accel::Tcg), &format!("-device {device}"));
        }
        assert_has(&plan(&c, Accel::Tcg), "id=net0-dev,iobase=0x300,irq=10,bootindex=");
        c.nics[0].model = NicModel::UsbNet;
        let line = plan(&c, Accel::Tcg);
        assert_has(&line, "-device usb-net,bus=");
        assert!(!line.contains("net0-dev,bootindex"), "{line}");
        // The one on the ISA bus comes first, whichever was added first. QEMU does not start otherwise.
        c.nics[0].model = NicModel::Ne2kPci;
        let mut second = c.nics[0].clone();
        (second.id, second.model) = ("net1".into(), NicModel::Ne2kIsa);
        c.nics.push(second);
        let line = plan(&c, Accel::Tcg);
        assert!(line.find("-device ne2k_isa").unwrap() < line.find("-device ne2k_pci").unwrap(), "{line}");
    }

    #[test]
    fn lan_segment_names_ignore_case() {
        let dir = Path::new("x");
        assert_eq!(lan_socket(dir, "Lab"), lan_socket(dir, "lab"));
        assert_ne!(lan_socket(dir, "lab"), lan_socket(dir, "lab2"));
    }

    #[test]
    fn disconnected_media_is_not_opened() {
        let mut c = sample();
        c.drives[0].media = Media::Image(r"C:/iso/a.iso".into());
        assert_has(&plan(&c, Accel::Whpx), "readonly=on,format=raw,file=C:/iso/a.iso");
        c.drives[0].connect_at_power_on = false;
        assert!(!plan(&c, Accel::Whpx).contains("a.iso"));
        c.drives[0].connect_at_power_on = true;
        c.drives[0].media = Media::HostDrive("D:".into());
        assert_has(&plan(&c, Accel::Whpx), "format=raw,file=//./D:");
    }

    #[test]
    fn optional_devices_and_modes() {
        let mut c = sample();
        c.sound = false;
        c.serial_ports.push(SerialPort { id: "serial0".into(), target: SerialTarget::File(r"C:/out.txt".into()) });
        c.options.extra_args = vec!["-global".into(), "a.b=c".into()];
        let line = plan_with(&c, Accel::Tcg, |i| {
            i.restore = true;
            i.enter_firmware = true;
            i.seed = Some("seed.img");
        });
        assert!(!line.contains("hda"));
        assert_has(&line, "-serial chardev:serial0");
        assert_has(&line, "-incoming unix:C:/run/000000000000.mig");
        assert_has(&line, "-boot menu=on");
        assert_has(&line, "virtio-blk-pci,drive=seed");
        assert!(line.ends_with("-global a.b=c"));
    }

    #[test]
    fn boards_can_be_changed() {
        let mut config = sample();
        let board = &mut config.options.board;
        board.firmware = Some("my, firmware.fd".into());
        board.identity.insert("product".into(), "Test, 1".into());
        board.config_files.insert("opt/org.test/x".into(), "x.bin".into());
        board.all_levels = true;
        assert!(config.problems().is_empty(), "{:?}", config.problems());
        let line = plan(&config, Accel::Tcg);
        assert_has(&line, "readonly=on,file=my,, firmware.fd");
        assert_has(&line, "product=Test,, 1");
        assert_has(&line, "-fw_cfg name=opt/org.test/x,file=x.bin");
        assert_has(&line, "virtualization=on,secure=on");
        assert!(!plan(&config, Accel::Whpx).contains("secure=on"));

        config.options.board.firmware = Some("../other/firmware.fd".into());
        config.options.board.identity.insert("colour".into(), "red".into());
        config.options.board.acpi_tables.push("t.aml".into());
        assert_eq!(config.problems().len(), 3, "{:?}", config.problems());
    }

    #[test]
    fn guests_from_before_usb_3_get_the_older_controllers() {
        let mut c = sample();
        c.arch = Arch::X86_64;
        c.guest = "windows7-x64".into();
        c.firmware = Firmware::Bios;
        let line = plan(&c, Accel::Tcg);
        assert_has(&line, "-M q35");
        assert_has(&line, "piix3-usb-uhci,id=uhci -device usb-ehci,id=ehci -device usb-tablet,bus=uhci.0");
        assert!(!line.contains("xhci") && !line.contains("pflash") && !line.contains("virtio-rng"));
        c.usb = false;
        assert!(!plan(&c, Accel::Tcg).contains("usb"));
    }

    #[test]
    fn hobby_systems_get_a_pc_of_the_nineties() {
        let mut c = sample();
        c.arch = Arch::X86_64;
        c.guest = "templeos".into();
        c.firmware = Firmware::Bios;
        c.options.board.old_pc = true;
        c.usb = false;
        c.disks[0].bus = DiskBus::Ide;
        c.nics[0].model = NicModel::Pcnet;
        c.drives.push(MediaDrive::floppy("floppy0", Media::Image("C:/a.img".into())));
        let line = plan(&c, Accel::Tcg);
        assert_has(&line, "-M pc,vmport=off,pcspk-audiodev=snd0 -accel tcg");
        assert_has(&line, "ide-hd,bus=ide.0,unit=0,drive=disk0");
        assert_has(&line, "ide-cd,bus=ide.1,unit=0,drive=cd0,id=cd0-dev,bootindex=2");
        assert_has(&line, "-global isa-fdc.bootindexA=0 -drive if=none,id=floppy0,format=raw,file=C:/a.img");
        assert_has(&line, "floppy,unit=0,drive=floppy0,id=floppy0-dev");
        assert_has(&line, "-device pcnet,netdev=net0");
        assert_has(&line, "-device AC97,audiodev=snd0 -device sb16,audiodev=snd0");
        assert_has(&line, "-rtc base=localtime -");
        assert!(
            !line.contains("virt")
                && !line.contains("usb")
                && !line.contains("ahci")
                && !line.contains("-device isa-fdc")
        );

        // A second disc takes the free places in between.
        c.drives.insert(1, MediaDrive::disc("cd1", Media::None));
        c.disks.push(Disk { id: "disk1".into(), ..c.disks[0].clone() });
        let line = plan(&c, Accel::Tcg);
        assert_has(&line, "ide-hd,bus=ide.0,unit=1,drive=disk1");
        assert_has(&line, "ide-cd,bus=ide.1,unit=1,drive=cd1");
    }
}

#[cfg(all(test, unix))]
mod local_tests {
    use super::*;
    use crate::{
        display::{Display, Route},
        image::Images,
        model::fixtures::sample,
        qmp::Qmp,
    };
    use serde_json::Value;
    use std::{
        fs,
        os::unix::fs::DirBuilderExt,
        process::{Child, Command},
        time::{Duration, Instant},
    };

    struct Lab(PathBuf, Option<Child>);
    impl Drop for Lab {
        fn drop(&mut self) {
            if let Some(child) = self.1.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[ignore = "requires local qemu-system-aarch64, qemu-img and ARM UEFI"]
    fn local_arm64_machine() -> anyhow::Result<()> {
        let path = std::env::temp_dir().join(format!("ep-{}", uuid::Uuid::new_v4().simple()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let mut lab = Lab(path, None);
        let qemu = Qemu::locate(std::env::var_os("EMUPILOT_QEMU_BIN").as_deref().map(Path::new))?;
        let mut vm = sample();
        let iso = std::env::var("EMUPILOT_TEST_ISO").ok();
        vm.memory_mib = 512;
        vm.cpu.cores = 1;
        vm.sound = false;
        vm.nics.clear();
        if let Some(path) = &iso {
            vm.guest = "alpine-arm64".into();
            vm.disks[0].bus = DiskBus::Virtio;
            vm.display.width = 1024;
            vm.display.height = 768;
            vm.cpu.cores = 2;
            vm.memory_mib = 1024;
            vm.drives[0] = crate::model::MediaDrive::disc("cd0", Media::Image(path.clone()));
        }
        vm.serial_ports
            .push(crate::model::SerialPort { id: "serial0".into(), target: SerialTarget::File("uefi.log".into()) });
        vm.options.board.firmware = std::env::var("EMUPILOT_ARM_UEFI").ok();
        let images = Images { qemu: &qemu, folder: &lab.0 };
        let disk = &vm.disks[0].file;
        images.create(disk, 64 << 20, false)?;
        assert_eq!(images.info(disk)?.virtual_size, 64 << 20);
        let sockets = Sockets::new(&lab.0, vm.id);
        let args = command_line(&PlanInput {
            config: &vm,
            qemu: &qemu,
            accel: Accel::Tcg,
            sockets: &sockets,
            run_dir: &lab.0,
            networks: &Networks::default(),
            audio: "none",
            nvram: None,
            seed: None,
            restore: false,
            enter_firmware: iso.is_none(),
        });
        let child = Command::new(qemu.system_binary(vm.arch)).current_dir(&lab.0).args(args).spawn()?;
        let pid = child.id();
        lab.1 = Some(child);
        let child = std::cell::RefCell::new(lab.1.as_mut().unwrap());
        let qmp = Qmp::connect_retry(
            &sockets.monitor(),
            Duration::from_secs(15),
            || matches!(child.borrow_mut().try_wait(), Ok(None)),
            |_| {},
        )?;
        let display = Display::connect(
            &Route { qmp: &qmp, process: pid, vnc: &sockets.display(), shared_memory: shares_screen(&vm) },
            |_| {},
        )?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let serial = lab.0.join("uefi.log");
        while !fs::read(&serial).is_ok_and(|bytes| {
            bytes.windows(4).any(|chunk| chunk == b"UEFI" || chunk == b"BdsD" || chunk == b"EDK " || chunk == b"Boot")
        }) || !display.with_frame(|f| {
            let pixels = f.read(&crate::display::Area { x: 0, y: 0, w: f.width, h: f.height });
            pixels.windows(2).any(|pair| (pair[0] ^ pair[1]) & 0xffffff != 0)
        }) {
            assert!(Instant::now() < deadline && !display.is_closed(), "no visible firmware output");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(display.size().0 > 0 && display.size().1 > 0);
        if iso.is_some() {
            // Confirm that input traverses the same guest USB keyboard that the mobile console uses.
            let deadline = Instant::now() + Duration::from_secs(180);
            loop {
                std::thread::sleep(Duration::from_secs(5));
                for key in "root\necho emupilot-ok >/dev/ttyAMA0\n".chars() {
                    let name = key.to_string();
                    let label = match key {
                        ' ' => "space",
                        '\n' => "enter",
                        '>' => ".",
                        _ => &name,
                    };
                    let k = crate::keys::find(label).unwrap();
                    if key == '>' {
                        display.key(42, false, true);
                    }
                    display.key(k.scancode, k.extended, true);
                    display.key(k.scancode, k.extended, false);
                    if key == '>' {
                        display.key(42, false, false);
                    }
                    if key == '\n' {
                        std::thread::sleep(Duration::from_millis(1200));
                    }
                }
                if fs::read(&serial)?.windows(11).any(|part| part == b"emupilot-ok") {
                    break;
                }
                assert!(!display.is_closed() && Instant::now() < deadline, "no Alpine console confirmation");
            }
        }
        display.key(1, false, true);
        display.key(1, false, false);
        for (command, running) in [("stop", false), ("cont", true)] {
            qmp.execute(command, Value::Null)?;
            assert_eq!(qmp.execute("query-status", Value::Null)?["running"], running);
        }
        qmp.execute("quit", Value::Null)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.borrow_mut().try_wait()? {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}
