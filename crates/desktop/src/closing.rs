use super::*;
use emupilot_core::prefs::OnClose;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Target {
    Tab(Uuid),
    App,
}

impl Desktop {
    fn active_for(&self, target: Target) -> Vec<Arc<Vm>> {
        self.machines
            .iter()
            .filter(|vm| {
                (target == Target::App || target == Target::Tab(vm.id))
                    && !matches!(vm.power(), Power::Off | Power::Suspended)
            })
            .cloned()
            .collect()
    }

    pub(super) fn request_close(&mut self, ctx: &Context, target: Target) {
        if self.pending.is_some() || self.confirm.is_some() || self.import.is_some() || self.closing.is_some() {
            self.report_error("Finish the current operation before closing.");
            return;
        }
        let active = self.active_for(target);
        if active.is_empty() {
            match target {
                Target::Tab(id) => self.close_tab(id),
                Target::App => {
                    if let Err(e) = self.save_workspace() {
                        self.report_error(e.to_string());
                        return;
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            return;
        }
        let choice = self.env.prefs.lock().unwrap().on_close;
        self.resolve_close(ctx, target, choice, active);
    }

    fn resolve_close(&mut self, ctx: &Context, target: Target, choice: OnClose, active: Vec<Arc<Vm>>) {
        match choice {
            OnClose::Ask => self.closing = Some(target),
            OnClose::RunInBackground => match target {
                Target::Tab(id) => self.close_tab(id),
                Target::App => {
                    if let Err(e) = self.save_workspace() {
                        self.report_error(e.to_string());
                        return;
                    }
                    self.leave_seamless();
                    self.console.ungrab();
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
            },
            OnClose::PowerOff => {
                if active
                    .iter()
                    .any(|vm| !matches!(vm.power(), Power::Running | Power::Paused) || vm.status().activity.is_some())
                {
                    self.report_error("Wait for machine operations to finish before powering off.");
                    return;
                }
                self.run(move || {
                    for vm in active {
                        if matches!(vm.power(), Power::Running | Power::Paused) {
                            vm.power_off()?;
                        }
                    }
                    Ok(Reply::Stopped(target))
                });
            }
        }
    }

    pub(super) fn close_dialog(&mut self, ctx: &Context) {
        let Some(target) = self.closing else { return };
        let active = self.active_for(target);
        if active.is_empty() {
            self.closing = None;
            return;
        }
        let mut choice = None;
        let mut cancel = ctx.input(|i| i.key_pressed(Key::Escape));
        Modal::new(Id::new("running machines")).show(ctx, |ui| {
            ui.set_max_width(440.);
            ui.heading("Virtual machines are still running");
            for vm in &active {
                ui.label(vm.name());
            }
            ui.label("Powering off is like pulling the plug. Unsaved work will be lost.");
            ui.horizontal_wrapped(|ui| {
                if ui.button("Run in Background").clicked() {
                    choice = Some(OnClose::RunInBackground);
                }
                if ui.add_enabled(self.pending.is_none(), Button::new("Power Off")).clicked() {
                    choice = Some(OnClose::PowerOff);
                }
                cancel |= ui.button("Cancel").clicked();
            });
        });
        if cancel {
            self.closing = None;
        } else if let Some(choice) = choice {
            self.closing = None;
            self.resolve_close(ctx, target, choice, active);
        }
    }
}
