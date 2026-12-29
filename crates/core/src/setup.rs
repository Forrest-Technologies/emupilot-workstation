//! Unattended installation ("Automated setup") and the volume that carries drivers and EmuPilot Tools.
//!
//! Everything is delivered on a small FAT volume attached as a USB drive. Windows Setup looks for
//! `autounattend.xml` on removable drives, cloud-init for a volume labelled `CIDATA`, and Anaconda for one
//! labelled `OEMDRV`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{Cursor, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::catalog::{EasyInstall, Family, Guest};
use crate::host::Qemu;
use crate::iso::Iso;
use crate::library::{NewDisk, NewVm};
use crate::model::{Arch, DiskBus, Firmware};

pub const VIRTIO_ISO_URL: &str =
    "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso";

/// Path below the volume root, with `/` separators, and contents.
pub type Files = Vec<(String, Vec<u8>)>;

#[derive(Debug, Clone, Default)]
pub struct Account {
    pub full_name: String,
    pub user: String,
    pub password: String,
    pub auto_logon: bool,
}

impl Account {
    pub fn check(&self, install: EasyInstall) -> Result<()> {
        let user = self.user.trim();
        if user.is_empty() {
            bail!("Enter a user name.");
        }
        if install == EasyInstall::Windows {
            let reserved = ["administrator", "guest", "system", "none", "defaultaccount"];
            if user.chars().count() > 20 || user.contains(|c: char| c.is_control() || r#""/\[]:;|=,+*?<>@"#.contains(c))
            {
                bail!(
                    "Windows user names have up to 20 characters and cannot contain \" / \\ [ ] : ; | = , + * ? < > @"
                );
            }
            if reserved.contains(&user.to_lowercase().as_str()) || user.ends_with('.') {
                bail!("'{user}' cannot be used as a Windows user name.");
            }
        } else {
            let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
            if user.len() > 32 || !user.starts_with(|c: char| c.is_ascii_lowercase()) || !user.chars().all(valid) {
                bail!("Linux user names use lowercase letters, digits, - and _, and start with a letter.");
            }
            if user == "root" {
                bail!("Choose a user name other than root.");
            }
            if self.password.is_empty() {
                bail!("Linux installations need a password.");
            }
        }
        if self.password.contains(|c: char| c.is_control()) {
            bail!("The password contains characters that cannot be typed.");
        }
        Ok(())
    }
}

/// Everything the unattended installation needs beyond the guest itself.
#[derive(Debug, Clone)]
pub struct Unattended<'a> {
    pub guest: &'a Guest,
    pub firmware: Firmware,
    pub account: &'a Account,
    pub vm_name: &'a str,
    /// Windows edition as named on the disc, such as `Windows 11 Pro`.
    pub edition: &'a str,
    pub product_key: &'a str,
    pub media_label: &'a str,
    /// The host's regional settings carry over.
    pub locale: &'a str,
    pub time_zone: &'a str,
    /// What the disk to install on is connected to.
    pub disk_bus: DiskBus,
    /// The system is installed already and only has to be told about its user.
    pub installed: bool,
    pub ssh_key: &'a str,
}

/// Answers to what an unattended installation asks.
#[derive(Debug, Clone, Default)]
pub struct Answers {
    pub account: Account,
    pub edition: String,
    pub product_key: String,
    pub media_label: String,
    /// Such as `en-CA`.
    pub locale: String,
    /// As Windows names it, such as `Eastern Standard Time`.
    pub time_zone: String,
    /// Public key that may sign in to a system made from an image for clouds.
    pub ssh_key: String,
}

/// Creates a VM, which installs its guest by itself if there are answers. Returns its configuration file.
/// `software` is for Windows guests, which can do without it.
pub fn build(mut vm: NewVm, qemu: &Qemu, answers: Option<&Answers>, software: Option<&Software>) -> Result<PathBuf> {
    if let Some(answers) = answers {
        let extra = match software {
            Some(software) => guest_software(vm.guest, software)?,
            None => Vec::new(),
        };
        if extra.is_empty() && vm.guest.family == Family::Windows && vm.disk_bus == DiskBus::Virtio {
            vm.disk_bus = vm.guest.disk_bus;
        }
        let unattended = Unattended {
            guest: vm.guest,
            firmware: vm.firmware,
            account: &answers.account,
            vm_name: &vm.name,
            edition: &answers.edition,
            product_key: &answers.product_key,
            media_label: &answers.media_label,
            locale: &answers.locale,
            time_zone: &answers.time_zone,
            disk_bus: vm.disk_bus,
            installed: matches!(vm.disk, NewDisk::Copy { .. }),
            ssh_key: &answers.ssh_key,
        };
        vm.setup_volume = Some(unattended.volume(extra)?);
    }
    let file = vm.create(qemu)?;
    if !file.is_file() {
        bail!("'{}' was not written.", file.display());
    }
    Ok(file)
}

/// The best disk type for a new VM. Windows brings no VirtIO driver of its own, so it gets the much faster
/// disks only when Automated setup hands it the driver.
pub fn recommended_bus(guest: &Guest, easy: bool) -> DiskBus {
    if easy && guest.easy_install == EasyInstall::Windows && guest.arch == Arch::Aarch64 {
        DiskBus::Virtio
    } else {
        guest.disk_bus
    }
}

/// Whether this is the label of a disc with Windows to try out, which Microsoft calls `X64FREE` instead of `X64FRE`.
/// It has editions of its own that take no key.
fn is_evaluation(media_label: &str) -> bool {
    media_label.to_ascii_uppercase().split('_').any(|part| part.ends_with("FREE"))
}

/// Editions offered for Windows on this disc, with the setup keys Microsoft publishes for volume clients. They select
/// an edition and do not activate it.
pub fn editions(guest: &Guest, media_label: &str) -> &'static [(&'static str, &'static str)] {
    match guest.id {
        id if is_evaluation(media_label) && !id.contains("server") => &[("Evaluation", "")],
        "windows-server-2025-x64" => &[
            ("Windows Server 2025 Standard (Desktop Experience)", "TVRH6-WHNXV-R9WG3-9XRFY-MY832"),
            ("Windows Server 2025 Datacenter (Desktop Experience)", "D764K-2NDRG-47T6Q-P8T8W-YP6DF"),
        ],
        "windows-server-2022-x64" => &[
            ("Windows Server 2022 Standard (Desktop Experience)", "VDYBN-27WPP-V4HQT-9VMD4-VMK7H"),
            ("Windows Server 2022 Datacenter (Desktop Experience)", "WX4NM-KYWYW-QJJR4-XV3QB-6VM33"),
        ],
        _ => &[
            ("Pro", "W269N-WFGWX-YVC9B-4J6C9-T83GX"),
            ("Home", "TX9XD-98N7V-6WMQ6-BX7FG-H8Q99"),
            ("Education", "NW6C2-QMPVW-D7KKK-3GKT6-VCFB2"),
            ("Enterprise", "NPPR9-FWDCX-D2C8J-H872K-2YT43"),
        ],
    }
}

pub fn is_product_key(key: &str) -> bool {
    let groups: Vec<_> = key.split('-').collect();
    groups.len() == 5 && groups.iter().all(|g| g.len() == 5 && g.bytes().all(|b| b.is_ascii_alphanumeric()))
}

impl Unattended<'_> {
    /// Builds the volume to attach. `extra` holds drivers and Tools from [`guest_software`].
    pub fn volume(&self, extra: Files) -> Result<Vec<u8>> {
        if self.installed {
            if self.guest.family == Family::Windows {
                bail!("The user name and password are only for new installations of Windows.");
            }
            self.account.check(EasyInstall::Ubuntu)?;
            return cloud_volume(self.cloud());
        }
        self.account.check(self.guest.easy_install)?;
        match self.guest.easy_install {
            EasyInstall::None => bail!("{} does not support unattended installation here.", self.guest.name),
            EasyInstall::Windows => {
                let mut files = extra;
                if self.disk_bus == DiskBus::Virtio {
                    // Setup loads the drivers in this folder by itself, before it looks for disks.
                    let driver = |(path, bytes): &(String, Vec<u8>)| {
                        let name = path.strip_prefix("EmuPilot/drivers/viostor/")?;
                        Some((format!("$WinPEDriver$/viostor/{name}"), bytes.clone()))
                    };
                    let copies: Files = files.iter().filter_map(driver).collect();
                    if copies.is_empty() {
                        bail!("The driver for VirtIO disks is missing. Choose another disk type.");
                    }
                    files.extend(copies);
                }
                files.push(("autounattend.xml".into(), self.windows().into_bytes()));
                fat_volume("EMUPILOT", &files)
            }
            EasyInstall::Ubuntu => cloud_volume(self.ubuntu()),
            EasyInstall::Kickstart => fat_volume("OEMDRV", &[("ks.cfg".into(), self.kickstart().into_bytes())]),
        }
    }

    fn host_name(&self) -> String {
        let name: String = self.vm_name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let name: String = name.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
        // Windows computer names are limited to 15 characters and cannot be all digits.
        let name: String = name.chars().take(15).collect();
        let name = name.trim_end_matches('-').to_owned();
        if name.is_empty() || name.bytes().all(|b| b.is_ascii_digit()) { "emupilot-vm".into() } else { name }
    }

    /// Setup's interface language has to exist on the disc, whose label usually names it.
    fn media_language(&self) -> String {
        let part = self.media_label.split('_').find(|p| {
            let b = p.as_bytes();
            b.len() == 5 && b[2] == b'-' && b[..2].iter().chain(&b[3..]).all(u8::is_ascii_alphabetic)
        });
        part.map_or_else(|| "en-US".into(), |p| format!("{}-{}", p[..2].to_lowercase(), p[3..].to_uppercase()))
    }

    fn windows(&self) -> String {
        let arch = if self.guest.arch == Arch::Aarch64 { "arm64" } else { "amd64" };
        let language = self.media_language();
        let locale = if self.locale.is_empty() { &language } else { self.locale };
        let user = xml(self.account.user.trim());
        let full_name =
            xml(if self.account.full_name.trim().is_empty() { &self.account.user } else { &self.account.full_name });
        let password = xml(&self.account.password);
        let all = editions(self.guest, self.media_label);
        let edition = all.iter().position(|(name, _)| *name == self.edition).unwrap_or(0);
        let (key, from) = if is_product_key(self.product_key) {
            (self.product_key.to_uppercase(), String::new())
        } else if is_evaluation(self.media_label) {
            // Without a key, its number says which one is meant. Every other one for servers has no desktop.
            let number = if all.len() > 1 { 2 * (edition + 1) } else { 1 };
            let from = format!(
                "<InstallFrom><MetaData wcm:action=\"add\"><Key>/IMAGE/INDEX</Key><Value>{number}</Value></MetaData>\
                 </InstallFrom>"
            );
            (String::new(), from)
        } else {
            (all[edition].1.to_owned(), String::new())
        };
        let key = if key.is_empty() { key } else { format!("<Key>{key}</Key>") };

        let mut o = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<unattend xmlns=\"urn:schemas-microsoft-com:unattend\" \
             xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\r\n",
        );
        let component = |name: &str, body: &str| {
            format!(
                "    <component name=\"{name}\" processorArchitecture=\"{arch}\" publicKeyToken=\"31bf3856ad364e35\" \
                 language=\"neutral\" versionScope=\"nonSxS\">\r\n{body}\r\n    </component>\r\n"
            )
        };
        let mut pass = |name: &str, components: &[String]| {
            let _ = write!(o, "  <settings pass=\"{name}\">\r\n{}  </settings>\r\n", components.concat());
        };
        let commands = |lines: &[String]| {
            let mut s = String::from("      <RunSynchronous>");
            for (i, line) in lines.iter().enumerate() {
                let _ = write!(
                    s,
                    "<RunSynchronousCommand wcm:action=\"add\"><Order>{}</Order><Path>{}</Path></RunSynchronousCommand>",
                    i + 1,
                    xml(line)
                );
            }
            s + "</RunSynchronous>"
        };

        // Setup numbers the disks as it finds them. It finds the drive with these answers right away, and
        // VirtIO disks only once it has loaded the driver from there.
        let disk = if self.disk_bus == DiskBus::Virtio { 1 } else { 0 };
        // This hypervisor has no TPM, so Windows 11's hardware checks are switched off for Setup.
        let checks: Vec<_> = ["TPM", "SecureBoot", "RAM", "CPU", "Storage"]
            .iter()
            .map(|c| format!(r"reg add HKLM\SYSTEM\Setup\LabConfig /v Bypass{c}Check /t REG_DWORD /d 1 /f"))
            .collect();
        let (partitions, formats, target) = if self.firmware == Firmware::Bios {
            (
                "<CreatePartition wcm:action=\"add\"><Order>1</Order><Type>Primary</Type><Size>500</Size></CreatePartition>\
                 <CreatePartition wcm:action=\"add\"><Order>2</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>",
                "<ModifyPartition wcm:action=\"add\"><Order>1</Order><PartitionID>1</PartitionID><Format>NTFS</Format>\
                 <Label>System</Label><Active>true</Active></ModifyPartition>\
                 <ModifyPartition wcm:action=\"add\"><Order>2</Order><PartitionID>2</PartitionID><Format>NTFS</Format>\
                 <Label>Windows</Label><Letter>C</Letter></ModifyPartition>",
                2,
            )
        } else {
            (
                "<CreatePartition wcm:action=\"add\"><Order>1</Order><Type>EFI</Type><Size>300</Size></CreatePartition>\
                 <CreatePartition wcm:action=\"add\"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>\
                 <CreatePartition wcm:action=\"add\"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>",
                "<ModifyPartition wcm:action=\"add\"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format>\
                 <Label>System</Label></ModifyPartition>\
                 <ModifyPartition wcm:action=\"add\"><Order>2</Order><PartitionID>2</PartitionID></ModifyPartition>\
                 <ModifyPartition wcm:action=\"add\"><Order>3</Order><PartitionID>3</PartitionID><Format>NTFS</Format>\
                 <Label>Windows</Label><Letter>C</Letter></ModifyPartition>",
                3,
            )
        };
        pass(
            "windowsPE",
            &[
                component(
                    "Microsoft-Windows-International-Core-WinPE",
                    &format!(
                        "      <SetupUILanguage><UILanguage>{language}</UILanguage></SetupUILanguage><InputLocale>{locale}</InputLocale>\
                         <SystemLocale>{locale}</SystemLocale><UILanguage>{language}</UILanguage><UserLocale>{locale}</UserLocale>"
                    ),
                ),
                component(
                    "Microsoft-Windows-Setup",
                    &format!(
                        "{}\r\n      <DiskConfiguration><Disk wcm:action=\"add\"><DiskID>{disk}</DiskID><WillWipeDisk>true</WillWipeDisk>\
                         <CreatePartitions>{partitions}</CreatePartitions><ModifyPartitions>{formats}</ModifyPartitions></Disk>\
                         </DiskConfiguration>\r\n      <ImageInstall><OSImage>{from}<InstallTo><DiskID>{disk}</DiskID>\
                         <PartitionID>{target}</PartitionID></InstallTo></OSImage></ImageInstall>\r\n      <UserData>\
                         <ProductKey>{key}<WillShowUI>OnError</WillShowUI></ProductKey><AcceptEula>true</AcceptEula>\
                         <FullName>{full_name}</FullName></UserData>",
                        commands(&checks)
                    ),
                ),
            ],
        );

        // The drive letter is not known in advance, so every letter is tried.
        let run_setup =
            r"cmd.exe /c for %d in (D E F G H I J K L) do if exist %d:\EmuPilot\setup.cmd call %d:\EmuPilot\setup.cmd";
        let zone = if self.time_zone.is_empty() {
            String::new()
        } else {
            format!("<TimeZone>{}</TimeZone>", xml(self.time_zone))
        };
        pass(
            "specialize",
            &[
                component("Microsoft-Windows-Shell-Setup", &format!("      <ComputerName>{}</ComputerName>{zone}", self.host_name())),
                component(
                    "Microsoft-Windows-Deployment",
                    &commands(&[
                        r"reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f".into(),
                        // There is no power to save in here, and a sleeping guest is of no use to anybody.
                        "powercfg /change monitor-timeout-ac 0".into(),
                        "powercfg /change standby-timeout-ac 0".into(),
                        run_setup.into(),
                    ]),
                ),
            ],
        );

        let auto_logon = if self.account.auto_logon {
            format!(
                "<AutoLogon><Enabled>true</Enabled><LogonCount>9999999</LogonCount><Username>{user}</Username>\
                 <Password><Value>{password}</Value><PlainText>true</PlainText></Password></AutoLogon>"
            )
        } else {
            String::new()
        };
        pass(
            "oobeSystem",
            &[
                component(
                    "Microsoft-Windows-International-Core",
                    &format!(
                        "      <InputLocale>{locale}</InputLocale><SystemLocale>{locale}</SystemLocale>\
                         <UILanguage>{language}</UILanguage><UserLocale>{locale}</UserLocale>"
                    ),
                ),
                component(
                    "Microsoft-Windows-Shell-Setup",
                    &format!(
                        "      <OOBE><HideEULAPage>true</HideEULAPage><HideOnlineAccountScreens>true</HideOnlineAccountScreens>\
                         <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE><ProtectYourPC>3</ProtectYourPC></OOBE>\r\n      \
                         <UserAccounts><LocalAccounts><LocalAccount wcm:action=\"add\"><Name>{user}</Name>\
                         <DisplayName>{full_name}</DisplayName><Group>Administrators</Group><Password><Value>{password}</Value>\
                         <PlainText>true</PlainText></Password></LocalAccount></LocalAccounts></UserAccounts>{auto_logon}"
                    ),
                ),
            ],
        );
        o + "</unattend>\r\n"
    }

    /// cloud-init accepts JSON, which avoids every YAML quoting problem.
    fn ubuntu(&self) -> String {
        let a = self.account;
        let locale = self.locale.replace('-', "_");
        let config = json!({
            "autoinstall": {
                "version": 1,
                "locale": if locale.is_empty() { "en_US.UTF-8".into() } else { format!("{locale}.UTF-8") },
                "storage": { "layout": { "name": "direct" } },
                "ssh": { "install-server": true, "allow-pw": true },
                "packages": ["qemu-guest-agent"],
                "user-data": {
                    "hostname": self.host_name().to_lowercase(),
                    "users": [{
                        "name": a.user.trim(),
                        "gecos": a.full_name.trim(),
                        "groups": ["adm", "cdrom", "dip", "plugdev", "sudo"],
                        "shell": "/bin/bash",
                        "lock_passwd": false,
                        "plain_text_passwd": a.password,
                    }],
                },
            }
        });
        format!("#cloud-config\n{}\n", serde_json::to_string_pretty(&config).unwrap())
    }

    /// For the images that Linux distributions offer for clouds.
    fn cloud(&self) -> String {
        let a = self.account;
        let keys: Vec<_> = self.ssh_key.lines().map(str::trim).filter(|k| !k.is_empty()).collect();
        let small = self.guest.id.starts_with("alpine") || self.guest.family == Family::Other;
        let mut config = json!({
            "hostname": self.host_name().to_lowercase(),
            "users": [{
                "name": a.user.trim(),
                "gecos": a.full_name.trim(),
                "sudo": "ALL=(ALL) NOPASSWD:ALL",
                "shell": if small { "/bin/sh" } else { "/bin/bash" },
                "lock_passwd": false,
                "plain_text_passwd": a.password,
            }],
            "ssh_pwauth": true,
            "package_update": true,
            // Alpine comes without `sudo`, and nobody could become root.
            "packages": ["qemu-guest-agent", "sudo"],
            "runcmd": [
                AGENT_MAY_RUN_PROGRAMS,
                "systemctl enable qemu-guest-agent; systemctl restart qemu-guest-agent \
                 || { rc-update add qemu-guest-agent; rc-service qemu-guest-agent restart; }",
            ],
        });
        // Cloud-init requires at least one entry when this field is present.
        if !keys.is_empty() {
            config["users"][0]["ssh_authorized_keys"] = json!(keys);
        }
        format!("#cloud-config\n{}\n", serde_json::to_string_pretty(&config).unwrap())
    }

    fn kickstart(&self) -> String {
        let quote = |s: &str| format!("'{}'", s.replace('\'', r#"'"'"'"#));
        let a = self.account;
        let locale = self.locale.replace('-', "_");
        let locale = if locale.is_empty() { "en_US" } else { &locale };
        format!(
            "lang {locale}.UTF-8\nkeyboard us\nnetwork --bootproto=dhcp --hostname={}\nrootpw --lock\n\
             user --name={} --gecos={} --password={} --plaintext --groups=wheel\n\
             ignoredisk --drives=/dev/disk/by-label/OEMDRV\nclearpart --all --initlabel\nautopart\nfirstboot --disable\n\
             reboot\n\n%packages\n@core\nqemu-guest-agent\n%end\n\n%post\n{AGENT_MAY_RUN_PROGRAMS}\n%end\n",
            self.host_name().to_lowercase(),
            a.user.trim(),
            quote(a.full_name.trim()),
            quote(&a.password),
        )
    }
}

/// Fedora and its relatives keep the guest agent from running programs and reading files.
const AGENT_MAY_RUN_PROGRAMS: &str =
    r"[ ! -f /etc/sysconfig/qemu-ga ] || sed -i -E 's/^(BLACKLIST_RPC|FILTER_RPC_ARGS)=/#&/' /etc/sysconfig/qemu-ga";

/// Where cloud-init looks for its instructions.
fn cloud_volume(instructions: String) -> Result<Vec<u8>> {
    let meta = format!("instance-id: {}\n", uuid::Uuid::new_v4());
    fat_volume("CIDATA", &[("user-data".into(), instructions.into_bytes()), ("meta-data".into(), meta.into_bytes())])
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Where EmuPilot Tools and the cached driver disc live on this computer.
pub struct Software {
    /// Folder with `emupilot-tools-arm64.exe` and `emupilot-tools-x64.exe`.
    pub tools: PathBuf,
    pub virtio_iso: PathBuf,
}

const DRIVERS: [&str; 7] = ["NetKVM", "vioserial", "viogpudo", "viorng", "viostor", "vioscsi", "Balloon"];

/// Drivers, Tools and the script that installs both, for a Windows guest.
pub fn guest_software(guest: &Guest, software: &Software) -> Result<Files> {
    if guest.family != Family::Windows {
        bail!(
            "EmuPilot Tools for {} is not available yet. Install qemu-guest-agent from its package manager.",
            guest.name
        );
    }
    let arm = guest.arch == Arch::Aarch64;
    let mut files: Files = vec![("EmuPilot/setup.cmd".into(), SETUP_SCRIPT.replace('\n', "\r\n").into_bytes())];
    let tools = software.tools.join(if arm { "emupilot-tools-arm64.exe" } else { "emupilot-tools-x64.exe" });
    let bytes = std::fs::read(&tools).with_context(|| format!("EmuPilot Tools is missing ({})", tools.display()))?;
    files.push(("EmuPilot/emupilot-tools.exe".into(), bytes));

    if !software.virtio_iso.is_file() {
        bail!("The Windows driver disc has not been downloaded yet.");
    }
    let release = match guest.id {
        "windows-server-2025-x64" => "2k25",
        "windows-server-2022-x64" => "2k22",
        "windows10-x64" => "w10",
        "windows7-x64" => "w7",
        _ => "w11",
    };
    let machine = if arm { "ARM64" } else { "amd64" };
    let mut iso = Iso::open(&software.virtio_iso)?;
    let mut found = BTreeSet::new();
    for driver in DRIVERS {
        for (name, bytes) in iso.files_in(&format!("{driver}/{release}/{machine}"))? {
            // Debug symbols are most of the disc and of no use here.
            if !name.to_ascii_lowercase().ends_with(".pdb") {
                found.insert(driver);
                files.push((format!("EmuPilot/drivers/{driver}/{name}"), bytes));
            }
        }
    }
    if !found.contains("vioserial") {
        bail!("The driver disc has no drivers for {}. Download it again.", guest.name);
    }
    for (name, bytes) in iso.files_in("cert")? {
        files.push((format!("EmuPilot/cert/{name}"), bytes));
    }
    Ok(files)
}

/// Windows Setup runs this as SYSTEM before the first sign-in; a user can also run it from Explorer.
const SETUP_SCRIPT: &str = r#"@echo off
rem Installs the virtual hardware drivers and EmuPilot Tools.
setlocal
net session >nul 2>&1
if errorlevel 1 (
  powershell -NoProfile -Command "Start-Process -Verb RunAs -FilePath '%~f0'"
  exit /b
)
echo Installing drivers. The screen may flicker.
rem Without this, Windows asks about each driver, which would stall an unattended setup.
for %%c in ("%~dp0cert\*.cer") do certutil -f -addstore TrustedPublisher "%%c" >nul 2>&1
pnputil /add-driver "%~dp0drivers\*.inf" /subdirs /install
echo Installing EmuPilot Tools.
"%~dp0emupilot-tools.exe" install
endlocal
"#;

/// A FAT file system without a partition table, as on a freshly formatted USB stick.
pub fn fat_volume(label: &str, files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    const MIB: usize = 1 << 20;
    let content: usize = files.iter().map(|(_, b)| b.len().next_multiple_of(4096)).sum();
    let size = (content + content / 16 + 4 * MIB).next_multiple_of(MIB);
    let mut image = Cursor::new(vec![0u8; size]);

    let mut name = [b' '; 11];
    label.bytes().take(11).enumerate().for_each(|(i, b)| name[i] = b);
    fatfs::format_volume(&mut image, fatfs::FormatVolumeOptions::new().volume_label(name))?;
    {
        let fs = fatfs::FileSystem::new(&mut image, fatfs::FsOptions::new())?;
        let root = fs.root_dir();
        let mut made = BTreeSet::new();
        for (path, bytes) in files {
            for (at, _) in path.match_indices('/') {
                if made.insert(&path[..at]) {
                    root.create_dir(&path[..at])?;
                }
            }
            let mut file = root.create_file(path)?;
            file.write_all(bytes)?;
            file.flush()?;
        }
        // Windows and blkid read the label from the root directory, which formatting does not fill in.
        drop(root);
        fs.unmount()?;
    }
    write_root_label(image.get_mut(), &name);
    Ok(image.into_inner())
}

/// Adds the volume label entry to the root directory of a FAT12, FAT16 or FAT32 image.
fn write_root_label(image: &mut [u8], label: &[u8; 11]) {
    let word = |at: usize| u16::from_le_bytes([image[at], image[at + 1]]) as usize;
    let long = |at: usize| u32::from_le_bytes(image[at..at + 4].try_into().unwrap()) as usize;
    let (sector, cluster, reserved, fats) = (word(11), image[13] as usize, word(14), image[16] as usize);
    let fat_sectors = if word(22) != 0 { word(22) } else { long(36) };
    let after_fats = (reserved + fats * fat_sectors) * sector;
    let (start, len) = if word(17) != 0 {
        (after_fats, word(17) * 32)
    } else {
        (after_fats + (long(44) - 2) * cluster * sector, cluster * sector)
    };
    let Some(directory) = image.get_mut(start..start + len) else { return };
    if directory.as_chunks::<32>().0.iter().any(|e| e[0] != 0 && e[11] == 0x08) {
        return;
    }
    if let Some(free) = directory.as_chunks_mut::<32>().0.iter_mut().find(|e| e[0] == 0) {
        free[..11].copy_from_slice(label);
        free[11] = 0x08;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;
    use std::io::Read;

    fn unattended<'a>(guest: &str, account: &'a Account) -> Unattended<'a> {
        let guest = catalog::GUESTS.iter().find(|g| g.id == guest).unwrap();
        Unattended {
            guest,
            firmware: guest.firmware,
            account,
            vm_name: "My VM: 1 & only",
            edition: "Home",
            product_key: "",
            media_label: "CCCOMA_A64FRE_DE-DE_DV9",
            locale: "en-CA",
            time_zone: "Eastern Standard Time",
            disk_bus: guest.disk_bus,
            installed: false,
            ssh_key: "ssh-ed25519 AAAA somebody\n",
        }
    }

    fn account() -> Account {
        Account { full_name: "O'Neil <x>".into(), user: "sam".into(), password: "a&'b\"<".into(), auto_logon: true }
    }

    #[test]
    fn volumes_keep_names_and_contents() {
        let long = "EmuPilot/drivers/NetKVM/a rather long file name.inf".to_owned();
        let image =
            fat_volume("CIDATA", &[(long.clone(), vec![7; 100_000]), ("user-data".into(), b"x".to_vec())]).unwrap();
        let fs = fatfs::FileSystem::new(Cursor::new(image), fatfs::FsOptions::new()).unwrap();
        assert_eq!(fs.read_volume_label_from_root_dir().unwrap().as_deref(), Some("CIDATA"));
        let mut bytes = Vec::new();
        fs.root_dir().open_file(&long).unwrap().read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, vec![7; 100_000]);
        assert!(fs.root_dir().open_file("user-data").is_ok());
    }

    #[test]
    fn windows_answers_are_valid_and_escaped() {
        let account = account();
        for guest in ["windows11-arm64", "windows10-x64"] {
            let text = unattended(guest, &account).windows();
            let doc = roxmltree::Document::parse(&text).unwrap();
            let value =
                |name: &str| doc.descendants().find(|n| n.tag_name().name() == name).and_then(|n| n.text()).unwrap();
            assert_eq!(value("UILanguage"), "de-DE");
            assert_eq!(value("InputLocale"), "en-CA");
            assert_eq!(value("ComputerName"), "My-VM-1-only");
            assert_eq!(value("Key"), "TX9XD-98N7V-6WMQ6-BX7FG-H8Q99");
            assert_eq!(value("Username"), "sam");
            assert!(doc.descendants().any(|n| n.text() == Some(&account.password)));
            let arch = if guest.ends_with("arm64") { "arm64" } else { "amd64" };
            let components = doc.descendants().filter(|n| n.tag_name().name() == "component");
            assert!(components.into_iter().all(|c| c.attribute("processorArchitecture") == Some(arch)));
        }
    }

    #[test]
    fn windows_to_try_out_is_chosen_by_its_number() {
        let account = account();
        let text = |guest: &str, label: &'static str, edition: &'static str| {
            Unattended { media_label: label, edition, ..unattended(guest, &account) }.windows()
        };
        let number = |text: &str| {
            let doc = roxmltree::Document::parse(text).unwrap();
            let found = doc.descendants().find(|n| {
                n.tag_name().name() == "Value"
                    && n.parent().unwrap().has_tag_name(("urn:schemas-microsoft-com:unattend", "MetaData"))
            });
            found.and_then(|n| n.text()).map(str::to_owned)
        };
        let trial = text("windows11-x64", "CESE_X64FREE_EN-US_DV9", "Pro");
        assert_eq!(number(&trial).as_deref(), Some("1"));
        assert!(!trial.contains("W269N"), "its key would be refused");
        let server = editions(catalog::guest("windows-server-2025-x64", Arch::X86_64), "SSS_X64FREE_EN-US_DV9");
        let datacenter = text("windows-server-2025-x64", "SSS_X64FREE_EN-US_DV9", server[1].0);
        assert_eq!(number(&datacenter).as_deref(), Some("4"));
        let bought = text("windows11-x64", "CCCOMA_X64FRE_EN-US_DV9", "Pro");
        assert!(number(&bought).is_none() && bought.contains("<Key>W269N"));
    }

    #[test]
    fn windows_gets_the_driver_for_its_disk() {
        let account = account();
        let mut answers = unattended("windows11-arm64", &account);
        assert_eq!(recommended_bus(answers.guest, false), DiskBus::Nvme);
        answers.disk_bus = recommended_bus(answers.guest, true);
        assert_eq!(answers.disk_bus, DiskBus::Virtio);
        assert!(answers.volume(Vec::new()).is_err());

        let image = answers.volume(vec![("EmuPilot/drivers/viostor/viostor.inf".into(), b"x".to_vec())]).unwrap();
        let fs = fatfs::FileSystem::new(Cursor::new(image), fatfs::FsOptions::new()).unwrap();
        let mut text = String::new();
        fs.root_dir().open_file("autounattend.xml").unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text.matches("<DiskID>1</DiskID>").count(), 2);
        assert!(fs.root_dir().open_file("$WinPEDriver$/viostor/viostor.inf").is_ok());
        assert_eq!(unattended("windows11-arm64", &account).windows().matches("<DiskID>0</DiskID>").count(), 2);
    }

    #[test]
    fn linux_answers_are_parsable() {
        let account = account();
        let text = unattended("ubuntu-arm64", &account).ubuntu();
        let value: serde_json::Value = serde_json::from_str(text.strip_prefix("#cloud-config\n").unwrap()).unwrap();
        assert_eq!(value["autoinstall"]["user-data"]["users"][0]["plain_text_passwd"], account.password.as_str());
        let text = unattended("debian-arm64", &account).cloud();
        let value: serde_json::Value = serde_json::from_str(text.strip_prefix("#cloud-config\n").unwrap()).unwrap();
        assert_eq!(value["users"][0]["ssh_authorized_keys"], json!(["ssh-ed25519 AAAA somebody"]));
        let mut alpine = unattended("alpine-arm64", &account);
        alpine.ssh_key = "  \n";
        let text = alpine.cloud();
        let value: serde_json::Value = serde_json::from_str(text.strip_prefix("#cloud-config\n").unwrap()).unwrap();
        assert!(value["users"][0].get("ssh_authorized_keys").is_none());
        let text = unattended("fedora-arm64", &account).kickstart();
        assert!(text.contains(r#"--password='a&'"'"'b"<' --plaintext"#), "{text}");
    }

    #[test]
    fn accounts_are_checked() {
        let with =
            |user: &str, password: &str| Account { user: user.into(), password: password.into(), ..Default::default() };
        assert!(with("Sam Smith", "").check(EasyInstall::Windows).is_ok());
        assert!(with("a/b", "").check(EasyInstall::Windows).is_err());
        assert!(with("Administrator", "").check(EasyInstall::Windows).is_err());
        assert!(with("Sam", "x").check(EasyInstall::Ubuntu).is_err());
        assert!(with("sam", "").check(EasyInstall::Ubuntu).is_err());
        assert!(with("sam", "x").check(EasyInstall::Kickstart).is_ok());
        assert!(is_product_key("ABCDE-12345-ABCDE-12345-ABCDE") && !is_product_key("ABCDE"));
    }

    /// Needs the real driver disc in `EMUPILOT_VIRTIO_ISO` and the built Tools in `EMUPILOT_TOOLS`.
    #[test]
    #[ignore = "needs a download"]
    fn the_driver_disc_has_what_guests_need() {
        let place = |name: &str| PathBuf::from(std::env::var_os(name).unwrap());
        let software = Software { tools: place("EMUPILOT_TOOLS"), virtio_iso: place("EMUPILOT_VIRTIO_ISO") };
        for guest in
            catalog::GUESTS.iter().filter(|g| g.family == Family::Windows && g.easy_install == EasyInstall::Windows)
        {
            let files = guest_software(guest, &software).unwrap();
            let has = |start: &str, end: &str| files.iter().any(|(p, _)| p.starts_with(start) && p.ends_with(end));
            for driver in ["NetKVM", "vioserial", "viorng", "Balloon"] {
                assert!(has(&format!("EmuPilot/drivers/{driver}/"), ".inf"), "{}: {driver}", guest.id);
                assert!(has(&format!("EmuPilot/drivers/{driver}/"), ".cat"), "{}: {driver}", guest.id);
            }
            let size: usize = files.iter().map(|f| f.1.len()).sum();
            let drivers: BTreeSet<_> =
                files.iter().filter_map(|(p, _)| p.strip_prefix("EmuPilot/drivers/")?.split('/').next()).collect();
            println!(
                "{}: {} files, {} KiB, {drivers:?}, certificates {}",
                guest.id,
                files.len(),
                size >> 10,
                has("EmuPilot/cert/", ".cer")
            );
            fat_volume("EMUPILOT", &files).unwrap();
        }
    }
}
