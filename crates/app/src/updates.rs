//! Looks for updates, gets them in the background, and starts the app again to install them.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use emupilot_core::download::download;
use emupilot_core::update::{self, Update};
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

use crate::app::{App, Cmd, app};
use crate::dialogs::with_progress;
use crate::icons::Icon;
use crate::launch;
use crate::shell::Notice;
use crate::surface::Target;
use crate::win::*;

const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// The app starts again after it has ended.
pub static RESTART: AtomicBool = AtomicBool::new(false);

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

/// Installs the update that waits for it, if there is one.
pub fn install(data_dir: &Path) -> Option<Result<()>> {
    let app = std::env::current_exe().ok()?;
    if !update::IS_RELEASE {
        return None;
    }
    update::clean_up(&app);
    let staged = update::staged(data_dir)?;
    Some(update::install(&staged, &app))
}

/// Starts the program that is in the place of this one now.
pub fn start(arguments: &[OsString], in_background: bool) -> std::io::Result<()> {
    if in_background {
        return launch::in_background();
    }
    Command::new(std::env::current_exe()?).args(arguments).spawn().map(drop)
}

fn can_install() -> bool {
    std::env::current_exe().is_ok_and(|app| update::can_install(&app))
}

impl App {
    /// Whether the user wants previews. Without a decision, those who use one get the next.
    pub fn wants_previews(&self) -> bool {
        self.prefs(|p| p.update_to_previews).unwrap_or_else(update::is_preview)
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
            let Ok(Some(found)) = update::find(&data, previews, &fetch) else { return };
            let version = found.version.to_string();
            let news = if !can_install() {
                News::Available(version)
            } else if update::prepare(&data, &found, &fetch).is_ok() {
                News::Ready(version)
            } else {
                return;
            };
            on_ui(move || app().tell(news));
        });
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
        let (data, previews) = (self.data_dir.clone(), self.wants_previews());
        let found = with_progress(owner, "Looking for updates", true, move |p| {
            update::find(&data, previews, &|url, target| download(url, target, &|_| !p.is_cancelled()))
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
            update::prepare(&data, &found, &|url, target| {
                download(url, target, &|size| {
                    p.label(&format!("Downloading the update: {:.1} MB", size as f64 / 1e6));
                    !p.is_cancelled()
                })
            })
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
        if self.is_working() {
            let detail = "Something is still being done for a virtual machine or an agent. The update is installed the \
                          next time the app starts, or choose Restart now on the home page later.";
            ask(owner, "The app cannot restart right now", detail, Tone::Info, &["OK"], 0);
            return;
        }
        let running = self.running();
        let detail = "They keep running while the app starts again, and appear in it afterwards. A virtual machine that \
                      restarts itself in that moment turns off instead.";
        let buttons = ["Restart the App", "Cancel"];
        if !running.is_empty()
            && ask(owner, "Virtual machines are still running", detail, Tone::Info, &buttons, 0) != Some(0)
        {
            return;
        }
        if self.full_screen.get().is_some() {
            self.leave_full_screen();
        }
        self.shell.save_notes(self);
        self.shell.save_window(self);
        running.iter().for_each(|vm| vm.detach());
        RESTART.store(true, Ordering::SeqCst);
        let _ = unsafe { DestroyWindow(owner) };
    }
}
