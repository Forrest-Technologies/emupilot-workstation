//! The network drive that shows the shared folders in Explorer. It belongs to the user's session, because
//! drive letters do.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::WNet::*;
use windows::Win32::Storage::FileSystem::GetLogicalDrives;
use windows::Win32::System::Registry::*;
use windows::core::*;

use crate::dav::SHARE;
use crate::log;

const RETRY: Duration = Duration::from_secs(3);
const ATTEMPTS: u32 = 10;

fn address(port: u16) -> String {
    format!(r"\\localhost@{port}\{SHARE}")
}

fn is_ours(address: &str) -> bool {
    let port = address.strip_prefix(r"\\localhost@").and_then(|a| a.strip_suffix(&format!(r"\{SHARE}")));
    port.is_some_and(|p| p.parse::<u16>().is_ok())
}

fn local_name(letter: u8) -> HSTRING {
    HSTRING::from(format!("{}:", letter as char))
}

/// Letters that lead to our server, and where exactly.
fn existing() -> Vec<(u8, String)> {
    let look = |letter: u8| {
        let mut text = [0u16; 512];
        let mut size = text.len() as u32;
        let found = unsafe { WNetGetConnectionW(&local_name(letter), Some(PWSTR(text.as_mut_ptr())), &mut size) };
        let end = text.iter().position(|c| *c == 0)?;
        let address = String::from_utf16_lossy(&text[..end]);
        (found == NO_ERROR && is_ours(&address)).then_some((letter, address))
    };
    (b'A'..=b'Z').filter_map(look).collect()
}

fn disconnect(letter: u8) {
    let _ = unsafe { WNetCancelConnection2W(&local_name(letter), NET_CONNECT_FLAGS(0), true) };
}

/// Explorer would otherwise show the name of the server as well.
fn set_label(port: u16) {
    let key = HSTRING::from(format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2\##localhost@{port}#{SHARE}"
    ));
    let label: Vec<u16> = SHARE.encode_utf16().chain([0]).collect();
    let size = size_of_val(&label[..]) as u32;
    let value = Some(label.as_ptr() as *const _);
    let _ = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, w!("_LabelFromReg"), REG_SZ.0, value, size) };
}

/// Returns `false` if it is worth another try.
fn connect(port: u16) -> bool {
    let wanted = address(port);
    let (right, wrong): (Vec<_>, Vec<_>) = existing().into_iter().partition(|(_, a)| *a == wanted);
    wrong.iter().for_each(|(letter, _)| disconnect(*letter));
    if !right.is_empty() {
        return true;
    }
    set_label(port);
    let mut remote: Vec<u16> = wanted.encode_utf16().chain([0]).collect();
    // The letters at the end of the alphabet are the least likely to be missed by something else.
    let taken = unsafe { GetLogicalDrives() };
    for letter in (b'D'..=b'Z').rev().filter(|l| taken & 1 << (l - b'A') == 0) {
        let mut local: Vec<u16> = local_name(letter).iter().copied().chain([0]).collect();
        let resource = NETRESOURCEW {
            dwType: RESOURCETYPE_DISK,
            lpLocalName: PWSTR(local.as_mut_ptr()),
            lpRemoteName: PWSTR(remote.as_mut_ptr()),
            ..Default::default()
        };
        match unsafe { WNetAddConnection2W(&resource, None, None, CONNECT_TEMPORARY) } {
            NO_ERROR => return true,
            // Letters can be reserved without being in use.
            ERROR_ALREADY_ASSIGNED | ERROR_DEVICE_ALREADY_REMEMBERED | ERROR_BAD_DEVICE => {}
            _ => return false,
        }
    }
    log("No drive letter is left for the shared folders");
    true
}

/// Follows the wishes of the host: the port of the server, or nothing if there should be no drive.
pub fn keep(wishes: &Receiver<Option<u16>>) {
    let mut wish = wishes.recv().ok().flatten();
    let mut attempts = 0;
    loop {
        let done = match wish {
            Some(port) => connect(port),
            None => {
                existing().iter().for_each(|(letter, _)| disconnect(*letter));
                true
            }
        };
        attempts += 1;
        if !done && attempts == ATTEMPTS {
            log("The drive for the shared folders could not be connected");
        }
        let next = if done || attempts >= ATTEMPTS {
            wishes.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            wishes.recv_timeout(RETRY)
        };
        match next {
            Ok(new) => (wish, attempts) = (new, 0),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Without Tools nothing would answer behind the letter.
pub fn remove() {
    existing().iter().for_each(|(letter, _)| disconnect(*letter));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_its_own_drives() {
        assert!(is_ours(&address(9843)));
        for other in [r"\\localhost@80\Else", r"\\server\Shared Folders", r"\\localhost@x\Shared Folders"] {
            assert!(!is_ours(other), "{other}");
        }
    }
}
