//! Looks for updates, gets them in the background, and starts the app again to install them.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use emupilot_core::download::download;
use emupilot_core::prefs::Prefs;
use emupilot_core::update::{self, Start, Update};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION_TYPE, TokenElevationType, TokenElevationTypeFull};
use windows::Win32::System::Threading::{GetExitCodeProcess, TerminateProcess, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

use crate::app::{App, Cmd, PREFERENCES, app};
use crate::dialogs::with_progress;
use crate::icons::Icon;
use crate::launch;
use crate::shell::Notice;
use crate::surface::Target;
use crate::win::*;

const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// The app starts again after it has ended.
pub static RESTART: AtomicBool = AtomicBool::new(false);

/// There is nothing to [`confirm`] any more.
static CONFIRMED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub struct Updates {
    last_look: Cell<Option<Instant>>,
    news: RefCell<Option<News>>,
}

enum News {
    /// Downloaded, and installed by the next start.
    Ready(String),
    /// The user has to install this, because the app may not change its own folder.
    Available(String),
}

impl Updates {
    /// What the home page says about updates.
    pub fn notice(&self) -> Option<Notice> {
        let (text, action) = match self.news.borrow().as_ref()? {
            News::Ready(version) => {
                let text = format!("Version {version} is ready and will be used the next time the app starts.");
                (text, ("Restart now", Target::Cmd(Cmd::InstallUpdate)))
            }
            News::Available(version) => {
                (format!("Version {version} is available."), ("Download", Target::Link(update::PAGE)))
            }
        };
        Some(Notice { icon: Icon::Info, text, action: Some(action) })
    }
}

/// Installs the update that waits for it, if there is one, and starts it with `start`. Returns whether another version
/// runs now. If the new one does not, the old one is back.
pub fn install(data_dir: &Path, start: impl FnOnce(&Path) -> Result<()>) -> Result<bool> {
    if !update::IS_RELEASE {
        return Ok(false);
    }
    let app = std::env::current_exe()?;
    let trial = update::starting(&app);
    if trial == Start::OnTrial {
        return Ok(false);
    }
    let result = install_or_undo(data_dir, &app, trial, start);
    // The old files could not come back. The next start needs them to try again.
    if !matches!(result, Ok(true)) && update::is_on_trial(&app) {
        CONFIRMED.store(true, Ordering::SeqCst);
    }
    result
}

fn install_or_undo(data_dir: &Path, app: &Path, trial: Start, start: impl FnOnce(&Path) -> Result<()>) -> Result<bool> {
    if let Start::Failed(version) = trial {
        update::has_failed(data_dir, &version);
        update::undo(app)?;
        return start(app).map(|()| true);
    }
    if can_be_misled() {
        return Ok(false);
    }
    let prefs = Prefs::load(&data_dir.join(PREFERENCES));
    let Some(staged) = update::staged(data_dir, wants_previews(&prefs)) else { return Ok(false) };
    let version = staged.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if let Err(e) = update::install(&staged, app) {
        update::could_not_install(data_dir, &version);
        return Err(e);
    }
    if let Err(e) = start(app) {
        update::has_failed(data_dir, &version);
        return Err(update::undo(app).err().map_or(e, |worse| worse.context("The version before did not come back")));
    }
    Ok(true)
}

/// Whether this process may do more than others of the same user. They can write to the folder where updates wait, and
/// must not get its rights that way.
fn can_be_misled() -> bool {
    let mut kind = TOKEN_ELEVATION_TYPE::default();
    let mut size = 0;
    let result = unsafe {
        // SAFETY: The pointer and the length describe `kind`.
        let length = size_of_val(&kind) as u32;
        let token = HANDLE(std::ptr::without_provenance_mut(-4isize as usize));
        GetTokenInformation(token, TokenElevationType, Some((&raw mut kind).cast()), length, &mut size)
    };
    result.is_err() || kind == TokenElevationTypeFull
}

/// Whether the user wants previews. Without a decision, those who use one get the next.
fn wants_previews(prefs: &Prefs) -> bool {
    prefs.update_to_previews.unwrap_or_else(update::is_preview)
}

/// Starts the program that is in the place of `app` now, and makes sure that it runs. `is_running` tells whether any
/// process is the running app.
pub fn start(app: &Path, arguments: &[OsString], in_background: bool, is_running: impl Fn() -> bool) -> Result<()> {
    let child: OwnedHandle = match in_background {
        true => launch::in_background()?,
        false => Command::new(app).args(arguments).spawn()?.into(),
    };
    let process = HANDLE(child.as_raw_handle());
    let start = Instant::now();
    let mut has_ended = false;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        if !has_ended && unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 {
            let mut code = 0;
            unsafe { GetExitCodeProcess(process, &mut code) }?;
            ensure!(code == 0, "The new version ended right after its start (exit code {code:#x}).");
            // It leaves again when the user has started yet another one in the meantime.
            has_ended = true;
        }
        // Before it says so, it may still wait for someone to close a message that something it needs is missing.
        let has_started = update::has_started(app) || is_running();
        if has_started && (has_ended || start.elapsed() > Duration::from_secs(3)) {
            return Ok(());
        }
        if !has_started && start.elapsed() > Duration::from_secs(30) {
            unsafe {
                let _ = TerminateProcess(process, 1);
                WaitForSingleObject(process, 5000);
            }
            bail!("The new version did not start.");
        }
    }
}

/// Ends the trial of this version, which has run for a while or ended as it should.
pub fn confirm() {
    if update::IS_RELEASE
        && !CONFIRMED.swap(true, Ordering::SeqCst)
        && let Ok(app) = std::env::current_exe()
    {
        update::confirm(&app);
    }
}

fn can_install() -> bool {
    !can_be_misled() && std::env::current_exe().is_ok_and(|app| update::can_install(&app))
}

impl App {
    pub fn wants_previews(&self) -> bool {
        self.prefs(wants_previews)
    }

    /// Gets a new version in the background once a day. This is called every minute.
    pub fn look_for_updates(&self) {
        let recent = self.updates.last_look.get().is_some_and(|t| t.elapsed() < INTERVAL);
        if !update::IS_RELEASE || recent || !self.prefs(|p| p.update) {
            return;
        }
        self.updates.last_look.set(Some(Instant::now()));
        let (data, previews) = (self.data_dir.clone(), self.wants_previews());
        std::thread::spawn(move || {
            let fetch = |url: &str, target: &Path| download(url, target, &|_| true);
            // Without a connection there is nothing to say. The next attempt is tomorrow.
            let Ok(Some(found)) = update::find(previews, &fetch) else { return };
            if update::failed_before(&data, &found) {
                return;
            }
            let version = found.version.to_string();
            let news = if !can_install() {
                News::Available(version)
            } else if update::prepare(&data, &found, &fetch, &|| true).is_ok() {
                News::Ready(version)
            } else {
                return;
            };
            on_ui(move || {
                let app = app();
                // The user may have changed the preferences since.
                if app.prefs(|p| p.update) && app.wants_previews() == previews {
                    app.tell(news);
                } else {
                    update::forget(&data);
                }
            });
        });
    }

    /// Starts over after the user has changed what updates to get.
    pub fn forget_updates(&self) {
        update::forget(&self.data_dir);
        *self.updates.news.borrow_mut() = None;
        self.updates.last_look.set(None);
    }

    fn tell(&self, news: News) {
        *self.updates.news.borrow_mut() = Some(news);
        self.refresh();
    }

    /// Looks for a new version because the user asks for it.
    pub fn check_for_updates(&self) {
        let owner = self.hwnd.get();
        let current = format!("This is version {}.", update::VERSION);
        if !update::IS_RELEASE {
            let detail = format!("{current} It was not made by a release, so it does not update itself.");
            if ask(owner, "This build has no updates", &detail, Tone::Info, &["Show Releases", "Close"], 1) == Some(0) {
                shell_open(owner, update::PAGE);
            }
            return;
        }
        let previews = self.wants_previews();
        let found = with_progress(owner, "Looking for updates", true, move |p| {
            update::find(previews, &|url, target| download(url, target, &|_| !p.is_cancelled()))
        });
        let found = match found {
            None => return,
            Some(Err(e)) => return show_error(owner, "Updates could not be looked for", &format!("{e:#}")),
            Some(Ok(None)) => {
                ask(owner, "EmuPilot Workstation is up to date", &current, Tone::Info, &["OK"], 0);
                return;
            }
            Some(Ok(Some(found))) => found,
        };
        let title = format!("Version {} is available", found.version);
        if !can_install() {
            let detail =
                format!("{current} The app may not change the folder it is in, so download the new one there.");
            if ask(owner, &title, &detail, Tone::Info, &["Show Releases", "Not Now"], 0) == Some(0) {
                shell_open(owner, update::PAGE);
            }
            return;
        }
        let detail = format!("{current} The app starts again to install the new one.");
        match ask(owner, &title, &detail, Tone::Info, &["Update", "Release Notes", "Not Now"], 0) {
            Some(0) => self.update_to(found),
            Some(1) => shell_open(owner, update::PAGE),
            _ => {}
        }
    }

    fn update_to(&self, found: Update) {
        let (data, version) = (self.data_dir.clone(), found.version.to_string());
        let ready = with_progress(self.hwnd.get(), "Downloading the update", true, move |p| {
            let fetch = |url: &str, target: &Path| {
                download(url, target, &|size| {
                    p.label(&format!("Downloading the update: {:.1} MB", size as f64 / 1e6));
                    !p.is_cancelled()
                })
            };
            update::prepare(&data, &found, &fetch, &|| !p.is_cancelled())?;
            // It may have been there already.
            ensure!(!p.is_cancelled(), "The download was cancelled.");
            Ok(())
        });
        match ready {
            None => {}
            Some(Err(e)) => show_error(self.hwnd.get(), "The update could not be downloaded", &format!("{e:#}")),
            Some(Ok(())) => {
                self.tell(News::Ready(version));
                self.restart_for_update();
            }
        }
    }

    /// Ends the app and starts it again. Virtual machines do not notice.
    pub fn restart_for_update(&self) {
        let owner = self.hwnd.get();
        let is_busy = || {
            if !self.is_working() {
                return false;
            }
            let detail = "Something is still being done for a virtual machine or an agent. The update is installed the \
                          next time the app starts, or choose Restart now on the home page later.";
            ask(owner, "The app cannot restart right now", detail, Tone::Info, &["OK"], 0);
            true
        };
        if is_busy() {
            return;
        }
        let detail = "They keep running while the app starts again, and appear in it afterwards. A virtual machine that \
                      restarts itself in that moment turns off instead.";
        let buttons = ["Restart the App", "Cancel"];
        if !self.running().is_empty()
            && ask(owner, "Virtual machines are still running", detail, Tone::Info, &buttons, 0) != Some(0)
        {
            return;
        }
        // Work can begin while the question is open.
        if is_busy() {
            return;
        }
        if self.full_screen.get().is_some() {
            self.leave_full_screen();
        }
        self.shell.save_notes(self);
        self.shell.save_window(self);
        self.close_guest_windows();
        self.running().iter().for_each(|vm| vm.detach());
        RESTART.store(true, Ordering::SeqCst);
        let _ = unsafe { DestroyWindow(owner) };
    }
}
