//! A session with the app that is operated from outside, for guests that take long to install.
//!
//! `ui_operate` keeps its virtual machines in the folder `EMUPILOT_UI_SESSION` names. It carries out the lines
//! that are added to `in.txt` there, and answers each one in `out.txt`. A guest that is still running at the
//! end stays running, and the next session finds it again.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::result::Result;
use std::sync::mpsc::channel;

use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

use emupilot_core::model::SharedFolder;

use super::*;
use crate::app::{app, try_app};
use crate::keyboard::play;

/// Runs `work` where the windows live and waits for what it returns.
fn ui<R: Send + 'static>(work: impl FnOnce(&App) -> R + Send + 'static) -> Option<R> {
    let (answer, result) = channel();
    on_ui(move || drop(answer.send(work(&app()))));
    result.recv_timeout(Duration::from_secs(20)).ok()
}

fn pause(milliseconds: u64) {
    std::thread::sleep(Duration::from_millis(milliseconds));
}

/// From a pixel of the guest's screen to one of the console.
fn on_console(app: &App, x: i32, y: i32) -> isize {
    let Some(session) = app.console.vm().and_then(|vm| vm.session()) else { return 0 };
    let (w, h) = session.display.size();
    let r = app.console.view((w, h));
    let place = |v: i32, start: f32, shown: f32, size: usize| (start + (v as f32 + 0.5) * shown / size as f32) as i32;
    ((place(x, r.x, r.w, w) & 0xFFFF) | place(y, r.y, r.h, h) << 16) as isize
}

fn mouse(messages: &'static [(u32, usize)], x: i32, y: i32) {
    for (message, w) in messages {
        ui(move |app| {
            POINTER_OVER.set(app.console.hwnd.get());
            send(app.console.hwnd.get(), *message, *w, on_console(app, x, y));
        });
        pause(40);
    }
}

const MOVE: (u32, usize) = (WM_MOUSEMOVE, 0);
const CLICK: &[(u32, usize)] = &[MOVE, (WM_LBUTTONDOWN, 1), (WM_LBUTTONUP, 0)];
const DOUBLE_CLICK: &[(u32, usize)] =
    &[MOVE, (WM_LBUTTONDOWN, 1), (WM_LBUTTONUP, 0), (WM_LBUTTONDOWN, 1), (WM_LBUTTONUP, 0)];
const RIGHT_CLICK: &[(u32, usize)] = &[MOVE, (WM_RBUTTONDOWN, 2), (WM_RBUTTONUP, 0)];

/// Keys the way the hook sees them.
fn keys(keys: &[VIRTUAL_KEY], down: bool) {
    for key in keys.iter().copied() {
        let code = unsafe { MapVirtualKeyW(key.0 as u32, MAPVK_VK_TO_VSC) };
        let extended = matches!(
            key,
            VK_LEFT
                | VK_RIGHT
                | VK_UP
                | VK_DOWN
                | VK_HOME
                | VK_END
                | VK_PRIOR
                | VK_NEXT
                | VK_INSERT
                | VK_DELETE
                | VK_LWIN
        );
        ui(move |_| play(key, code, extended, down));
        pause(12);
    }
}

fn chord(names: &str) -> Result<(), String> {
    let key = |name: &str| {
        Ok(match name {
            "ctrl" => VK_LCONTROL,
            "alt" => VK_LMENU,
            "shift" => VK_LSHIFT,
            "win" => VK_LWIN,
            "enter" => VK_RETURN,
            "esc" => VK_ESCAPE,
            "tab" => VK_TAB,
            "space" => VK_SPACE,
            "delete" => VK_DELETE,
            "left" => VK_LEFT,
            "right" => VK_RIGHT,
            "up" => VK_UP,
            "down" => VK_DOWN,
            "f4" => VK_F4,
            "f5" => VK_F5,
            _ if name.len() == 1 => VIRTUAL_KEY(unsafe { VkKeyScanW(name.as_bytes()[0] as u16) } as u16 & 0xFF),
            _ => return Err(format!("there is no key '{name}'")),
        })
    };
    let mut pressed = names.split('+').map(key).collect::<Result<Vec<_>, String>>()?;
    keys(&pressed, true);
    pressed.reverse();
    keys(&pressed, false);
    Ok(())
}

fn type_text(text: &str) {
    for unit in text.replace("\\n", "\r").encode_utf16() {
        let scan = unsafe { VkKeyScanW(unit) } as u16;
        let key = [VIRTUAL_KEY(scan & 0xFF)];
        let shift: &[VIRTUAL_KEY] = if scan >> 8 & 1 != 0 { &[VK_LSHIFT] } else { &[] };
        keys(shift, true);
        keys(&key, true);
        keys(&key, false);
        keys(shift, false);
    }
}

/// Every window the app shows, topmost first. Questions about agents have a thread of their own.
fn windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, l: LPARAM) -> BOOL {
        if is_visible(hwnd) {
            unsafe { (*(l.0 as *mut Vec<HWND>)).push(hwnd) };
        }
        true.into()
    }
    let mut found = Vec::new();
    let _ = unsafe { EnumDesktopWindows(None, Some(collect), LPARAM(&mut found as *mut _ as isize)) };
    found
}

fn window(title: &str) -> Result<HWND, String> {
    windows().into_iter().find(|h| text_of(*h).contains(title)).ok_or_else(|| format!("no window '{title}'"))
}

/// The wizard with Automated setup, page by page.
fn wizard(d: &Driver, iso: &str, user: &str, password: &str, folder: &Path) -> String {
    on_ui(|| app().run(Cmd::NewVm, None));
    let w = d.dialog("Create machine");
    let mut pages = String::new();
    let mut page = |name: &str| {
        d.shot(w, &format!("windows-wizard-{name}"));
        let _ = write!(pages, "{name}: {} / ", d.text(w, 4));
    };
    page("start");
    d.click(w, OK);
    d.set(w, 23, iso);
    pause(1500);
    page("disc");
    d.click(w, OK);
    for (id, text) in [(34, user), (35, user), (36, password), (37, password)] {
        d.set(w, id, text);
    }
    page("account");
    d.click(w, OK);
    d.set(w, 50, "Windows 11");
    d.set(w, 51, &folder.join("Virtual Machines").join("Windows 11").to_string_lossy());
    page("name");
    for name in ["next-1", "next-2", "next-3"] {
        d.click(w, OK);
        pause(500);
        if !d.dialogs().contains(&w) {
            break;
        }
        page(name);
    }
    pages
}

fn status(app: &App) -> String {
    let mut text = String::new();
    for vm in app.vms.borrow().iter() {
        let s = vm.status();
        let size = vm.session().map(|s| s.display.size());
        let _ = write!(
            text,
            "{}: {:?}, {:?}, {:?}, activity {:?}, has input {}, unity {}, adapter {:?}; ",
            vm.name(),
            s.power,
            s.guest,
            size,
            s.activity.is_some(),
            app.console.has_input(),
            app.unity.borrow().contains_key(&vm.id),
            s.config.display.adapter,
        );
    }
    text
}

fn command(name: &str) -> Option<Cmd> {
    Some(match name {
        "power-on" => Cmd::PowerOn,
        "power-off" => Cmd::PowerOff,
        "pause" => Cmd::TogglePause,
        "reset" => Cmd::Reset,
        "shut-down" => Cmd::ShutDownGuest,
        "restart" => Cmd::RestartGuest,
        "unity" => Cmd::ToggleSeamless,
        "full-screen" => Cmd::FullScreen,
        "console-view" => Cmd::ConsoleView,
        "fit-guest" => Cmd::FitGuest,
        "fit-window" => Cmd::FitWindow,
        "autofit" => Cmd::ToggleAutofit,
        "grab" => Cmd::GrabInput,
        "cad" => Cmd::SendCad,
        "install-tools" => Cmd::InstallTools,
        "snapshot" => Cmd::TakeSnapshot,
        "revert" => Cmd::RevertToSnapshot,
        "settings" => Cmd::Settings,
        "game-mouse" => Cmd::ToggleGameMouse,
        "home" => Cmd::SelectTab(0),
        "next-tab" => Cmd::NextTab,
        _ => return None,
    })
}

fn carry_out(d: &Driver, folder: &Path, line: &str) -> Result<String, String> {
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let words: Vec<&str> = rest.split_whitespace().collect();
    let number =
        |i: usize| words.get(i).and_then(|w| w.parse::<i32>().ok()).ok_or(format!("number {} is missing", i + 1));
    let gone = || "the interface does not answer".to_owned();
    match verb {
        "status" => return ui(status).ok_or_else(gone),
        "run" => {
            let cmd = command(rest).ok_or(format!("there is no command '{rest}'"))?;
            // Not waited for, because it may open a dialog.
            on_ui(move || app().run(cmd, None));
        }
        "shot" => capture(ui(|app| app.hwnd.get().0 as isize).map(|h| HWND(h as *mut _)).ok_or_else(gone)?, rest),
        "windows" => {
            let mut list = String::new();
            for (i, hwnd) in windows().into_iter().enumerate() {
                let r = window_rect(hwnd);
                let _ = write!(
                    list,
                    "{i}: '{}' {},{} {}x{}; ",
                    text_of(hwnd),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top
                );
                if !rest.is_empty() && r.right > r.left && r.bottom > r.top {
                    capture(hwnd, &format!("{rest}-{i}"));
                }
            }
            return Ok(list);
        }
        "guest" => {
            let vm = ui(|app| app.console.vm().or_else(|| app.current_vm())).flatten().ok_or("no guest is shown")?;
            vm.screenshot(&shots().join(format!("{rest}.png"))).map_err(|e| format!("{e:#}"))?;
        }
        "move" => mouse(&[MOVE], number(0)?, number(1)?),
        "click" => mouse(CLICK, number(0)?, number(1)?),
        "double-click" => mouse(DOUBLE_CLICK, number(0)?, number(1)?),
        "right-click" => mouse(RIGHT_CLICK, number(0)?, number(1)?),
        "drag" => {
            let (from, to) = ((number(0)?, number(1)?), (number(2)?, number(3)?));
            mouse(&[MOVE, (WM_LBUTTONDOWN, 1)], from.0, from.1);
            for step in 1..=10 {
                let at = |a: i32, b: i32| a + (b - a) * step / 10;
                mouse(&[(WM_MOUSEMOVE, 1)], at(from.0, to.0), at(from.1, to.1));
            }
            mouse(&[(WM_LBUTTONUP, 0)], to.0, to.1);
        }
        "type" => type_text(rest),
        "chord" => chord(rest)?,
        "wizard" => {
            let [iso, user, password] = words[..] else { return Err("disc, user and password are needed".into()) };
            return Ok(wizard(d, iso, user, password, folder));
        }
        // A button of a dialog, by its number: `press 1 Install EmuPilot Tools`.
        "press" => {
            let title = rest.split_once(' ').map_or("", |r| r.1);
            d.click(window(title)?, number(0)? as Id);
        }
        // A button of the question on top, by its place: `answer 0`.
        "answer" => {
            let is_dialog = |h: &HWND| {
                let mut class = [0u16; 16];
                let n = unsafe { GetClassNameW(*h, &mut class) } as usize;
                String::from_utf16_lossy(&class[..n]) == "#32770"
            };
            let question = windows().into_iter().find(is_dialog).ok_or("nothing is asked")?;
            send(question, TDM_CLICK_BUTTON.0 as u32, 100 + number(0)? as usize, 0);
        }
        // The button of the note about an agent.
        "take" => {
            let click = |app: &App| {
                let hwnd = app.console.note().surface.hwnd.get();
                let r = client_rect(hwnd);
                for (message, w) in CLICK {
                    send(hwnd, *message, *w, ((r.right - r.bottom) | (r.bottom / 2) << 16) as isize);
                }
                is_visible(hwnd)
            };
            if !ui(click).ok_or_else(gone)? {
                return Err("there is no note".into());
            }
        }
        // A click in one of the guest's windows in Seamless: `press-in 40 40 Notepad`.
        "press-in" => {
            let title = rest.splitn(3, ' ').nth(2).unwrap_or_default();
            let hwnd = window(title)?;
            let at = ((number(0)? & 0xFFFF) | number(1)? << 16) as isize;
            for (message, w) in CLICK {
                send(hwnd, *message, *w, at);
                pause(40);
            }
        }
        "close" => _ = unsafe { PostMessageW(Some(window(rest)?), WM_CLOSE, WPARAM(0), LPARAM(0)) },
        "place" => {
            let (x, y, w, h) = (number(0)?, number(1)?, number(2)?, number(3)?);
            let title = rest.splitn(5, ' ').nth(4).unwrap_or_default();
            let _ = unsafe { MoveWindow(window(title)?, x, y, w, h, true) };
        }
        "send-file" => {
            let file = PathBuf::from(rest);
            on_ui(move || {
                let app = app();
                if let Some(vm) = app.current_vm() {
                    crate::seamless::send_files(&app, &vm, vec![file]);
                }
            });
        }
        // A command to the engine: `qmp query-blockstats`, or `qmp device_del {"id":"disk1"}`.
        "qmp" => {
            let (command, arguments) = rest.split_once(' ').unwrap_or((rest, "null"));
            let arguments = serde_json::from_str(arguments).map_err(|e| e.to_string())?;
            let session = ui(|app| app.current_vm()).flatten().and_then(|vm| vm.session()).ok_or("nothing runs")?;
            return session.qmp.execute(command, arguments).map(|v| v.to_string()).map_err(|e| format!("{e:#}"));
        }
        "clipboard" => {
            let vm = ui(|app| app.current_vm()).flatten().ok_or("no guest is shown")?;
            vm.edit(false, |c| c.options.copy_paste = rest == "on").map_err(|e| format!("{e:#}"))?;
        }
        // `share on C:/some/folder`, `share read-only ...`, or `share off`.
        "share" => {
            let (how, path) = rest.split_once(' ').unwrap_or((rest, ""));
            let vm = ui(|app| app.current_vm()).flatten().ok_or("no guest is shown")?;
            let (enabled, read_only, path) = (how != "off", how == "read-only", path.replace('/', "\\"));
            vm.edit(false, |c| {
                let shared = &mut c.options.shared_folders;
                shared.enabled = enabled;
                if enabled {
                    let name = path.rsplit('\\').next().unwrap_or_default().to_owned();
                    shared.folders.retain(|f| f.name != name);
                    shared.folders.push(SharedFolder { name, path, read_only, enabled });
                }
            })
            .map_err(|e| format!("{e:#}"))?;
        }
        // A guest that boots from a folder with an EFI program in it.
        "card" => {
            let (path, folder) = (rest.to_owned(), folder.join("Virtual Machines").join("Card"));
            ui(move |app| {
                let mut new = NewVm::recommended(catalog::guest("alpine-arm64", Arch::HOST), "Card", folder, 4);
                new.disk = NewDisk::Create { gib: 1, preallocate: false };
                let mut new = new.create(&app.env.qemu().unwrap()).unwrap();
                new = app.add_to_library(&new).map(|vm| vm.file.clone()).unwrap();
                let vm = app.vms.borrow().iter().find(|vm| vm.file == new).cloned().unwrap();
                vm.edit(true, |c| {
                    let drive = format!("if=none,id=card,format=raw,readonly=on,file=fat:{path}");
                    let device = "virtio-blk-pci,drive=card,bootindex=0";
                    c.options.extra_args = ["-drive", &drive, "-device", device].map(str::to_owned).into();
                })
                .unwrap();
            })
            .ok_or_else(gone)?;
        }
        // How busy the app and the guest's screen are: `speed 5`.
        "speed" => {
            let sample = |thread: u32| {
                let cpu = |times: &dyn Fn(*mut FILETIME, *mut FILETIME, *mut FILETIME, *mut FILETIME)| {
                    let mut t = [FILETIME::default(); 4];
                    let [a, b, kernel, user] = &mut t;
                    times(a, b, kernel, user);
                    let ms = |t: &FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 1e4;
                    ms(&t[2]) + ms(&t[3])
                };
                let (all, one) = unsafe {
                    let handle = OpenThread(THREAD_QUERY_INFORMATION, false, thread).unwrap_or_default();
                    let all = cpu(&|a, b, c, d| _ = GetProcessTimes(GetCurrentProcess(), a, b, c, d));
                    let one = cpu(&|a, b, c, d| _ = GetThreadTimes(handle, a, b, c, d));
                    let _ = CloseHandle(handle);
                    (all, one)
                };
                let counts = ui(|app| {
                    let session = app.console.vm().and_then(|vm| vm.session());
                    (session.map_or(0, |s| s.display.updates()), app.console.paints.get())
                });
                (counts.unwrap_or_default(), all, one, Instant::now())
            };
            let before = sample(d.thread);
            pause(number(0)? as u64 * 1000);
            let after = sample(d.thread);
            let ms = (after.3 - before.3).as_secs_f64() * 1000.0;
            let rate = |a: u32, b: u32| (b - a) as f64 * 1000.0 / ms;
            return Ok(format!(
                "{:.0} changes/s, {:.0} paints/s, app CPU {:.1}%, interface thread {:.1}%",
                rate(before.0.0, after.0.0),
                rate(before.0.1, after.0.1),
                (after.1 - before.1) / ms * 100.0,
                (after.2 - before.2) / ms * 100.0
            ));
        }
        "launch" => {
            let path = rest.to_owned();
            on_ui(move || app().run(Cmd::LaunchApp(path), None));
        }
        _ => return Err("this is not a command".into()),
    }
    Ok("done".into())
}

#[test]
#[ignore = "waits for commands"]
fn ui_operate() {
    let Some(folder) = std::env::var_os("EMUPILOT_UI_SESSION").map(PathBuf::from) else { return };
    let (input, output) = (folder.join("in.txt"), folder.join("out.txt"));
    let f = std::mem::ManuallyDrop::new(Fixture::open("operate", folder.clone()));
    f.app.load_library();
    f.app.refresh();
    f.app.agents.listen(crate::agents::socket(&folder.join("data")), || {});
    let _ = std::fs::write(&input, "");
    let thread = unsafe { GetCurrentThreadId() };
    let desktop = f.desktop.0 as isize;
    std::thread::spawn(move || {
        let _ = unsafe { SetThreadDesktop(HDESK(desktop as *mut _)) };
        let d = Driver { thread };
        let mut done = 0;
        loop {
            pause(50);
            let text = std::fs::read_to_string(&input).unwrap_or_default();
            for line in text.lines().skip(done) {
                done += 1;
                if line == "quit" {
                    // Not a power off: the guests keep running.
                    std::process::exit(0);
                }
                let answer =
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| carry_out(&d, &folder, line))) {
                        Ok(Ok(answer)) => answer,
                        Ok(Err(problem)) => format!("PROBLEM: {problem}"),
                        Err(_) => "PROBLEM: it panicked".into(),
                    };
                let mut out = std::fs::File::options().append(true).create(true).open(&output).unwrap();
                writeln!(out, "{done} {line} => {answer}").unwrap();
            }
        }
    });
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if !crate::shell::accelerator(&message) {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    assert!(try_app().is_some());
}
