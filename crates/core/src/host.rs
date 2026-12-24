//! What this machine and its QEMU installation can do.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::model::{AccelChoice, Arch};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Oldest release whose ARM64 Windows build has WHPX.
const MIN_WHPX_ARM: (u32, u32) = (11, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accel {
    Whpx,
    Tcg,
}

impl Accel {
    pub fn label(self) -> &'static str {
        match self {
            Accel::Whpx => "Hardware virtualization (Windows Hypervisor Platform)",
            Accel::Tcg => "Software emulation",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Qemu {
    pub dir: PathBuf,
    pub version: (u32, u32, u32),
}

impl Qemu {
    /// Uses `configured` when set, otherwise the first standard location that has QEMU.
    pub fn locate(configured: Option<&Path>) -> Result<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(dir) = configured {
            candidates.push(dir.to_owned());
        } else {
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                candidates.push(dir.join("qemu"));
            }
            for var in ["ProgramW6432", "ProgramFiles", "LOCALAPPDATA"] {
                if let Some(base) = std::env::var_os(var) {
                    candidates.push(Path::new(&base).join("qemu"));
                }
            }
            if let Some(path) = std::env::var_os("PATH") {
                candidates.extend(std::env::split_paths(&path));
            }
        }
        let Some(dir) = candidates.into_iter().find(|d| d.join("qemu-img.exe").is_file()) else {
            bail!(
                "QEMU was not found. Install the matching Windows build from qemu.org, or choose its folder in \
                 Edit > Preferences."
            );
        };
        let output = Command::new(dir.join("qemu-img.exe"))
            .arg("--version")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .with_context(|| format!("running qemu-img in {}", dir.display()))?;
        if !output.status.success() {
            bail!("qemu-img --version failed ({}): {}", output.status, String::from_utf8_lossy(&output.stderr).trim());
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let version = parse_version(&text).with_context(|| format!("unrecognised QEMU version: {}", text.trim()))?;
        Ok(Self { dir, version })
    }

    pub fn system_binary(&self, arch: Arch) -> PathBuf {
        self.dir.join(match arch {
            Arch::Aarch64 => "qemu-system-aarch64.exe",
            Arch::X86_64 => "qemu-system-x86_64.exe",
        })
    }

    pub fn img(&self) -> PathBuf {
        self.dir.join("qemu-img.exe")
    }

    pub fn share(&self, file: &str) -> PathBuf {
        self.dir.join("share").join(file)
    }

    pub fn version_text(&self) -> String {
        format!("{}.{}.{}", self.version.0, self.version.1, self.version.2)
    }
}

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split_once("version ")?.1.split(|c: char| !c.is_ascii_digit()).map(str::parse);
    Some((parts.next()?.ok()?, parts.next()?.ok()?, parts.next().and_then(Result::ok).unwrap_or(0)))
}

#[derive(Debug, Clone)]
pub struct Host {
    pub cpus: u32,
    pub memory_mib: u64,
    pub whpx: bool,
}

impl Host {
    pub fn probe() -> Self {
        let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let memory_mib = unsafe { GlobalMemoryStatusEx(&mut memory) }.map(|_| memory.ullTotalPhys >> 20).unwrap_or(0);
        Self {
            cpus: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            memory_mib,
            whpx: whpx_present(),
        }
    }

    /// Largest guest that still leaves Windows room to work.
    pub fn max_guest_memory_mib(&self) -> u64 {
        self.memory_mib.saturating_sub(4096).max(self.memory_mib / 2)
    }

    /// An explicit choice is never silently downgraded.
    pub fn resolve_accel(&self, choice: AccelChoice, arch: Arch, qemu: &Qemu) -> Result<Accel> {
        let blocker = if arch != Arch::HOST {
            Some(format!(
                "{} guests cannot be hardware accelerated on this {} computer",
                arch.label(),
                Arch::HOST.label()
            ))
        } else if !self.whpx {
            Some(
                "the Windows Hypervisor Platform feature is turned off. Enable it in 'Turn Windows features on or off'"
                    .into(),
            )
        } else if Arch::HOST == Arch::Aarch64 && (qemu.version.0, qemu.version.1) < MIN_WHPX_ARM {
            Some(format!("QEMU {} is too old. Version 11.0 or later is required", qemu.version_text()))
        } else {
            None
        };
        match (choice, blocker) {
            (AccelChoice::Emulated, _) | (AccelChoice::Auto, Some(_)) => Ok(Accel::Tcg),
            (_, None) => Ok(Accel::Whpx),
            (AccelChoice::Hardware, Some(why)) => bail!("Hardware virtualization is not available: {why}."),
        }
    }
}

/// `WinHvPlatform.dll` only exists once the Windows feature is enabled. Importing it normally would stop
/// the whole app from loading on machines without it, so it is looked up at run time.
fn whpx_present() -> bool {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::{s, w};
    type GetCapability = unsafe extern "system" fn(code: i32, buffer: *mut u64, size: u32, written: *mut u32) -> i32;
    const HYPERVISOR_PRESENT: i32 = 0;
    unsafe {
        let Ok(library) = LoadLibraryExW(w!("WinHvPlatform.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            return false;
        };
        let Some(address) = GetProcAddress(library, s!("WHvGetCapability")) else { return false };
        let get_capability: GetCapability = std::mem::transmute(address);
        let mut present = 0u64;
        get_capability(HYPERVISOR_PRESENT, &mut present, size_of::<u64>() as u32, std::ptr::null_mut()) >= 0
            && present as u32 != 0
    }
}

/// Friendly names of installed TAP adapters, which bridged networking attaches to.
pub fn tap_adapters() -> Vec<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;
    let read = |key: &str, value: &str| -> Option<String> {
        let mut buf = [0u16; 512];
        let mut size = size_of_val(&buf) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(key),
                &HSTRING::from(value),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut size),
            )
        };
        status.is_ok().then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
    };
    const CLASS: &str = "{4D36E972-E325-11CE-BFC1-08002BE10318}";
    (0..200)
        .filter_map(|n| {
            let key = format!(r"SYSTEM\CurrentControlSet\Control\Class\{CLASS}\{n:04}");
            let component = read(&key, "ComponentId")?.to_ascii_lowercase();
            if !component.ends_with("tap0901") && !component.ends_with("tap0801") {
                return None;
            }
            let instance = read(&key, "NetCfgInstanceId")?;
            read(&format!(r"SYSTEM\CurrentControlSet\Control\Network\{CLASS}\{instance}\Connection"), "Name")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qemu(version: (u32, u32, u32)) -> Qemu {
        Qemu { dir: PathBuf::new(), version }
    }

    fn foreign() -> Arch {
        if Arch::HOST == Arch::Aarch64 { Arch::X86_64 } else { Arch::Aarch64 }
    }

    #[test]
    fn parses_version_banners() {
        assert_eq!(parse_version("qemu-img version 11.1.0 (v11.1.0)\nCopyright"), Some((11, 1, 0)));
        assert_eq!(parse_version("qemu-img version 10.2.50"), Some((10, 2, 50)));
        assert_eq!(parse_version("nonsense"), None);
    }

    #[test]
    fn accelerates_only_matching_guests() {
        let host = Host { cpus: 8, memory_mib: 16384, whpx: true };
        let q = qemu((11, 1, 0));
        assert_eq!(host.resolve_accel(AccelChoice::Auto, Arch::HOST, &q).unwrap(), Accel::Whpx);
        assert_eq!(host.resolve_accel(AccelChoice::Auto, foreign(), &q).unwrap(), Accel::Tcg);
        assert_eq!(host.resolve_accel(AccelChoice::Emulated, Arch::HOST, &q).unwrap(), Accel::Tcg);
        assert!(host.resolve_accel(AccelChoice::Hardware, foreign(), &q).is_err());
    }

    #[test]
    fn missing_hypervisor_falls_back_only_when_automatic() {
        let host = Host { cpus: 8, memory_mib: 16384, whpx: false };
        let q = qemu((11, 1, 0));
        assert_eq!(host.resolve_accel(AccelChoice::Auto, Arch::HOST, &q).unwrap(), Accel::Tcg);
        assert!(host.resolve_accel(AccelChoice::Hardware, Arch::HOST, &q).is_err());
    }

    #[test]
    fn leaves_memory_for_the_host() {
        let host = |memory_mib| Host { cpus: 1, memory_mib, whpx: false };
        assert_eq!(host(49152).max_guest_memory_mib(), 45056);
        assert_eq!(host(4096).max_guest_memory_mib(), 2048);
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    #[ignore = "depends on this machine's Windows features"]
    fn finds_the_hypervisor_here() {
        assert!(Host::probe().whpx);
    }
}
