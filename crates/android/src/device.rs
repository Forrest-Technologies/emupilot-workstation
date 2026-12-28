//! The Android side of the app: its window, what touches it, the keys, and the work that takes time.

use crate::{
    agents::{
        Agents, House, Shown,
        phone::{self, Window, window_is},
    },
    app::{App, Command, Metrics, Report},
    canvas::{Canvas, Fonts, Rect},
    console::{Finger, Guest, Phase},
    desktop::{Desktop, Wanted},
    host::{self, Happened, Home},
    java::{self, on},
    keys::Press,
    model::{Image, Library},
    rights::Desk,
    shell::Shells,
    watch::{Answer, Watch},
};
use android_activity::{
    AndroidApp, AndroidAppWaker, InputStatus, MainEvent, PollEvent,
    input::{InputEvent, KeyAction, KeyMapChar, MetaState, MotionAction},
};
use anyhow::{Context, Result, ensure};
use emupilot_core::setup::Account;
use emupilot_space::{
    desktop::{Kind, Program, Room},
    images::Progress,
    pty::Start,
    space::Share,
};
use jni::{
    JNIEnv,
    objects::{JClass, JObject, JString, JValue},
};
use ndk::hardware_buffer_format::HardwareBufferFormat;
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    os::{fd::FromRawFd, unix::fs::symlink},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// What a thread that worked, or Java, has to say.
enum News {
    Release(emupilot_core::update::Update),
    Report(Report),
    Typed(String),
    Back,
    /// Something was shared with the app that is open already.
    Look,
    Shared(Result<Shared>),
    /// Agents did something that is to be seen.
    Shown(Shown),
    /// Something about the machines is different.
    Machines,
    /// The title of something that went wrong by itself, and what it was.
    Trouble(String, String),
    /// Something takes permissions that only a window can ask for.
    Wish(Vec<String>),
    /// Somebody touched that in the notification.
    StopAll,
}

/// Programs in spaces. They, and the machines, go on when Android closes the window of the app.
static SHELLS: LazyLock<Mutex<Shells>> = LazyLock::new(Mutex::default);
static HOME: OnceLock<Arc<Home>> = OnceLock::new();
/// The way in for agents, from the first window on.
static AGENTS: OnceLock<Agents> = OnceLock::new();
/// What agents do, for the notifications, whose buttons work without a window.
static WATCH: OnceLock<Arc<Watch>> = OnceLock::new();
/// The device of the last window, for the next one.
static LEFT: Mutex<Option<Left>> = Mutex::new(None);
/// How Java reaches the window that is open.
static LISTENER: Mutex<Option<(mpsc::Sender<News>, AndroidAppWaker)>> = Mutex::new(None);

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a window leaves behind for the one after it.
struct Left {
    app: App,
    news: (mpsc::Sender<News>, mpsc::Receiver<News>),
    since: Instant,
    kept: String,
}

/// Tells the window, or gives back what it was if there is none.
fn send(news: News) -> Result<(), News> {
    let listener = lock(&LISTENER);
    let Some((sender, waker)) = &*listener else { return Err(news) };
    let told = sender.send(news).map_err(|e| e.0);
    waker.wake();
    told
}

fn tell(news: News) -> bool {
    send(news).is_ok()
}

#[unsafe(no_mangle)]
extern "system" fn Java_com_forresttechnologies_emupilot_Letters_typed(mut env: JNIEnv, _: JClass, text: JString) {
    if let Ok(text) = env.get_string(&text) {
        tell(News::Typed(text.into()));
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_com_forresttechnologies_emupilot_Letters_back(_: JNIEnv, _: JClass) {
    tell(News::Back);
}

#[unsafe(no_mangle)]
extern "system" fn Java_com_forresttechnologies_emupilot_Letters_look(_: JNIEnv, _: JClass) {
    tell(News::Look);
}

#[unsafe(no_mangle)]
extern "system" fn Java_com_forresttechnologies_emupilot_Keep_stopAll(_: JNIEnv, _: JClass) {
    lock(&SHELLS).stop(None);
    if let Some(home) = HOME.get() {
        // They take a moment to end, and Android waits for this.
        std::thread::spawn(|| home.power_off_all());
    }
    if let Some(agents) = AGENTS.get() {
        agents.close();
    }
    tell(News::StopAll);
}

#[unsafe(no_mangle)]
extern "system" fn Java_com_forresttechnologies_emupilot_Notices_said(
    mut env: JNIEnv,
    _: JClass,
    what: JString,
    question: i64,
) {
    let (Some(watch), Ok(what)) = (WATCH.get(), env.get_string(&what)) else { return };
    match &*String::from(what) {
        "allow" => drop(watch.answer(question as u64, Answer::Once)),
        "refuse" => drop(watch.answer(question as u64, Answer::No)),
        "take" => watch.take(true),
        "back" => watch.take(false),
        _ => {}
    }
}

/// Shows among the notifications what agents do and ask, for as long as the app itself is not on the screen.
fn notify(watch: &Watch) {
    let (mut seen, mut asked, mut shown) = (0, None, None);
    loop {
        // What an agent did leaves some time after its last step, so this looks without news as well.
        seen = watch.wait(seen, Duration::from_secs(5));
        let is_away = !watch.is_front();
        let question = watch.question().filter(|_| is_away).map(|q| {
            let title = format!("{}: {}", q.who.name, q.wish.label);
            // A notification shows the beginning of a long text, and nobody should allow what they have not seen.
            let is_short = q.wish.detail.chars().count() <= 300 && q.wish.detail.lines().count() <= 6;
            let hint = if is_short { "" } else { "This is long. Open EmuPilot to read all of it, and to allow it.\n" };
            (q.id, title, format!("{hint}{}", q.wish.detail), is_short)
        });
        if question != asked {
            let what = question.as_ref().map(|(id, title, text, short)| (*id, title.as_str(), text.as_str(), *short));
            if java::ask_about(what).is_ok() {
                asked = question;
            }
        }
        let taken = watch.is_taken();
        let work = watch.work().map(|work| format!("{}: {}", work.who, work.what));
        let work = if taken { Some("Agents look, but change nothing.".to_owned()) } else { work };
        let work = work.filter(|_| is_away).map(|work| (work, taken));
        if work != shown && java::show_work(work.as_ref().map(|(text, taken)| (text.as_str(), *taken))).is_ok() {
            shown = work;
        }
        // Android ignores those who say something all the time.
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The file someone shared with the app, what it is, and what it is called.
struct Shared {
    file: Box<dyn Read + Send>,
    image: Image,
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

/// What the bars, the camera and the keyboard cover of the window: left, top, right, bottom, keyboard.
fn insets(app: &AndroidApp) -> Result<[i32; 5]> {
    on(app, |env, activity| {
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

/// Where the window is on the screen, and whether keys go to it.
fn window(app: &AndroidApp) -> Result<Window> {
    on(app, |env, activity| {
        let window = env.call_method(activity, "getWindow", "()Landroid/view/Window;", &[])?.l()?;
        let view = env.call_method(window, "getDecorView", "()Landroid/view/View;", &[])?.l()?;
        let corner = env.new_int_array(2)?;
        env.call_method(&view, "getLocationOnScreen", "([I)V", &[JValue::Object(&corner)])?;
        let mut at = [0; 2];
        env.get_int_array_region(&corner, 0, &mut at)?;
        let (w, h) =
            (env.call_method(&view, "getWidth", "()I", &[])?, env.call_method(&view, "getHeight", "()I", &[])?);
        let has_keys = env.call_method(&view, "hasWindowFocus", "()Z", &[])?.z()?;
        Ok(Window { place: [at[0], at[1], w.i()?, h.i()?], has_keys })
    })
}

/// Where the file is that was shared with the app or opened with it, if one was and nobody was asked about it yet.
fn shared(app: &AndroidApp) -> Result<Option<String>> {
    // Only what Android grants is read. A path that came with the request is never opened.
    on(app, |env, activity| {
        let intent = env.call_method(activity, "getIntent", "()Landroid/content/Intent;", &[])?.l()?;
        let action = env.call_method(&intent, "getAction", "()Ljava/lang/String;", &[])?.l()?;
        let action = if action.is_null() { String::new() } else { env.get_string(&JString::from(action))?.into() };
        let uri = match action.as_str() {
            "android.intent.action.SEND" => {
                let key = env.new_string("android.intent.extra.STREAM")?;
                let got = "(Ljava/lang/String;)Landroid/os/Parcelable;";
                env.call_method(&intent, "getParcelableExtra", got, &[JValue::Object(&key)])?.l()?
            }
            "android.intent.action.VIEW" => env.call_method(&intent, "getData", "()Landroid/net/Uri;", &[])?.l()?,
            _ => return Ok(None),
        };
        ensure!(!uri.is_null() && env.is_instance_of(&uri, "android/net/Uri")?, "Share one image at a time.");
        let text = env.call_method(&uri, "toString", "()Ljava/lang/String;", &[])?.l()?;
        let text = String::from(env.get_string(&JString::from(text))?);
        // Picking the same image twice is intentional. Resuming the same activity is not a new pick.
        let key = env.new_string("emupilot.pick")?;
        let pick = env
            .call_method(&intent, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&key)])?
            .l()?;
        let identity = if pick.is_null() {
            text.clone()
        } else {
            format!("{}:{}", text, String::from(env.get_string(&JString::from(pick))?))
        };
        let mut asked = lock(&ASKED);
        if *asked == identity {
            return Ok(None);
        }
        *asked = identity;
        ensure!(
            text.starts_with("content:"),
            "This app cannot read what was shared. Share the file from a file manager."
        );
        Ok(Some(text))
    })
}

/// Opens what was shared.
fn fetch(link: &str) -> Result<Shared> {
    java::with(|env, context| {
        let resolver =
            env.call_method(context, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
        let (parse, text) = ("(Ljava/lang/String;)Landroid/net/Uri;", env.new_string(link)?);
        let uri = env.call_static_method("android/net/Uri", "parse", parse, &[JValue::Object(&text)])?.l()?;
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
        let (image, file) = host::kind_of(unsafe { File::from_raw_fd(raw) })?;
        let name = if name.trim().is_empty() { "Shared image".to_owned() } else { name };
        Ok(Shared { file: Box::new(file), image, name })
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

/// The letter a key stands for on the keyboard it belongs to, and whether the right Alt key makes it that one.
fn letter(
    app: &AndroidApp,
    device: i32,
    code: android_activity::input::Keycode,
    meta: MetaState,
) -> (Option<char>, bool) {
    // Shift and Caps Lock choose the letter. Ctrl and the left Alt are the guest's to interpret.
    const SHIFT: u32 = 0x1 | 0x40 | 0x80;
    const CAPS_LOCK: u32 = 0x100000;
    const RIGHT_ALT: u32 = 0x2 | 0x20;
    let Some(map) = (device != 0).then(|| app.device_key_character_map(device).ok()).flatten() else {
        return (None, false);
    };
    let get = |meta| match map.get(code, MetaState(meta)) {
        Ok(KeyMapChar::Unicode(letter)) if !letter.is_control() => Some(letter),
        _ => None,
    };
    let usual = get(meta.0 & (SHIFT | CAPS_LOCK));
    let third = get(meta.0 & (SHIFT | CAPS_LOCK) | RIGHT_ALT);
    match third {
        Some(_) if meta.0 & RIGHT_ALT == RIGHT_ALT && third != usual => (third, true),
        _ => (usual, false),
    }
}

/// Where the app keeps all of its files.
fn root(app: &AndroidApp) -> Result<PathBuf> {
    app.internal_data_path().context("Android gave the app no storage of its own")
}

/// Copies a file of the package to where QEMU looks for it, unless it is there.
fn unpack(name: &str, path: &Path) -> Result<()> {
    let missing = || format!("The package lacks {name}. Install the complete app again.");
    let mut asset = java::assets()?.open(&CString::new(name)?).with_context(missing)?;
    let size = asset.length() as u64;
    if fs::metadata(path).is_ok_and(|about| about.len() == size) {
        return Ok(());
    }
    fs::create_dir_all(path.parent().context("It has no folder")?)?;
    let partial = path.with_added_extension("partial");
    let mut file = File::create(&partial)?;
    ensure!(io::copy(&mut asset, &mut file)? == size, "It was not copied completely");
    file.sync_all()?;
    Ok(fs::rename(partial, path)?)
}

/// QEMU asks for its libraries by names that a package cannot contain, so each gets a link with that name.
fn link(root: &Path, libraries: &Path) -> Result<()> {
    let mut aliases = String::new();
    let mut list = java::assets()?.open(c"aliases").context("The package has no list of its libraries")?;
    list.read_to_string(&mut aliases)?;
    let links = root.join("links");
    fs::create_dir_all(&links)?;
    for name in aliases.lines() {
        ensure!(name.starts_with("lib") && !name.contains('/'), "'{name}' is no name for a library");
        let link = links.join(name);
        if link.is_symlink() {
            fs::remove_file(&link)?;
        }
        symlink(libraries.join(format!("{name}.so")), link)?;
    }
    Ok(())
}

/// The machines, from the first time that somebody asks on.
fn home(root: &Path) -> Result<Arc<Home>> {
    if let Some(home) = HOME.get() {
        return Ok(home.clone());
    }
    let _ = emupilot_machine::host::ANDROID_FILES.set(root.to_owned());
    let libraries = java::libraries()?;
    link(root, &libraries)?;
    let home = Home::new(&root.join("preview-1"), Some(libraries), root.to_owned(), Box::new(unpack), |happened| {
        let news = match happened {
            Happened::Changed => News::Machines,
            Happened::Problem(title, text) => News::Trouble(title, text),
        };
        if let Err(news) = send(news)
            && let Some(left) = &mut *lock(&LEFT)
        {
            // Nobody looks at the moment. The next window shows it.
            match news {
                News::Trouble(title, text) => left.app.trouble(&title, &text),
                _ => look_at_machines(&mut left.app),
            }
        }
    })?;
    Ok(HOME.get_or_init(|| home).clone())
}

/// Lets the app and the engine tell each other which machines there are, and which of them run.
fn look_at_machines(app: &mut App) {
    let Some(home) = HOME.get() else { return };
    home.settle(&mut app.library);
    let running = home.attached().into_iter().map(|(id, guest)| (id, guest as Arc<dyn Guest>));
    app.machines_run(running.collect());
    app.dirty = true;
}

/// Finds out what spaces have to know about this device, and writes it where they look.
fn describe(desk: &Desk) {
    let mut facts = desk.shelf.device();
    facts.dns = java::dns().unwrap_or(facts.dns);
    facts.zone = java::time_zone().unwrap_or_default();
    let files = java::allowed().is_ok_and(|allowed| allowed.files);
    let card = Share { guest: "/sdcard".into(), host: "/storage/emulated/0".into() };
    facts.shares = if files { vec![card] } else { Vec::new() };
    facts.env = AGENTS.get().map(Agents::env).unwrap_or_default();
    let _ = desk.shelf.set_device(&facts);
}

/// The name of a file without what kind it is.
fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

struct Device {
    android: AndroidApp,
    app: App,
    fonts: Fonts,
    desk: Desk,
    /// Set when what is being made is not wanted any more.
    unwanted: Arc<AtomicBool>,
    /// What the notification says, which is there while something runs.
    kept: String,
    /// When programs were counted, and when the network was last asked about.
    counted: Option<Instant>,
    described: Option<Instant>,
    /// When the rights were last looked at.
    glanced: Instant,
    /// Until when the screen is drawn as often as it can be.
    lively: Instant,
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

    /// Does something that takes time, and hears what came of it later.
    fn work(&self, work: impl FnOnce() -> Report + Send + 'static) {
        let news = self.news.0.clone();
        std::thread::spawn(move || drop(news.send(News::Report(work()))));
    }

    /// Finds out which rights there are, after doing something about them.
    fn look_at_rights(&self, work: Option<crate::app::RightsWork>) {
        let desk = self.desk.clone();
        self.work(move || {
            let said = work.map_or(Ok(""), |work| desk.work(work));
            match (said, desk.look()) {
                (Ok(said), Ok((rights, allowed))) => {
                    describe(&desk);
                    Report::Rights(rights, allowed, said.into())
                }
                (Err(e), _) | (_, Err(e)) => Report::Failed(format!("{e:#}")),
            }
        });
    }

    /// Runs a command in a space, or a shell, and shows it.
    fn open(&mut self, space: &str, words: &[String]) {
        let start =
            Start { helper: &self.desk.helper, shelf: &self.desk.shelf.dir, space, user: None, folder: None, words };
        let shell = lock(&SHELLS).open(start);
        match shell {
            Ok(shell) => self.app.opened(space, shell, !words.is_empty()),
            Err(e) => self.app.report(Report::Failed(format!("{e:#}"))),
        }
        self.goes_on();
    }

    /// Something runs from now on, also when nobody looks.
    fn goes_on(&mut self) {
        self.counted = None;
        // There is a notification for that. Android asks once.
        if AndroidApp::sdk_version() >= 33 {
            let _ = java::wish(&self.android, &["android.permission.POST_NOTIFICATIONS"]);
        }
    }

    /// Shows a display of a space.
    fn display(&mut self, desktop: Result<Arc<Desktop>>) {
        match desktop {
            Ok(desktop) => {
                let (space, name, number) = (desktop.space.clone(), desktop.name.clone(), desktop.number);
                self.app.displayed(&space, number, &name, desktop, false);
            }
            Err(e) => self.fail(format!("{e:#}")),
        }
        self.goes_on();
    }

    fn show(&mut self, space: &str, kind: Kind, name: &str, room: Room) {
        let (helper, shelf) = (&self.desk.helper, &self.desk.shelf);
        let desktop = lock(&SHELLS).show(Wanted { helper, shelf, space, kind, name, room });
        self.display(desktop);
    }

    /// Starts a program where it belongs: in a terminal, on the desktop of its space, or on a display of its own.
    fn start(&mut self, space: &str, program: Program, room: Room) {
        if program.terminal {
            return self.open(space, &program.words);
        }
        let desktop = lock(&SHELLS).desktop_of(space);
        let Some(desktop) = desktop else {
            return self.show(space, Kind::Alone(program.words), &program.name, room);
        };
        if !desktop.has_display() {
            return self.app.say("The desktop is still starting.");
        }
        let (helper, shelf, words) = (&self.desk.helper, &self.desk.shelf.dir, &program.words);
        let start = Start { helper, shelf, space, user: None, folder: None, words };
        let job = lock(&SHELLS).work(start, &program.name, 10_000);
        // Nobody asks how it ended, because one sees that.
        let shown = job.map(|job| {
            job.forget();
            desktop
        });
        self.display(shown);
    }

    /// Lets the programs of a desktop and the device have one clipboard. Only the desktop that somebody looks at can
    /// read what is on it, and only when one of its programs asks.
    fn share_clipboard(&mut self, new: bool) {
        let desktops = lock(&SHELLS).desktops().to_vec();
        let front = self.app.front_display();
        for desktop in desktops {
            let is_front = front == Some(desktop.number);
            if new
                && is_front
                && let Ok(stamp) = java::clip_stamp()
                && stamp != 0
            {
                desktop.offer(stamp);
            }
            if desktop.take_question() {
                desktop.provide(&is_front.then(java::pasted).and_then(Result::ok).unwrap_or_default());
            }
            if let Some(text) = desktop.take_copied().filter(|text| is_front && !text.is_empty()) {
                self.copy(&text, false);
                desktop.knows(java::clip_stamp().unwrap_or_default());
            }
        }
    }

    /// Does something with the machines that takes time.
    fn with_home(&mut self, work: impl FnOnce(&Home) -> Report + Send + 'static) {
        match root(&self.android).and_then(|root| home(&root)) {
            Ok(home) => self.work(move || work(&home)),
            Err(e) => self.fail(format!("{e:#}")),
        }
    }

    /// Makes a space or a machine on a thread, which says every now and then how far it is.
    fn make(&mut self, work: impl FnOnce(&dyn Fn(Progress) -> bool) -> Result<Report> + Send + 'static) {
        self.unwanted = Arc::default();
        let (unwanted, news) = (self.unwanted.clone(), self.news.0.clone());
        self.work(move || {
            let said = Mutex::new(None::<Instant>);
            let goes_on = |Progress { what, done, total }: Progress| {
                let mut said = lock(&said);
                if said.is_none_or(|at| at.elapsed() > Duration::from_millis(100)) {
                    *said = Some(Instant::now());
                    let of = |bytes: u64| bytes as f64 / 1e6;
                    let text = if total > 0 {
                        format!("{what}: {:.0} of {:.0} MB", of(done), of(total))
                    } else {
                        format!("{what}: {:.0} MB", of(done))
                    };
                    let part = (done * 1000).checked_div(total).unwrap_or(0) as u32;
                    let _ = news.send(News::Report(Report::Making(text, part)));
                }
                !unwanted.load(Ordering::Relaxed)
            };
            match work(&goes_on) {
                Ok(report) => report,
                Err(_) if unwanted.load(Ordering::Relaxed) => Report::NotMade(String::new()),
                Err(e) => Report::NotMade(format!("{e:#}")),
            }
        });
    }

    /// Tells everybody what runs: the app, Android, and the person who holds the device.
    fn count(&mut self) {
        if self.counted.is_some_and(|at| at.elapsed() < Duration::from_millis(500)) {
            return;
        }
        self.counted = Some(Instant::now());
        let (running, desktops) = {
            let mut shells = lock(&SHELLS);
            let running = shells.tidy();
            shells.room = Some(self.app.room());
            let desktops = shells.desktops().iter().filter(|desktop| !desktop.is_alone);
            (running, desktops.map(|desktop| desktop.space.clone()).collect::<Vec<_>>())
        };
        self.share_clipboard(true);
        let machines = HOME.get().map(|home| home.vms()).unwrap_or_default();
        let machines = machines.iter().filter(|vm| vm.power().is_live()).map(|vm| vm.name());
        let agents = AGENTS.get().is_some_and(Agents::is_open);
        if (&running, &desktops) != (&self.app.running, &self.app.desktops) {
            self.app.running.clone_from(&running);
            self.app.desktops = desktops;
            self.app.dirty = true;
        }
        let mut what = running;
        what.extend(machines);
        what.extend(self.app.is_making().then(|| "something new".to_owned()));
        what.extend(agents.then(|| "agents".to_owned()));
        let text = if what.is_empty() { String::new() } else { format!("Running: {}.", what.join(", ")) };
        if text != self.kept && java::keep(Some(&*text).filter(|t| !t.is_empty())).is_ok() {
            self.kept = text;
        }
        // Rights are often given on a computer while somebody watches this screen.
        if self.app.shows_rights() && self.glanced.elapsed() > Duration::from_secs(2) {
            self.glanced = Instant::now();
            self.look_at_rights(None);
        }
        // The device may have come into another network, or been carried across a border.
        let often = Duration::from_secs(if what.is_empty() { 60 } else { 10 });
        if self.described.is_none_or(|at| at.elapsed() > often) {
            self.described = Some(Instant::now());
            let desk = self.desk.clone();
            std::thread::spawn(move || describe(&desk));
        }
    }

    /// Lets agents in, or no longer, as the settings say.
    fn admit(&mut self) {
        let Some(agents) = AGENTS.get() else { return };
        let settings = &self.app.library.settings;
        // Agents ask in a notification when nobody looks at the app.
        if settings.agents && AndroidApp::sdk_version() >= 33 {
            let _ = java::wish(&self.android, &["android.permission.POST_NOTIFICATIONS"]);
        }
        self.app.agents = if settings.agents {
            agents.open(settings.network, settings.port, &settings.token).map_err(|e| format!("{e:#}"))
        } else {
            agents.close();
            Ok(String::new())
        };
        self.app.dirty = true;
        // Spaces have to know the address, and Android that something runs.
        (self.counted, self.described) = (None, None);
    }

    fn copy(&mut self, text: &str, secret: bool) {
        if let Err(e) = java::copy(text, secret) {
            self.fail(format!("{e:#}"));
        }
    }

    /// What somebody shared with the app. The other app is asked for it, which may take as long as that one likes.
    fn look(&mut self) {
        match shared(&self.android) {
            Ok(Some(link)) => {
                std::thread::spawn(move || {
                    if !tell(News::Shared(fetch(&link))) {
                        // The next window asks again.
                        lock(&ASKED).clear();
                    }
                });
            }
            Ok(None) => {}
            Err(e) => self.fail(format!("{e:#}")),
        }
    }

    /// Measures what is free of the window. The keyboard slides in over a few frames, so this is asked often.
    fn measure(&mut self, window: (i32, i32)) {
        if let Ok(window) = self::window(&self.android) {
            window_is(Some(window));
        }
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
                self.lively = Instant::now() + Duration::from_secs(1);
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
                let (letter, third) = letter(&android, key.device_id(), key.key_code(), meta);
                let press = Press {
                    down,
                    code,
                    scan: key.scan_code().max(0) as u32,
                    letter,
                    third,
                    shift: meta.shift_on(),
                    ctrl: meta.ctrl_on(),
                    alt: meta.alt_on() && !third,
                };
                self.lively = Instant::now() + Duration::from_secs(1);
                if self.app.key(press) { InputStatus::Handled } else { InputStatus::Unhandled }
            }
            _ => InputStatus::Unhandled,
        }) {}
    }

    /// Does what the app asked for. What takes time happens on a thread of its own.
    fn obey(&mut self) {
        if self.app.library.touched {
            look_at_machines(&mut self.app);
        }
        for command in self.app.take_commands() {
            match command {
                Command::Release => {
                    if let Some(new) = &self.app.release
                        && let Err(e) = on(&self.android, |env, activity| {
                            let url = env.new_string(new.url())?;
                            env.call_method(
                                activity,
                                "downloadRelease",
                                "(Ljava/lang/String;)V",
                                &[JValue::Object(&url)],
                            )?;
                            Ok(())
                        })
                    {
                        self.fail(format!("{e:#}"));
                    }
                }
                Command::PickImage => {
                    if let Err(e) = on(&self.android, |env, activity| {
                        env.call_method(activity, "pickImage", "()V", &[])?;
                        Ok(())
                    }) {
                        self.fail(format!("{e:#}"));
                    }
                }
                Command::Keyboard(true) => {
                    self.keyboard_seen = false;
                    let _ = java::keyboard(&self.android, true);
                }
                Command::Keyboard(false) => {
                    self.keyboard_seen = false;
                    let _ = java::keyboard(&self.android, false);
                }
                Command::Decline => self.shared = None,
                Command::Import { name, x64, target } => {
                    let Some(shared) = self.shared() else { continue };
                    let dir = self.app.library.dir.clone();
                    self.work(move || match host::import(shared.file, &dir, name, x64) {
                        Ok(image) => Report::Imported(image, target),
                        Err(e) => Report::Failed(format!("{e:#}")),
                    });
                }
                Command::ImportAppliance => {
                    let Some(shared) = self.shared() else { continue };
                    self.with_home(move |home| match home.import_appliance(shared.file) {
                        Ok(id) => Report::Arrived(id),
                        Err(e) => Report::Failed(format!("{e:#}")),
                    });
                }
                Command::ImportDisk { name, x64 } => {
                    let Some(shared) = self.shared() else { continue };
                    let name = self.app.library.free_name(stem(&name));
                    self.with_home(move |home| match home.import_disk(shared.file, &name, x64) {
                        Ok(id) => Report::Arrived(id),
                        Err(e) => Report::Failed(format!("{e:#}")),
                    });
                }
                Command::Start { id, size, restore } => {
                    self.with_home(move |home| match home.boot(id, size, restore) {
                        Ok(()) => Report::Done(String::new()),
                        Err(e) => Report::Failed(format!("{e:#}")),
                    });
                }
                Command::Offline { id, work } => self.with_home(move |home| home.work(id, work)),
                Command::Live(id, work) => self.with_home(move |home| home.live(id, work)),
                Command::Inspect(id, probe) => {
                    self.with_home(move |home| Report::Inspected(id, Box::new(home.inspect(id, probe))));
                }
                Command::Make { name, source } => {
                    let shelf = self.desk.shelf.clone();
                    self.make(move |goes_on| Ok(Report::Made(shelf.create(&name, &source, goes_on)?.name)));
                }
                Command::Prepare { name, guest, user, password } => {
                    let home = root(&self.android).and_then(|root| home(&root));
                    let account = Account { user, password, ..Account::default() };
                    self.make(move |goes_on| Ok(Report::Prepared(home?.prepare(&name, guest, account, goes_on)?)));
                }
                Command::StopMaking => self.unwanted.store(true, Ordering::Relaxed),
                Command::Open { space, words } => self.open(&space, &words),
                Command::Desktop { space, kind, room } => {
                    let running = lock(&SHELLS).desktop_of(&space);
                    match running {
                        Some(desktop) => self.display(Ok(desktop)),
                        None => self.show(&space, kind, &format!("{space} desktop"), room),
                    }
                }
                Command::Programs(space) => {
                    let shelf = self.desk.shelf.clone();
                    self.work(move || match shelf.programs(&space) {
                        Ok(programs) => Report::Programs(space, programs),
                        Err(e) => Report::Failed(format!("{e:#}")),
                    });
                }
                Command::Program { space, program, room } => self.start(&space, program, room),
                Command::ShutDown(number) => {
                    let desktops = lock(&SHELLS).desktops().to_vec();
                    desktops.iter().filter(|desktop| desktop.number == number).for_each(|desktop| desktop.hang_up());
                    self.counted = None;
                }
                Command::Stop(space) => {
                    lock(&SHELLS).stop(Some(&space));
                    self.counted = None;
                }
                Command::Delete(space) => {
                    let shelf = self.desk.shelf.clone();
                    self.work(move || {
                        lock(&SHELLS).stop(Some(&space));
                        match shelf.delete(&space) {
                            Ok(()) => Report::Gone(space),
                            Err(e) => Report::Failed(format!("{e:#}")),
                        }
                    });
                }
                Command::Copy(text) => self.copy(&text, false),
                Command::CopySecret(text) => self.copy(&text, true),
                Command::Paste => match java::pasted() {
                    Ok(text) if text.is_empty() => self.app.say("There is no text on the clipboard."),
                    Ok(text) => self.app.pasted(&text),
                    Err(e) => self.fail(format!("{e:#}")),
                },
                Command::Browse(link) => {
                    if let Err(e) = java::open("android.intent.action.VIEW", Some(&link), &[]) {
                        self.fail(format!("{e:#}"));
                    }
                }
                Command::Rights(work) => self.look_at_rights(work),
                Command::Agents => self.admit(),
            }
        }
    }

    fn shared(&mut self) -> Option<Shared> {
        let shared = self.shared.take();
        if shared.is_none() {
            self.fail("The shared file is no longer there. Share it again.".into());
        }
        shared
    }

    fn listen(&mut self) {
        while let Ok(news) = self.news.1.try_recv() {
            match news {
                News::Report(report) => {
                    // It may be about a machine that the app has not heard of yet.
                    if !matches!(report, Report::Making(..) | Report::Rights(..)) {
                        look_at_machines(&mut self.app);
                    }
                    self.app.report(report);
                }
                News::Release(update) => self.app.release = Some(update),
                News::Machines => {
                    look_at_machines(&mut self.app);
                    self.counted = None;
                }
                News::Trouble(title, text) => self.app.trouble(&title, &text),
                News::Typed(text) => {
                    self.app.typed(&text);
                    self.lively = Instant::now() + Duration::from_secs(1);
                }
                News::Back => {
                    self.app.back();
                }
                News::Look => self.look(),
                News::Shared(Ok(shared)) => {
                    self.app.incoming(&shared.name, shared.image);
                    self.shared = Some(shared);
                }
                News::Shared(Err(e)) => self.fail(format!("{e:#}")),
                News::Shown(Shown::Window(space, shell)) => {
                    self.app.joined(&space, shell);
                    self.counted = None;
                }
                News::Shown(Shown::Display(desktop)) => {
                    let (space, name, number) = (desktop.space.clone(), desktop.name.clone(), desktop.number);
                    self.app.displayed(&space, number, &name, desktop, true);
                    self.counted = None;
                }
                News::Shown(Shown::Made(space)) => self.app.report(Report::Added(space)),
                News::Shown(Shown::Gone(space)) => self.app.report(Report::Gone(space)),
                News::Wish(permissions) => {
                    let permissions: Vec<&str> = permissions.iter().map(String::as_str).collect();
                    if let Err(e) = java::wish(&self.android, &permissions) {
                        self.fail(format!("{e:#}"));
                    }
                }
                News::StopAll => {
                    // It is over for now, but whoever turned agents on wants them the next time as well.
                    self.app.agents = Err("They were stopped from the notification.".into());
                    self.app.dirty = true;
                    self.kept.clear();
                    self.counted = None;
                }
            }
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
        self.lively = self.lively.max(Instant::now() + Duration::from_millis(500));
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

/// What the first window starts with.
fn begin(android: &AndroidApp) -> Left {
    let (library, failure) = match root(android).and_then(|root| Library::open(&root.join("preview-1"))) {
        Ok(library) => (library, None),
        Err(e) => (Library::default(), Some(format!("{e:#}"))),
    };
    let mut app = App::new(library);
    app.open_clipboard = AndroidApp::sdk_version() < 29;
    app.cores = std::thread::available_parallelism().map_or(4, |n| n.get() as u32);
    if let Some(failure) = failure {
        app.report(Report::Failed(failure));
    }
    Left { app, news: mpsc::channel(), since: Instant::now(), kept: String::new() }
}

/// Makes the way in for agents, and opens the part of it that programs in spaces use.
fn agents(desk: &Desk, watch: &Arc<Watch>) -> Result<()> {
    if AGENTS.get().is_some() {
        return Ok(());
    }
    let home = home(&root(&desk.app)?)?;
    let _ = WATCH.set(watch.clone());
    let seen = watch.clone();
    std::thread::Builder::new().name("notices".into()).spawn(move || notify(&seen))?;
    let house = House {
        shelf: desk.shelf.clone(),
        helper: desk.helper.clone(),
        shells: &SHELLS,
        watch: watch.clone(),
        home,
        show: Box::new(|shown| tell(News::Shown(shown))),
    };
    let phone = phone::tools(&desk.shelf, |permissions| tell(News::Wish(permissions)));
    AGENTS.get_or_init(|| Agents::new(house, phone)).listen()
}

pub fn run(android: AndroidApp) {
    if let Err(e) = java::enter(&android) {
        // Without Java there is no window either.
        eprintln!("EmuPilot cannot start: {e:#}");
        return;
    }
    let left = lock(&LEFT).take();
    let is_first = left.is_none();
    let Left { app, news, since, kept } = left.unwrap_or_else(|| begin(&android));
    *lock(&LISTENER) = Some((news.0.clone(), android.create_waker()));
    if is_first && emupilot_core::update::IS_RELEASE && !app.library.dir.as_os_str().is_empty() {
        let dir = app.library.dir.clone();
        std::thread::spawn(move || {
            use emupilot_core::update;
            if let Ok(Some(new)) = update::find_in(&dir, update::is_preview(), &|url, path| {
                emupilot_space::images::download(url, path, &|_| true)
            }) {
                tell(News::Release(new));
            }
        });
    }
    let helper = java::libraries().unwrap_or_default().join("libemupilot_space.so");
    let desk = Desk { app: android.clone(), shelf: app.library.shelf.clone(), helper };
    let mut device = Device {
        fonts: fonts(&android),
        android: android.clone(),
        app,
        desk,
        unwanted: Arc::default(),
        kept,
        counted: None,
        described: None,
        glanced: Instant::now(),
        lively: Instant::now(),
        shared: None,
        news,
        since,
        metrics: Metrics { dp: 2.5, safe: Rect::new(0, 0, 0, 0), keyboard: 0 },
        keyboard_seen: false,
        measured: None,
    };
    device.app.dirty = true;
    match device.desk.ways() {
        Ok(ways) => device.app.ways = ways,
        Err(e) => device.fail(format!("{e:#}")),
    }
    if let Err(e) = agents(&device.desk, &device.app.watch) {
        device.fail(format!("{e:#}"));
    }
    look_at_machines(&mut device.app);
    if is_first && device.app.library.settings.agents {
        device.admit();
    }
    device.look();
    let (mut done, mut visible, mut ready) = (false, false, false);
    let mut handling_back = false;
    while !done {
        let wait = match (visible && ready, device.app.console().is_some() && Instant::now() < device.lively) {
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
                    device.app.watch.set_front(false);
                    window_is(None);
                    device.app.release();
                }
                MainEvent::Resume { .. } => {
                    visible = true;
                    device.app.watch.set_front(true);
                    device.app.dirty = true;
                    // Whoever comes back from the settings may have allowed something there.
                    device.look_at_rights(None);
                }
                MainEvent::InitWindow { .. } => {
                    if let Some(window) = android.native_window() {
                        ready = window.set_buffers_geometry(0, 0, Some(HardwareBufferFormat::R8G8B8A8_UNORM)).is_ok();
                    }
                    device.app.dirty = true;
                }
                MainEvent::TerminateWindow { .. } => {
                    ready = false;
                    device.app.release();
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
        let wanted = device.app.handles_back();
        if wanted != handling_back && AndroidApp::sdk_version() >= 33 && java::handle_back(&android, wanted).is_ok() {
            handling_back = wanted;
        }
        device.count();
        device.share_clipboard(false);
        if visible && ready {
            device.paint();
        }
    }
    *lock(&LISTENER) = None;
    let Device { app, news, since, kept, .. } = device;
    *lock(&LEFT) = Some(Left { app, news, since, kept });
}
