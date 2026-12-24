//! Sends the keyboard to a guest.
//!
//! While a guest has the keyboard, a low-level hook sees every key before Windows acts on it, the Windows key
//! and Alt+Tab included. The hook has a thread of its own: Windows quietly drops hooks that answer too
//! slowly, and the interface thread is busy at times.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};

use emupilot_core::display::Display;
use emupilot_core::vm::Session;
use windows::Win32::Foundation::*;
use windows::Win32::System::StationsAndDesktops::{GetThreadDesktop, HDESK, SetThreadDesktop};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{Cmd, app};
use crate::win::{instance, on_ui};

/// A PC set 1 make code, and whether it has an `E0` prefix.
pub type Code = (u8, bool);

const CTRL: u8 = 0x1D;
const ALT: u8 = 0x38;
const LEFT_CTRL: Code = (CTRL, false);
const LEFT_SHIFT: Code = (0x2A, false);

fn leaves(code: Code) -> bool {
    code.0 == CTRL || code.0 == ALT
}

fn modifies(code: Code) -> bool {
    leaves(code) || matches!(code, (0x2A | 0x36, false) | (0x5B | 0x5C, true))
}

// ---- What is pressed -----------------------------------------------------------------------------------

/// Who believes that a key is down. Both sides have to hear about its release.
#[derive(Debug, Default, Clone, Copy)]
struct Held {
    guest: bool,
    host: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    /// Ctrl+Alt went down and up with nothing in between: the user wants the keyboard back.
    Leave,
    FullScreen,
    CtrlAltDel,
    PreviousTab,
    NextTab,
    Capture,
}

#[derive(Debug, Default, PartialEq)]
struct Outcome {
    /// Keys to press (true) or release in the guest.
    send: Vec<(Code, bool)>,
    /// The host should see this event as well.
    pass: bool,
    action: Option<Action>,
}

/// The keys the user holds down right now.
#[derive(Default)]
struct Keys {
    down: BTreeMap<Code, Held>,
    /// Something happened since Ctrl+Alt went down, so letting go is not a request to leave.
    combined: bool,
}

impl Keys {
    fn both(&self) -> bool {
        let held = |code| self.down.contains_key(&(code, false)) || self.down.contains_key(&(code, true));
        held(CTRL) && held(ALT)
    }

    /// Modifiers that are down and that the guest has not heard of.
    fn modifiers(&mut self) -> Vec<(Code, bool)> {
        let missing = self.down.iter_mut().filter(|(code, held)| modifies(**code) && !held.guest);
        missing
            .map(|(code, held)| {
                held.guest = true;
                (*code, true)
            })
            .collect()
    }

    /// Lets go of everything in the guest while the user's fingers stay where they are.
    fn lift(&mut self) -> Vec<(Code, bool)> {
        let held = self.down.iter_mut().filter(|(_, held)| held.guest);
        held.map(|(code, held)| {
            held.guest = false;
            (*code, false)
        })
        .collect()
    }

    fn press(&mut self, code: Code) -> Outcome {
        let both = self.both();
        let repeated = self.down.get(&code).copied();
        if both && !leaves(code) {
            self.combined = true;
            let action = match code {
                (0x1C, _) => Some(Action::FullScreen),
                (0x52, true) => Some(Action::CtrlAltDel),
                (0x4B, true) => Some(Action::PreviousTab),
                (0x4D, true) => Some(Action::NextTab),
                (0x37, true) => Some(Action::Capture),
                _ => None,
            };
            if let Some(action) = action {
                self.down.entry(code).or_default();
                let action = repeated.is_none().then_some(action);
                return Outcome { send: self.lift(), pass: false, action };
            }
        }
        // A key that was down before the guest got the keyboard, or whose shortcut was carried out, repeats.
        if repeated.is_some_and(|held| !held.guest) {
            return Outcome::default();
        }
        if leaves(code) && !both {
            self.combined = false;
        }
        let mut send = if modifies(code) { Vec::new() } else { self.modifiers() };
        self.down.entry(code).or_default().guest = true;
        send.push((code, true));
        Outcome { send, ..Default::default() }
    }

    fn release(&mut self, code: Code) -> Outcome {
        let both = self.both();
        // The host saw this key go down before the guest got the keyboard.
        let Some(held) = self.down.remove(&code) else { return Outcome { pass: true, ..Default::default() } };
        let mut send = Vec::new();
        if held.guest {
            send.push((code, false));
        }
        let leave = leaves(code) && both && !self.combined;
        if leave {
            send.extend(self.lift());
        }
        Outcome { send, pass: held.host, action: leave.then_some(Action::Leave) }
    }

    /// Notes a key that is down without telling the guest.
    fn note(&mut self, code: Code) {
        self.down.entry(code).or_default().host = true;
        self.combined = self.both();
    }
}

// ---- Where the keys go ---------------------------------------------------------------------------------

#[derive(Default)]
struct State {
    target: Option<Arc<Session>>,
    keys: Keys,
}

static STATE: Mutex<State> = Mutex::new(State { target: None, keys: Keys { down: BTreeMap::new(), combined: false } });
static HOOKED: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap()
}

impl State {
    fn deliver(&mut self, keys: Vec<(Code, bool)>) {
        let Some(session) = &self.target else { return };
        for ((code, extended), down) in keys {
            // The keys 1 to 9.
            if down && (0x02..=0x0A).contains(&code) && !extended && self.keys.both() {
                session.tap(code);
            } else {
                session.display.key(code, extended, down);
            }
        }
    }

    fn carry_out(&mut self, outcome: Outcome) -> bool {
        self.deliver(outcome.send);
        let cmd = match outcome.action {
            None => return outcome.pass,
            Some(Action::Leave) => {
                // Whatever is typed next belongs to the host, even if the interface takes a moment to react.
                self.target = None;
                on_ui(|| app().console.leave());
                return outcome.pass;
            }
            Some(Action::FullScreen) => Cmd::FullScreen,
            Some(Action::CtrlAltDel) => Cmd::SendCad,
            Some(Action::PreviousTab) => Cmd::PreviousTab,
            Some(Action::NextTab) => Cmd::NextTab,
            Some(Action::Capture) => Cmd::CaptureScreen,
        };
        on_ui(move || app().run(cmd, None));
        outcome.pass
    }
}

pub fn active() -> bool {
    state().target.is_some()
}

/// Every key goes to this guest from now on.
pub fn enter(session: &Arc<Session>) {
    let mut state = state();
    if state.target.as_ref().is_some_and(|t| Arc::ptr_eq(t, session)) {
        return;
    }
    let lifted = state.keys.lift();
    state.deliver(lifted);
    if state.target.replace(session.clone()).is_none() {
        state.keys = Keys::default();
        held_on_host().for_each(|code| state.keys.note(code));
        tell_hook(WM_HOOK);
    }
    follow_locks(&session.display);
}

pub fn leave() {
    let mut state = state();
    let lifted = state.keys.lift();
    state.deliver(lifted);
    *state = State::default();
    tell_hook(WM_UNHOOK);
}

/// Before a click or a turn of the wheel: the guest has to know about modifiers that were pressed before it
/// got the keyboard, and Ctrl+Alt+click is not a request to leave.
pub fn before_pointer() {
    let mut state = state();
    if state.target.is_some() {
        state.keys.combined |= state.keys.both();
        let modifiers = state.keys.modifiers();
        state.deliver(modifiers);
    }
}

/// Sends the key that made the guest get the keyboard.
pub fn first_key(w: WPARAM, l: LPARAM) {
    let Some(code) = message_code(w, l) else { return };
    let mut state = state();
    // The host saw it go down, so it has to see it come up.
    state.keys.down.insert(code, Held { guest: true, host: true });
    let mut send = state.keys.modifiers();
    send.push((code, true));
    state.deliver(send);
}

/// A key message for the console. They only arrive for keys the hook lets through, and when there is no hook.
pub fn window_key(w: WPARAM, l: LPARAM, down: bool) {
    let Some(code) = message_code(w, l) else { return };
    if HOOKED.load(Ordering::Relaxed) && is_lock(VIRTUAL_KEY(w.0 as u16)) {
        return;
    }
    let mut state = state();
    if state.target.is_none() {
        return;
    }
    let outcome = if down { state.keys.press(code) } else { state.keys.release(code) };
    if down && let Some(held) = state.keys.down.get_mut(&code) {
        held.host = true;
    }
    state.carry_out(outcome);
}

pub fn message_code(w: WPARAM, l: LPARAM) -> Option<Code> {
    code_of(VIRTUAL_KEY(w.0 as u16), (l.0 >> 16) as u32 & 0xFF, l.0 & 1 << 24 != 0)
}

fn is_lock(key: VIRTUAL_KEY) -> bool {
    matches!(key, VK_CAPITAL | VK_NUMLOCK | VK_SCROLL)
}

/// The code a guest expects for a key, or none for keys that stay with the host.
fn code_of(key: VIRTUAL_KEY, scancode: u32, extended: bool) -> Option<Code> {
    match key {
        VK_VOLUME_MUTE | VK_VOLUME_DOWN | VK_VOLUME_UP | VK_SLEEP => None,
        VK_NUMLOCK => Some((0x45, false)),
        // Pause shares its code with Num Lock; the guest side knows it as Ctrl+Num Lock.
        VK_PAUSE => Some((0x46, true)),
        VK_SNAPSHOT => Some((0x37, true)),
        // The hook calls this one extended, but no keyboard sends it that way.
        VK_RSHIFT => Some((0x36, false)),
        _ if scancode & 0x7F == 0 => {
            // Made up by a program that only gave the key's meaning.
            let code = unsafe { MapVirtualKeyW(key.0 as u32, MAPVK_VK_TO_VSC_EX) };
            // Windows may name the key of the keypad instead, which has the same code.
            let gray = matches!(
                key,
                VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE
            );
            (code != 0).then_some((code as u8 & 0x7F, extended || gray || code >> 8 == 0xE0))
        }
        _ => Some((scancode as u8 & 0x7F, extended)),
    }
}

/// Keys that are down as far as the host knows.
fn held_on_host() -> impl Iterator<Item = Code> {
    // Mouse buttons come first, and Shift, Ctrl and Alt also exist without a side.
    let keys = (0x08..=0xFEu16).filter(|vk| !(0x10..=0x12).contains(vk));
    keys.filter(|vk| unsafe { GetAsyncKeyState(*vk as i32) } < 0).filter_map(|vk| code_of(VIRTUAL_KEY(vk), 0, false))
}

/// Presses the lock keys whose state differs from the host's keyboard. Guests that never report their lights
/// are left alone after one attempt, because every other press would make it worse.
pub fn follow_locks(display: &Display) {
    let on = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0 as i32) } & 1 != 0;
    let lights = display.leds();
    let wrong = [(VK_NUMLOCK, 1 << 1, 0x45), (VK_CAPITAL, 1 << 2, 0x3A)]
        .into_iter()
        .filter(|(k, bit, _)| on(*k) != (lights & bit != 0));
    let wrong: Vec<_> = wrong.collect();
    if !wrong.is_empty() && display.may_correct_locks() {
        for (_, _, code) in wrong {
            display.key(code, false, true);
            display.key(code, false, false);
        }
    }
}

// ---- The hook ------------------------------------------------------------------------------------------

const WM_HOOK: u32 = WM_APP + 1;
const WM_UNHOOK: u32 = WM_APP + 2;

fn tell_hook(message: u32) {
    static THREAD: OnceLock<u32> = OnceLock::new();
    let thread = *THREAD.get_or_init(|| {
        let (ready, started) = mpsc::channel();
        // Hooks work per desktop, and new threads start on the one of the process.
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.map_or(0, |d| d.0 as isize);
        let _ = std::thread::Builder::new().name("keyboard".into()).spawn(move || run(desktop, ready));
        started.recv().unwrap_or(0)
    });
    if thread != 0 {
        let _ = unsafe { PostThreadMessageW(thread, message, WPARAM(0), LPARAM(0)) };
    }
}

fn run(desktop: isize, ready: mpsc::Sender<u32>) {
    let mut message = MSG::default();
    unsafe {
        if SetThreadDesktop(HDESK(desktop as *mut _)).is_err() {
            return;
        }
        // Creates the queue that messages can be posted to.
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let (from, to) = (EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_DESKTOPSWITCH);
        let _ = SetWinEventHook(from, to, None, Some(desktop_switched), 0, 0, WINEVENT_OUTOFCONTEXT);
        let _ = ready.send(GetCurrentThreadId());

        let mut hook = HHOOK::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            match message.message {
                WM_HOOK if hook.is_invalid() => {
                    hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(instance()), 0).unwrap_or_default();
                }
                WM_UNHOOK if !hook.is_invalid() => {
                    let _ = UnhookWindowsHookEx(std::mem::take(&mut hook));
                }
                _ => {}
            }
            HOOKED.store(!hook.is_invalid(), Ordering::Relaxed);
            DispatchMessageW(&message);
        }
    }
}

/// The lock screen and the Ctrl+Alt+Del screen keep what happens to the keys to themselves.
unsafe extern "system" fn desktop_switched(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let mut state = state();
    let lifted = state.keys.lift();
    state.deliver(lifted);
    state.keys = Keys::default();
}

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if !handle(info, matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN)) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// Returns whether the host may see the event.
fn handle(info: &KBDLLHOOKSTRUCT, down: bool) -> bool {
    let mut state = state();
    if state.target.is_none() {
        return true;
    }
    let key = VIRTUAL_KEY(info.vkCode as u16);
    if key == VK_PACKET {
        if down {
            let send = typed(info.scanCode as u16);
            state.deliver(send);
        }
        return false;
    }
    if info.scanCode & 0x200 != 0 {
        // Windows makes up a left Ctrl for AltGr and releases Shift around keypad keys. The guest does the
        // same by itself. Only a release that the host waits for matters.
        let waiting = key == VK_LCONTROL && !down && state.keys.down.get(&LEFT_CTRL).is_some_and(|held| held.host);
        return waiting && state.keys.release(LEFT_CTRL).pass;
    }
    let Some(code) = code_of(key, info.scanCode & 0xFF, info.flags.contains(LLKHF_EXTENDED)) else { return true };
    let outcome = if down { state.keys.press(code) } else { state.keys.release(code) };
    // The lights of the keyboard follow the host, which therefore has to know as well.
    state.carry_out(outcome) || is_lock(key)
}

/// Plays a key the way the hook reports it, and returns whether the host would see it too.
#[cfg(test)]
pub fn play(key: VIRTUAL_KEY, scancode: u32, extended: bool, down: bool) -> bool {
    let flags = if extended { LLKHF_EXTENDED } else { KBDLLHOOKSTRUCT_FLAGS(0) };
    handle(&KBDLLHOOKSTRUCT { vkCode: key.0 as u32, scanCode: scancode, flags, ..Default::default() }, down)
}

/// Keys that type a character from a program such as an on-screen keyboard.
fn typed(unit: u16) -> Vec<(Code, bool)> {
    let key = unsafe { VkKeyScanW(unit) };
    let Some(code) = (key != -1).then(|| code_of(VIRTUAL_KEY(key as u16 & 0xFF), 0, false)).flatten() else {
        return Vec::new();
    };
    match key >> 8 {
        0 => vec![(code, true), (code, false)],
        1 => vec![(LEFT_SHIFT, true), (code, true), (code, false), (LEFT_SHIFT, false)],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT_ALT: Code = (ALT, false);
    const T: Code = (0x14, false);
    const ENTER: Code = (0x1C, false);
    const RIGHT: Code = (0x4D, true);

    fn sent(keys: &[(Code, bool)]) -> Outcome {
        Outcome { send: keys.to_vec(), ..Default::default() }
    }

    #[test]
    fn ctrl_alt_leaves_the_guest() {
        let mut k = Keys::default();
        assert_eq!(k.press(LEFT_CTRL), sent(&[(LEFT_CTRL, true)]));
        assert_eq!(k.press(LEFT_ALT), sent(&[(LEFT_ALT, true)]));
        // The guest is left without a key held down.
        let left = k.release(LEFT_ALT);
        assert_eq!(left.send, [(LEFT_ALT, false), (LEFT_CTRL, false)]);
        assert_eq!((left.pass, left.action), (false, Some(Action::Leave)));
        // The other key is let go a moment later.
        assert_eq!(k.release(LEFT_CTRL), Outcome::default());
    }

    #[test]
    fn combinations_with_ctrl_alt_belong_to_the_guest() {
        let mut k = Keys::default();
        k.press(LEFT_CTRL);
        k.press(LEFT_ALT);
        assert_eq!(k.press(T), sent(&[(T, true)]));
        assert_eq!(k.release(T), sent(&[(T, false)]));
        assert_eq!(k.release(LEFT_ALT), sent(&[(LEFT_ALT, false)]));
        assert_eq!(k.release(LEFT_CTRL), sent(&[(LEFT_CTRL, false)]));
        assert!(k.down.is_empty());
        // The next time starts afresh.
        k.press(LEFT_ALT);
        k.press(LEFT_CTRL);
        assert_eq!(k.release(LEFT_ALT).action, Some(Action::Leave));
    }

    #[test]
    fn shortcuts_stay_with_the_app_and_can_be_repeated() {
        let mut k = Keys::default();
        k.press(LEFT_CTRL);
        k.press(LEFT_ALT);
        let next = k.press(RIGHT);
        assert_eq!(next.action, Some(Action::NextTab));
        assert_eq!(next.send, [(LEFT_CTRL, false), (LEFT_ALT, false)]);
        // Holding the key does nothing, pressing it again does.
        assert_eq!(k.press(RIGHT), Outcome::default());
        assert_eq!(k.release(RIGHT), Outcome::default());
        assert_eq!(k.press(RIGHT).action, Some(Action::NextTab));
        k.release(RIGHT);
        // A combination for the new guest arrives complete.
        assert_eq!(k.press(T), sent(&[(LEFT_CTRL, true), (LEFT_ALT, true), (T, true)]));
        k.release(T);
        assert_eq!(k.release(LEFT_ALT).action, None);
        assert_eq!(k.release(LEFT_CTRL).action, None);
    }

    #[test]
    fn keys_from_before_reach_both_sides() {
        // Ctrl+Alt+Enter pressed in the app has just shown the guest full screen.
        let mut k = Keys::default();
        [LEFT_CTRL, LEFT_ALT, ENTER].into_iter().for_each(|code| k.note(code));
        assert_eq!(k.press(ENTER), Outcome::default(), "holding the keys does not leave full screen again");
        let up = Outcome { pass: true, ..Default::default() };
        assert_eq!(k.release(ENTER), up);
        assert_eq!(k.release(LEFT_ALT), up);
        assert_eq!(k.release(LEFT_CTRL), up);

        // Ctrl held while the pointer moves in.
        k.note(LEFT_CTRL);
        assert_eq!(k.press(T), sent(&[(LEFT_CTRL, true), (T, true)]));
        assert_eq!(k.release(LEFT_CTRL), Outcome { send: vec![(LEFT_CTRL, false)], pass: true, action: None });
        // A release that nobody waits for in the guest.
        assert_eq!(k.release(ENTER), up);
    }

    #[test]
    fn keys_have_the_codes_guests_expect() {
        assert_eq!(code_of(VK_RSHIFT, 0x36, true), Some((0x36, false)));
        assert_eq!(code_of(VK_NUMLOCK, 0x45, true), Some((0x45, false)));
        assert_eq!(code_of(VK_PAUSE, 0x45, false), Some((0x46, true)));
        assert_eq!(code_of(VK_RCONTROL, 0x1D, true), Some((CTRL, true)));
        assert_eq!(code_of(VK_VOLUME_UP, 0x30, true), None);
        // Without a scan code.
        assert_eq!(code_of(VK_LEFT, 0, false), Some((0x4B, true)));
        assert_eq!(code_of(VK_LWIN, 0, false), Some((0x5B, true)));
    }
}
