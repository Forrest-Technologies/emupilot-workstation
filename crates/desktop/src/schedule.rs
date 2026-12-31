use super::*;
use emupilot_core::vm::Status;
use std::time::SystemTime;

pub(super) const CHECK_INTERVAL: Duration = Duration::from_secs(60);
const INTERVALS: [(u32, &str); 5] =
    [(30, "Half-hourly"), (60, "Hourly"), (1440, "Daily"), (10080, "Weekly"), (43200, "Monthly")];

fn elapsed(latest: Option<SystemTime>, now: SystemTime, interval_minutes: u32) -> bool {
    latest.is_none_or(|latest| {
        now.duration_since(latest).is_ok_and(|age| age >= Duration::from_secs(u64::from(interval_minutes) * 60))
    })
}

fn due(status: &Status, now: SystemTime) -> bool {
    let policy = &status.config.options.auto_protect;
    status.power == Power::Running
        && !status.is_busy()
        && policy.enabled
        && elapsed(
            status.config.snapshots.items.iter().filter(|s| s.auto).map(|s| s.created).max().map(Into::into),
            now,
            policy.interval_minutes,
        )
}

impl Desktop {
    pub(super) fn scheduled_snapshots(&mut self) {
        let now = Instant::now();
        if now < self.next_snapshot_check {
            return;
        }
        self.next_snapshot_check = now + CHECK_INTERVAL;
        let now = SystemTime::now();
        let machines: Vec<_> = self.machines.iter().filter(|vm| due(&vm.status(), now)).cloned().collect();
        if !machines.is_empty() {
            self.run(move || {
                let errors = machines
                    .iter()
                    .filter_map(|vm| {
                        vm.auto_protect()
                            .err()
                            .map(|error| format!("Scheduled snapshot for {} failed: {error:#}", vm.name()))
                    })
                    .collect();
                Ok(Reply::Scheduled(errors))
            });
        }
    }

    pub(super) fn snapshot_schedule(&mut self, ui: &mut Ui, status: &Status) {
        let previous = &status.config.options.auto_protect;
        let mut policy = previous.clone();
        ui.heading("Schedule");
        ui.label("The scheduler takes snapshots at a regular interval while the virtual machine is on.");
        ui.checkbox(&mut policy.enabled, "Enable scheduled snapshots");
        ui.add_enabled_ui(policy.enabled, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Interval:");
                for (minutes, label) in INTERVALS {
                    if ui.selectable_label(policy.interval_minutes == minutes, label).clicked() {
                        policy.interval_minutes = minutes;
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Maximum number to keep");
                if ui.button("-").clicked() {
                    policy.keep = policy.keep.saturating_sub(1).clamp(1, 100);
                }
                ui.label(policy.keep.to_string());
                if ui.button("+").clicked() {
                    policy.keep = policy.keep.saturating_add(1).clamp(1, 100);
                }
            });
        });
        ui.small("The oldest scheduled snapshot is deleted when there are more. Your own snapshots are never touched.");
        if &policy != previous {
            self.action(move |vm| vm.edit(false, |config| config.options.auto_protect = policy));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_is_due_at_the_interval_and_waits_for_future_timestamps() {
        let last = SystemTime::UNIX_EPOCH + Duration::from_secs(60);
        assert!(elapsed(None, last, 30));
        assert!(!elapsed(Some(last), SystemTime::UNIX_EPOCH, 30));
        assert!(!elapsed(Some(last), last + Duration::from_secs(1799), 30));
        assert!(elapsed(Some(last), last + Duration::from_secs(1800), 30));
    }
}
