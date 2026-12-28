use super::*;
use emupilot_core::{
    display::{Area, button},
    keys,
    vm::Session,
};

#[derive(Default)]
pub(super) struct Console {
    session: Option<Arc<Session>>,
    screen: Option<TextureHandle>,
    captured: bool,
    pub(super) grab: bool,
    pub(super) grab_on_click: bool,
    pub(super) grab_on_motion: bool,
    pub(super) grab_on_key: bool,
    hovering: bool,
    pub(super) fit: bool,
    pub(super) fit_window: bool,
    last_size: Option<(usize, usize)>,
    pub(super) stretch: emupilot_core::prefs::Stretch,
    pub(super) focus: Option<u64>,
    held: Vec<keys::Key>,
    pointer: Option<(usize, usize, u8)>,
}
fn code(key: Key) -> Option<keys::Key> {
    keys::find(key.name()).or_else(|| keys::find(key.symbol_or_name()))
}
impl Console {
    #[cfg(all(unix, test))]
    pub(super) fn has_frame(&self) -> bool {
        self.screen.is_some()
    }
    pub(super) fn captured(&self) -> bool {
        self.captured
    }
    fn key(&mut self, key: keys::Key, down: bool) {
        if down == self.held.contains(&key) {
            return;
        }
        if down {
            self.held.push(key);
        } else {
            self.held.retain(|k| *k != key);
        }
        if let Some(s) = &self.session {
            s.display.key(key.scancode, key.extended, down);
        }
    }
    pub(super) fn ungrab(&mut self) {
        if let Some(s) = &self.session {
            for k in self.held.drain(..) {
                s.display.key(k.scancode, k.extended, false);
            }
            if let Some((x, y, _)) = self.pointer.take() {
                s.display.pointer(x, y, 0);
            }
        }
        self.hovering = false;
        self.captured = false;
        self.focus = None;
    }
    pub(super) fn release(&mut self) {
        self.ungrab();
        if let Some(s) = self.session.take() {
            s.display.set_visible(false);
        }
        self.screen = None;
        self.last_size = None;
        self.grab = false;
    }
    // The window backend replaces these key presses with clipboard events.
    fn shortcut(&mut self, key: Key, mods: Modifiers) {
        if mods.mac_cmd {
            self.key(keys::find("win").unwrap(), false);
        }
        let ctrl = keys::find("ctrl").unwrap();
        self.key(ctrl, true);
        if let Some(k) = code(key) {
            self.key(k, true);
            self.key(k, false);
        }
        self.key(ctrl, mods.ctrl);
        if mods.mac_cmd {
            self.key(keys::find("win").unwrap(), true);
        }
    }
    pub(super) fn show(&mut self, ui: &mut Ui, vm: &Vm, s: Arc<Session>, shared: &seamless::Shared) {
        let display = &s.display;
        if self.session.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &s)) {
            self.release();
            display.set_visible(true);
            self.session = Some(s.clone());
        }
        let dirty = display.take_dirty();
        if dirty.is_some() || self.screen.is_none() {
            let old = self.screen.as_ref().map(|t| t.size());
            let update = display.with_frame(|f| {
                if f.width == 0 || f.height == 0 {
                    return None;
                }
                let full = Area { x: 0, y: 0, w: f.width, h: f.height };
                let r = dirty.filter(|r| old == Some([f.width, f.height]) && f.contains(r)).unwrap_or(full);
                Some((r, full, f.read(&r)))
            });
            if let Some((area, full, data)) = update {
                let pixels =
                    data.into_iter().map(|p| Color32::from_rgb((p >> 16) as u8, (p >> 8) as u8, p as u8)).collect();
                let image = ColorImage { size: [area.w, area.h], pixels };
                if let Some(t) = &mut self.screen
                    && area != full
                {
                    t.set_partial([area.x, area.y], image, TextureOptions::LINEAR);
                } else {
                    self.screen = Some(ui.ctx().load_texture("guest", image, TextureOptions::LINEAR));
                }
            }
        }
        let Some(screen) = &self.screen else {
            ui.spinner();
            return;
        };
        let size = screen.size_vec2();
        let id = screen.id();
        if let Some(state) = seamless::snapshot(shared, vm.id) {
            self.mirrors(ui, vm, id, size, state);
            return;
        }
        let pixels = ui.ctx().pixels_per_point();
        let available = ui.available_size();
        if self.fit_window {
            self.fit_window = false;
            let outer = ui.ctx().screen_rect().size();
            ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(outer - available + size / pixels));
        } else if self.fit || vm.status().config.options.autofit_guest {
            let (w, h) = display.fit((available.x * pixels) as usize, (available.y * pixels) as usize);
            if (self.fit || self.last_size != Some((w, h))) && display.size() != (w, h) {
                if display.can_resize() {
                    display.request_size(w, h, (96. * pixels) as u32);
                }
                let _ = vm.send_tools(&HostMessage::SetResolution { width: w as u32, height: h as u32 }, &[]);
            }
            self.fit = false;
            self.last_size = Some((w, h));
        }
        if std::mem::take(&mut self.grab) {
            self.captured = true;
            self.focus = Some(0);
            return;
        }
        self.paint(ui, vm, id, size, Rect::from_min_size(Pos2::ZERO, size), 0);
    }
    pub(super) fn paint(&mut self, ui: &mut Ui, vm: &Vm, id: TextureId, full: Vec2, area: Rect, window: u64) {
        let size = area.size();
        let scale = ui.available_size() / size;
        let (bounds, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        use emupilot_core::prefs::Stretch;
        let target = match self.stretch {
            Stretch::None if window == 0 => size / ui.ctx().pixels_per_point(),
            Stretch::Free if window == 0 => bounds.size(),
            _ => size * scale.x.min(scale.y),
        };
        let r = Rect::from_center_size(bounds.center(), target);
        let ui = &mut ui.new_child(UiBuilder::new().max_rect(bounds));
        ui.set_clip_rect(bounds.intersect(ui.clip_rect()));
        ui.painter().image(
            id,
            r,
            Rect::from_min_max((area.min.to_vec2() / full).to_pos2(), (area.max.to_vec2() / full).to_pos2()),
            Color32::WHITE,
        );
        let Some(s) = self.session.clone() else { return };
        let display = &s.display;
        let response = ui.interact(r, ui.id().with("guest"), Sense::click_and_drag());
        let (focused, pressed, mods) = ui.input(|i| (i.focused, i.pointer.any_pressed(), i.modifiers));
        if !ui.is_enabled()
            || !focused
            || (mods.ctrl && mods.alt)
            || (pressed && !response.hovered() && !response.is_pointer_button_down_on())
        {
            if self.focus == Some(window) {
                self.ungrab();
            }
            return;
        }
        if self.hovering && !response.hovered() && !ui.input(|i| i.pointer.any_down()) {
            self.ungrab();
        }
        let click = pressed && response.is_pointer_button_down_on() && (window != 0 || self.grab_on_click);
        let (motion, key) = ui.input(|i| {
            let moved = i.events.iter().any(|e| matches!(e, Event::PointerMoved(_)));
            let typed = i.events.iter().any(|e| matches!(e, Event::Key { pressed: true, repeat: false, .. }));
            (
                moved && response.hovered() && display.is_absolute() && self.grab_on_motion,
                typed && self.grab_on_key && !mods.command && !mods.ctrl && !mods.alt && !i.key_pressed(Key::F9),
            )
        });
        if click
            || (window == 0
                && !self.captured
                && !ui.ctx().wants_keyboard_input()
                && !ui.memory(|m| m.any_popup_open())
                && (motion || key))
        {
            if self.focus != Some(window) {
                self.ungrab();
                if window != 0 {
                    seamless::activate(vm, window);
                }
            }
            self.hovering = !click && motion && !key;
            self.focus = Some(window);
            self.captured = true;
        }
        if !self.captured || self.focus != Some(window) {
            return;
        }
        for (name, down) in [("ctrl", mods.ctrl), ("shift", mods.shift), ("alt", mods.alt), ("win", mods.mac_cmd)] {
            if let Some(k) = keys::find(name) {
                self.key(k, down);
            }
        }
        ui.input(|i| {
            for event in &i.events {
                match event {
                    Event::Copy => self.shortcut(Key::C, mods),
                    Event::Cut => self.shortcut(Key::X, mods),
                    Event::Paste(text) => {
                        if vm.status().config.options.copy_paste {
                            let _ =
                                vm.send_tools(&HostMessage::Clipboard { kind: ClipboardKind::Text }, text.as_bytes());
                        }
                        self.shortcut(Key::V, mods);
                    }
                    _ => (),
                }
                if let Event::Key { key, physical_key, pressed, .. } = event
                    && let Some(k) = code(physical_key.unwrap_or(*key))
                {
                    self.key(k, *pressed);
                }
            }
            if let Some(pos) = i.pointer.interact_pos() {
                let at = area.min.to_vec2() + (r.clamp(pos) - r.min) * size / r.size();
                let x = (at.x as usize).min(full.x as usize - 1);
                let y = (at.y as usize).min(full.y as usize - 1);
                let buttons = (u8::from(i.pointer.primary_down()) * button::LEFT)
                    | (u8::from(i.pointer.secondary_down()) * button::RIGHT)
                    | (u8::from(i.pointer.middle_down()) * button::MIDDLE);
                let wheel = i.raw_scroll_delta.y;
                if wheel != 0. {
                    display.pointer(x, y, buttons | if wheel > 0. { button::WHEEL_UP } else { button::WHEEL_DOWN });
                }
                if self.pointer != Some((x, y, buttons)) || wheel != 0. {
                    display.pointer(x, y, buttons);
                    self.pointer = Some((x, y, buttons));
                }
            }
        });
    }
}
