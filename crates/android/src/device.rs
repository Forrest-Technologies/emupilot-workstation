//! The Android side of the app: its window, what touches it, the keys, and the work that takes time.

use crate::{
    app::{App, Command, Metrics, Report},
    canvas::{Canvas, Fonts, Rect},
    console::{Finger, Phase},
    host::{self, Home, Session},
    keys::Press,
    model::{Library, Machine},
};
use android_activity::{
    AndroidApp, InputStatus, MainEvent, PollEvent,
    input::{InputEvent, KeyAction, KeyMapChar, MetaState, MotionAction},
};
use anyhow::{Result, ensure};
use emupilot_machine::model::Firmware;
use jni::{
    JNIEnv, JavaVM,
    objects::{JObject, JString, JValue},
};
use ndk::hardware_buffer_format::HardwareBufferFormat;
use std::{
    fs::File,
    io::Read,
    os::fd::FromRawFd,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

/// What a thread that worked has to say.
enum News {
    Started(Box<Result<Session>>),
    Report(Report),
}

/// The file someone shared with the app, and what it is called.
struct Shared {
    file: File,
    name: String,
}

/// Which shared file was already asked about, so that Android showing the app again does not ask again.
static ASKED: Mutex<String> = Mutex::new(String::new());

fn asset(app: &AndroidApp, name: &std::ffi::CStr) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    app.asset_manager().open(name)?.read_to_end(&mut data).ok()?;
    Some(data)
}

fn fonts(app: &AndroidApp) -> Fonts {
    let first = |paths: &[&str]| paths.iter().find_map(|path| std::fs::read(path).ok());
    let ui = first(&[
        "/system/fonts/Roboto-Regular.ttf",
        "/system/fonts/RobotoStatic-Regular.ttf",
        "/system/fonts/NotoSans-Regular.ttf",
        "/system/fonts/DroidSans.ttf",
    ]);
    let mono =
        asset(app, c"mono.ttf").or_else(|| first(&["/system/fonts/DroidSansMono.ttf", "/system/fonts/CutiveMono.ttf"]));
    Fonts::new(ui, mono, asset(app, c"fallback.ttf"))
}

/// Runs something with Java, and leaves no exception behind that would end the app at its next call.
fn java<T>(app: &AndroidApp, work: impl FnOnce(&mut JNIEnv, &JObject) -> Result<T>) -> Result<T> {
    // The Activity owns the global reference for as long as the app runs.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast())? };
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let result = env.with_local_frame(32, |env| work(env, &activity));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    result
}

/// What the bars, the camera and the keyboard cover of the window: left, top, right, bottom, keyboard.
fn insets(app: &AndroidApp) -> Result<[i32; 5]> {
    java(app, |env, activity| {
        let window = env.call_method(activity, "getWindow", "()Landroid/view/Window;", &[])?.l()?;
        let view = env.call_method(window, "getDecorView", "()Landroid/view/View;", &[])?.l()?;
        let all = env.call_method(view, "getRootWindowInsets", "()Landroid/view/WindowInsets;", &[])?.l()?;
        ensure!(!all.is_null(), "The window is not there yet");
        let mut edge = |name: &str| -> Result<i32> { Ok(env.call_method(&all, name, "()I", &[])?.i()?) };
        if AndroidApp::sdk_version() < 30 {
            // Here the window ends where the keyboard begins, so there is nothing to leave free for it.
            let top = edge("getSystemWindowInsetTop")?;
            return Ok([edge("getSystemWindowInsetLeft")?, top, edge("getSystemWindowInsetRight")?, 0, 0]);
        }
        // WindowInsets.Type: the bars of the system and the cut-out of the display, then the keyboard.
        const BARS: i32 = 1 | 2 | 4 | 128;
        const KEYBOARD: i32 = 8;
        let mut of = |kinds: i32| -> Result<[i32; 4]> {
            let found =
                env.call_method(&all, "getInsets", "(I)Landroid/graphics/Insets;", &[JValue::Int(kinds)])?.l()?;
            let mut side = |name: &str| -> Result<i32> { Ok(env.get_field(&found, name, "I")?.i()?) };
            Ok([side("left")?, side("top")?, side("right")?, side("bottom")?])
        };
        let [left, top, right, bottom] = of(BARS)?;
        Ok([left, top, right, bottom, of(KEYBOARD)?[3]])
    })
}

/// The file that was shared with the app, if one was and nobody was asked about it yet.
fn shared(app: &AndroidApp) -> Result<Option<Shared>> {
    // Only what Android grants is read. A path that came with the request is never opened.
    java(app, |env, activity| {
        let intent = env.call_method(activity, "getIntent", "()Landroid/content/Intent;", &[])?.l()?;
        let action = env.call_method(&intent, "getAction", "()Ljava/lang/String;", &[])?.l()?;
        if action.is_null() || String::from(env.get_string(&JString::from(action))?) != "android.intent.action.SEND" {
            return Ok(None);
        }
        let key = env.new_string("android.intent.extra.STREAM")?;
        let got = "(Ljava/lang/String;)Landroid/os/Parcelable;";
        let uri = env.call_method(intent, "getParcelableExtra", got, &[JValue::Object(&key)])?.l()?;
        ensure!(!uri.is_null() && env.is_instance_of(&uri, "android/net/Uri")?, "Share one ISO image at a time.");
        let text = env.call_method(&uri, "toString", "()Ljava/lang/String;", &[])?.l()?;
        let text = String::from(env.get_string(&JString::from(text))?);
        let mut asked = ASKED.lock().unwrap();
        if *asked == text {
            return Ok(None);
        }
        asked.clone_from(&text);
        ensure!(
            text.starts_with("content:"),
            "This app cannot read what was shared. Share the file from a file manager."
        );
        let resolver =
            env.call_method(activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
        let name = name_of(env, &resolver, &uri).unwrap_or_default();
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        let mode = env.new_string("r")?;
        let opened = "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;";
        let args = [JValue::Object(&uri), JValue::Object(&mode)];
        let descriptor = env.call_method(resolver, "openFileDescriptor", opened, &args)?.l()?;
        ensure!(!descriptor.is_null(), "The shared file cannot be read.");
        let raw = env.call_method(descriptor, "detachFd", "()I", &[])?.i()?;
        ensure!(raw >= 0, "The shared file cannot be read.");
        // detachFd hands the descriptor over, and it is closed with the File.
        let file = unsafe { File::from_raw_fd(raw) };
        let name = if name.trim().is_empty() { "Shared image.iso".to_owned() } else { name };
        Ok(Some(Shared { file, name }))
    })
}

/// What the app that shared a file calls it.
fn name_of(env: &mut JNIEnv, resolver: &JObject, uri: &JObject) -> Result<String> {
    let query = "(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)\
                 Landroid/database/Cursor;";
    let none = JObject::null();
    let args = [JValue::Object(uri), (&none).into(), (&none).into(), (&none).into(), (&none).into()];
    let cursor = env.call_method(resolver, "query", query, &args)?.l()?;
    ensure!(!cursor.is_null(), "No answer");
    let read = |env: &mut JNIEnv| -> Result<String> {
        ensure!(env.call_method(&cursor, "moveToFirst", "()Z", &[])?.z()?, "No answer");
        let column = env.new_string("_display_name")?;
        let at =
            env.call_method(&cursor, "getColumnIndex", "(Ljava/lang/String;)I", &[JValue::Object(&column)])?.i()?;
        ensure!(at >= 0, "No name");
        let name = env.call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[JValue::Int(at)])?.l()?;
        ensure!(!name.is_null(), "No name");
        Ok(env.get_string(&JString::from(name))?.into())
    };
    let name = read(env);
    let _ = env.call_method(&cursor, "close", "()V", &[]);
    name
}

/// The letter a key stands for on the keyboard it belongs to.
fn letter(app: &AndroidApp, device: i32, code: android_activity::input::Keycode, meta: MetaState) -> Option<char> {
    // Shift and Caps Lock choose the letter. Ctrl and Alt are the guest's to interpret.
    const SHIFT: u32 = 0x1 | 0x40 | 0x80;
    const CAPS_LOCK: u32 = 0x100000;
    if device == 0 {
        return None;
    }
    let map = app.device_key_character_map(device).ok()?;
    match map.get(code, MetaState(meta.0 & (SHIFT | CAPS_LOCK))).ok()? {
        KeyMapChar::Unicode(letter) if !letter.is_control() => Some(letter),
        _ => None,
    }
}

/// A machine as the snapshot it returns to had it, so that it gets the files that snapshot needs.
fn as_it_was(library: &Library, mut machine: Machine, restore: Option<uuid::Uuid>) -> Machine {
    let Some(id) = restore else { return machine };
    if let Some(point) = library.snapshots(&machine).into_iter().find(|p| p.id == id) {
        adopt(&mut machine, &point.config);
    }
    machine
}

/// Takes over what the configuration of a machine says, where it says something else than the library.
fn adopt(machine: &mut Machine, config: &emupilot_core::model::VmConfig) {
    let way = config.unknown.get("emupilotMobileBoot").and_then(|v| v.as_u64());
    machine.boot = way.map_or(machine.boot, |b| b as u8);
    machine.bios = config.firmware == Firmware::Bios;
    machine.ram = config.memory_mib;
    machine.cpus = config.cpu.total();
    machine.network = !config.nics.is_empty();
}

struct Device {
    android: AndroidApp,
    app: App,
    fonts: Fonts,
    home: Option<Home>,
    session: Option<Arc<Session>>,
    /// The machine that starts or runs.
    running: Option<uuid::Uuid>,
    shared: Option<Shared>,
    news: (mpsc::Sender<News>, mpsc::Receiver<News>),
    since: Instant,
    metrics: Metrics,
    /// Whether the keyboard was seen on the screen since it was asked for.
    keyboard_seen: bool,
    measured: Option<Instant>,
}

impl Device {
    fn now(&self) -> Duration {
        self.since.elapsed()
    }

    fn fail(&mut self, text: String) {
        self.app.report(Report::Failed(text));
    }

    fn home(&mut self) -> Option<Home> {
        if self.home.is_none() {
            match Home::new(&self.android) {
                Ok(home) => self.home = Some(home),
                Err(e) => self.fail(format!("{e:#}")),
            }
        }
        self.home.clone()
    }

    /// Measures what is free of the window. The keyboard slides in over a few frames, so this is asked often.
    fn measure(&mut self, window: (i32, i32)) {
        let dp = self.android.config().density().map_or(2.5, |dpi| dpi as f32 / 160.0);
        let (w, h) = window;
        let content = self.android.content_rect();
        let content = Rect::new(content.left, content.top, content.right - content.left, content.bottom - content.top);
        let (safe, keyboard) = match insets(&self.android) {
            Ok([left, top, right, bottom, keyboard]) if AndroidApp::sdk_version() >= 30 => {
                (Rect::new(left, top, w - left - right, h - top - bottom), keyboard)
            }
            Ok([left, top, right, ..]) if content.h > 0 => {
                (Rect::new(left, top.max(content.y), w - left - right, content.bottom() - top.max(content.y)), 0)
            }
            _ if content.w > 0 && content.h > 0 => (content, 0),
            // Nothing is known, so room is left for a status bar and for a bar to navigate with.
            _ => (Rect::new(0, (28.0 * dp) as i32, w, h - (76.0 * dp) as i32), 0),
        };
        let metrics = Metrics { dp, safe, keyboard };
        if (metrics.safe, metrics.keyboard) != (self.metrics.safe, self.metrics.keyboard)
            || metrics.dp != self.metrics.dp
        {
            self.metrics = metrics;
            self.app.dirty = true;
        }
        // Someone closed the keyboard with the gesture of Android for that.
        if keyboard > 0 {
            self.keyboard_seen = true;
        } else if std::mem::take(&mut self.keyboard_seen) {
            self.app.keyboard_gone();
        }
    }

    fn input(&mut self) {
        let android = self.android.clone();
        let Ok(mut events) = android.input_events_iter() else { return };
        while events.next(|event| match event {
            InputEvent::MotionEvent(motion) => {
                let finger = |p: android_activity::input::Pointer| Finger { id: p.pointer_id(), x: p.x(), y: p.y() };
                let all: Vec<Finger> = motion.pointers().map(finger).collect();
                let lifted = motion.pointer_index();
                let rest = || all.iter().enumerate().filter(|(i, _)| *i != lifted).map(|(_, f)| *f).collect::<Vec<_>>();
                let (phase, fingers) = match motion.action() {
                    MotionAction::Down | MotionAction::PointerDown => (Phase::Down, all.clone()),
                    MotionAction::Move => (Phase::Move, all.clone()),
                    MotionAction::PointerUp => (Phase::Up, rest()),
                    MotionAction::Up => (Phase::Up, Vec::new()),
                    MotionAction::Cancel => (Phase::Cancel, Vec::new()),
                    _ => return InputStatus::Unhandled,
                };
                let now = self.since.elapsed();
                self.app.touch(phase, &fingers, now);
                InputStatus::Handled
            }
            InputEvent::KeyEvent(key) => {
                let code: u32 = key.key_code().into();
                let down = match key.action() {
                    KeyAction::Down => true,
                    KeyAction::Up => false,
                    _ => return InputStatus::Unhandled,
                };
                // The volume and the power button stay Android's.
                if matches!(code, 24..=26 | 164) {
                    return InputStatus::Unhandled;
                }
                let meta = key.meta_state();
                let press = Press {
                    down,
                    code,
                    scan: key.scan_code().max(0) as u32,
                    letter: letter(&android, key.device_id(), key.key_code(), meta),
                    shift: meta.shift_on(),
                    ctrl: meta.ctrl_on(),
                    alt: meta.alt_on(),
                };
                if self.app.key(press) { InputStatus::Handled } else { InputStatus::Unhandled }
            }
            _ => InputStatus::Unhandled,
        }) {}
    }

    /// Does what the app asked for. What takes time happens on a thread of its own.
    fn obey(&mut self) {
        for command in self.app.take_commands() {
            match command {
                Command::Keyboard(true) => {
                    self.keyboard_seen = false;
                    self.android.show_soft_input(false);
                }
                Command::Keyboard(false) => {
                    self.keyboard_seen = false;
                    self.android.hide_soft_input(false);
                }
                Command::Decline => self.shared = None,
                Command::Import { name, x64 } => {
                    let Some(shared) = self.shared.take() else {
                        self.fail("The shared file is no longer there. Share it again.".into());
                        continue;
                    };
                    let (dir, news) = (self.app.library.dir.clone(), self.news.0.clone());
                    std::thread::spawn(move || {
                        let report = match host::import(shared.file, &dir, name, x64) {
                            Ok(image) => Report::Imported(image),
                            Err(e) => Report::Failed(format!("{e:#}")),
                        };
                        let _ = news.send(News::Report(report));
                    });
                }
                Command::Start { machine, restore } => {
                    let Some(home) = self.home() else { continue };
                    self.running = Some(machine.id);
                    let machine = as_it_was(&self.app.library, machine, restore);
                    let news = self.news.0.clone();
                    std::thread::spawn(move || {
                        // Linux ends the guest when the thread that started it ends, so this one stays until the
                        // session lets go of it.
                        let (keep, closed) = mpsc::channel();
                        let session = home.boot(&machine, restore, keep);
                        if news.send(News::Started(Box::new(session))).is_ok() {
                            let _ = closed.recv();
                        }
                    });
                }
                Command::Offline { machine, work } => {
                    let Some(home) = self.home() else { continue };
                    let news = self.news.0.clone();
                    std::thread::spawn(move || {
                        let _ = news.send(News::Report(home.work(&machine, work)));
                    });
                }
                Command::Live(work) => {
                    let Some(session) = self.session.clone() else {
                        self.fail("The machine no longer runs.".into());
                        continue;
                    };
                    let news = self.news.0.clone();
                    std::thread::spawn(move || {
                        let _ = news.send(News::Report(session.work(work)));
                    });
                }
            }
        }
    }

    fn listen(&mut self) {
        while let Ok(news) = self.news.1.try_recv() {
            match news {
                News::Report(report) => self.app.report(report),
                News::Started(session) => match *session {
                    Ok(session) => {
                        // A suspended machine continued with the hardware it had, whatever the library said.
                        let config = session.vm.status().config;
                        let id = self.running;
                        if let Some(machine) = self.app.library.machines.iter_mut().find(|m| Some(m.id) == id) {
                            adopt(machine, &config);
                            self.app.library.save();
                        }
                        self.app.started(session.guest.clone());
                        self.session = Some(Arc::new(session));
                    }
                    Err(e) => {
                        self.running = None;
                        self.fail(format!("{e:#}"));
                    }
                },
            }
        }
        if self.session.as_ref().is_some_and(|s| s.has_ended()) {
            self.session = None;
            self.running = None;
            self.app.ended(None);
        }
    }

    fn paint(&mut self) {
        let Some(window) = self.android.native_window() else { return };
        let size = (window.width(), window.height());
        // Asking Java costs a little, so it happens a few times a second and whenever something changed.
        if self.app.dirty || self.measured.is_none_or(|at| at.elapsed() > Duration::from_millis(250)) {
            self.measured = Some(Instant::now());
            self.measure(size);
        }
        let now = self.now();
        if !self.app.tick(now) {
            return;
        }
        let Ok(mut lock) = window.lock(None) else { return };
        let (w, h, stride) = (lock.width() as i32, lock.height() as i32, lock.stride());
        if w < 100 || h < 100 || stride < w as usize || lock.format() != HardwareBufferFormat::R8G8B8A8_UNORM {
            return;
        }
        if (w, h) != size {
            self.measure((w, h));
        }
        // The locked surface is stride * height pixels of four bytes each until the guard posts it.
        let pixels = unsafe { std::slice::from_raw_parts_mut(lock.bits().cast::<u32>(), stride * h as usize) };
        let mut canvas = Canvas::new(pixels, stride, w, h, &mut self.fonts);
        self.app.paint(&mut canvas, self.metrics, now);
    }
}

pub fn run(android: AndroidApp) {
    let (library, failure) = match Home::folder(&android).and_then(|dir| Library::open(&dir)) {
        Ok(library) => (library, None),
        Err(e) => (Library::default(), Some(format!("{e:#}"))),
    };
    let mut app = App::new(library);
    app.cores = std::thread::available_parallelism().map_or(4, |n| n.get() as u32);
    let mut device = Device {
        fonts: fonts(&android),
        android: android.clone(),
        app,
        home: None,
        session: None,
        running: None,
        shared: None,
        news: mpsc::channel(),
        since: Instant::now(),
        metrics: Metrics { dp: 2.5, safe: Rect::new(0, 0, 0, 0), keyboard: 0 },
        keyboard_seen: false,
        measured: None,
    };
    if let Some(failure) = failure {
        device.fail(failure);
    }
    match shared(&android) {
        Ok(Some(shared)) => {
            device.app.incoming(&shared.name);
            device.shared = Some(shared);
        }
        Ok(None) => {}
        Err(e) => device.fail(format!("{e:#}")),
    }
    let (mut done, mut visible, mut ready) = (false, false, false);
    while !done {
        let wait = match (visible && ready, device.app.console.is_some()) {
            (false, _) => 250,
            (true, true) => 16,
            (true, false) => 50,
        };
        android.poll_events(Some(Duration::from_millis(wait)), |event| {
            let PollEvent::Main(event) = event else { return };
            match event {
                MainEvent::Destroy => done = true,
                MainEvent::Pause => {
                    visible = false;
                    if let Some(console) = &mut device.app.console {
                        console.release();
                    }
                }
                MainEvent::Resume { .. } => {
                    visible = true;
                    device.app.dirty = true;
                }
                MainEvent::InitWindow { .. } => {
                    if let Some(window) = android.native_window() {
                        ready = window.set_buffers_geometry(0, 0, Some(HardwareBufferFormat::R8G8B8A8_UNORM)).is_ok();
                    }
                    device.app.dirty = true;
                }
                MainEvent::TerminateWindow { .. } => {
                    ready = false;
                    if let Some(console) = &mut device.app.console {
                        console.release();
                    }
                }
                MainEvent::InputAvailable => device.input(),
                _ => device.app.dirty = true,
            }
        });
        if done {
            break;
        }
        device.obey();
        device.listen();
        if visible && ready {
            device.paint();
        }
    }
}
