use super::*;
use machine::firmware_choices;

pub(super) struct Review {
    source: Import,
    folder: String,
    compress: bool,
}

impl Review {
    pub(super) fn new(mut source: Import, root: &Path) -> Self {
        if !firmware_choices(source.guest.arch).iter().any(|(f, _)| *f == source.firmware) {
            source.firmware = source.guest.firmware;
        }
        Self { source, folder: root.display().to_string(), compress: false }
    }

    fn validate(&self) -> Result<PathBuf> {
        validate_name(self.source.name.trim())?;
        let path = PathBuf::from(self.folder.trim().trim_matches('"'));
        ensure!(path.is_absolute(), "Choose an absolute destination folder.");
        ensure!(!path.exists() || path.is_dir(), "The destination must be a folder.");
        Ok(path)
    }

    fn fields(&mut self, ui: &mut Ui) {
        let spec = &mut self.source;
        ui.label("Name");
        ui.add(TextEdit::singleline(&mut spec.name).desired_width(f32::INFINITY));
        ui.label("Location");
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.folder).desired_width(ui.available_width() - 90.));
            if ui.button("Browse…").clicked()
                && let Some(dir) = FileDialog::new().set_directory(&self.folder).pick_folder()
            {
                self.folder = dir.display().to_string();
            }
        });
        ComboBox::from_label("Guest operating system")
            .selected_text(format!("{} · {}", spec.guest.name, spec.guest.arch.label()))
            .show_ui(ui, |ui| {
                for guest in GUESTS {
                    let label = format!("{} · {}", guest.name, guest.arch.label());
                    if ui.selectable_label(spec.guest.id == guest.id, label).clicked() {
                        spec.guest = guest;
                        if !firmware_choices(guest.arch).iter().any(|(f, _)| *f == spec.firmware) {
                            spec.firmware = guest.firmware;
                        }
                    }
                }
            });
        ui.horizontal_wrapped(|ui| {
            ui.label("Firmware");
            for &(firmware, label) in firmware_choices(spec.guest.arch) {
                ui.selectable_value(&mut spec.firmware, firmware, label);
            }
        });
        ui.separator();
        ui.label(format!(
            "{} processors, {} MiB memory, {} disk(s), {} network adapter(s)",
            spec.cpu.total(),
            spec.memory_mib,
            spec.disks.len(),
            spec.networks.len()
        ));
        ui.label("The original files are not changed.");
        for note in &spec.notes {
            ui.colored_label(DIM, note);
        }
        ui.checkbox(&mut self.compress, "Keep the disks compressed to save space");
    }
}

impl Desktop {
    pub(super) fn read_import(&mut self, path: PathBuf) {
        self.run(move || Ok(Reply::Review(Box::new(Import::read(&path)?))));
    }

    pub(super) fn review_import(&mut self, ctx: &Context) {
        let Some(review) = &mut self.import else { return };
        let mut cancel = !ctx.memory(|m| m.any_popup_open()) && ctx.input(|i| i.key_pressed(Key::Escape));
        let mut destination = None;
        Window::new("Import Virtual Machine")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(510.);
                ScrollArea::vertical().max_height(ctx.screen_rect().height() - 150.).show(ui, |ui| review.fields(ui));
                let folder = review.validate();
                if let Err(e) = &folder {
                    ui.colored_label(ui.visuals().error_fg_color, e.to_string());
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.pending.is_none() && folder.is_ok(), Button::new("Import")).clicked() {
                        destination = folder.ok();
                    }
                    cancel |= ui.button("Cancel").clicked();
                });
            });
        if cancel {
            self.import = None;
        } else if let Some(folder) = destination {
            self.begin_import(folder);
        }
    }

    pub(super) fn begin_import(&mut self, folder: PathBuf) {
        if self.pending.is_some() {
            return;
        }
        let Some(mut review) = self.import.take() else { return };
        review.source.name = review.source.name.trim().to_owned();
        let env = self.env.clone();
        let progress = Arc::new(std::sync::atomic::AtomicU32::new(0));
        self.import_progress = Some(progress.clone());
        self.run(move || {
            let path = review.source.create(&env.qemu()?, &folder, review.compress, &|p| {
                progress.store(p.clamp(0., 100.) as u32, std::sync::atomic::Ordering::Relaxed);
            })?;
            Ok(Reply::Open(path))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_validates_before_creating_any_files() -> Result<()> {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let mut review = Review::new(Import::read(Path::new("example.img"))?, &root);
        assert_eq!(review.validate()?, root);
        assert!(!root.exists());
        review.source.name = "  ".into();
        assert!(review.validate().is_err());
        review.source.name = "guest".into();
        review.folder = "relative".into();
        assert!(review.validate().is_err());
        Ok(())
    }
}
