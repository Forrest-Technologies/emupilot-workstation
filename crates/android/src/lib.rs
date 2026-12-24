#![cfg(target_os = "android")]
mod host;
mod library;
mod ui;
use android_activity::{
    AndroidApp, InputStatus, MainEvent, PollEvent,
    input::{InputEvent, KeyAction},
};
use ndk::hardware_buffer_format::HardwareBufferFormat;
use std::{sync::mpsc, time::Duration};

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    let font = [
        "/system/fonts/Roboto-Regular.ttf",
        "/system/fonts/RobotoStatic-Regular.ttf",
        "/system/fonts/DroidSans.ttf",
        "/system/fonts/NotoSans-Regular.ttf",
    ]
    .into_iter()
    .find_map(|path| fontdue::Font::from_bytes(std::fs::read(path).ok()?, Default::default()).ok())
    .or_else(|| {
        use std::io::Read;
        let mut data = Vec::new();
        app.asset_manager().open(c"fallback.ttf")?.read_to_end(&mut data).ok()?;
        fontdue::Font::from_bytes(data, Default::default()).ok()
    })
    .expect("packaged font");
    let mut ui = ui::Ui::default();
    ui.library = match library::Library::open(&app) {
        Ok(l) => l,
        Err(e) => {
            ui.message = format!("{e:#}");
            Default::default()
        }
    };
    let (import_tx, import_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let (mut done, mut visible, mut ready) = (false, false, false);
    while !done {
        app.poll_events(Some(Duration::from_millis(if visible { 32 } else { 250 })), |event| {
            let PollEvent::Main(event) = event else { return };
            match event {
                MainEvent::Destroy => done = true,
                MainEvent::Pause => {
                    visible = false;
                    ui.release();
                }
                MainEvent::Resume { .. } => {
                    visible = true;
                    ui.dirty = true;
                }
                MainEvent::InitWindow { .. } => {
                    if let Some(w) = app.native_window() {
                        ready = w.set_buffers_geometry(0, 0, Some(HardwareBufferFormat::R8G8B8A8_UNORM)).is_ok();
                    }
                    ui.dirty = true;
                }
                MainEvent::TerminateWindow { .. } => {
                    ready = false;
                    ui.release();
                }
                MainEvent::InputAvailable => {
                    if let Ok(mut it) = app.input_events_iter() {
                        while it.next(|event| match event {
                            InputEvent::MotionEvent(m) if m.pointer_count() > 0 => {
                                let p = m.pointer_at_index(0);
                                ui.touch(m.action(), p.x() as i32, p.y() as i32);
                                InputStatus::Handled
                            }
                            InputEvent::KeyEvent(k) if (1..=83).contains(&k.scan_code()) && ui.vm.is_some() => {
                                ui.hardware(k.scan_code() as u8, k.action() == KeyAction::Down);
                                InputStatus::Handled
                            }
                            InputEvent::KeyEvent(k)
                                if ui.vm.is_some()
                                    && ui.android_key(k.key_code().into(), k.action() == KeyAction::Down) =>
                            {
                                InputStatus::Handled
                            }
                            _ => InputStatus::Unhandled,
                        }) {}
                    }
                }
                _ => ui.dirty = true,
            }
        });
        if done {
            break;
        }
        if let Some(show) = ui.ime.take() {
            if show { app.show_soft_input(false) } else { app.hide_soft_input(false) }
        }
        if ui.importing
            && let Some(file) = ui.library.incoming.take()
        {
            let dir = ui.library.dir.clone();
            let tx = import_tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(library::import(file, dir));
            });
        }
        if let Ok(result) = import_rx.try_recv() {
            ui.importing = false;
            match result {
                Ok(id) => ui.library.add(Some(id)),
                Err(e) => ui.library.failure = format!("{e:#}"),
            }
            ui.dirty = true;
        }
        if ui.start {
            let mut machine = ui.library.selected().clone();
            let restore = ui.restore;
            if let Some(id) = restore
                && let Some(point) = ui.library.checkpoints().into_iter().find(|p| p.id == id)
            {
                let c = point.config;
                machine.boot = c.unknown.get("emupilotMobileBoot").and_then(|v| v.as_u64()).unwrap_or(1) as u8;
                machine.bios = c.firmware == emupilot_machine::model::Firmware::Bios;
                machine.ram = c.memory_mib;
                machine.cpus = c.cpu.total();
                machine.network = !c.nics.is_empty();
            }
            let lib = std::mem::take(&mut ui.library);
            ui = ui::Ui::loading();
            ui.library = lib;
            ui.graphics = machine.boot != 0;
            let (app, tx) = (app.clone(), tx.clone());
            std::thread::spawn(move || {
                // Linux associates the parent-death signal with the spawning thread.
                // Keep that thread alive until the session releases its child.
                let (keep, closed) = mpsc::channel();
                let session = host::boot(&app, machine, restore, keep);
                drop(app);
                if tx.send(session).is_ok() {
                    let _ = closed.recv();
                }
            });
        }
        if let Ok(result) = rx.try_recv() {
            match result {
                Ok(session) => {
                    let config = session.vm.status().config;
                    let m = &mut ui.library.machines[ui.library.index];
                    m.bios = config.firmware == emupilot_machine::model::Firmware::Bios;
                    m.cpus = config.cpu.total();
                    m.ram = config.memory_mib;
                    m.network = !config.nics.is_empty();
                    m.boot = config.unknown.get("emupilotMobileBoot").and_then(|v| v.as_u64()).unwrap_or(m.boot as u64)
                        as u8;
                    ui.library.save();
                    ui.vm = Some(session);
                    ui.message.clear()
                }
                Err(e) => ui.message = format!("{e:#}"),
            }
            ui.dirty = true;
        }
        if ui.vm.as_ref().is_some_and(|v| v.qmp.is_closed() || v.display.is_closed()) {
            app.hide_soft_input(false);
            let library = std::mem::take(&mut ui.library);
            ui = ui::Ui::default();
            ui.library = library;
            ui.dirty = true;
        }
        if visible && ready {
            ui.paint(&app, &font);
        }
    }
}
