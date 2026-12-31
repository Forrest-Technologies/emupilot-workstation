//! What this machine and its QEMU installation can do.

#[cfg(test)]
use std::path::PathBuf;

use anyhow::{Result, bail};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::catalog::Guest;
use crate::model::{AccelChoice, Arch};

/// Oldest release whose ARM64 Windows build has WHPX.
const MIN_WHPX_ARM: (u32, u32) = (11, 0);

pub use emupilot_machine::host::{Accel, CREATE_NO_WINDOW, Qemu, audio};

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

    pub(crate) fn memory_mib(&self) -> u64 {
        self.memory_mib
    }

    pub(crate) fn available_memory(&self) -> Option<crate::resources::MemorySample> {
        let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe { GlobalMemoryStatusEx(&mut memory) }.ok()?;
        Some(crate::resources::MemorySample {
            physical: memory.ullAvailPhys >> 20,
            commit: Some(memory.ullAvailPageFile >> 20),
        })
    }

    /// Logical processors of this computer, as on the other systems.
    pub fn cpus(&self) -> u32 {
        self.cpus
    }

    /// Largest guest that still leaves Windows room to work.
    pub fn max_guest_memory_mib(&self) -> u64 {
        crate::resources::desktop_budget(self.memory_mib)
    }

    /// Memory for a new machine with this guest, in MiB.
    pub fn suits(&self, guest: &Guest) -> u64 {
        let cores = guest.cores.min(self.cpus().max(1));
        guest.memory_mib.min(crate::resources::recommended_limit(self.max_guest_memory_mib(), cores))
    }

    /// An explicit choice is never silently downgraded.
    pub fn resolve_config_accel(&self, config: &crate::model::VmConfig, qemu: &Qemu) -> Result<Accel> {
        let Some(saved) = &config.saved_state else {
            return self.resolve_accel(config.accel, config.arch, qemu);
        };
        match saved.accelerator.as_deref() {
            Some("tcg") => Ok(Accel::Tcg),
            Some("whpx") => self.resolve_accel(AccelChoice::Hardware, config.arch, qemu),
            Some(engine) => bail!("Saved memory requires {engine}. Resume on the original host."),
            None if config.accel == AccelChoice::Auto => Ok(Accel::Tcg),
            None => self.resolve_accel(config.accel, config.arch, qemu),
        }
    }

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
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::{s, w};
    type GetCapability = unsafe extern "system" fn(code: i32, buffer: *mut u64, size: u32, written: *mut u32) -> i32;
    const HYPERVISOR_PRESENT: i32 = 0;
    unsafe {
        let Ok(library) = LoadLibraryExW(w!("WinHvPlatform.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            return false;
        };
        let present = GetProcAddress(library, s!("WHvGetCapability")).is_some_and(|address| {
            let get_capability: GetCapability = std::mem::transmute(address);
            let mut present = 0u64;
            get_capability(HYPERVISOR_PRESENT, &mut present, size_of::<u64>() as u32, std::ptr::null_mut()) >= 0
                && present as u32 != 0
        });
        let _ = FreeLibrary(library);
        present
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
    fn automatic_resume_does_not_switch_a_software_image_to_whpx() {
        let host = Host { cpus: 8, memory_mib: 16384, whpx: true };
        let mut config = crate::model::fixtures::sample();
        config.arch = Arch::HOST;
        config.accel = AccelChoice::Auto;
        let q = qemu((11, 0, 0));
        assert_eq!(host.resolve_config_accel(&config, &q).unwrap(), Accel::Whpx);
        for engine in [None, Some("tcg")] {
            config.saved_state = Some(crate::model::SavedState {
                file: "guest.vmss".into(),
                shared: false,
                accelerator: engine.map(String::from),
            });
            assert_eq!(host.resolve_config_accel(&config, &q).unwrap(), Accel::Tcg);
        }
        config.saved_state.as_mut().unwrap().accelerator = Some("hvf".into());
        assert!(host.resolve_config_accel(&config, &q).is_err());
    }

    #[test]
    fn leaves_memory_for_the_host() {
        let host = |memory_mib| Host { cpus: 1, memory_mib, whpx: false };
        assert_eq!(host(49152).max_guest_memory_mib(), 43008);
        assert_eq!(host(4096).max_guest_memory_mib(), 2048);
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    #[ignore = "depends on this machine's Windows features"]
    fn finds_the_hypervisor_here() {
        assert!(Host::probe().whpx);
    }
}
