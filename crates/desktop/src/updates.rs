//! Use the Windows release selection, checksums, staged install and trial rollback.
use super::*;
use emupilot_core::{
    download,
    update::{self, Start},
};
use std::{os::unix::process::CommandExt, process::Command, time::Instant};

#[derive(Default)]
pub(super) struct Updates {
    dir: Option<PathBuf>,
    trial: Option<(PathBuf, Instant)>,
    checking: Option<mpsc::Receiver<Result<String>>>,
}
impl Desktop {
    fn previews(&self) -> bool {
        self.env.prefs.lock().unwrap().update_to_previews.unwrap_or_else(update::is_preview)
    }
    pub(super) fn start_updates(&mut self, dir: PathBuf) -> Result<()> {
        let exe = std::env::current_exe()?;
        if !update::IS_RELEASE || !update::user_install(&exe) {
            return Ok(());
        }
        self.updates.dir = Some(dir.clone());
        let restart = || Command::new(&exe).args(std::env::args_os().skip(1)).exec();
        let auto = self.env.prefs.lock().unwrap().update;
        match update::starting(&exe) {
            Start::OnTrial => self.updates.trial = Some((exe, Instant::now())),
            Start::Failed(version) => {
                update::has_failed(&dir, &version);
                update::undo(&exe)?;
                return Err(restart().into());
            }
            Start::Normal => {
                if auto && let Some(staged) = update::staged(&dir, self.previews()) {
                    let version = staged.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    match update::install(&staged, &exe) {
                        Ok(()) => {
                            let error = restart();
                            update::has_failed(&dir, &version);
                            update::undo(&exe)?;
                            self.report_error(error.to_string());
                        }
                        Err(e) => {
                            update::could_not_install(&dir, &version);
                            self.report_error(format!("{e:#}"));
                        }
                    }
                } else if auto {
                    self.check_updates(false);
                }
            }
        }
        Ok(())
    }
    pub(super) fn check_updates(&mut self, manual: bool) {
        if self.updates.checking.is_some() {
            return;
        }
        let Some(dir) = self.updates.dir.clone() else {
            self.status = "Automatic updates require a user-owned release build. See Help for downloads.".into();
            return;
        };
        let previews = self.previews();
        let (tx, rx) = mpsc::channel();
        self.updates.checking = Some(rx);
        if manual {
            self.status = "Checking for updates...".into();
        }
        std::thread::spawn(move || {
            let check = || -> Result<String> {
                let fetch = |url: &str, path: &Path| download::download(url, path, &|_| true);
                let Some(new) = update::find(previews, &fetch)? else {
                    return Ok(if manual { "EmuPilot is up to date.".into() } else { String::new() });
                };
                if !manual && update::failed_before(&dir, &new) {
                    return Ok(String::new());
                }
                update::prepare(&dir, &new, &fetch, &|| true)?;
                Ok(format!(
                    "Version {} is ready. Enable automatic updates and reopen Workstation to install.",
                    new.version
                ))
            };
            let _ = tx.send(check());
        });
    }
    pub(super) fn poll_updates(&mut self) {
        if let Some((exe, start)) = &self.updates.trial
            && start.elapsed() >= Duration::from_secs(10)
        {
            update::confirm(exe);
            self.updates.trial = None;
        }
        if let Some(rx) = &self.updates.checking
            && let Ok(answer) = rx.try_recv()
        {
            self.updates.checking = None;
            match answer {
                Ok(message) if !message.is_empty() => self.status = message,
                Ok(_) => (),
                Err(error) => self.report_error(format!("Update check failed: {error:#}")),
            }
        }
    }
    pub(super) fn update_options(&mut self, ui: &mut Ui) {
        let mut previews = self.previews();
        ui.add_enabled_ui(self.updates.dir.is_some(), |ui| {
            let mut prefs = self.env.prefs.lock().unwrap();
            let auto =
                ui.checkbox(&mut prefs.update, "Download updates automatically and install on next start").changed();
            let preview = ui.checkbox(&mut previews, "Include preview releases").changed();
            if preview {
                prefs.update_to_previews = Some(previews);
            }
            if (preview || auto)
                && let Err(e) = prefs.save(&self.root.join(".preferences.json"))
            {
                drop(prefs);
                self.report_error(e.to_string());
            }
        });
        ui.hyperlink_to("Release notes and downloads", update::PAGE);
    }
}
