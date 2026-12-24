#![cfg(target_os = "android")]
mod host;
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
                                if let Some(vm) = &ui.vm {
                                    vm.display.key(k.scan_code() as u8, false, k.action() == KeyAction::Down);
                                }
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
        if ui.start {
            ui = ui::Ui::loading();
            let (app, tx) = (app.clone(), tx.clone());
            std::thread::spawn(move || {
                // Linux associates the parent-death signal with the spawning thread.
                // Keep that thread alive until the session releases its child.
                let (keep, closed) = mpsc::channel();
                let session = host::boot(&app, keep);
                drop(app);
                if tx.send(session).is_ok() {
                    let _ = closed.recv();
                }
            });
        }
        if let Ok(result) = rx.try_recv() {
            match result {
                Ok(session) => {
                    ui.vm = Some(session);
                    ui.message.clear()
                }
                Err(e) => ui.message = format!("{e:#}"),
            }
            ui.dirty = true;
        }
        if ui.vm.as_ref().is_some_and(|v| v.qmp.is_closed() || v.display.is_closed()) {
            ui = ui::Ui::default();
            ui.dirty = true;
        }
        if visible && ready {
            ui.paint(&app, &font);
        }
    }
}
