//! Mirror guest windows from a single display texture. All input remains in guest coordinates.
use super::*;
use emupilot_tools_proto::{GuestApp, GuestWindow, MAX_WINDOWS, Rect as GuestRect, WindowAction};

pub(super) type Shared = Arc<Mutex<State>>;
#[derive(Default, Clone)]
pub(super) struct State {
    pub id: Option<Uuid>,
    windows: Arc<Vec<GuestWindow>>,
    apps: Arc<Vec<GuestApp>>,
    active: u64,
    announce: bool,
}
pub(super) fn receive(shared: &Shared, id: Uuid, message: GuestMessage) {
    let mut state = shared.lock().unwrap();
    if state.id != Some(id) {
        return;
    }
    match message {
        GuestMessage::Windows { active, windows, .. } => {
            state.active = active;
            state.windows = Arc::new(if windows.len() <= MAX_WINDOWS { windows } else { vec![] });
        }
        GuestMessage::Apps { apps } => state.apps = Arc::new(apps),
        GuestMessage::Hello { .. } => state.announce = true,
        _ => (),
    }
}
pub(super) fn snapshot(shared: &Shared, id: Uuid) -> Option<State> {
    let mut state = shared.lock().unwrap();
    if state.id != Some(id) {
        return None;
    }
    let copy = state.clone();
    state.announce = false;
    Some(copy)
}
fn send(vm: &Vm, id: u64, action: WindowAction) {
    let _ = vm.send_tools(&HostMessage::WindowAction { id, action }, &[]);
}
pub(super) fn activate(vm: &Vm, id: u64) {
    send(vm, id, WindowAction::Activate);
}
impl Desktop {
    pub(super) fn leave_seamless(&mut self) {
        let state = std::mem::take(&mut *self.seamless.lock().unwrap());
        if let Some(vm) = self.machines.iter().find(|v| Some(v.id) == state.id) {
            let _ =
                vm.send_tools(&HostMessage::Unity { enabled: false, work_area: GuestRect::default(), scale: 100 }, &[]);
            self.console.ungrab();
        }
    }
    pub(super) fn toggle_seamless(&mut self, vm: &Vm) {
        let active = self.seamless.lock().unwrap().id.is_some();
        self.leave_seamless();
        if !active {
            self.page = Page::Machine;
            self.console.ungrab();
            *self.seamless.lock().unwrap() = State { id: Some(vm.id), announce: true, ..Default::default() };
        }
    }
}
fn region(r: GuestRect, size: Vec2) -> Option<Rect> {
    let area = Rect::from_min_size(pos2(r.x as f32, r.y as f32), vec2(r.w as f32, r.h as f32))
        .intersect(Rect::from_min_size(Pos2::ZERO, size));
    area.is_positive().then_some(area)
}
impl console::Console {
    pub(super) fn mirrors(&mut self, ui: &mut Ui, vm: &Vm, texture: TextureId, size: Vec2, state: State) {
        let scale = ui.ctx().pixels_per_point();
        let enabled = ui.is_enabled();
        if state.announce {
            let work_area = GuestRect { x: 0, y: 0, w: size.x as i32, h: size.y as i32 };
            let percent = if vm.status().config.options.match_scaling { (scale * 100.).round() as u32 } else { 0 };
            let _ = vm.send_tools(&HostMessage::Unity { enabled: true, work_area, scale: percent }, &[]);
            let _ = vm.send_tools(&HostMessage::ListApps, &[]);
        }
        ui.heading("Seamless");
        ui.label("Guest windows open on your desktop. Select Seamless again to return to the guest screen.");
        ui.menu_button("Applications", |ui| {
            ScrollArea::vertical().max_height(320.).show(ui, |ui| {
                for app in state.apps.iter() {
                    if ui.button(&app.name).on_hover_text(&app.folder).clicked() {
                        let _ = vm.send_tools(&HostMessage::Launch { path: app.path.clone() }, &[]);
                        ui.close_menu();
                    }
                }
            });
        });
        ScrollArea::vertical().show(ui, |ui| {
            for w in state.windows.iter().filter(|w| !w.popup) {
                ui.horizontal(|ui| {
                    if ui.selectable_label(state.active == w.id, &w.title).clicked() {
                        if w.minimized {
                            send(vm, w.id, WindowAction::Restore);
                        }
                        activate(vm, w.id);
                        ui.ctx().send_viewport_cmd_to(ViewportId::from_hash_of((vm.id, w.id)), ViewportCommand::Focus);
                    }
                    if ui.button("Close").clicked() {
                        send(vm, w.id, WindowAction::Close);
                    }
                });
            }
        });
        if self.focus.is_some_and(|id| !state.windows.iter().any(|w| w.id == id && !w.minimized)) {
            self.ungrab();
        }
        for w in state.windows.iter().rev().filter(|w| !w.minimized) {
            let Some(area) = region(w.rect, size) else { continue };
            let builder = ViewportBuilder::default()
                .with_title(&w.title)
                .with_decorations(false)
                .with_position(area.min / scale)
                .with_inner_size(area.size() / scale)
                .with_active(false)
                .with_taskbar(!w.popup);
            ui.ctx().show_viewport_immediate(ViewportId::from_hash_of((vm.id, w.id)), builder, |ctx, _| {
                if enabled && ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                    send(vm, w.id, WindowAction::Close);
                }
                CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| {
                    if !enabled {
                        ui.disable();
                    }
                    self.paint(ui, vm, texture, size, area, w.id);
                });
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_belong_only_to_the_active_guest() {
        let guest = Uuid::new_v4();
        let shared = Arc::new(Mutex::new(State { id: Some(guest), announce: true, ..Default::default() }));
        let windows = |active| GuestMessage::Windows {
            active,
            windows: vec![],
            screen: GuestRect::default(),
            work_area: GuestRect::default(),
        };
        receive(&shared, guest, windows(4));
        receive(&shared, Uuid::new_v4(), windows(7));
        let first = snapshot(&shared, guest).unwrap();
        assert!(first.announce);
        assert_eq!(first.active, 4);
        assert!(!snapshot(&shared, guest).unwrap().announce);
        assert!(snapshot(&shared, Uuid::new_v4()).is_none());
    }
    #[test]
    fn windows_are_clipped_to_the_guest_display() {
        let size = vec2(640., 480.);
        let mut r = GuestRect { x: -30, y: 420, w: 180, h: 200 };
        assert_eq!(region(r, size), Some(Rect::from_min_max(pos2(0., 420.), pos2(150., 480.))));
        r.x = i32::MAX;
        assert_eq!(region(r, size), None);
    }
}
