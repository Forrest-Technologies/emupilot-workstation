//! Facts about the guest as a whole, and what only the service may do to it.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, ensure};

use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::*;
use windows::Win32::Security::*;
use windows::Win32::System::Power::{IsPwrHibernateAllowed, SetSuspendState};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Services::*;
use windows::Win32::System::Shutdown::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::core::*;

/// Smaller differences are left to Windows, which would otherwise see its clock jump all the time.
const TOLERANCE_MS: i128 = 1000;

fn version_text(name: PCWSTR) -> Option<String> {
    let mut text = [0u16; 128];
    let mut size = size_of_val(&text) as u32;
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    result.is_ok().then(|| String::from_utf16_lossy(&text).trim_end_matches('\0').to_owned())
}

/// Such as `Windows 11 Pro 24H2`.
pub fn os_name() -> String {
    let mut name = version_text(w!("ProductName")).unwrap_or_else(|| "Windows".into());
    let build: u32 = version_text(w!("CurrentBuildNumber")).and_then(|b| b.parse().ok()).unwrap_or(0);
    // The registry never learned about Windows 11.
    if build >= 22000 {
        name = name.replace("Windows 10", "Windows 11");
    }
    match version_text(w!("DisplayVersion")) {
        Some(release) if !release.is_empty() => format!("{name} {release}"),
        _ => name,
    }
}

pub fn host_name() -> String {
    let mut text = [0u16; 256];
    let mut size = text.len() as u32;
    let result =
        unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(PWSTR(text.as_mut_ptr())), &mut size) };
    if result.is_ok() { String::from_utf16_lossy(&text[..size as usize]) } else { String::new() }
}

/// The host's virtual GPU may only appear after its driver is in place, so this looks at the drivers Windows
/// keeps in store.
pub fn has_gpu_driver() -> bool {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let store = std::path::Path::new(&windows).join(r"System32\DriverStore\FileRepository");
    std::fs::read_dir(store).is_ok_and(|entries| {
        entries.flatten().any(|e| e.file_name().to_string_lossy().to_ascii_lowercase().starts_with("viogpudo.inf_"))
    })
}

pub fn addresses() -> Vec<String> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 32u32 << 10;
    let mut storage: Vec<u64> = Vec::new();
    for _ in 0..4 {
        storage.resize((size as usize).div_ceil(8), 0);
        let first = storage.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let result = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(first), &mut size) };
        match WIN32_ERROR(result) {
            NO_ERROR => return unsafe { collect(first) },
            ERROR_BUFFER_OVERFLOW => {}
            _ => break,
        }
    }
    Vec::new()
}

/// # Safety
/// `next` starts a list filled in by `GetAdaptersAddresses`.
unsafe fn collect(mut next: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<String> {
    let mut found = Vec::new();
    while let Some(adapter) = unsafe { next.as_ref() } {
        next = adapter.Next;
        if adapter.OperStatus != IfOperStatusUp {
            continue;
        }
        let mut address = adapter.FirstUnicastAddress as *const IP_ADAPTER_UNICAST_ADDRESS_LH;
        while let Some(entry) = unsafe { address.as_ref() } {
            address = entry.Next;
            let socket = entry.Address.lpSockaddr;
            match unsafe { (*socket).sa_family } {
                AF_INET => {
                    let ip = unsafe { (*(socket as *const SOCKADDR_IN)).sin_addr.S_un.S_addr };
                    found.push(std::net::Ipv4Addr::from(ip.to_ne_bytes()).to_string());
                }
                AF_INET6 => {
                    let ip = unsafe { (*(socket as *const SOCKADDR_IN6)).sin6_addr.u.Byte };
                    found.push(std::net::Ipv6Addr::from(ip).to_string());
                }
                _ => {}
            }
        }
    }
    found
}

pub fn set_time(secs: i64, nanos: u32) -> Result<()> {
    let wanted = secs as i128 * 1000 + nanos as i128 / 1_000_000;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i128);
    // A date before 2020 means the host's own clock is wrong.
    if (wanted - now).abs() < TOLERANCE_MS || secs < 1_577_836_800 {
        return Ok(());
    }
    // Counted in units of 100 nanoseconds since 1601.
    let ticks = (secs + 11_644_473_600) as u64 * 10_000_000 + nanos as u64 / 100;
    let file_time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut time = SYSTEMTIME::default();
    unsafe {
        windows::Win32::System::Time::FileTimeToSystemTime(&file_time, &mut time)?;
        SetSystemTime(&time)
    }
}

/// Programs with unsaved work may still object, exactly as when the user shuts down from the Start menu.
pub fn shut_down(reboot: bool) -> Result<()> {
    enable_privilege(SE_SHUTDOWN_NAME)?;
    let reason = SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_MINOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
    unsafe { InitiateSystemShutdownExW(None, None, 0, false, reboot, reason) }
}

pub fn can_hibernate() -> bool {
    unsafe { IsPwrHibernateAllowed() != 0 }
}

pub fn hibernate() -> anyhow::Result<()> {
    ensure!(can_hibernate(), "Windows cannot hibernate. Check hibernation in the guest's Power Options.");
    enable_privilege(SE_SHUTDOWN_NAME).context("EmuPilot Tools could not obtain the guest shutdown privilege")?;
    if unsafe { SetSuspendState(1, 0, 0) } == 0 {
        return Err(Error::from_thread()).context("Windows refused to hibernate. Check the guest's Power Options");
    }
    Ok(())
}

/// Starts the part of Windows that connects to the shared folders, without its usual limits: 50 MB for a file
/// and about a thousand files in a folder.
pub fn prepare_web_client() -> Result<()> {
    const PARAMETERS: PCWSTR = w!(r"SYSTEM\CurrentControlSet\Services\WebClient\Parameters");
    let raise = |name: PCWSTR, limit: u32| unsafe {
        let mut value = 0u32;
        let mut size = size_of::<u32>() as u32;
        let current = Some(&mut value as *mut _ as *mut _);
        let _ = RegGetValueW(HKEY_LOCAL_MACHINE, PARAMETERS, name, RRF_RT_REG_DWORD, None, current, Some(&mut size));
        let wanted = Some(&limit as *const _ as *const _);
        value < limit
            && RegSetKeyValueW(HKEY_LOCAL_MACHINE, PARAMETERS, name, REG_DWORD.0, wanted, size_of::<u32>() as u32)
                .is_ok()
    };
    unsafe {
        let manager = Owned::new(OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?);
        let rights = SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS;
        let service = Owned::new(OpenServiceW(*manager, w!("WebClient"), rights)?);
        let raised = [raise(w!("FileSizeLimitInBytes"), u32::MAX), raise(w!("FileAttributesLimitInBytes"), 256 << 20)];
        let mut status = SERVICE_STATUS::default();
        if raised.contains(&true) && ControlService(*service, SERVICE_CONTROL_STOP, &mut status).is_ok() {
            // It only looks at its limits when it starts.
            for _ in 0..50 {
                if QueryServiceStatus(*service, &mut status).is_err() || status.dwCurrentState == SERVICE_STOPPED {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        match StartServiceW(*service, None) {
            Err(e) if e.code() != ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => Err(e),
            _ => Ok(()),
        }
    }
}

fn enable_privilege(name: PCWSTR) -> Result<()> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)?;
        let mut wanted = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
        wanted.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let result = LookupPrivilegeValueW(None, name, &mut wanted.Privileges[0].Luid)
            .and_then(|_| AdjustTokenPrivileges(token, false, Some(&wanted), 0, None, None));
        let _ = CloseHandle(token);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_this_computer() {
        assert!(os_name().starts_with("Windows"), "{}", os_name());
        assert!(!host_name().is_empty());
        let addresses = addresses();
        assert!(addresses.iter().all(|a| a.parse::<std::net::IpAddr>().is_ok()), "{addresses:?}");
        assert!(addresses.contains(&"127.0.0.1".to_string()));
    }
}
