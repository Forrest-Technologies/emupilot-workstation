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
    fn ungrab(&mut self) {
        if let Some(s) = &self.session {
            for k in self.held.drain(..) {
                s.display.key(k.scancode, k.extended, false);
            }
            if let Some((x, y, _)) = self.pointer.take() {
                s.display.pointer(x, y, 0);
            }
        }
        self.captured = false;
    }
    pub(super) fn release(&mut self) {
        self.ungrab();
        if let Some(s) = self.session.take() {
            s.display.set_visible(false);
        }
        self.screen = None;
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
    pub(super) fn show(&mut self, ui: &mut Ui, vm: &Vm, s: Arc<Session>) {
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
        let scale = ui.available_size() / size;
        let (bounds, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let r = Rect::from_center_size(bounds.center(), size * scale.x.min(scale.y));
        ui.painter().image(screen.id(), r, Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)), Color32::WHITE);
        let response = ui.interact(r, ui.id().with("guest"), Sense::click_and_drag());
        let (focused, pressed, mods) = ui.input(|i| (i.focused, i.pointer.any_pressed(), i.modifiers));
        if !ui.is_enabled()
            || !focused
            || (mods.ctrl && mods.alt)
            || (pressed && !response.hovered() && !response.is_pointer_button_down_on())
        {
            self.ungrab();
            return;
        }
        if pressed && response.is_pointer_button_down_on() {
            self.captured = true;
        }
        if !self.captured {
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
                let at = (r.clamp(pos) - r.min) * size / r.size();
                let x = (at.x as usize).min(size.x as usize - 1);
                let y = (at.y as usize).min(size.y as usize - 1);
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
