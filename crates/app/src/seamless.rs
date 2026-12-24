//! What EmuPilot Tools adds to a running guest: a shared clipboard and Seamless. And files that are dropped on it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emupilot_core::display::DisplayEvent;
use emupilot_core::vm::Vm;
use emupilot_tools_proto::copied::CopiedFiles;
use emupilot_tools_proto::{ClipboardKind, FILE_CHUNK, FileCall, GuestMessage, HostMessage};
use emupilot_winkit::clipboard::{self, Content};
use emupilot_winkit::promise::{self, PromisedFile};
use uuid::Uuid;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::App;
use crate::gfx::{Align, Canvas, Font, Rect};
use crate::icons::Icon;
use crate::unity::Seamless;
use crate::win::*;

// ---- Clipboard -----------------------------------------------------------------------------------------

/// What each guest's clipboard is known to hold. Comparing contents keeps the two sides from sending the
/// same thing back and forth forever.
struct Known {
    sequence: u32,
    content: u64,
}

static KNOWN: Mutex<Option<HashMap<Uuid, Known>>> = Mutex::new(None);
/// The guest that had the keyboard last, and when it lost it.
static LAST_INPUT: Mutex<Option<(Uuid, Instant)>> = Mutex::new(None);

/// A copy made just before leaving the guest still counts.
const GRACE: Duration = Duration::from_secs(3);

fn remember(id: Uuid, known: Known) {
    KNOWN.lock().unwrap().get_or_insert_default().insert(id, known);
}

fn guest_with_input(app: &App) -> Option<Arc<Vm>> {
    if app.console.has_input() {
        return app.console.vm();
    }
    app.unity.borrow().values().find(|u| u.has_input()).map(|u| u.vm.clone())
}

pub fn host_clipboard_changed(app: &App) {
    if let Some(vm) = guest_with_input(app) {
        input_gained(app.hwnd.get(), &vm);
    }
}

/// The host's clipboard only goes to the guest the user is working in.
pub fn input_gained(owner: HWND, vm: &Arc<Vm>) {
    let status = vm.status();
    let sequence = unsafe { GetClipboardSequenceNumber() };
    let current = KNOWN.lock().unwrap().as_ref().and_then(|k| k.get(&vm.id)).is_some_and(|k| k.sequence == sequence);
    if current || !status.config.options.copy_paste || status.guest.tools.is_none() {
        return;
    }
    let (vm, owner) = (vm.clone(), owner.0 as isize);
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let Some(content) = clipboard::read(HWND(owner as *mut _)) else { return };
        let mark = content.fingerprint();
        // Files can have changed under the same names. They never come back from the guest.
        let files = matches!(content, Content::Files(_));
        let same =
            !files && KNOWN.lock().unwrap().as_ref().and_then(|k| k.get(&vm.id)).is_some_and(|k| k.content == mark);
        remember(vm.id, Known { sequence, content: mark });
        if !same {
            let (kind, payload) = match &content {
                Content::Text(text) => (ClipboardKind::Text, text.as_bytes()),
                Content::Picture(png) => (ClipboardKind::Image, png.as_slice()),
                Content::Files(paths) => return offer_files(&vm, paths),
            };
            let _ = vm.send_tools(&HostMessage::Clipboard { kind }, payload);
        }
    });
}

fn offer_files(vm: &Vm, paths: &[PathBuf]) {
    if let Err(e) = vm.offer_files(paths) {
        let problem = format!("The copied files cannot be pasted in the guest: {e:#}");
        on_ui(move || crate::app::app().shell.say(&problem));
    }
}

pub fn input_lost(id: Uuid) {
    *LAST_INPUT.lock().unwrap() = Some((id, Instant::now()));
}

/// A guest may only change the host's clipboard while the user is, or was a moment ago, working in it.
fn accept_clipboard(app: &App, vm: &Arc<Vm>, kind: ClipboardKind, payload: Vec<u8>) {
    let recent = LAST_INPUT.lock().unwrap().is_some_and(|(id, at)| id == vm.id && at.elapsed() < GRACE);
    let has_input = guest_with_input(app).is_some_and(|v| v.id == vm.id);
    if !(has_input || recent) || !vm.status().config.options.copy_paste {
        return;
    }
    let content = match kind {
        ClipboardKind::Text => Content::Text(String::from_utf8_lossy(&payload).into_owned()),
        ClipboardKind::Image => Content::Picture(payload),
        ClipboardKind::Files => return accept_files(vm, &payload),
    };
    let (id, owner) = (vm.id, app.hwnd.get().0 as isize);
    remember(id, Known { sequence: 0, content: content.fingerprint() });
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _ = clipboard::write(HWND(owner as *mut _), &content);
    });
}

/// Files that were copied in the guest can be pasted here. They are read from the guest when that happens.
fn accept_files(vm: &Arc<Vm>, payload: &[u8]) {
    let Some(list) = CopiedFiles::parse(payload) else { return };
    let (files, paths): (Vec<_>, Vec<_>) = list
        .files
        .into_iter()
        .map(|f| (PromisedFile { name: f.name, folder: f.folder, size: f.size, modified: f.modified }, f.path))
        .unzip();
    let vm = Arc::downgrade(vm);
    let fetch = move |file: usize, offset: u64, length: usize| {
        let gone = || std::io::Error::other("The virtual machine is gone.");
        let path = paths.get(file).cloned().ok_or_else(gone)?;
        let call = FileCall::Read { path, offset, length: length.min(FILE_CHUNK) as u32 };
        match vm.upgrade().ok_or_else(gone)?.guest_file(false, call, &[]) {
            Ok(Ok((_, bytes))) => Ok(bytes),
            Ok(Err(e)) => Err(std::io::Error::other(format!("{e:?}"))),
            Err(e) => Err(std::io::Error::other(format!("{e:#}"))),
        }
    };
    std::thread::spawn(move || promise::offer(files, Arc::new(fetch)));
}

// ---- Files ---------------------------------------------------------------------------------------------

pub fn send_files(app: &App, vm: &Arc<Vm>, files: Vec<PathBuf>) {
    if let Err(e) = vm.reach() {
        show_error(app.hwnd.get(), "The files cannot be copied to the guest", &e.to_string());
        return;
    }
    app.shell.say("Copying to the guest's desktop...");
    let work = move |vm: &Arc<Vm>| vm.send_files(&files);
    app.task_then(vm, "Not everything could be copied to the guest", work, |copied| {
        let what = if copied.files == 1 { "The file is".into() } else { format!("{} files are", copied.files) };
        crate::app::app().shell.say(&format!("{what} on the guest's desktop."));
    });
}

// ---- Scaling -------------------------------------------------------------------------------------------

thread_local! {
    /// What each guest was told last.
    static TOLD: RefCell<HashMap<Uuid, [HostMessage; 2]>> = RefCell::default();
}

/// Tells Tools how the guest should present itself. Text and programs should be as large in it as next to it.
fn share_wishes(app: &App, vm: &Vm) {
    let status = vm.status();
    if status.guest.tools.is_none() || !status.power.is_live() {
        return;
    }
    let options = &status.config.options;
    let percent = if options.match_scaling { (dpi_scale(app.hwnd.get()) * 100.0).round() as u32 } else { 0 };
    let shared = &options.shared_folders;
    let enabled = shared.active().next().is_some();
    let wishes = [
        HostMessage::SetScale { percent },
        HostMessage::SharedFolders { enabled, map_drive: shared.map_drive, port: 0 },
    ];
    let told = TOLD.with_borrow(|t| t.get(&vm.id).cloned());
    let is_new = |index: usize| told.as_ref().is_none_or(|t| t[index] != wishes[index]);
    if (0..wishes.len()).filter(|i| is_new(*i)).all(|i| vm.send_tools(&wishes[i], &[]).is_ok()) {
        TOLD.with_borrow_mut(|t| t.insert(vm.id, wishes));
    }
}

// ---- Events --------------------------------------------------------------------------------------------

pub fn on_display(app: &App, id: Uuid, event: DisplayEvent) {
    let unity = app.unity.borrow().get(&id).cloned();
    if let Some(unity) = unity {
        unity.on_display(event);
    }
}

pub fn on_tools(app: &App, id: Uuid, message: GuestMessage, payload: Vec<u8>) {
    let Some(vm) = app.vm(id) else { return };
    let unity = app.unity.borrow().get(&id).cloned();
    match message {
        GuestMessage::Clipboard { kind } => accept_clipboard(app, &vm, kind, payload),
        GuestMessage::Hello { .. } => {
            KNOWN.lock().unwrap().get_or_insert_default().remove(&id);
            if guest_with_input(app).is_some_and(|v| v.id == id) {
                input_gained(app.hwnd.get(), &vm);
            }
            // The user session inside the guest was replaced, and the new one has not heard of Seamless.
            if let Some(unity) = unity {
                unity.announce();
            }
            TOLD.with_borrow_mut(|t| t.remove(&id));
            share_wishes(app, &vm);
            app.console.layout_changed();
        }
        GuestMessage::Windows { active, windows, .. } => {
            if let Some(unity) = unity {
                unity.update(active, windows);
            }
        }
        GuestMessage::Icon { id } => {
            if let Some(unity) = unity {
                unity.set_icon(id, &payload);
            }
        }
        GuestMessage::Apps { apps } => {
            if let Some(unity) = unity {
                unity.set_apps(apps);
            }
        }
        _ => {}
    }
}

// ---- Seamless ---------------------------------------------------------------------------------------------

pub fn in_unity(vm: Option<&Vm>) -> bool {
    vm.is_some_and(|vm| crate::app::try_app().is_some_and(|a| a.unity.borrow().contains_key(&vm.id)))
}

pub fn toggle(app: &App, vm: &Arc<Vm>) {
    if app.unity.borrow().contains_key(&vm.id) {
        leave(app, vm.id);
        return;
    }
    let Some(session) = vm.session() else { return };
    app.leave_full_screen();
    let unity = Seamless::enter(app, vm, &session);
    app.unity.borrow_mut().insert(vm.id, unity);
    app.refresh();
    let _ = unsafe { ShowWindow(app.hwnd.get(), SW_MINIMIZE) };
}

pub fn leave(app: &App, id: Uuid) {
    let unity = app.unity.borrow_mut().remove(&id);
    if let Some(unity) = unity {
        unity.close();
        let hwnd = app.hwnd.get();
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        on_ui(move || {
            let app = crate::app::app();
            app.refresh();
            app.console.layout_changed();
        });
    }
}

/// Ends Seamless for guests that can no longer take part, and keeps the others drawing at full speed.
pub fn sync(app: &App) {
    for vm in app.vms.borrow().iter() {
        share_wishes(app, vm);
    }
    let active: Vec<_> = app.unity.borrow().values().cloned().collect();
    for unity in active {
        let status = unity.vm.status();
        if status.power.is_live() && status.guest.tools.is_some() {
            unity.keep_visible();
        } else {
            leave(app, unity.vm.id);
        }
    }
}

pub fn paint_placeholder(c: &Canvas) {
    c.clear(0x1B2733);
    let size = c.u(64.0);
    let middle = (c.height / 2.0).floor();
    c.icon(Icon::Seamless, ((c.width - size) / 2.0).floor(), middle - c.u(90.0), size, false);
    let line = |y: f32| Rect::new(0.0, middle + c.u(y), c.width, c.u(26.0));
    c.text("This virtual machine is in Seamless", line(-8.0), Font::Title, 0xFFFFFF, Align::Center);
    let hint = "Its windows are on your desktop. Choose View > Seamless to bring them back here.";
    c.text(hint, line(26.0), Font::Normal, 0xB8C7D6, Align::Center);
}
