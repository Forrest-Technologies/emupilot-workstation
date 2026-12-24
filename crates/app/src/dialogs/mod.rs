//! Dialog boxes, one module per subject.

pub mod about;
pub mod agents;
pub mod clone;
pub mod download;
pub mod import;
pub mod networks;
pub mod new_vm;
pub mod preferences;
pub mod settings;
pub mod snapshots;
pub mod transfer;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{Result, anyhow, bail};
use emupilot_core::model::{Arch, Firmware};
use emupilot_core::vm::Vm;
use windows::Win32::Foundation::HWND;

use crate::form::{CANCEL, Event, Form, OK, run};

/// Shared between a slow job and the dialog that shows how far it is.
#[derive(Default)]
pub struct Progress {
    percent: Mutex<Option<f32>>,
    label: Mutex<String>,
    cancelled: AtomicBool,
}

impl Progress {
    pub fn set(&self, percent: f32) {
        *self.percent.lock().unwrap() = Some(percent);
    }

    pub fn label(&self, text: &str) {
        *self.label.lock().unwrap() = text.to_owned();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Runs `work` on another thread behind a modal progress dialog. `None` means the user cancelled it.
pub fn with_progress<T: Send + 'static>(
    owner: HWND,
    title: &str,
    can_cancel: bool,
    work: impl FnOnce(&Progress) -> Result<T> + Send + 'static,
) -> Option<Result<T>> {
    let progress = Arc::new(Progress::default());
    progress.label(title);
    let shared = progress.clone();
    let thread = std::thread::spawn(move || work(&shared));
    let result = wait(owner, title, can_cancel, &progress, thread, &|| {});
    if progress.is_cancelled() && result.is_err() { None } else { Some(result) }
}

/// Runs an operation of a VM behind a dialog that shows what the VM reports about it.
pub fn with_vm<T: Send + 'static>(
    owner: HWND,
    vm: &Arc<Vm>,
    title: &str,
    work: impl FnOnce(&Arc<Vm>) -> Result<T> + Send + 'static,
) -> Result<T> {
    let progress = Arc::new(Progress::default());
    progress.label(title);
    let worker = vm.clone();
    let thread = std::thread::spawn(move || work(&worker));
    wait(owner, title, false, &progress, thread, &|| {
        if let Some(activity) = vm.status().activity {
            progress.label(&activity.label);
            *progress.percent.lock().unwrap() = activity.percent;
        }
    })
}

fn wait<T>(
    owner: HWND,
    title: &str,
    can_cancel: bool,
    progress: &Progress,
    thread: JoinHandle<Result<T>>,
    poll: &dyn Fn(),
) -> Result<T> {
    const LABEL: u16 = 10;
    const BAR: u16 = 11;
    let mut form = Form::new(title, 230, if can_cancel { 62 } else { 42 });
    form.text(LABEL, title, 8, 8, 214, 10).progress(BAR, 8, 22, 214);
    if can_cancel {
        form.button(CANCEL, "Cancel", 172, 42, 50);
    }
    run(owner, &form, &mut |d, e| {
        match e {
            Event::Init => d.start_timer(100),
            Event::Timer => {
                if thread.is_finished() {
                    d.end(1);
                } else {
                    poll();
                    d.set_text(LABEL, &progress.label.lock().unwrap());
                    d.set_progress(BAR, *progress.percent.lock().unwrap());
                }
            }
            // The job notices and stops by itself; the dialog stays until it has.
            Event::Cancel => {
                if can_cancel {
                    progress.cancelled.store(true, Ordering::Relaxed);
                    progress.label("Cancelling...");
                    d.enable(CANCEL, false);
                }
            }
            _ => return false,
        }
        true
    });
    thread.join().unwrap_or_else(|_| Err(anyhow!("The operation failed unexpectedly.")))
}

/// Asks for one line of text, which `check` can refuse.
pub fn prompt(
    owner: HWND,
    title: &str,
    label: &str,
    initial: &str,
    check: impl Fn(&str) -> Result<()>,
) -> Option<String> {
    let mut form = Form::new(title, 220, 62);
    form.label(label, 8, 8, 200, 9).edit(10, 8, 18, 204).ok_cancel("OK");
    let mut text = String::new();
    let code = run(owner, &form, &mut |d, e| match e {
        Event::Init => {
            d.set_text(10, initial);
            d.focus(10);
            true
        }
        Event::Click(OK) => {
            text = d.text(10).trim().to_owned();
            match check(&text) {
                Ok(()) => false,
                Err(e) => {
                    d.complain(10, &e.to_string());
                    true
                }
            }
        }
        _ => false,
    });
    (code == 1).then_some(text)
}

pub fn firmware_choices(arch: Arch) -> &'static [(Firmware, &'static str)] {
    match arch {
        Arch::Aarch64 => &[(Firmware::Uefi, "UEFI")],
        Arch::X86_64 => {
            &[(Firmware::Bios, "BIOS"), (Firmware::Uefi, "UEFI"), (Firmware::UefiSecure, "UEFI with Secure Boot")]
        }
    }
}

/// Accepts paths as people paste them, including the quotes Explorer adds.
pub fn path_from(text: &str) -> Result<PathBuf> {
    let text = text.trim().trim_matches('"').trim();
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        bail!("Enter a complete path that starts with a drive letter.");
    }
    Ok(path)
}
