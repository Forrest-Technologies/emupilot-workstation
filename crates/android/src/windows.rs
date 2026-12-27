//! The windows on a display of programs: which there are, and a manager for displays without a desktop, on which every
//! program fills the whole display like an app of Android does.

use crate::console::Pane;
use anyhow::{Context, Result};
use std::{
    os::unix::net::UnixStream,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    errors::ReplyError,
    properties::{WmHints, WmSizeHints},
    protocol::{
        ErrorKind, Event,
        xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageData, ClientMessageEvent, ConfigureNotifyEvent,
            ConfigureRequestEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus,
            MapState, NotifyMode, PropMode, StackMode, Window, WindowClass,
        },
    },
    rust_connection::{DefaultStream, RustConnection},
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        UTF8_STRING,
        WM_DELETE_WINDOW,
        WM_PROTOCOLS,
        WM_STATE,
        WM_TAKE_FOCUS,
        _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST,
        _NET_CLOSE_WINDOW,
        _NET_CURRENT_DESKTOP,
        _NET_DESKTOP_GEOMETRY,
        _NET_FRAME_EXTENTS,
        _NET_NUMBER_OF_DESKTOPS,
        _NET_REQUEST_FRAME_EXTENTS,
        _NET_SUPPORTED,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_NAME,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_SPLASH,
        _NET_WM_WINDOW_TYPE_TOOLBAR,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WORKAREA,
    }
}

/// A connection to the server of a display.
pub struct Windows {
    x: RustConnection,
    root: Window,
    atoms: Atoms,
}

/// A window that is gone, which may happen at any time, is no reason to give up.
fn there<T>(answer: Result<T, ReplyError>) -> Result<Option<T>, ReplyError> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(ReplyError::X11Error(e)) if matches!(e.error_kind, ErrorKind::Window | ErrorKind::Drawable) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Windows {
    pub fn connect(socket: &Path) -> Result<Self> {
        let stream = UnixStream::connect(socket).context("The display does not answer")?;
        let (stream, _) = DefaultStream::from_unix_stream(stream)?;
        let x = RustConnection::connect_to_stream(stream, 0).context("The display does not answer")?;
        let root = x.setup().roots.first().context("The display has no screen")?.root;
        let atoms = Atoms::new(&x)?.reply()?;
        Ok(Self { x, root, atoms })
    }

    /// Says how large letters are, for the programs that start from now on. The terminal that every X server has would
    /// otherwise use letters that nobody can read on a phone.
    pub fn set_dots(&self, dots: u32) -> Result<()> {
        let mut text = format!("Xft.dpi:\t{dots}\n");
        // The second one is what the menus of Debian start.
        for class in ["XTerm", "UXTerm"] {
            text += &format!(
                "{class}*faceName:\tmonospace\n{class}*faceSize:\t11\n{class}*background:\t#0c1018\n\
                 {class}*foreground:\t#ecf2fc\n{class}*saveLines:\t5000\n{class}*selectToClipboard:\ttrue\n"
            );
        }
        let (kind, name) = (AtomEnum::STRING, AtomEnum::RESOURCE_MANAGER);
        self.x.change_property8(PropMode::REPLACE, self.root, name, kind, text.as_bytes())?.check()?;
        Ok(())
    }

    fn numbers(&self, window: Window, name: Atom) -> Result<Option<Vec<u32>>, ReplyError> {
        let answer = self.x.get_property(false, window, name, AtomEnum::ANY, 0, 1024)?.reply();
        Ok(there(answer)?.and_then(|property| Some(property.value32()?.collect())))
    }

    fn text(&self, window: Window, name: Atom) -> Result<Option<String>, ReplyError> {
        let answer = self.x.get_property(false, window, name, AtomEnum::ANY, 0, 256)?.reply();
        let Some(property) = there(answer)?.filter(|property| property.format == 8 && !property.value.is_empty())
        else {
            return Ok(None);
        };
        // What is not Unicode has Latin letters.
        let latin = |e: std::string::FromUtf8Error| e.into_bytes().into_iter().map(char::from).collect();
        Ok(Some(String::from_utf8(property.value).unwrap_or_else(latin)))
    }

    /// The windows of programs, the first one that was opened first.
    pub fn all(&self) -> Result<Vec<Pane>> {
        let ids = match self.numbers(self.root, self.atoms._NET_CLIENT_LIST)? {
            Some(ids) => ids,
            None => self.find(self.root, 2)?,
        };
        let active = self.active()?;
        ids.into_iter().filter_map(|id| self.look(id, active).transpose()).collect()
    }

    fn active(&self) -> Result<Window, ReplyError> {
        let active = self.numbers(self.root, self.atoms._NET_ACTIVE_WINDOW)?;
        Ok(active.and_then(|active| active.first().copied()).unwrap_or(NONE))
    }

    /// Managers that do not keep a list at least mark what is a window of a program, also inside of their frames.
    fn find(&self, within: Window, depth: u32) -> Result<Vec<Window>> {
        let Some(tree) = there(self.x.query_tree(within)?.reply())? else { return Ok(Vec::new()) };
        let mut found = Vec::new();
        for child in tree.children {
            if self.numbers(child, self.atoms.WM_STATE)?.is_some() {
                found.push(child);
            } else if depth > 1 {
                found.extend(self.find(child, depth - 1)?);
            }
        }
        Ok(found)
    }

    fn look(&self, id: Window, active: Window) -> Result<Option<Pane>> {
        let Some(size) = there(self.x.get_geometry(id)?.reply())? else { return Ok(None) };
        let Some(corner) = there(self.x.translate_coordinates(id, self.root, 0, 0)?.reply())? else { return Ok(None) };
        let title = match self.text(id, self.atoms._NET_WM_NAME)? {
            Some(title) => Some(title),
            None => self.text(id, AtomEnum::WM_NAME.into())?,
        };
        let class = self.text(id, AtomEnum::WM_CLASS.into())?.unwrap_or_default();
        let states = self.numbers(id, self.atoms._NET_WM_STATE)?.unwrap_or_default();
        Ok(Some(Pane {
            id,
            title: title.unwrap_or_default(),
            // The name of the program itself, and then that of the kind of program.
            program: class.split('\0').nth(1).unwrap_or_default().to_owned(),
            place: [corner.dst_x.into(), corner.dst_y.into(), size.width.into(), size.height.into()],
            is_active: id == active,
            is_hidden: states.contains(&self.atoms._NET_WM_STATE_HIDDEN),
        }))
    }

    /// The part of the display that maximized windows fill, as left, top, width and height.
    pub fn area(&self) -> Result<Option<[u32; 4]>> {
        let area = self.numbers(self.root, self.atoms._NET_WORKAREA)?;
        Ok(area.and_then(|area| area.first_chunk().copied()))
    }

    /// Lets maximized windows fill a display that has become larger. IceWM only makes them smaller with it, and with
    /// each keyboard that comes and goes half of the display would stay empty.
    pub fn stretch(&self, [left, top, width, height]: [u32; 4]) -> Result<()> {
        let atoms = &self.atoms;
        for id in self.numbers(self.root, atoms._NET_CLIENT_LIST)?.unwrap_or_default() {
            let states = self.numbers(id, atoms._NET_WM_STATE)?.unwrap_or_default();
            let is = |state| states.contains(&state);
            if !is(atoms._NET_WM_STATE_MAXIMIZED_HORZ) || !is(atoms._NET_WM_STATE_MAXIMIZED_VERT) {
                continue;
            }
            let Some(size) = there(self.x.get_geometry(id)?.reply())? else { continue };
            let Some(corner) = there(self.x.translate_coordinates(id, self.root, 0, 0)?.reply())? else { continue };
            let missing = |end: u32, at: i16, length: u16| {
                let missing = u32::try_from(end as i32 - i32::from(at) - i32::from(length)).unwrap_or(0);
                // Less than that is its border, or a line that does not fit any more.
                if missing > 48 { missing } else { 0 }
            };
            let wider = missing(left + width, corner.dst_x, size.width);
            let higher = missing(top + height, corner.dst_y, size.height);
            if wider + higher > 0 {
                let (width, height) = (u32::from(size.width) + wider, u32::from(size.height) + higher);
                let new = ConfigureWindowAux::new().width(width).height(height);
                self.x.configure_window(id, &new)?.ignore_error();
            }
        }
        Ok(self.x.sync()?)
    }

    /// Brings a window to the front, and gives it the keys.
    pub fn activate(&self, id: u32) -> Result<()> {
        // 2 is for those who do what a person asks for.
        self.request(id, self.atoms._NET_ACTIVE_WINDOW, [2, CURRENT_TIME, 0, 0, 0])
    }

    /// Does what the button in the title of a window does.
    #[cfg(all(test, target_arch = "aarch64"))]
    pub fn maximize(&self, id: u32) -> Result<()> {
        let atoms = &self.atoms;
        let (across, down) = (atoms._NET_WM_STATE_MAXIMIZED_HORZ, atoms._NET_WM_STATE_MAXIMIZED_VERT);
        self.request(id, atoms._NET_WM_STATE, [1, across, down, 2, 0])
    }

    /// Asks the manager to do something with a window.
    fn request(&self, id: Window, what: Atom, data: [u32; 5]) -> Result<()> {
        let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
        self.x.send_event(false, self.root, mask, ClientMessageEvent::new(32, id, what, data))?.check()?;
        Ok(())
    }

    /// Asks a window to close, like the button for that does. The program may ask whether to save something first.
    pub fn close(&self, id: u32) -> Result<()> {
        if self.understands(id, self.atoms.WM_DELETE_WINDOW)? {
            self.say(id, self.atoms.WM_DELETE_WINDOW)?;
        } else {
            self.x.kill_client(id)?;
        }
        Ok(self.x.sync()?)
    }

    fn understands(&self, id: Window, word: Atom) -> Result<bool, ReplyError> {
        Ok(self.numbers(id, self.atoms.WM_PROTOCOLS)?.is_some_and(|words| words.contains(&word)))
    }

    fn say(&self, id: Window, word: Atom) -> Result<(), ReplyError> {
        let message = ClientMessageEvent::new(32, id, self.atoms.WM_PROTOCOLS, [word, CURRENT_TIME, 0, 0, 0]);
        self.x.send_event(false, id, EventMask::NO_EVENT, message)?.ignore_error();
        Ok(())
    }
}

/// A window that the manager looks after.
struct Managed {
    id: Window,
    /// It has the whole display. Others are in the middle, above those.
    is_main: bool,
    /// How large it wants to be.
    size: (u32, u32),
}

/// Looks after the windows of a display on which nobody else does.
pub struct Manager {
    windows: Windows,
    size: (u32, u32),
    /// The last one has the keys.
    all: Vec<Managed>,
}

impl Manager {
    pub fn new(socket: &Path) -> Result<Self> {
        let windows = Windows::connect(socket)?;
        let (x, root, atoms) = (&windows.x, windows.root, &windows.atoms);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY | EventMask::STRUCTURE_NOTIFY;
        let attributes = ChangeWindowAttributesAux::new().event_mask(mask).background_pixel(0x0c1018);
        x.change_window_attributes(root, &attributes)?.check().context("Somebody else manages this display")?;
        x.clear_area(false, root, 0, 0, 0, 0)?;
        // Programs ask by this window who the manager is.
        let own = x.generate_id()?;
        let inside = WindowClass::INPUT_ONLY;
        x.create_window(0, own, root, -1, -1, 1, 1, 0, inside, 0, &CreateWindowAux::new())?;
        for window in [root, own] {
            let name = atoms._NET_SUPPORTING_WM_CHECK;
            x.change_property32(PropMode::REPLACE, window, name, AtomEnum::WINDOW, &[own])?;
        }
        x.change_property8(PropMode::REPLACE, own, atoms._NET_WM_NAME, atoms.UTF8_STRING, b"EmuPilot")?;
        let known = [
            atoms._NET_ACTIVE_WINDOW,
            atoms._NET_CLIENT_LIST,
            atoms._NET_CLOSE_WINDOW,
            atoms._NET_FRAME_EXTENTS,
            atoms._NET_REQUEST_FRAME_EXTENTS,
            atoms._NET_SUPPORTING_WM_CHECK,
            atoms._NET_WM_NAME,
            atoms._NET_WM_STATE,
            atoms._NET_WM_STATE_FULLSCREEN,
            atoms._NET_WM_STATE_MAXIMIZED_HORZ,
            atoms._NET_WM_STATE_MAXIMIZED_VERT,
            atoms._NET_WM_WINDOW_TYPE,
            atoms._NET_WORKAREA,
        ];
        x.change_property32(PropMode::REPLACE, root, atoms._NET_SUPPORTED, AtomEnum::ATOM, &known)?;
        for (name, value) in [(atoms._NET_NUMBER_OF_DESKTOPS, 1), (atoms._NET_CURRENT_DESKTOP, 0)] {
            x.change_property32(PropMode::REPLACE, root, name, AtomEnum::CARDINAL, &[value])?;
        }
        let place = x.get_geometry(root)?.reply()?;
        let mut manager = Self { windows, size: (0, 0), all: Vec::new() };
        manager.resized((place.width.into(), place.height.into()))?;
        manager.list()?;
        Ok(manager)
    }

    /// Does its work until the display is gone. `count` is how many windows there are.
    pub fn run(mut self, count: &AtomicUsize) -> Result<()> {
        loop {
            self.windows.x.flush()?;
            let event = self.windows.x.wait_for_event()?;
            match self.hear(event) {
                // Something is always just being closed by its program.
                Ok(()) | Err(ReplyError::X11Error(_)) => {}
                Err(e) => return Err(e.into()),
            }
            count.store(self.all.len(), Ordering::Relaxed);
        }
    }

    fn at(&self, id: Window) -> Option<usize> {
        self.all.iter().position(|window| window.id == id)
    }

    fn hear(&mut self, event: Event) -> Result<(), ReplyError> {
        match event {
            Event::MapRequest(asks) => self.open(asks.window),
            Event::ConfigureRequest(asks) => self.move_as(asks),
            Event::UnmapNotify(news) => self.gone(news.window),
            Event::DestroyNotify(news) => self.gone(news.window),
            Event::ConfigureNotify(news) if news.window == self.windows.root => {
                self.resized((news.width.into(), news.height.into()))
            }
            // Fingers and mice give the keys to what they touch.
            Event::EnterNotify(news) if news.mode == NotifyMode::NORMAL => match self.at(news.event) {
                Some(at) if at + 1 < self.all.len() => self.raise(at, false),
                _ => Ok(()),
            },
            Event::ClientMessage(message) => self.asked(message.type_, message.window, message.data),
            _ => Ok(()),
        }
    }

    fn open(&mut self, id: Window) -> Result<(), ReplyError> {
        if let Some(at) = self.at(id) {
            self.windows.x.map_window(id)?;
            return self.raise(at, true);
        }
        let (x, atoms) = (&self.windows.x, &self.windows.atoms);
        let Some(attributes) = there(x.get_window_attributes(id)?.reply())? else { return Ok(()) };
        if attributes.override_redirect || attributes.map_state != MapState::UNMAPPED {
            return x.map_window(id)?.check();
        }
        let Some(place) = there(x.get_geometry(id)?.reply())? else { return Ok(()) };
        let owner = self.windows.numbers(id, AtomEnum::WM_TRANSIENT_FOR.into())?;
        let kinds = self.windows.numbers(id, atoms._NET_WM_WINDOW_TYPE)?.unwrap_or_default();
        let small = [
            atoms._NET_WM_WINDOW_TYPE_DIALOG,
            atoms._NET_WM_WINDOW_TYPE_DOCK,
            atoms._NET_WM_WINDOW_TYPE_SPLASH,
            atoms._NET_WM_WINDOW_TYPE_TOOLBAR,
            atoms._NET_WM_WINDOW_TYPE_UTILITY,
        ];
        let hints = WmSizeHints::get_normal_hints(x, id)?.reply()?.unwrap_or_default();
        let is_fixed = hints.max_size.is_some() && hints.max_size == hints.min_size;
        let is_small = owner.is_some_and(|owner| owner.first().is_some_and(|owner| *owner != NONE))
            || is_fixed
            || kinds.first().is_some_and(|kind| small.contains(kind));
        let window = Managed { id, is_main: !is_small, size: (place.width.into(), place.height.into()) };
        let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::ENTER_WINDOW);
        x.change_window_attributes(id, &mask)?;
        x.configure_window(id, &ConfigureWindowAux::new().border_width(0))?;
        x.change_property32(PropMode::REPLACE, id, atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL, &[0; 4])?;
        // Those that draw their own frames leave them out when they fill the screen.
        let states = [atoms._NET_WM_STATE_MAXIMIZED_VERT, atoms._NET_WM_STATE_MAXIMIZED_HORZ];
        let states = if window.is_main { &states[..] } else { &[] };
        x.change_property32(PropMode::REPLACE, id, atoms._NET_WM_STATE, AtomEnum::ATOM, states)?;
        self.fit(&window)?;
        let x = &self.windows.x;
        x.change_property32(PropMode::REPLACE, id, self.windows.atoms.WM_STATE, self.windows.atoms.WM_STATE, &[1, 0])?;
        x.map_window(id)?;
        self.all.push(window);
        self.list()?;
        self.raise(self.all.len() - 1, true)
    }

    /// Where a window goes: left, top, width, height.
    fn place(&self, window: &Managed) -> [i32; 4] {
        let (wide, high) = (self.size.0 as i32, self.size.1 as i32);
        if window.is_main {
            return [0, 0, wide, high];
        }
        let (w, h) = (window.size.0 as i32, window.size.1 as i32);
        [((wide - w) / 2).max(0), ((high - h) / 2).max(0), w, h]
    }

    fn fit(&self, window: &Managed) -> Result<(), ReplyError> {
        let [x, y, w, h] = self.place(window);
        let place = ConfigureWindowAux::new().x(x).y(y).width(w.max(1) as u32).height(h.max(1) as u32);
        self.windows.x.configure_window(window.id, &place)?;
        // One that is where it was already hears of it only this way, and some wait for it.
        let news = ConfigureNotifyEvent {
            response_type: x11rb::protocol::xproto::CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: window.id,
            window: window.id,
            above_sibling: NONE,
            x: x as i16,
            y: y as i16,
            width: w as u16,
            height: h as u16,
            border_width: 0,
            override_redirect: false,
        };
        self.windows.x.send_event(false, window.id, EventMask::STRUCTURE_NOTIFY, news)?;
        Ok(())
    }

    /// A window wants to be somewhere else, or of another size.
    fn move_as(&mut self, asks: ConfigureRequestEvent) -> Result<(), ReplyError> {
        if let Some(at) = self.at(asks.window) {
            let window = &mut self.all[at];
            if !window.is_main {
                window.size = (asks.width.into(), asks.height.into());
            }
            return self.fit(&self.all[at]);
        }
        self.windows.x.configure_window(asks.window, &ConfigureWindowAux::from_configure_request(&asks))?;
        Ok(())
    }

    fn gone(&mut self, id: Window) -> Result<(), ReplyError> {
        let Some(at) = self.at(id) else { return Ok(()) };
        self.all.remove(at);
        // It may only be hidden, and then has to look like one that was never there.
        let atoms = &self.windows.atoms;
        self.windows
            .x
            .change_property32(PropMode::REPLACE, id, atoms.WM_STATE, atoms.WM_STATE, &[0, 0])?
            .ignore_error();
        self.list()?;
        match self.all.len() {
            0 => self.focus(None),
            count => self.raise(count - 1, true),
        }
    }

    /// Gives a window the keys, and with `above` puts it above the others.
    fn raise(&mut self, at: usize, above: bool) -> Result<(), ReplyError> {
        let window = self.all.remove(at);
        let (id, is_main) = (window.id, window.is_main);
        self.all.push(window);
        if above {
            let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            self.windows.x.configure_window(id, &above)?;
            // What is small would be lost behind what fills the display.
            for small in self.all.iter().filter(|other| is_main && !other.is_main) {
                self.windows.x.configure_window(small.id, &above)?;
            }
        }
        self.focus(Some(id))
    }

    fn focus(&self, id: Option<Window>) -> Result<(), ReplyError> {
        let (x, atoms) = (&self.windows.x, &self.windows.atoms);
        let name = atoms._NET_ACTIVE_WINDOW;
        x.change_property32(PropMode::REPLACE, self.windows.root, name, AtomEnum::WINDOW, &[id.unwrap_or(NONE)])?;
        let Some(id) = id else {
            x.set_input_focus(InputFocus::POINTER_ROOT, self.windows.root, CURRENT_TIME)?.ignore_error();
            return Ok(());
        };
        if WmHints::get(x, id)?.reply()?.and_then(|hints| hints.input).unwrap_or(true) {
            x.set_input_focus(InputFocus::POINTER_ROOT, id, CURRENT_TIME)?.ignore_error();
        }
        if self.windows.understands(id, atoms.WM_TAKE_FOCUS)? {
            self.windows.say(id, atoms.WM_TAKE_FOCUS)?;
        }
        Ok(())
    }

    /// The display is larger or smaller than before.
    fn resized(&mut self, size: (u32, u32)) -> Result<(), ReplyError> {
        if self.size == size {
            return Ok(());
        }
        self.size = size;
        let (x, root, atoms) = (&self.windows.x, self.windows.root, &self.windows.atoms);
        let area = [0, 0, size.0, size.1];
        x.change_property32(PropMode::REPLACE, root, atoms._NET_WORKAREA, AtomEnum::CARDINAL, &area)?;
        let name = atoms._NET_DESKTOP_GEOMETRY;
        x.change_property32(PropMode::REPLACE, root, name, AtomEnum::CARDINAL, &area[2..])?;
        self.all.iter().try_for_each(|window| self.fit(window))
    }

    /// Tells everybody which windows there are, in the order in which they were opened.
    fn list(&self) -> Result<(), ReplyError> {
        let mut ids: Vec<u32> = self.all.iter().map(|window| window.id).collect();
        let name = self.windows.atoms._NET_CLIENT_LIST;
        let before = self.windows.numbers(self.windows.root, name)?.unwrap_or_default();
        ids.sort_by_key(|id| before.iter().position(|other| other == id).unwrap_or(usize::MAX));
        self.windows.x.change_property32(PropMode::REPLACE, self.windows.root, name, AtomEnum::WINDOW, &ids)?;
        Ok(())
    }

    /// What programs, and the app, ask of a manager.
    fn asked(&mut self, what: Atom, id: Window, data: ClientMessageData) -> Result<(), ReplyError> {
        let atoms = &self.windows.atoms;
        let extents = atoms._NET_FRAME_EXTENTS;
        if what == atoms._NET_REQUEST_FRAME_EXTENTS {
            self.windows.x.change_property32(PropMode::REPLACE, id, extents, AtomEnum::CARDINAL, &[0; 4])?;
            return Ok(());
        }
        let Some(at) = self.at(id) else { return Ok(()) };
        if what == atoms._NET_ACTIVE_WINDOW {
            return self.raise(at, true);
        }
        if what == atoms._NET_CLOSE_WINDOW {
            return self.windows.say(id, atoms.WM_DELETE_WINDOW);
        }
        if what != atoms._NET_WM_STATE {
            return Ok(());
        }
        let [how, first, second, ..] = data.as_data32();
        let mut states = self.windows.numbers(id, atoms._NET_WM_STATE)?.unwrap_or_default();
        // Nothing is ever small that could fill the display, so only the way it is drawn changes.
        for state in [first, second].into_iter().filter(|state| *state != NONE) {
            let is_on = states.contains(&state);
            states.retain(|other| *other != state);
            if how == 1 || (how == 2 && !is_on) {
                states.push(state);
            }
        }
        let is_full = states.contains(&atoms._NET_WM_STATE_FULLSCREEN);
        self.windows.x.change_property32(PropMode::REPLACE, id, atoms._NET_WM_STATE, AtomEnum::ATOM, &states)?;
        if is_full && !self.all[at].is_main {
            self.all[at].is_main = true;
            return self.fit(&self.all[at]);
        }
        Ok(())
    }
}
